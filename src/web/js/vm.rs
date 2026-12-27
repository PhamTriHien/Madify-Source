#![allow(dead_code)]

use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};

use super::bytecode::{BytecodeChunk, ChunkPool, Op, UpvalueDesc};
use super::gc::{GcClosure, GcHeap, GcKind, GcUpvalue, UpvalueLoc};
use super::jit_x64::{
    self, JitCode, JitEntryFn, JIT_DEOPT_SENTINEL, JIT_STEP_BUDGET, JIT_TIER_UP_THRESHOLD,
};
use super::value::{AtomId, GcRef, Value};

const MAX_VM_FRAMES: usize = 256;
const BUDGET_BATCH_STRIDE: usize = 64;
const MAX_ARRAY_AUTO_EXTEND: usize = 1_048_576;
const MAX_STR_DEPTH: usize = 64;
const MAX_STR_BYTES: usize = 4 * 1024 * 1024;
const MAX_STR_VISITS: usize = 100_000;

#[derive(Clone, Debug)]
pub enum VmError {
    Throw(Value),
    TypeError(String),
    ReferenceError(String),
    RangeError(String),
    BudgetExceeded(String),
    Internal(String),
}

impl VmError {
    pub fn message(&self, heap: &GcHeap) -> String {
        match self {
            Self::Throw(val) => format_thrown_value(heap, *val),
            Self::TypeError(msg) => format!("TypeError: {msg}"),
            Self::ReferenceError(msg) => format!("ReferenceError: {msg}"),
            Self::RangeError(msg) => format!("RangeError: {msg}"),
            Self::BudgetExceeded(msg) => format!("BudgetExceeded: {msg}"),
            Self::Internal(msg) => format!("InternalError: {msg}"),
        }
    }
}

pub trait VmHost {
    fn get_global(&mut self, heap: &mut GcHeap, name: AtomId) -> Result<Value, VmError>;
    fn set_global(&mut self, heap: &mut GcHeap, name: AtomId, val: Value) -> Result<(), VmError>;
    fn call_host(
        &mut self,
        heap: &mut GcHeap,
        callee: Value,
        this_val: Value,
        args: &[Value],
    ) -> Result<Value, VmError>;
    fn get_host_prop(
        &mut self,
        heap: &mut GcHeap,
        obj: Value,
        key: AtomId,
    ) -> Result<Value, VmError>;
    fn set_host_prop(
        &mut self,
        heap: &mut GcHeap,
        obj: Value,
        key: AtomId,
        val: Value,
    ) -> Result<(), VmError>;
    fn check_budget(&mut self, step_inc: usize) -> Result<(), VmError>;

    fn has_global(&self, _heap: &GcHeap, _name: AtomId) -> bool {
        false
    }

    fn instance_of(
        &mut self,
        _heap: &mut GcHeap,
        _lhs: Value,
        _rhs: Value,
    ) -> Result<bool, VmError> {
        Ok(false)
    }
}

#[derive(Clone, Copy, Debug)]
struct CallFrame {
    chunk_id: u32,
    ip: usize,
    base: usize,
    local_count: usize,
    closure: Option<GcRef>,
    this_val: Value,
    is_strict: bool,
    try_base: usize,
}

#[derive(Clone, Copy, Debug)]
struct TryHandler {
    frame_idx: usize,
    stack_len: usize,
    catch_ip: usize,
}

#[derive(Debug)]
enum JitEntry {
    Compiled(JitCode),
    Unsupported,
}

#[derive(Debug)]
struct JitCacheSlot {
    code_len: usize,
    consts_len: usize,
    local_count: u16,
    entry: JitEntry,
}

#[derive(Debug, Default)]
struct JitCache {
    entries: HashMap<u32, JitCacheSlot>,
    pool_high_water: usize,
}

impl JitCache {
    fn clear(&mut self) {
        self.entries.clear();
        self.pool_high_water = 0;
    }

    fn get_or_compile(
        &mut self,
        pool: &ChunkPool,
        chunk_id: u32,
        compiled_chunks: &mut u64,
    ) -> Option<(JitEntryFn, usize, *const u64)> {
        if pool.len() < self.pool_high_water {
            self.entries.clear();
        }
        self.pool_high_water = pool.len();

        let chunk = pool.get(chunk_id)?;
        let stale = self.entries.get(&chunk_id).is_some_and(|slot| {
            slot.code_len != chunk.code.len()
                || slot.consts_len != chunk.consts.len()
                || slot.local_count != chunk.local_count
        });
        if stale {
            self.entries.remove(&chunk_id);
        }

        let slot = self.entries.entry(chunk_id).or_insert_with(|| {
            let entry = match jit_x64::compile_chunk(chunk) {
                Some(code) => {
                    *compiled_chunks = compiled_chunks.saturating_add(1);
                    JitEntry::Compiled(code)
                }
                None => JitEntry::Unsupported,
            };
            JitCacheSlot {
                code_len: chunk.code.len(),
                consts_len: chunk.consts.len(),
                local_count: chunk.local_count,
                entry,
            }
        });

        match &slot.entry {
            JitEntry::Compiled(code) => Some((
                code.entry(),
                code.local_count(),
                chunk.consts.as_ptr().cast::<u64>(),
            )),
            JitEntry::Unsupported => None,
        }
    }
}

#[derive(Debug, Default)]
pub struct Vm {
    frames: Vec<CallFrame>,
    stack: Vec<Value>,
    open_upvalues: Vec<(usize, GcRef)>,
    try_stack: Vec<TryHandler>,
    step_count: u64,
    pending_budget_steps: usize,
    jit_cache: JitCache,
    jit_locals: Vec<u64>,
    jit_compiled_chunks: u64,
    jit_executions: u64,
    jit_deopts: u64,
}

impl Vm {
    pub fn new() -> Self {
        Self::default()
    }

    #[inline]
    pub fn step_count(&self) -> u64 {
        self.step_count
    }

    #[inline]
    pub fn jit_stats(&self) -> (u64, u64, u64) {
        (
            self.jit_compiled_chunks,
            self.jit_executions,
            self.jit_deopts,
        )
    }

    pub fn clear_jit_cache(&mut self) {
        self.jit_cache.clear();
    }

    fn run_jit_prepared(
        &mut self,
        entry_fn: JitEntryFn,
        consts_ptr: *const u64,
        host: &mut dyn VmHost,
    ) -> Result<Option<Value>, VmError> {
        let mut budget = JIT_STEP_BUDGET;
        let ret_bits = unsafe { entry_fn(self.jit_locals.as_mut_ptr(), consts_ptr, &mut budget) };

        let steps_used = JIT_STEP_BUDGET.saturating_sub(budget).max(1);
        self.step_count = self.step_count.wrapping_add(steps_used);
        let budget_charge = self
            .pending_budget_steps
            .saturating_add(steps_used as usize);
        self.pending_budget_steps = 0;

        if ret_bits == JIT_DEOPT_SENTINEL {
            self.jit_deopts = self.jit_deopts.saturating_add(1);
            host.check_budget(budget_charge)?;
            return Ok(None);
        }

        host.check_budget(budget_charge)?;
        self.jit_executions = self.jit_executions.saturating_add(1);
        Ok(Some(jit_x64::value_from_bits(ret_bits)))
    }

    pub fn gc_safepoint(&self, heap: &mut GcHeap, pool: &ChunkPool) {
        if !heap.should_collect() {
            return;
        }
        let mut roots = Vec::with_capacity(
            self.stack.len() + self.frames.len() * 2 + self.open_upvalues.len() + 32,
        );
        for &v in &self.stack {
            if v.is_gc() {
                roots.push(v);
            }
        }
        for frame in &self.frames {
            if frame.this_val.is_gc() {
                roots.push(frame.this_val);
            }
            if let Some(cl) = frame.closure {
                roots.push(Value::from_gc(cl));
            }
        }
        for &(_, uv_ref) in &self.open_upvalues {
            roots.push(Value::from_gc(uv_ref));
        }
        pool.trace_consts(&mut roots);
        let collected = heap.collect(&roots);
        if collected > 0 {
            heap.shapes.bump_epoch();
        }
    }

    pub fn execute_chunk(
        &mut self,
        heap: &mut GcHeap,
        pool: &mut ChunkPool,
        host: &mut dyn VmHost,
        chunk_id: u32,
        this_val: Value,
        args: &[Value],
    ) -> Result<Value, VmError> {
        self.enter_frame(heap, pool, host, chunk_id, None, this_val, args)
    }

    pub fn call_closure(
        &mut self,
        heap: &mut GcHeap,
        pool: &mut ChunkPool,
        host: &mut dyn VmHost,
        closure_ref: GcRef,
        this_val: Value,
        args: &[Value],
    ) -> Result<Value, VmError> {
        let chunk_id = match heap.get(closure_ref) {
            Some(GcKind::Closure(cl)) => cl.chunk_id,
            _ => return Err(VmError::TypeError("Value is not a function".into())),
        };
        self.enter_frame(
            heap,
            pool,
            host,
            chunk_id,
            Some(closure_ref),
            this_val,
            args,
        )
    }

    fn enter_frame(
        &mut self,
        heap: &mut GcHeap,
        pool: &mut ChunkPool,
        host: &mut dyn VmHost,
        chunk_id: u32,
        closure: Option<GcRef>,
        this_val: Value,
        args: &[Value],
    ) -> Result<Value, VmError> {
        if self.frames.len() >= MAX_VM_FRAMES {
            return Err(VmError::RangeError(
                "Maximum call stack size exceeded".into(),
            ));
        }
        let (local_count, is_strict, hot_count) = {
            let chunk = pool
                .get_mut(chunk_id)
                .ok_or_else(|| VmError::Internal(format!("Invalid bytecode chunk id {chunk_id}")))?;
            chunk.hot_count = chunk.hot_count.saturating_add(1);
            (chunk_local_slots(chunk), chunk.is_strict, chunk.hot_count)
        };

        if hot_count >= JIT_TIER_UP_THRESHOLD {
            if let Some((entry_fn, jit_locals_n, consts_ptr)) =
                self.jit_cache
                    .get_or_compile(pool, chunk_id, &mut self.jit_compiled_chunks)
            {
                let copy_n = args.len().min(jit_locals_n);
                self.jit_locals.clear();
                self.jit_locals
                    .extend(args[..copy_n].iter().map(|v| v.raw_bits()));
                self.jit_locals
                    .resize(jit_locals_n, Value::UNDEFINED.raw_bits());
                if let Some(val) = self.run_jit_prepared(entry_fn, consts_ptr, host)? {
                    return Ok(val);
                }
            }
        }

        let entry_frame_depth = self.frames.len();
        let entry_stack_len = self.stack.len();
        let entry_try_len = self.try_stack.len();

        let copy_n = args.len().min(local_count);
        self.stack.reserve(local_count);
        self.stack.extend_from_slice(&args[..copy_n]);
        if local_count > copy_n {
            self.stack
                .resize(entry_stack_len + local_count, Value::UNDEFINED);
        }

        self.frames.push(CallFrame {
            chunk_id,
            ip: 0,
            base: entry_stack_len,
            local_count,
            closure,
            this_val,
            is_strict,
            try_base: entry_try_len,
        });

        self.run_loop(
            heap,
            pool,
            host,
            entry_frame_depth,
            entry_stack_len,
            entry_try_len,
        )
    }

    fn run_loop(
        &mut self,
        heap: &mut GcHeap,
        pool: &mut ChunkPool,
        host: &mut dyn VmHost,
        entry_frame_depth: usize,
        entry_stack_len: usize,
        entry_try_len: usize,
    ) -> Result<Value, VmError> {
        macro_rules! try_vm {
            ($expr:expr, $frame_idx:expr, $ip:expr) => {
                match $expr {
                    Ok(v) => v,
                    Err(err) => {
                        self.frames[$frame_idx].ip = $ip;
                        if let Some(fatal) = self.unwind_or_fail(
                            heap,
                            entry_frame_depth,
                            entry_stack_len,
                            entry_try_len,
                            err,
                        ) {
                            return Err(fatal);
                        }
                        continue;
                    }
                }
            };
        }

        loop {
            let frame_idx = self.frames.len() - 1;
            let frame = self.frames[frame_idx];
            let chunk_id = frame.chunk_id;
            let base = frame.base;
            let local_end = base + frame.local_count;
            let is_strict = frame.is_strict;
            let mut ip = frame.ip;

            let op = {
                let Some(chunk) = pool.get(chunk_id) else {
                    self.rollback_to_entry(heap, entry_frame_depth, entry_stack_len, entry_try_len);
                    return Err(VmError::Internal(format!(
                        "Missing bytecode chunk id {chunk_id}"
                    )));
                };
                if ip >= chunk.code.len() {
                    if let Some(ret_val) = self.finish_frame(heap, entry_frame_depth, Value::UNDEFINED) {
                        return Ok(ret_val);
                    }
                    continue;
                }
                chunk.code[ip]
            };
            ip += 1;

            self.step_count = self.step_count.wrapping_add(1);
            self.pending_budget_steps += 1;
            if self.pending_budget_steps >= BUDGET_BATCH_STRIDE {
                let inc = self.pending_budget_steps;
                self.pending_budget_steps = 0;
                if let Err(err) = host.check_budget(inc) {
                    self.rollback_to_entry(heap, entry_frame_depth, entry_stack_len, entry_try_len);
                    return Err(err);
                }
            }

            match op {
                Op::LoadConst(idx) => {
                    let val = {
                        let Some(chunk) = pool.get(chunk_id) else {
                            self.rollback_to_entry(
                                heap,
                                entry_frame_depth,
                                entry_stack_len,
                                entry_try_len,
                            );
                            return Err(VmError::Internal("Missing chunk".into()));
                        };
                        match chunk.consts.get(idx as usize).copied() {
                            Some(v) => v,
                            None => {
                                self.rollback_to_entry(
                                    heap,
                                    entry_frame_depth,
                                    entry_stack_len,
                                    entry_try_len,
                                );
                                return Err(VmError::Internal(format!(
                                    "Constant index {idx} out of bounds"
                                )));
                            }
                        }
                    };
                    self.stack.push(val);
                }
                Op::LoadUndef => self.stack.push(Value::UNDEFINED),
                Op::LoadNull => self.stack.push(Value::NULL),
                Op::LoadTrue => self.stack.push(Value::TRUE),
                Op::LoadFalse => self.stack.push(Value::FALSE),
                Op::LoadI32(v) => self.stack.push(Value::from_i32(v)),
                Op::LoadThis => self.stack.push(frame.this_val),
                Op::Pop => {
                    try_vm!(self.pop_operand(local_end), frame_idx, ip);
                }
                Op::Dup => {
                    let val = try_vm!(self.peek_operand(local_end), frame_idx, ip);
                    self.stack.push(val);
                }
                Op::Swap => {
                    let len = self.stack.len();
                    if len < local_end + 2 {
                        self.rollback_to_entry(
                            heap,
                            entry_frame_depth,
                            entry_stack_len,
                            entry_try_len,
                        );
                        return Err(VmError::Internal("Stack underflow on Swap".into()));
                    }
                    self.stack.swap(len - 1, len - 2);
                }

                Op::LoadLocal(slot) => {
                    let abs = base + slot as usize;
                    if abs >= local_end {
                        self.rollback_to_entry(
                            heap,
                            entry_frame_depth,
                            entry_stack_len,
                            entry_try_len,
                        );
                        return Err(VmError::Internal(format!(
                            "Local slot {slot} out of bounds"
                        )));
                    }
                    let val = self.stack[abs];
                    self.stack.push(val);
                }
                Op::StoreLocal(slot) => {
                    let val = try_vm!(self.peek_operand(local_end), frame_idx, ip);
                    let abs = base + slot as usize;
                    if abs >= local_end {
                        self.rollback_to_entry(
                            heap,
                            entry_frame_depth,
                            entry_stack_len,
                            entry_try_len,
                        );
                        return Err(VmError::Internal(format!(
                            "Local slot {slot} out of bounds"
                        )));
                    }
                    self.stack[abs] = val;
                }
                Op::IncLocal(slot, delta) => {
                    let abs = base + slot as usize;
                    if abs >= local_end {
                        self.rollback_to_entry(
                            heap,
                            entry_frame_depth,
                            entry_stack_len,
                            entry_try_len,
                        );
                        return Err(VmError::Internal(format!(
                            "Local slot {slot} out of bounds"
                        )));
                    }
                    let cur = self.stack[abs];
                    let next = if let Some(i) = cur.as_i32() {
                        match i.checked_add(delta as i32) {
                            Some(n) => Value::from_i32(n),
                            None => Value::from_f64(i as f64 + delta as f64),
                        }
                    } else {
                        let n = try_vm!(to_number(heap, cur), frame_idx, ip);
                        Value::from_number(n + delta as f64)
                    };
                    self.stack[abs] = next;
                    self.stack.push(next);
                }
                Op::PostIncLocal(slot, delta) => {
                    let abs = base + slot as usize;
                    if abs >= local_end {
                        self.rollback_to_entry(
                            heap,
                            entry_frame_depth,
                            entry_stack_len,
                            entry_try_len,
                        );
                        return Err(VmError::Internal(format!(
                            "Local slot {slot} out of bounds"
                        )));
                    }
                    let cur = self.stack[abs];
                    let (old_val, next) = if let Some(i) = cur.as_i32() {
                        let next = match i.checked_add(delta as i32) {
                            Some(n) => Value::from_i32(n),
                            None => Value::from_f64(i as f64 + delta as f64),
                        };
                        (cur, next)
                    } else {
                        let n = try_vm!(to_number(heap, cur), frame_idx, ip);
                        (Value::from_number(n), Value::from_number(n + delta as f64))
                    };
                    self.stack[abs] = next;
                    self.stack.push(old_val);
                }
                Op::LoadUpvalue(idx) => {
                    let val = try_vm!(self.read_upvalue(heap, frame.closure, idx), frame_idx, ip);
                    self.stack.push(val);
                }
                Op::StoreUpvalue(idx) => {
                    let val = try_vm!(self.peek_operand(local_end), frame_idx, ip);
                    try_vm!(
                        self.write_upvalue(heap, frame.closure, idx, val),
                        frame_idx,
                        ip
                    );
                }
                Op::CloseUpvalue(slot) => {
                    self.close_upvalue_at(heap, base + slot as usize);
                }

                Op::LoadGlobal(atom_raw) => {
                    self.frames[frame_idx].ip = ip;
                    let val = try_vm!(host.get_global(heap, AtomId(atom_raw)), frame_idx, ip);
                    self.stack.push(val);
                }
                Op::StoreGlobal(atom_raw) => {
                    let val = try_vm!(self.peek_operand(local_end), frame_idx, ip);
                    self.frames[frame_idx].ip = ip;
                    try_vm!(host.set_global(heap, AtomId(atom_raw), val), frame_idx, ip);
                }
                Op::TypeOfGlobal(atom_raw) => {
                    self.frames[frame_idx].ip = ip;
                    let atom = AtomId(atom_raw);
                    let val = match host.get_global(heap, atom) {
                        Ok(v) => v,
                        Err(VmError::ReferenceError(_)) => Value::UNDEFINED,
                        Err(err) => {
                            if let Some(fatal) = self.unwind_or_fail(
                                heap,
                                entry_frame_depth,
                                entry_stack_len,
                                entry_try_len,
                                err,
                            ) {
                                return Err(fatal);
                            }
                            continue;
                        }
                    };
                    let tag_atom = heap.interner.intern(typeof_str(heap, val));
                    self.stack.push(Value::from_atom(tag_atom));
                }

                Op::Add => {
                    let b = try_vm!(self.pop_operand(local_end), frame_idx, ip);
                    let a = try_vm!(self.pop_operand(local_end), frame_idx, ip);
                    let out = try_vm!(eval_add(heap, a, b), frame_idx, ip);
                    self.stack.push(out);
                }
                Op::Sub => {
                    let b = try_vm!(self.pop_operand(local_end), frame_idx, ip);
                    let a = try_vm!(self.pop_operand(local_end), frame_idx, ip);
                    let out = if let (Some(ai), Some(bi)) = (a.as_i32(), b.as_i32()) {
                        match ai.checked_sub(bi) {
                            Some(r) => Value::from_i32(r),
                            None => Value::from_f64(ai as f64 - bi as f64),
                        }
                    } else {
                        let af = try_vm!(to_number(heap, a), frame_idx, ip);
                        let bf = try_vm!(to_number(heap, b), frame_idx, ip);
                        Value::from_number(af - bf)
                    };
                    self.stack.push(out);
                }
                Op::Mul => {
                    let b = try_vm!(self.pop_operand(local_end), frame_idx, ip);
                    let a = try_vm!(self.pop_operand(local_end), frame_idx, ip);
                    let out = if let (Some(ai), Some(bi)) = (a.as_i32(), b.as_i32()) {
                        if (ai == 0 && bi < 0) || (bi == 0 && ai < 0) {
                            Value::from_f64(-0.0)
                        } else {
                            match ai.checked_mul(bi) {
                                Some(r) => Value::from_i32(r),
                                None => Value::from_f64(ai as f64 * bi as f64),
                            }
                        }
                    } else {
                        let af = try_vm!(to_number(heap, a), frame_idx, ip);
                        let bf = try_vm!(to_number(heap, b), frame_idx, ip);
                        Value::from_number(af * bf)
                    };
                    self.stack.push(out);
                }
                Op::Div => {
                    let b = try_vm!(self.pop_operand(local_end), frame_idx, ip);
                    let a = try_vm!(self.pop_operand(local_end), frame_idx, ip);
                    let af = try_vm!(to_number(heap, a), frame_idx, ip);
                    let bf = try_vm!(to_number(heap, b), frame_idx, ip);
                    self.stack.push(Value::from_number(af / bf));
                }
                Op::Mod => {
                    let b = try_vm!(self.pop_operand(local_end), frame_idx, ip);
                    let a = try_vm!(self.pop_operand(local_end), frame_idx, ip);
                    let out = match (a.as_i32(), b.as_i32()) {
                        (Some(ai), Some(bi)) if ai > 0 && bi > 0 => Value::from_i32(ai % bi),
                        _ => {
                            let af = try_vm!(to_number(heap, a), frame_idx, ip);
                            let bf = try_vm!(to_number(heap, b), frame_idx, ip);
                            Value::from_number(af % bf)
                        }
                    };
                    self.stack.push(out);
                }
                Op::Pow => {
                    let b = try_vm!(self.pop_operand(local_end), frame_idx, ip);
                    let a = try_vm!(self.pop_operand(local_end), frame_idx, ip);
                    let af = try_vm!(to_number(heap, a), frame_idx, ip);
                    let bf = try_vm!(to_number(heap, b), frame_idx, ip);
                    let out = if bf.is_nan() {
                        Value::NAN
                    } else if bf == 0.0 {
                        Value::from_i32(1)
                    } else if af.abs() == 1.0 && bf.is_infinite() {
                        Value::NAN
                    } else {
                        Value::from_number(af.powf(bf))
                    };
                    self.stack.push(out);
                }
                Op::Neg => {
                    let a = try_vm!(self.pop_operand(local_end), frame_idx, ip);
                    let out = if let Some(i) = a.as_i32() {
                        if i == 0 {
                            Value::from_f64(-0.0)
                        } else if i == i32::MIN {
                            Value::from_f64(-(i as f64))
                        } else {
                            Value::from_i32(-i)
                        }
                    } else {
                        let af = try_vm!(to_number(heap, a), frame_idx, ip);
                        Value::from_number(-af)
                    };
                    self.stack.push(out);
                }
                Op::Pos => {
                    let a = try_vm!(self.pop_operand(local_end), frame_idx, ip);
                    let out = if a.is_number() {
                        a
                    } else {
                        let af = try_vm!(to_number(heap, a), frame_idx, ip);
                        Value::from_number(af)
                    };
                    self.stack.push(out);
                }
                Op::Not => {
                    let a = try_vm!(self.pop_operand(local_end), frame_idx, ip);
                    self.stack.push(Value::from_bool(!is_truthy(heap, a)));
                }
                Op::BitNot => {
                    let a = try_vm!(self.pop_operand(local_end), frame_idx, ip);
                    let out = if let Some(i) = a.as_i32() {
                        Value::from_i32(!i)
                    } else {
                        let af = try_vm!(to_number(heap, a), frame_idx, ip);
                        Value::from_i32(!to_int32(af))
                    };
                    self.stack.push(out);
                }
                Op::TypeOf => {
                    let a = try_vm!(self.pop_operand(local_end), frame_idx, ip);
                    let tag_atom = heap.interner.intern(typeof_str(heap, a));
                    self.stack.push(Value::from_atom(tag_atom));
                }
                Op::Void => {
                    try_vm!(self.pop_operand(local_end), frame_idx, ip);
                    self.stack.push(Value::UNDEFINED);
                }

                Op::BitAnd => {
                    let b = try_vm!(self.pop_operand(local_end), frame_idx, ip);
                    let a = try_vm!(self.pop_operand(local_end), frame_idx, ip);
                    let out = if let (Some(ai), Some(bi)) = (a.as_i32(), b.as_i32()) {
                        Value::from_i32(ai & bi)
                    } else {
                        let ai = to_int32(try_vm!(to_number(heap, a), frame_idx, ip));
                        let bi = to_int32(try_vm!(to_number(heap, b), frame_idx, ip));
                        Value::from_i32(ai & bi)
                    };
                    self.stack.push(out);
                }
                Op::BitOr => {
                    let b = try_vm!(self.pop_operand(local_end), frame_idx, ip);
                    let a = try_vm!(self.pop_operand(local_end), frame_idx, ip);
                    let out = if let (Some(ai), Some(bi)) = (a.as_i32(), b.as_i32()) {
                        Value::from_i32(ai | bi)
                    } else {
                        let ai = to_int32(try_vm!(to_number(heap, a), frame_idx, ip));
                        let bi = to_int32(try_vm!(to_number(heap, b), frame_idx, ip));
                        Value::from_i32(ai | bi)
                    };
                    self.stack.push(out);
                }
                Op::BitXor => {
                    let b = try_vm!(self.pop_operand(local_end), frame_idx, ip);
                    let a = try_vm!(self.pop_operand(local_end), frame_idx, ip);
                    let out = if let (Some(ai), Some(bi)) = (a.as_i32(), b.as_i32()) {
                        Value::from_i32(ai ^ bi)
                    } else {
                        let ai = to_int32(try_vm!(to_number(heap, a), frame_idx, ip));
                        let bi = to_int32(try_vm!(to_number(heap, b), frame_idx, ip));
                        Value::from_i32(ai ^ bi)
                    };
                    self.stack.push(out);
                }
                Op::Shl => {
                    let b = try_vm!(self.pop_operand(local_end), frame_idx, ip);
                    let a = try_vm!(self.pop_operand(local_end), frame_idx, ip);
                    let out = if let (Some(ai), Some(bi)) = (a.as_i32(), b.as_i32()) {
                        Value::from_i32(ai.wrapping_shl((bi as u32) & 31))
                    } else {
                        let ai = to_int32(try_vm!(to_number(heap, a), frame_idx, ip));
                        let bu = to_uint32(try_vm!(to_number(heap, b), frame_idx, ip)) & 31;
                        Value::from_i32(ai.wrapping_shl(bu))
                    };
                    self.stack.push(out);
                }
                Op::Shr => {
                    let b = try_vm!(self.pop_operand(local_end), frame_idx, ip);
                    let a = try_vm!(self.pop_operand(local_end), frame_idx, ip);
                    let out = if let (Some(ai), Some(bi)) = (a.as_i32(), b.as_i32()) {
                        Value::from_i32(ai.wrapping_shr((bi as u32) & 31))
                    } else {
                        let ai = to_int32(try_vm!(to_number(heap, a), frame_idx, ip));
                        let bu = to_uint32(try_vm!(to_number(heap, b), frame_idx, ip)) & 31;
                        Value::from_i32(ai.wrapping_shr(bu))
                    };
                    self.stack.push(out);
                }
                Op::Ushr => {
                    let b = try_vm!(self.pop_operand(local_end), frame_idx, ip);
                    let a = try_vm!(self.pop_operand(local_end), frame_idx, ip);
                    let au = if let Some(ai) = a.as_i32() {
                        ai as u32
                    } else {
                        to_uint32(try_vm!(to_number(heap, a), frame_idx, ip))
                    };
                    let bu = if let Some(bi) = b.as_i32() {
                        (bi as u32) & 31
                    } else {
                        to_uint32(try_vm!(to_number(heap, b), frame_idx, ip)) & 31
                    };
                    let res = au.wrapping_shr(bu);
                    let out = if res <= i32::MAX as u32 {
                        Value::from_i32(res as i32)
                    } else {
                        Value::from_f64(res as f64)
                    };
                    self.stack.push(out);
                }

                Op::StrictEq => {
                    let b = try_vm!(self.pop_operand(local_end), frame_idx, ip);
                    let a = try_vm!(self.pop_operand(local_end), frame_idx, ip);
                    self.stack.push(Value::from_bool(strict_eq(heap, a, b)));
                }
                Op::StrictNe => {
                    let b = try_vm!(self.pop_operand(local_end), frame_idx, ip);
                    let a = try_vm!(self.pop_operand(local_end), frame_idx, ip);
                    self.stack.push(Value::from_bool(!strict_eq(heap, a, b)));
                }
                Op::Eq => {
                    let b = try_vm!(self.pop_operand(local_end), frame_idx, ip);
                    let a = try_vm!(self.pop_operand(local_end), frame_idx, ip);
                    self.stack.push(Value::from_bool(loose_eq(heap, a, b)));
                }
                Op::Ne => {
                    let b = try_vm!(self.pop_operand(local_end), frame_idx, ip);
                    let a = try_vm!(self.pop_operand(local_end), frame_idx, ip);
                    self.stack.push(Value::from_bool(!loose_eq(heap, a, b)));
                }
                Op::Lt => {
                    let b = try_vm!(self.pop_operand(local_end), frame_idx, ip);
                    let a = try_vm!(self.pop_operand(local_end), frame_idx, ip);
                    let res = try_vm!(eval_lt(heap, a, b), frame_idx, ip);
                    self.stack.push(Value::from_bool(res));
                }
                Op::Le => {
                    let b = try_vm!(self.pop_operand(local_end), frame_idx, ip);
                    let a = try_vm!(self.pop_operand(local_end), frame_idx, ip);
                    let res = try_vm!(eval_le(heap, a, b), frame_idx, ip);
                    self.stack.push(Value::from_bool(res));
                }
                Op::Gt => {
                    let b = try_vm!(self.pop_operand(local_end), frame_idx, ip);
                    let a = try_vm!(self.pop_operand(local_end), frame_idx, ip);
                    let res = try_vm!(eval_lt(heap, b, a), frame_idx, ip);
                    self.stack.push(Value::from_bool(res));
                }
                Op::Ge => {
                    let b = try_vm!(self.pop_operand(local_end), frame_idx, ip);
                    let a = try_vm!(self.pop_operand(local_end), frame_idx, ip);
                    let res = try_vm!(eval_le(heap, b, a), frame_idx, ip);
                    self.stack.push(Value::from_bool(res));
                }
                Op::In => {
                    let rhs = try_vm!(self.pop_operand(local_end), frame_idx, ip);
                    let lhs = try_vm!(self.pop_operand(local_end), frame_idx, ip);
                    self.frames[frame_idx].ip = ip;
                    let found = try_vm!(eval_in(heap, host, lhs, rhs), frame_idx, ip);
                    self.stack.push(Value::from_bool(found));
                }
                Op::InstanceOf => {
                    let rhs = try_vm!(self.pop_operand(local_end), frame_idx, ip);
                    let lhs = try_vm!(self.pop_operand(local_end), frame_idx, ip);
                    self.frames[frame_idx].ip = ip;
                    let res = try_vm!(host.instance_of(heap, lhs, rhs), frame_idx, ip);
                    self.stack.push(Value::from_bool(res));
                }

                Op::Jump(off) => {
                    ip = try_vm!(apply_jump(ip, off), frame_idx, ip);
                }
                Op::JumpIfFalse(off) => {
                    let cond = try_vm!(self.pop_operand(local_end), frame_idx, ip);
                    if !is_truthy(heap, cond) {
                        ip = try_vm!(apply_jump(ip, off), frame_idx, ip);
                    }
                }
                Op::JumpIfTrue(off) => {
                    let cond = try_vm!(self.pop_operand(local_end), frame_idx, ip);
                    if is_truthy(heap, cond) {
                        ip = try_vm!(apply_jump(ip, off), frame_idx, ip);
                    }
                }
                Op::JumpIfFalseKeep(off) => {
                    let cond = try_vm!(self.peek_operand(local_end), frame_idx, ip);
                    if !is_truthy(heap, cond) {
                        ip = try_vm!(apply_jump(ip, off), frame_idx, ip);
                    } else {
                        self.stack.pop();
                    }
                }
                Op::JumpIfTrueKeep(off) => {
                    let cond = try_vm!(self.peek_operand(local_end), frame_idx, ip);
                    if is_truthy(heap, cond) {
                        ip = try_vm!(apply_jump(ip, off), frame_idx, ip);
                    } else {
                        self.stack.pop();
                    }
                }
                Op::JumpIfNotNullishKeep(off) => {
                    let val = try_vm!(self.peek_operand(local_end), frame_idx, ip);
                    if !val.is_nullish() {
                        ip = try_vm!(apply_jump(ip, off), frame_idx, ip);
                    } else {
                        self.stack.pop();
                    }
                }
                Op::LoopCheck => {
                    self.frames[frame_idx].ip = ip;
                    let inc = self.pending_budget_steps.max(1);
                    self.pending_budget_steps = 0;
                    if let Err(err) = host.check_budget(inc) {
                        self.rollback_to_entry(
                            heap,
                            entry_frame_depth,
                            entry_stack_len,
                            entry_try_len,
                        );
                        return Err(err);
                    }
                    if heap.should_collect() {
                        self.gc_safepoint(heap, pool);
                    }
                }

                Op::NewObject => {
                    let obj_ref = heap.alloc_object(None);
                    self.stack.push(Value::from_gc(obj_ref));
                }
                Op::NewArray(count) => {
                    let n = count as usize;
                    if self.stack.len() < local_end + n {
                        self.rollback_to_entry(
                            heap,
                            entry_frame_depth,
                            entry_stack_len,
                            entry_try_len,
                        );
                        return Err(VmError::Internal("Stack underflow on NewArray".into()));
                    }
                    let start = self.stack.len() - n;
                    let elems: Vec<Value> = self.stack.drain(start..).collect();
                    let arr_ref = heap.alloc_array(elems);
                    self.stack.push(Value::from_gc(arr_ref));
                }
                Op::GetPropIC(atom_raw, ic_idx) => {
                    let obj = try_vm!(self.pop_operand(local_end), frame_idx, ip);
                    self.frames[frame_idx].ip = ip;
                    let val = try_vm!(
                        exec_get_prop_ic(heap, pool, host, chunk_id, ic_idx, AtomId(atom_raw), obj, false),
                        frame_idx,
                        ip
                    );
                    self.stack.push(val);
                }
                Op::GetPropOptIC(atom_raw, ic_idx) => {
                    let obj = try_vm!(self.pop_operand(local_end), frame_idx, ip);
                    self.frames[frame_idx].ip = ip;
                    let val = try_vm!(
                        exec_get_prop_ic(heap, pool, host, chunk_id, ic_idx, AtomId(atom_raw), obj, true),
                        frame_idx,
                        ip
                    );
                    self.stack.push(val);
                }
                Op::SetPropIC(atom_raw, ic_idx) => {
                    let val = try_vm!(self.pop_operand(local_end), frame_idx, ip);
                    let obj = try_vm!(self.pop_operand(local_end), frame_idx, ip);
                    self.frames[frame_idx].ip = ip;
                    try_vm!(
                        exec_set_prop_ic(
                            heap,
                            pool,
                            host,
                            chunk_id,
                            ic_idx,
                            AtomId(atom_raw),
                            obj,
                            val,
                            is_strict,
                        ),
                        frame_idx,
                        ip
                    );
                    self.stack.push(val);
                }
                Op::GetElem => {
                    let key = try_vm!(self.pop_operand(local_end), frame_idx, ip);
                    let obj = try_vm!(self.pop_operand(local_end), frame_idx, ip);
                    self.frames[frame_idx].ip = ip;
                    let val = try_vm!(exec_get_elem(heap, host, obj, key), frame_idx, ip);
                    self.stack.push(val);
                }
                Op::SetElem => {
                    let val = try_vm!(self.pop_operand(local_end), frame_idx, ip);
                    let key = try_vm!(self.pop_operand(local_end), frame_idx, ip);
                    let obj = try_vm!(self.pop_operand(local_end), frame_idx, ip);
                    self.frames[frame_idx].ip = ip;
                    try_vm!(
                        exec_set_elem(heap, host, obj, key, val, is_strict),
                        frame_idx,
                        ip
                    );
                    self.stack.push(val);
                }
                Op::DeleteProp(atom_raw) => {
                    let obj = try_vm!(self.pop_operand(local_end), frame_idx, ip);
                    let deleted = try_vm!(
                        exec_delete_prop(heap, obj, AtomId(atom_raw), is_strict),
                        frame_idx,
                        ip
                    );
                    self.stack.push(Value::from_bool(deleted));
                }
                Op::DeleteElem => {
                    let key = try_vm!(self.pop_operand(local_end), frame_idx, ip);
                    let obj = try_vm!(self.pop_operand(local_end), frame_idx, ip);
                    let deleted = try_vm!(
                        exec_delete_elem(heap, obj, key, is_strict),
                        frame_idx,
                        ip
                    );
                    self.stack.push(Value::from_bool(deleted));
                }

                Op::CreateClosure(child_chunk_id) => {
                    let cl_ref = try_vm!(
                        self.create_closure(heap, pool, frame, child_chunk_id),
                        frame_idx,
                        ip
                    );
                    self.stack.push(Value::from_gc(cl_ref));
                }
                Op::Call(argc) => {
                    let argc = argc as usize;
                    if self.stack.len() < local_end + argc + 1 {
                        self.rollback_to_entry(
                            heap,
                            entry_frame_depth,
                            entry_stack_len,
                            entry_try_len,
                        );
                        return Err(VmError::Internal("Stack underflow on Call".into()));
                    }
                    self.frames[frame_idx].ip = ip;
                    let inc = self.pending_budget_steps.max(1);
                    self.pending_budget_steps = 0;
                    if let Err(err) = host.check_budget(inc) {
                        self.rollback_to_entry(
                            heap,
                            entry_frame_depth,
                            entry_stack_len,
                            entry_try_len,
                        );
                        return Err(err);
                    }
                    if heap.should_collect() {
                        self.gc_safepoint(heap, pool);
                    }

                    let call_base = self.stack.len() - argc - 1;
                    let callee = self.stack[call_base];
                    if let Some((cl_ref, cl_chunk_id, cl_is_arrow)) =
                        extract_closure(heap, callee)
                    {
                        let this_val = if cl_is_arrow {
                            frame.this_val
                        } else {
                            Value::UNDEFINED
                        };
                        try_vm!(
                            self.push_closure_call(
                                pool,
                                host,
                                cl_ref,
                                cl_chunk_id,
                                this_val,
                                call_base,
                                call_base + 1,
                                argc,
                            ),
                            frame_idx,
                            ip
                        );
                        continue;
                    }

                    let args_copy: Vec<Value> = self.stack[call_base + 1..].to_vec();
                    let res = host.call_host(heap, callee, Value::UNDEFINED, &args_copy);
                    self.stack.truncate(call_base);
                    let ret = try_vm!(res, frame_idx, ip);
                    self.stack.push(ret);
                }
                Op::CallMethodIC(atom_raw, ic_idx, argc) => {
                    let argc = argc as usize;
                    if self.stack.len() < local_end + argc + 1 {
                        self.rollback_to_entry(
                            heap,
                            entry_frame_depth,
                            entry_stack_len,
                            entry_try_len,
                        );
                        return Err(VmError::Internal("Stack underflow on CallMethodIC".into()));
                    }
                    self.frames[frame_idx].ip = ip;
                    let inc = self.pending_budget_steps.max(1);
                    self.pending_budget_steps = 0;
                    if let Err(err) = host.check_budget(inc) {
                        self.rollback_to_entry(
                            heap,
                            entry_frame_depth,
                            entry_stack_len,
                            entry_try_len,
                        );
                        return Err(err);
                    }
                    if heap.should_collect() {
                        self.gc_safepoint(heap, pool);
                    }

                    let call_base = self.stack.len() - argc - 1;
                    let receiver = self.stack[call_base];
                    let key = AtomId(atom_raw);

                    if receiver.is_nullish() {
                        self.stack.truncate(call_base);
                        let err = VmError::TypeError(format!(
                            "Cannot read properties of {} (reading '{}')",
                            if receiver.is_null() { "null" } else { "undefined" },
                            heap.interner.get(key)
                        ));
                        if let Some(fatal) = self.unwind_or_fail(
                            heap,
                            entry_frame_depth,
                            entry_stack_len,
                            entry_try_len,
                            err,
                        ) {
                            return Err(fatal);
                        }
                        continue;
                    }

                    if let Some(arr_ref) = receiver.as_gc() {
                        if matches!(heap.get(arr_ref), Some(GcKind::Array(_))) {
                            match heap.interner.get(key) {
                                "push" => {
                                    let new_len = {
                                        let args_slice = &self.stack[call_base + 1..];
                                        if let Some(GcKind::Array(elems)) = heap.get_mut(arr_ref) {
                                            elems.extend_from_slice(args_slice);
                                            elems.len()
                                        } else {
                                            0
                                        }
                                    };
                                    self.stack.truncate(call_base);
                                    self.stack.push(Value::from_number(new_len as f64));
                                    continue;
                                }
                                "pop" => {
                                    let popped = if let Some(GcKind::Array(elems)) =
                                        heap.get_mut(arr_ref)
                                    {
                                        elems.pop().unwrap_or(Value::UNDEFINED)
                                    } else {
                                        Value::UNDEFINED
                                    };
                                    self.stack.truncate(call_base);
                                    self.stack.push(popped);
                                    continue;
                                }
                                _ => {}
                            }
                        }
                    }

                    let callee_res = resolve_method_ic(
                        heap,
                        pool,
                        host,
                        chunk_id,
                        ic_idx,
                        key,
                        receiver,
                    );
                    let callee = match callee_res {
                        Ok(c) => c,
                        Err(err) => {
                            self.stack.truncate(call_base);
                            if let Some(fatal) = self.unwind_or_fail(
                                heap,
                                entry_frame_depth,
                                entry_stack_len,
                                entry_try_len,
                                err,
                            ) {
                                return Err(fatal);
                            }
                            continue;
                        }
                    };

                    if let Some((cl_ref, cl_chunk_id, cl_is_arrow)) =
                        extract_closure(heap, callee)
                    {
                        let this_val = if cl_is_arrow {
                            frame.this_val
                        } else {
                            receiver
                        };
                        try_vm!(
                            self.push_closure_call(
                                pool,
                                host,
                                cl_ref,
                                cl_chunk_id,
                                this_val,
                                call_base,
                                call_base + 1,
                                argc,
                            ),
                            frame_idx,
                            ip
                        );
                        continue;
                    }

                    if callee.is_undefined() {
                        self.stack.truncate(call_base);
                        let err = VmError::TypeError(format!(
                            "'{}' is not a function",
                            heap.interner.get(key)
                        ));
                        if let Some(fatal) = self.unwind_or_fail(
                            heap,
                            entry_frame_depth,
                            entry_stack_len,
                            entry_try_len,
                            err,
                        ) {
                            return Err(fatal);
                        }
                        continue;
                    }

                    let args_copy: Vec<Value> = self.stack[call_base + 1..].to_vec();
                    let res = host.call_host(heap, callee, receiver, &args_copy);
                    self.stack.truncate(call_base);
                    let ret = try_vm!(res, frame_idx, ip);
                    self.stack.push(ret);
                }
                Op::CallWithThis(argc) => {
                    let argc = argc as usize;
                    if self.stack.len() < local_end + argc + 2 {
                        self.rollback_to_entry(
                            heap,
                            entry_frame_depth,
                            entry_stack_len,
                            entry_try_len,
                        );
                        return Err(VmError::Internal("Stack underflow on CallWithThis".into()));
                    }
                    self.frames[frame_idx].ip = ip;
                    let inc = self.pending_budget_steps.max(1);
                    self.pending_budget_steps = 0;
                    if let Err(err) = host.check_budget(inc) {
                        self.rollback_to_entry(
                            heap,
                            entry_frame_depth,
                            entry_stack_len,
                            entry_try_len,
                        );
                        return Err(err);
                    }
                    if heap.should_collect() {
                        self.gc_safepoint(heap, pool);
                    }

                    let call_base = self.stack.len() - argc - 2;
                    let receiver = self.stack[call_base];
                    let callee = self.stack[call_base + 1];

                    if let Some((cl_ref, cl_chunk_id, cl_is_arrow)) =
                        extract_closure(heap, callee)
                    {
                        let this_val = if cl_is_arrow {
                            frame.this_val
                        } else {
                            receiver
                        };
                        try_vm!(
                            self.push_closure_call(
                                pool,
                                host,
                                cl_ref,
                                cl_chunk_id,
                                this_val,
                                call_base,
                                call_base + 2,
                                argc,
                            ),
                            frame_idx,
                            ip
                        );
                        continue;
                    }

                    let args_copy: Vec<Value> = self.stack[call_base + 2..].to_vec();
                    let res = host.call_host(heap, callee, receiver, &args_copy);
                    self.stack.truncate(call_base);
                    let ret = try_vm!(res, frame_idx, ip);
                    self.stack.push(ret);
                }
                Op::Return => {
                    let ret_val = if self.stack.len() > local_end {
                        self.stack.pop().unwrap_or(Value::UNDEFINED)
                    } else {
                        Value::UNDEFINED
                    };
                    if let Some(final_val) = self.finish_frame(heap, entry_frame_depth, ret_val) {
                        return Ok(final_val);
                    }
                    continue;
                }

                Op::TryPush(catch_ip) => {
                    self.try_stack.push(TryHandler {
                        frame_idx,
                        stack_len: self.stack.len(),
                        catch_ip: catch_ip as usize,
                    });
                }
                Op::TryPop => {
                    if self.try_stack.len() > frame.try_base {
                        self.try_stack.pop();
                    }
                }
                Op::Throw => {
                    let val = try_vm!(self.pop_operand(local_end), frame_idx, ip);
                    self.frames[frame_idx].ip = ip;
                    if let Some(fatal) = self.unwind_or_fail(
                        heap,
                        entry_frame_depth,
                        entry_stack_len,
                        entry_try_len,
                        VmError::Throw(val),
                    ) {
                        return Err(fatal);
                    }
                    continue;
                }
            }

            self.frames[frame_idx].ip = ip;
        }
    }

    #[inline]
    fn pop_operand(&mut self, local_end: usize) -> Result<Value, VmError> {
        if self.stack.len() <= local_end {
            return Err(VmError::Internal("Operand stack underflow".into()));
        }
        Ok(self.stack.pop().unwrap_or(Value::UNDEFINED))
    }

    #[inline]
    fn peek_operand(&self, local_end: usize) -> Result<Value, VmError> {
        if self.stack.len() <= local_end {
            return Err(VmError::Internal("Operand stack underflow".into()));
        }
        Ok(*self.stack.last().unwrap_or(&Value::UNDEFINED))
    }

    fn finish_frame(
        &mut self,
        heap: &mut GcHeap,
        entry_frame_depth: usize,
        ret_val: Value,
    ) -> Option<Value> {
        let frame = self.frames.pop()?;
        self.close_upvalues_from(heap, frame.base);
        self.try_stack.truncate(frame.try_base);
        self.stack.truncate(frame.base);
        if self.frames.len() == entry_frame_depth {
            Some(ret_val)
        } else {
            self.stack.push(ret_val);
            None
        }
    }

    fn push_closure_call(
        &mut self,
        pool: &mut ChunkPool,
        host: &mut dyn VmHost,
        cl_ref: GcRef,
        cl_chunk_id: u32,
        this_val: Value,
        call_base: usize,
        args_start: usize,
        argc: usize,
    ) -> Result<(), VmError> {
        if self.frames.len() >= MAX_VM_FRAMES {
            return Err(VmError::RangeError(
                "Maximum call stack size exceeded".into(),
            ));
        }
        let (local_count, is_strict, hot_count) = {
            let chunk = pool.get_mut(cl_chunk_id).ok_or_else(|| {
                VmError::Internal(format!("Invalid closure chunk id {cl_chunk_id}"))
            })?;
            chunk.hot_count = chunk.hot_count.saturating_add(1);
            (chunk_local_slots(chunk), chunk.is_strict, chunk.hot_count)
        };

        if hot_count >= JIT_TIER_UP_THRESHOLD {
            if let Some((entry_fn, jit_locals_n, consts_ptr)) =
                self.jit_cache
                    .get_or_compile(pool, cl_chunk_id, &mut self.jit_compiled_chunks)
            {
                let copy_n = argc.min(jit_locals_n);
                self.jit_locals.clear();
                self.jit_locals.extend(
                    self.stack[args_start..args_start + copy_n]
                        .iter()
                        .map(|v| v.raw_bits()),
                );
                self.jit_locals
                    .resize(jit_locals_n, Value::UNDEFINED.raw_bits());
                if let Some(val) = self.run_jit_prepared(entry_fn, consts_ptr, host)? {
                    self.stack.truncate(call_base);
                    self.stack.push(val);
                    return Ok(());
                }
            }
        }

        let copy_n = argc.min(local_count);
        if copy_n > 0 && args_start != call_base {
            self.stack
                .copy_within(args_start..args_start + copy_n, call_base);
        }
        self.stack.truncate(call_base + copy_n);
        if local_count > copy_n {
            self.stack
                .resize(call_base + local_count, Value::UNDEFINED);
        }

        let try_base = self.try_stack.len();
        self.frames.push(CallFrame {
            chunk_id: cl_chunk_id,
            ip: 0,
            base: call_base,
            local_count,
            closure: Some(cl_ref),
            this_val,
            is_strict,
            try_base,
        });
        Ok(())
    }

    fn create_closure(
        &mut self,
        heap: &mut GcHeap,
        pool: &ChunkPool,
        frame: CallFrame,
        child_chunk_id: u32,
    ) -> Result<GcRef, VmError> {
        let (name, arity, is_arrow, is_strict, uv_descs): (
            AtomId,
            u16,
            bool,
            bool,
            Vec<UpvalueDesc>,
        ) = {
            let chunk = pool.get(child_chunk_id).ok_or_else(|| {
                VmError::Internal(format!("Invalid closure chunk id {child_chunk_id}"))
            })?;
            (
                chunk.name,
                chunk.arity,
                chunk.is_arrow,
                chunk.is_strict,
                chunk.upvalues.clone(),
            )
        };

        let mut captured = Vec::with_capacity(uv_descs.len());
        for desc in uv_descs {
            if desc.is_local {
                let abs_slot = frame.base + desc.index as usize;
                let uv_ref = self.capture_open_upvalue(heap, abs_slot);
                captured.push(uv_ref);
            } else {
                let parent_cl = frame.closure.ok_or_else(|| {
                    VmError::Internal("Non-local upvalue captured without enclosing closure".into())
                })?;
                let uv_ref = match heap.get(parent_cl) {
                    Some(GcKind::Closure(cl)) => cl
                        .upvalues
                        .get(desc.index as usize)
                        .copied()
                        .ok_or_else(|| {
                            VmError::Internal(format!(
                                "Parent upvalue index {} out of bounds",
                                desc.index
                            ))
                        })?,
                    _ => {
                        return Err(VmError::Internal(
                            "Frame closure reference is not a GcClosure".into(),
                        ))
                    }
                };
                captured.push(uv_ref);
            }
        }

        let cl_ref = heap.alloc_closure(GcClosure {
            chunk_id: child_chunk_id,
            upvalues: captured,
            name,
            arity,
            is_arrow,
            is_strict,
            props: None,
        });
        Ok(cl_ref)
    }

    fn capture_open_upvalue(&mut self, heap: &mut GcHeap, abs_slot: usize) -> GcRef {
        for &(slot, uv_ref) in &self.open_upvalues {
            if slot == abs_slot {
                return uv_ref;
            }
        }
        let uv_ref = heap.alloc_upvalue(UpvalueLoc::Open(abs_slot));
        self.open_upvalues.push((abs_slot, uv_ref));
        uv_ref
    }

    fn read_upvalue(
        &self,
        heap: &GcHeap,
        closure: Option<GcRef>,
        idx: u16,
    ) -> Result<Value, VmError> {
        let uv_ref = lookup_upvalue_ref(heap, closure, idx)?;
        match heap.get(uv_ref) {
            Some(GcKind::Upvalue(GcUpvalue {
                location: UpvalueLoc::Open(abs_slot),
            })) => self
                .stack
                .get(*abs_slot)
                .copied()
                .ok_or_else(|| VmError::Internal("Open upvalue stack slot out of bounds".into())),
            Some(GcKind::Upvalue(GcUpvalue {
                location: UpvalueLoc::Closed(val),
            })) => Ok(*val),
            _ => Err(VmError::Internal("Invalid upvalue reference".into())),
        }
    }

    fn write_upvalue(
        &mut self,
        heap: &mut GcHeap,
        closure: Option<GcRef>,
        idx: u16,
        val: Value,
    ) -> Result<(), VmError> {
        let uv_ref = lookup_upvalue_ref(heap, closure, idx)?;
        match heap.get_mut(uv_ref) {
            Some(GcKind::Upvalue(GcUpvalue {
                location: UpvalueLoc::Open(abs_slot),
            })) => {
                let slot = *abs_slot;
                if slot >= self.stack.len() {
                    return Err(VmError::Internal(
                        "Open upvalue stack slot out of bounds".into(),
                    ));
                }
                self.stack[slot] = val;
                Ok(())
            }
            Some(GcKind::Upvalue(GcUpvalue {
                location: UpvalueLoc::Closed(cell),
            })) => {
                *cell = val;
                Ok(())
            }
            _ => Err(VmError::Internal("Invalid upvalue reference".into())),
        }
    }

    fn close_upvalue_at(&mut self, heap: &mut GcHeap, abs_slot: usize) {
        let mut i = 0;
        while i < self.open_upvalues.len() {
            let (slot_idx, uv_ref) = self.open_upvalues[i];
            if slot_idx == abs_slot {
                let val = self.stack.get(slot_idx).copied().unwrap_or(Value::UNDEFINED);
                if let Some(GcKind::Upvalue(GcUpvalue { location })) = heap.get_mut(uv_ref) {
                    *location = UpvalueLoc::Closed(val);
                }
                self.open_upvalues.swap_remove(i);
            } else {
                i += 1;
            }
        }
    }

    fn close_upvalues_from(&mut self, heap: &mut GcHeap, from_slot: usize) {
        let mut i = 0;
        while i < self.open_upvalues.len() {
            let (slot_idx, uv_ref) = self.open_upvalues[i];
            if slot_idx >= from_slot {
                let val = self.stack.get(slot_idx).copied().unwrap_or(Value::UNDEFINED);
                if let Some(GcKind::Upvalue(GcUpvalue { location })) = heap.get_mut(uv_ref) {
                    *location = UpvalueLoc::Closed(val);
                }
                self.open_upvalues.swap_remove(i);
            } else {
                i += 1;
            }
        }
    }

    fn rollback_to_entry(
        &mut self,
        heap: &mut GcHeap,
        entry_frame_depth: usize,
        entry_stack_len: usize,
        entry_try_len: usize,
    ) {
        self.close_upvalues_from(heap, entry_stack_len);
        self.frames.truncate(entry_frame_depth);
        self.stack.truncate(entry_stack_len);
        self.try_stack.truncate(entry_try_len);
    }

    fn unwind_or_fail(
        &mut self,
        heap: &mut GcHeap,
        entry_frame_depth: usize,
        entry_stack_len: usize,
        entry_try_len: usize,
        err: VmError,
    ) -> Option<VmError> {
        if matches!(err, VmError::BudgetExceeded(_) | VmError::Internal(_)) {
            self.rollback_to_entry(heap, entry_frame_depth, entry_stack_len, entry_try_len);
            return Some(err);
        }

        let has_handler = self
            .try_stack
            .last()
            .is_some_and(|h| h.frame_idx >= entry_frame_depth);
        if !has_handler {
            self.rollback_to_entry(heap, entry_frame_depth, entry_stack_len, entry_try_len);
            return Some(err);
        }

        let thrown_val = match err {
            VmError::Throw(v) => v,
            VmError::TypeError(msg) => alloc_error_object(heap, "TypeError", &msg),
            VmError::ReferenceError(msg) => alloc_error_object(heap, "ReferenceError", &msg),
            VmError::RangeError(msg) => alloc_error_object(heap, "RangeError", &msg),
            VmError::BudgetExceeded(_) | VmError::Internal(_) => unreachable!(),
        };

        let handler = self.try_stack.pop().unwrap();
        while self.frames.len() > handler.frame_idx + 1 {
            if let Some(f) = self.frames.pop() {
                self.close_upvalues_from(heap, f.base);
            }
        }
        self.close_upvalues_from(heap, handler.stack_len);
        self.stack.truncate(handler.stack_len);
        self.stack.push(thrown_val);
        self.frames[handler.frame_idx].ip = handler.catch_ip;
        None
    }
}

#[inline]
fn chunk_local_slots(chunk: &BytecodeChunk) -> usize {
    (chunk.local_count as usize).max(chunk.arity as usize)
}

#[inline]
fn extract_closure(heap: &GcHeap, val: Value) -> Option<(GcRef, u32, bool)> {
    let r = val.as_gc()?;
    match heap.get(r) {
        Some(GcKind::Closure(cl)) => Some((r, cl.chunk_id, cl.is_arrow)),
        _ => None,
    }
}

#[inline]
fn lookup_upvalue_ref(heap: &GcHeap, closure: Option<GcRef>, idx: u16) -> Result<GcRef, VmError> {
    let cl_ref = closure
        .ok_or_else(|| VmError::Internal("Upvalue access outside of closure frame".into()))?;
    match heap.get(cl_ref) {
        Some(GcKind::Closure(cl)) => cl
            .upvalues
            .get(idx as usize)
            .copied()
            .ok_or_else(|| VmError::Internal(format!("Upvalue index {idx} out of bounds"))),
        _ => Err(VmError::Internal(
            "Frame closure reference is not a GcClosure".into(),
        )),
    }
}

#[inline]
fn apply_jump(ip: usize, off: i32) -> Result<usize, VmError> {
    let target = (ip as isize)
        .checked_add(off as isize)
        .ok_or_else(|| VmError::Internal("Jump target arithmetic overflow".into()))?;
    usize::try_from(target).map_err(|_| VmError::Internal("Negative jump target".into()))
}

fn alloc_error_object(heap: &mut GcHeap, name: &str, msg: &str) -> Value {
    let obj = heap.alloc_object(None);
    let k_name = heap.interner.intern("name");
    let k_msg = heap.interner.intern("message");
    let v_name = Value::from_atom(heap.interner.intern(name));
    let v_msg = Value::from_gc(heap.alloc_string(msg));
    heap.set_prop_with_meta(obj, k_name, v_name);
    heap.set_prop_with_meta(obj, k_msg, v_msg);
    Value::from_gc(obj)
}

#[inline]
fn is_truthy(heap: &GcHeap, val: Value) -> bool {
    if let Some(fast) = val.is_truthy_fast() {
        return fast;
    }
    if let Some(atom) = val.as_atom() {
        return !heap.interner.get(atom).is_empty();
    }
    if let Some(r) = val.as_gc() {
        if let Some(GcKind::String(s)) = heap.get(r) {
            return !s.is_empty();
        }
    }
    true
}

#[inline]
fn is_string(heap: &GcHeap, val: Value) -> bool {
    if val.is_atom() {
        return true;
    }
    if let Some(r) = val.as_gc() {
        return matches!(heap.get(r), Some(GcKind::String(_)));
    }
    false
}

#[inline]
fn typeof_str(heap: &GcHeap, val: Value) -> &'static str {
    if val.is_undefined() || val.is_hole() {
        "undefined"
    } else if val.is_null() {
        "object"
    } else if val.is_bool() {
        "boolean"
    } else if val.is_number() {
        "number"
    } else if val.is_atom() {
        "string"
    } else if val.is_symbol() {
        "symbol"
    } else if let Some(r) = val.as_gc() {
        match heap.get(r) {
            Some(GcKind::String(_)) => "string",
            Some(GcKind::Closure(_)) => "function",
            _ => "object",
        }
    } else {
        "object"
    }
}

#[inline]
fn to_uint32(n: f64) -> u32 {
    if !n.is_finite() || n == 0.0 {
        return 0;
    }
    let t = n.trunc();
    if t >= 0.0 && t < 4_294_967_296.0 {
        return t as u32;
    }
    t.rem_euclid(4_294_967_296.0) as u32
}

#[inline]
fn to_int32(n: f64) -> i32 {
    to_uint32(n) as i32
}

fn parse_js_number(s: &str) -> f64 {
    let t = s.trim();
    if t.is_empty() {
        return 0.0;
    }
    if t == "Infinity" || t == "+Infinity" {
        return f64::INFINITY;
    }
    if t == "-Infinity" {
        return f64::NEG_INFINITY;
    }
    if let Some(hex) = t.strip_prefix("0x").or_else(|| t.strip_prefix("0X")) {
        if hex.is_empty() {
            return f64::NAN;
        }
        return u64::from_str_radix(hex, 16)
            .map(|n| n as f64)
            .unwrap_or(f64::NAN);
    }
    if let Some(bin) = t.strip_prefix("0b").or_else(|| t.strip_prefix("0B")) {
        if bin.is_empty() {
            return f64::NAN;
        }
        return u64::from_str_radix(bin, 2)
            .map(|n| n as f64)
            .unwrap_or(f64::NAN);
    }
    if let Some(oct) = t.strip_prefix("0o").or_else(|| t.strip_prefix("0O")) {
        if oct.is_empty() {
            return f64::NAN;
        }
        return u64::from_str_radix(oct, 8)
            .map(|n| n as f64)
            .unwrap_or(f64::NAN);
    }
    if t.bytes().any(|b| matches!(b, b'i' | b'I' | b'n' | b'N')) {
        return f64::NAN;
    }
    t.parse::<f64>().unwrap_or(f64::NAN)
}

#[inline]
fn to_number(heap: &GcHeap, val: Value) -> Result<f64, VmError> {
    if let Some(f) = val.as_f64() {
        return Ok(f);
    }
    if val.is_undefined() || val.is_hole() {
        return Ok(f64::NAN);
    }
    if val.is_null() {
        return Ok(0.0);
    }
    if let Some(b) = val.as_bool() {
        return Ok(if b { 1.0 } else { 0.0 });
    }
    if val.is_symbol() {
        return Err(VmError::TypeError(
            "Cannot convert a Symbol value to a number".into(),
        ));
    }
    if let Some(s) = heap.get_str(val) {
        return Ok(parse_js_number(s));
    }
    if let Some(r) = val.as_gc() {
        if matches!(heap.get(r), Some(GcKind::Array(_))) {
            let s = value_to_string(heap, val);
            return Ok(parse_js_number(&s));
        }
    }
    Ok(f64::NAN)
}

fn format_number(n: f64, out: &mut String, rem_bytes: &mut usize) {
    if n.is_nan() {
        push_bounded(out, rem_bytes, "NaN");
    } else if n.is_infinite() {
        push_bounded(out, rem_bytes, if n > 0.0 { "Infinity" } else { "-Infinity" });
    } else if n == 0.0 {
        push_bounded(out, rem_bytes, "0");
    } else if n.fract() == 0.0 && n.abs() < 1e15 {
        let s = format!("{}", n as i64);
        push_bounded(out, rem_bytes, &s);
    } else {
        let s = format!("{n}");
        push_bounded(out, rem_bytes, &s);
    }
}

#[inline]
fn push_bounded(out: &mut String, rem_bytes: &mut usize, s: &str) {
    if s.len() <= *rem_bytes {
        out.push_str(s);
        *rem_bytes -= s.len();
    } else {
        let mut cut = *rem_bytes;
        while cut > 0 && !s.is_char_boundary(cut) {
            cut -= 1;
        }
        out.push_str(&s[..cut]);
        *rem_bytes = 0;
    }
}

fn value_to_string(heap: &GcHeap, val: Value) -> String {
    if let Some(s) = heap.get_str(val) {
        return s.to_owned();
    }
    let mut seen = HashSet::new();
    let mut out = String::new();
    let mut rem_bytes = MAX_STR_BYTES;
    let mut rem_visits = MAX_STR_VISITS;
    value_to_string_inner(
        heap,
        val,
        &mut seen,
        0,
        &mut out,
        &mut rem_bytes,
        &mut rem_visits,
    );
    out
}

fn value_to_string_inner(
    heap: &GcHeap,
    val: Value,
    seen: &mut HashSet<GcRef>,
    depth: usize,
    out: &mut String,
    rem_bytes: &mut usize,
    rem_visits: &mut usize,
) {
    if depth >= MAX_STR_DEPTH || *rem_visits == 0 || *rem_bytes == 0 {
        return;
    }
    *rem_visits -= 1;

    if val.is_undefined() || val.is_hole() {
        push_bounded(out, rem_bytes, "undefined");
    } else if val.is_null() {
        push_bounded(out, rem_bytes, "null");
    } else if let Some(b) = val.as_bool() {
        push_bounded(out, rem_bytes, if b { "true" } else { "false" });
    } else if let Some(i) = val.as_i32() {
        let s = i.to_string();
        push_bounded(out, rem_bytes, &s);
    } else if let Some(n) = val.as_f64() {
        format_number(n, out, rem_bytes);
    } else if let Some(s) = heap.get_str(val) {
        push_bounded(out, rem_bytes, s);
    } else if val.is_symbol() {
        push_bounded(out, rem_bytes, "Symbol()");
    } else if val.is_node() {
        push_bounded(out, rem_bytes, "[object HTMLElement]");
    } else if let Some(r) = val.as_gc() {
        match heap.get(r) {
            Some(GcKind::Array(elems)) => {
                if !seen.insert(r) {
                    return;
                }
                for (i, &el) in elems.iter().enumerate() {
                    if *rem_visits == 0 || *rem_bytes == 0 {
                        break;
                    }
                    if i > 0 {
                        push_bounded(out, rem_bytes, ",");
                        if *rem_bytes == 0 {
                            break;
                        }
                    }
                    if el.is_nullish() || el.is_hole() {
                        *rem_visits = rem_visits.saturating_sub(1);
                    } else {
                        value_to_string_inner(
                            heap,
                            el,
                            seen,
                            depth + 1,
                            out,
                            rem_bytes,
                            rem_visits,
                        );
                    }
                }
                seen.remove(&r);
            }
            Some(GcKind::Closure(_)) => push_bounded(out, rem_bytes, "[Function]"),
            Some(GcKind::Map(_)) => push_bounded(out, rem_bytes, "[object Map]"),
            Some(GcKind::Set(_)) => push_bounded(out, rem_bytes, "[object Set]"),
            Some(GcKind::WeakMap(_)) => push_bounded(out, rem_bytes, "[object WeakMap]"),
            _ => push_bounded(out, rem_bytes, "[object Object]"),
        }
    } else {
        push_bounded(out, rem_bytes, "[object Object]");
    }
}

fn format_thrown_value(heap: &GcHeap, val: Value) -> String {
    if let Some(r) = val.as_gc() {
        if matches!(heap.get(r), Some(GcKind::Object(_))) {
            let name = heap
                .interner
                .lookup("name")
                .and_then(|k| heap.get_prop(r, k))
                .map(|v| value_to_string(heap, v));
            let msg = heap
                .interner
                .lookup("message")
                .and_then(|k| heap.get_prop(r, k))
                .map(|v| value_to_string(heap, v));
            match (name, msg) {
                (Some(n), Some(m)) if !m.is_empty() => return format!("{n}: {m}"),
                (Some(n), Some(_)) => return n,
                (None, Some(m)) if !m.is_empty() => return m,
                _ => {}
            }
        }
    }
    value_to_string(heap, val)
}

#[inline]
fn alloc_concat_str(heap: &mut GcHeap, s: String) -> Value {
    if s.len() <= 32 {
        if let Some(atom) = heap.interner.lookup(&s) {
            return Value::from_atom(atom);
        }
    }
    Value::from_gc(heap.alloc_string(&s))
}

#[inline]
fn is_object_like(heap: &GcHeap, val: Value) -> bool {
    if val.is_node() {
        return true;
    }
    let Some(r) = val.as_gc() else {
        return false;
    };
    !matches!(heap.get(r), Some(GcKind::String(_)) | None)
}

fn eval_add(heap: &mut GcHeap, a: Value, b: Value) -> Result<Value, VmError> {
    if let (Some(ai), Some(bi)) = (a.as_i32(), b.as_i32()) {
        return Ok(match ai.checked_add(bi) {
            Some(r) => Value::from_i32(r),
            None => Value::from_f64(ai as f64 + bi as f64),
        });
    }
    if let (Some(af), Some(bf)) = (a.as_f64(), b.as_f64()) {
        return Ok(Value::from_number(af + bf));
    }
    if a.is_symbol() || b.is_symbol() {
        return Err(VmError::TypeError(
            "Cannot convert a Symbol value to a primitive".into(),
        ));
    }
    if is_string(heap, a) || is_string(heap, b) || is_object_like(heap, a) || is_object_like(heap, b)
    {
        if let (Some(sa), Some(sb)) = (heap.get_str(a), heap.get_str(b)) {
            let mut out = String::with_capacity(sa.len() + sb.len());
            out.push_str(sa);
            out.push_str(sb);
            return Ok(alloc_concat_str(heap, out));
        }
        let sa = value_to_string(heap, a);
        let sb = value_to_string(heap, b);
        let mut out = String::with_capacity(sa.len() + sb.len());
        out.push_str(&sa);
        out.push_str(&sb);
        return Ok(alloc_concat_str(heap, out));
    }
    let af = to_number(heap, a)?;
    let bf = to_number(heap, b)?;
    Ok(Value::from_number(af + bf))
}

#[inline]
fn strict_eq(heap: &GcHeap, a: Value, b: Value) -> bool {
    if let (Some(ai), Some(bi)) = (a.as_i32(), b.as_i32()) {
        return ai == bi;
    }
    if a.raw_bits() == b.raw_bits() {
        return a != Value::NAN;
    }
    if let (Some(af), Some(bf)) = (a.as_f64(), b.as_f64()) {
        return af == bf;
    }
    if let (Some(sa), Some(sb)) = (heap.get_str(a), heap.get_str(b)) {
        return sa == sb;
    }
    false
}

fn loose_eq(heap: &GcHeap, a: Value, b: Value) -> bool {
    if let (Some(ai), Some(bi)) = (a.as_i32(), b.as_i32()) {
        return ai == bi;
    }
    if a.is_nullish() && b.is_nullish() {
        return true;
    }
    if a.is_nullish() || b.is_nullish() {
        return false;
    }
    if a.is_number() && b.is_number() {
        return a.as_f64().unwrap() == b.as_f64().unwrap();
    }
    if let (Some(sa), Some(sb)) = (heap.get_str(a), heap.get_str(b)) {
        return sa == sb;
    }
    if a.is_bool() && b.is_bool() {
        return a.raw_bits() == b.raw_bits();
    }
    if let Some(ab) = a.as_bool() {
        return loose_eq(heap, Value::from_i32(if ab { 1 } else { 0 }), b);
    }
    if let Some(bb) = b.as_bool() {
        return loose_eq(heap, a, Value::from_i32(if bb { 1 } else { 0 }));
    }
    if a.is_number() && is_string(heap, b) {
        let bf = parse_js_number(heap.get_str(b).unwrap_or(""));
        return a.as_f64().unwrap() == bf;
    }
    if is_string(heap, a) && b.is_number() {
        let af = parse_js_number(heap.get_str(a).unwrap_or(""));
        return af == b.as_f64().unwrap();
    }
    if is_object_like(heap, a) && (b.is_number() || is_string(heap, b)) {
        let sa = value_to_string(heap, a);
        if let Some(sb) = heap.get_str(b) {
            return sa == sb;
        }
        return parse_js_number(&sa) == b.as_f64().unwrap();
    }
    if (a.is_number() || is_string(heap, a)) && is_object_like(heap, b) {
        let sb = value_to_string(heap, b);
        if let Some(sa) = heap.get_str(a) {
            return sa == sb;
        }
        return a.as_f64().unwrap() == parse_js_number(&sb);
    }
    a.raw_bits() == b.raw_bits()
}

#[inline]
fn cmp_js_strings(a: &str, b: &str) -> Ordering {
    if a.is_ascii() && b.is_ascii() {
        a.as_bytes().cmp(b.as_bytes())
    } else {
        a.encode_utf16().cmp(b.encode_utf16())
    }
}

#[inline]
fn eval_lt(heap: &GcHeap, a: Value, b: Value) -> Result<bool, VmError> {
    if let (Some(ai), Some(bi)) = (a.as_i32(), b.as_i32()) {
        return Ok(ai < bi);
    }
    if let (Some(af), Some(bf)) = (a.as_f64(), b.as_f64()) {
        return Ok(af < bf);
    }
    if let (Some(sa), Some(sb)) = (heap.get_str(a), heap.get_str(b)) {
        return Ok(cmp_js_strings(sa, sb) == Ordering::Less);
    }
    let af = to_number(heap, a)?;
    let bf = to_number(heap, b)?;
    Ok(af < bf)
}

#[inline]
fn eval_le(heap: &GcHeap, a: Value, b: Value) -> Result<bool, VmError> {
    if let (Some(ai), Some(bi)) = (a.as_i32(), b.as_i32()) {
        return Ok(ai <= bi);
    }
    if let (Some(af), Some(bf)) = (a.as_f64(), b.as_f64()) {
        return Ok(af <= bf);
    }
    if let (Some(sa), Some(sb)) = (heap.get_str(a), heap.get_str(b)) {
        return Ok(cmp_js_strings(sa, sb) != Ordering::Greater);
    }
    let af = to_number(heap, a)?;
    let bf = to_number(heap, b)?;
    Ok(af <= bf)
}

#[inline]
fn value_as_array_index(heap: &GcHeap, key: Value) -> Option<usize> {
    if let Some(i) = key.as_i32() {
        return (i >= 0).then_some(i as usize);
    }
    if let Some(f) = key.as_f64() {
        if f.is_finite() && f >= 0.0 && f.fract() == 0.0 && f <= (u32::MAX - 1) as f64 {
            return Some(f as usize);
        }
        return None;
    }
    if let Some(s) = heap.get_str(key) {
        if s.is_empty() || (s.len() > 1 && s.starts_with('0')) {
            return None;
        }
        if let Ok(idx) = s.parse::<u32>() {
            if idx < u32::MAX {
                return Some(idx as usize);
            }
        }
    }
    None
}

fn value_to_atom(heap: &mut GcHeap, key: Value) -> AtomId {
    if let Some(atom) = key.as_atom() {
        return atom;
    }
    if let Some(s) = heap.get_str(key) {
        let owned = s.to_owned();
        return heap.interner.intern(&owned);
    }
    let owned = value_to_string(heap, key);
    heap.interner.intern(&owned)
}

#[inline]
fn utf16_len(s: &str) -> usize {
    if s.is_ascii() {
        s.len()
    } else {
        s.encode_utf16().count()
    }
}

fn utf16_char_at(heap: &mut GcHeap, s: &str, idx: usize) -> Value {
    if s.is_ascii() {
        let Some(&b) = s.as_bytes().get(idx) else {
            return Value::UNDEFINED;
        };
        let buf = [b];
        let ch_str = std::str::from_utf8(&buf).unwrap_or("");
        return Value::from_atom(heap.interner.intern(ch_str));
    }
    let Some(cu) = s.encode_utf16().nth(idx) else {
        return Value::UNDEFINED;
    };
    let ch = char::from_u32(cu as u32).unwrap_or('\u{FFFD}');
    let mut buf = [0u8; 4];
    let ch_str = ch.encode_utf8(&mut buf);
    Value::from_gc(heap.alloc_string(ch_str))
}

fn eval_in(
    heap: &mut GcHeap,
    host: &mut dyn VmHost,
    lhs: Value,
    rhs: Value,
) -> Result<bool, VmError> {
    if !is_object_like(heap, rhs) {
        return Err(VmError::TypeError(
            "Cannot use 'in' operator to search in a non-object".into(),
        ));
    }
    if let Some(r) = rhs.as_gc() {
        match heap.get(r) {
            Some(GcKind::Object(_)) => {
                let key = value_to_atom(heap, lhs);
                return Ok(heap.get_prop(r, key).is_some());
            }
            Some(GcKind::Array(elems)) => {
                if let Some(idx) = value_as_array_index(heap, lhs) {
                    return Ok(elems.get(idx).is_some_and(|v| !v.is_hole()));
                }
                let key = value_to_atom(heap, lhs);
                return Ok(heap.interner.get(key) == "length");
            }
            Some(GcKind::Closure(cl)) => {
                let props = cl.props;
                let key = value_to_atom(heap, lhs);
                let name = heap.interner.get(key);
                if name == "length" || name == "name" {
                    return Ok(true);
                }
                if let Some(p_ref) = props {
                    return Ok(heap.get_prop(p_ref, key).is_some());
                }
                return Ok(false);
            }
            _ => {}
        }
    }
    let key = value_to_atom(heap, lhs);
    Ok(!host.get_host_prop(heap, rhs, key)?.is_undefined())
}

fn exec_get_prop_ic(
    heap: &mut GcHeap,
    pool: &mut ChunkPool,
    host: &mut dyn VmHost,
    chunk_id: u32,
    ic_idx: u16,
    key: AtomId,
    obj: Value,
    optional: bool,
) -> Result<Value, VmError> {
    if obj.is_nullish() {
        if optional {
            return Ok(Value::UNDEFINED);
        }
        return Err(VmError::TypeError(format!(
            "Cannot read properties of {} (reading '{}')",
            if obj.is_null() { "null" } else { "undefined" },
            heap.interner.get(key)
        )));
    }

    if let Some(obj_ref) = obj.as_gc() {
        match heap.get(obj_ref) {
            Some(GcKind::Object(_)) => {
                let found = if let Some(chunk) = pool.get_mut(chunk_id) {
                    if let Some(ic) = chunk.get_ics.get_mut(ic_idx as usize) {
                        ic.get(heap, obj_ref, key)
                    } else {
                        heap.get_prop(obj_ref, key)
                    }
                } else {
                    heap.get_prop(obj_ref, key)
                };
                if let Some(val) = found {
                    return Ok(val);
                }
                return host.get_host_prop(heap, obj, key);
            }
            Some(GcKind::Array(elems)) => {
                if heap.interner.get(key) == "length" {
                    return Ok(Value::from_number(elems.len() as f64));
                }
                return host.get_host_prop(heap, obj, key);
            }
            Some(GcKind::String(s)) => {
                if heap.interner.get(key) == "length" {
                    return Ok(Value::from_number(utf16_len(s) as f64));
                }
                return host.get_host_prop(heap, obj, key);
            }
            Some(GcKind::Closure(cl)) => {
                let arity = cl.arity;
                let name = cl.name;
                let props = cl.props;
                match heap.interner.get(key) {
                    "length" => return Ok(Value::from_i32(arity as i32)),
                    "name" => {
                        return Ok(if name.is_valid() {
                            Value::from_atom(name)
                        } else {
                            Value::from_atom(heap.interner.intern(""))
                        });
                    }
                    _ => {
                        if let Some(p_ref) = props {
                            if let Some(val) = heap.get_prop(p_ref, key) {
                                return Ok(val);
                            }
                        }
                        return host.get_host_prop(heap, obj, key);
                    }
                }
            }
            Some(GcKind::Map(m)) => {
                if heap.interner.get(key) == "size" {
                    return Ok(Value::from_number(m.len() as f64));
                }
                return host.get_host_prop(heap, obj, key);
            }
            Some(GcKind::Set(s)) => {
                if heap.interner.get(key) == "size" {
                    return Ok(Value::from_number(s.len() as f64));
                }
                return host.get_host_prop(heap, obj, key);
            }
            _ => return host.get_host_prop(heap, obj, key),
        }
    }

    if let Some(atom) = obj.as_atom() {
        if heap.interner.get(key) == "length" {
            let len = utf16_len(heap.interner.get(atom));
            return Ok(Value::from_number(len as f64));
        }
    }

    host.get_host_prop(heap, obj, key)
}

fn resolve_method_ic(
    heap: &mut GcHeap,
    pool: &mut ChunkPool,
    host: &mut dyn VmHost,
    chunk_id: u32,
    ic_idx: u16,
    key: AtomId,
    receiver: Value,
) -> Result<Value, VmError> {
    if let Some(obj_ref) = receiver.as_gc() {
        if matches!(heap.get(obj_ref), Some(GcKind::Object(_))) {
            let found = if let Some(chunk) = pool.get_mut(chunk_id) {
                if let Some(ic) = chunk.call_ics.get_mut(ic_idx as usize) {
                    ic.lookup(heap, obj_ref, key)
                } else {
                    heap.get_prop(obj_ref, key)
                }
            } else {
                heap.get_prop(obj_ref, key)
            };
            if let Some(val) = found {
                return Ok(val);
            }
        }
    }
    host.get_host_prop(heap, receiver, key)
}

#[allow(clippy::too_many_arguments)]
fn exec_set_prop_ic(
    heap: &mut GcHeap,
    pool: &mut ChunkPool,
    host: &mut dyn VmHost,
    chunk_id: u32,
    ic_idx: u16,
    key: AtomId,
    obj: Value,
    val: Value,
    is_strict: bool,
) -> Result<(), VmError> {
    if obj.is_nullish() {
        return Err(VmError::TypeError(format!(
            "Cannot set properties of {} (setting '{}')",
            if obj.is_null() { "null" } else { "undefined" },
            heap.interner.get(key)
        )));
    }

    if let Some(obj_ref) = obj.as_gc() {
        match heap.get(obj_ref) {
            Some(GcKind::Object(_)) => {
                let ok = if let Some(chunk) = pool.get_mut(chunk_id) {
                    if let Some(ic) = chunk.set_ics.get_mut(ic_idx as usize) {
                        ic.set(heap, obj_ref, key, val)
                    } else {
                        heap.set_prop_detailed(obj_ref, key, val).0
                    }
                } else {
                    heap.set_prop_detailed(obj_ref, key, val).0
                };
                if !ok && is_strict {
                    return Err(VmError::TypeError(format!(
                        "Cannot assign to read-only or non-extensible property '{}'",
                        heap.interner.get(key)
                    )));
                }
                return Ok(());
            }
            Some(GcKind::Array(_)) => {
                if heap.interner.get(key) == "length" {
                    return set_array_length(heap, obj_ref, val);
                }
                return host.set_host_prop(heap, obj, key, val);
            }
            Some(GcKind::Closure(cl)) => {
                let existing_props = cl.props;
                let props_ref = match existing_props {
                    Some(p) => p,
                    None => {
                        let p = heap.alloc_object(None);
                        if let Some(GcKind::Closure(cl_mut)) = heap.get_mut(obj_ref) {
                            cl_mut.props = Some(p);
                        }
                        p
                    }
                };
                let ok = heap.set_prop_detailed(props_ref, key, val).0;
                if !ok && is_strict {
                    return Err(VmError::TypeError(format!(
                        "Cannot assign to property '{}'",
                        heap.interner.get(key)
                    )));
                }
                return Ok(());
            }
            _ => return host.set_host_prop(heap, obj, key, val),
        }
    }

    if obj.is_node() {
        return host.set_host_prop(heap, obj, key, val);
    }

    if is_strict {
        return Err(VmError::TypeError(format!(
            "Cannot create property '{}' on primitive",
            heap.interner.get(key)
        )));
    }
    host.set_host_prop(heap, obj, key, val)
}

fn set_array_length(heap: &mut GcHeap, arr_ref: GcRef, val: Value) -> Result<(), VmError> {
    let n = to_number(heap, val)?;
    if !n.is_finite() || n < 0.0 || n.fract() != 0.0 || n > u32::MAX as f64 {
        return Err(VmError::RangeError("Invalid array length".into()));
    }
    let new_len = n as usize;
    if new_len > MAX_ARRAY_AUTO_EXTEND {
        return Err(VmError::RangeError("Invalid array length".into()));
    }
    if let Some(GcKind::Array(elems)) = heap.get_mut(arr_ref) {
        elems.resize(new_len, Value::UNDEFINED);
    }
    Ok(())
}

fn exec_get_elem(
    heap: &mut GcHeap,
    host: &mut dyn VmHost,
    obj: Value,
    key: Value,
) -> Result<Value, VmError> {
    if obj.is_nullish() {
        return Err(VmError::TypeError(format!(
            "Cannot read properties of {}",
            if obj.is_null() { "null" } else { "undefined" }
        )));
    }

    if let Some(obj_ref) = obj.as_gc() {
        match heap.get(obj_ref) {
            Some(GcKind::Array(elems)) => {
                if let Some(idx) = key.as_i32() {
                    if idx >= 0 {
                        let v = elems.get(idx as usize).copied().unwrap_or(Value::UNDEFINED);
                        return Ok(if v.is_hole() { Value::UNDEFINED } else { v });
                    }
                } else if let Some(idx) = value_as_array_index(heap, key) {
                    let v = elems.get(idx).copied().unwrap_or(Value::UNDEFINED);
                    return Ok(if v.is_hole() { Value::UNDEFINED } else { v });
                }
                let atom = value_to_atom(heap, key);
                if heap.interner.get(atom) == "length" {
                    if let Some(GcKind::Array(elems)) = heap.get(obj_ref) {
                        return Ok(Value::from_number(elems.len() as f64));
                    }
                }
                return host.get_host_prop(heap, obj, atom);
            }
            Some(GcKind::Object(_)) => {
                let atom = value_to_atom(heap, key);
                if let Some(val) = heap.get_prop(obj_ref, atom) {
                    return Ok(val);
                }
                return host.get_host_prop(heap, obj, atom);
            }
            Some(GcKind::String(s)) => {
                if let Some(idx) = value_as_array_index(heap, key) {
                    let owned = s.to_owned();
                    return Ok(utf16_char_at(heap, &owned, idx));
                }
                let atom = value_to_atom(heap, key);
                if heap.interner.get(atom) == "length" {
                    if let Some(GcKind::String(s)) = heap.get(obj_ref) {
                        return Ok(Value::from_number(utf16_len(s) as f64));
                    }
                }
                return host.get_host_prop(heap, obj, atom);
            }
            _ => {
                let atom = value_to_atom(heap, key);
                return host.get_host_prop(heap, obj, atom);
            }
        }
    }

    if let Some(str_atom) = obj.as_atom() {
        if let Some(idx) = value_as_array_index(heap, key) {
            let owned = heap.interner.get(str_atom).to_owned();
            return Ok(utf16_char_at(heap, &owned, idx));
        }
        let atom = value_to_atom(heap, key);
        if heap.interner.get(atom) == "length" {
            let len = utf16_len(heap.interner.get(str_atom));
            return Ok(Value::from_number(len as f64));
        }
        return host.get_host_prop(heap, obj, atom);
    }

    let atom = value_to_atom(heap, key);
    host.get_host_prop(heap, obj, atom)
}

fn exec_set_elem(
    heap: &mut GcHeap,
    host: &mut dyn VmHost,
    obj: Value,
    key: Value,
    val: Value,
    is_strict: bool,
) -> Result<(), VmError> {
    if obj.is_nullish() {
        return Err(VmError::TypeError(format!(
            "Cannot set properties of {}",
            if obj.is_null() { "null" } else { "undefined" }
        )));
    }

    if let Some(obj_ref) = obj.as_gc() {
        match heap.get(obj_ref) {
            Some(GcKind::Array(_)) => {
                if let Some(idx) = value_as_array_index(heap, key) {
                    if idx >= MAX_ARRAY_AUTO_EXTEND {
                        return Err(VmError::RangeError("Invalid array length".into()));
                    }
                    if let Some(GcKind::Array(elems)) = heap.get_mut(obj_ref) {
                        if idx >= elems.len() {
                            elems.resize(idx + 1, Value::UNDEFINED);
                        }
                        elems[idx] = val;
                    }
                    return Ok(());
                }
                let atom = value_to_atom(heap, key);
                if heap.interner.get(atom) == "length" {
                    return set_array_length(heap, obj_ref, val);
                }
                return host.set_host_prop(heap, obj, atom, val);
            }
            Some(GcKind::Object(_)) => {
                let atom = value_to_atom(heap, key);
                let ok = heap.set_prop_detailed(obj_ref, atom, val).0;
                if !ok && is_strict {
                    return Err(VmError::TypeError(format!(
                        "Cannot assign to read-only or non-extensible property '{}'",
                        heap.interner.get(atom)
                    )));
                }
                return Ok(());
            }
            _ => {
                let atom = value_to_atom(heap, key);
                return host.set_host_prop(heap, obj, atom, val);
            }
        }
    }

    if is_strict {
        return Err(VmError::TypeError(
            "Cannot create property on primitive".into(),
        ));
    }
    let atom = value_to_atom(heap, key);
    host.set_host_prop(heap, obj, atom, val)
}

fn exec_delete_prop(
    heap: &mut GcHeap,
    obj: Value,
    key: AtomId,
    is_strict: bool,
) -> Result<bool, VmError> {
    if obj.is_nullish() {
        return Err(VmError::TypeError(
            "Cannot convert undefined or null to object".into(),
        ));
    }
    let deleted = if let Some(obj_ref) = obj.as_gc() {
        match heap.get(obj_ref) {
            Some(GcKind::Object(_)) => heap.delete_prop(obj_ref, key),
            Some(GcKind::Array(_)) => heap.interner.get(key) != "length",
            Some(GcKind::Closure(cl)) => {
                let props = cl.props;
                match props {
                    Some(p_ref) => heap.delete_prop(p_ref, key),
                    None => !matches!(heap.interner.get(key), "length" | "name"),
                }
            }
            _ => true,
        }
    } else {
        true
    };
    if !deleted && is_strict {
        return Err(VmError::TypeError(format!(
            "Cannot delete property '{}'",
            heap.interner.get(key)
        )));
    }
    Ok(deleted)
}

fn exec_delete_elem(
    heap: &mut GcHeap,
    obj: Value,
    key: Value,
    is_strict: bool,
) -> Result<bool, VmError> {
    if obj.is_nullish() {
        return Err(VmError::TypeError(
            "Cannot convert undefined or null to object".into(),
        ));
    }
    let deleted = if let Some(obj_ref) = obj.as_gc() {
        match heap.get(obj_ref) {
            Some(GcKind::Array(_)) => {
                if let Some(idx) = value_as_array_index(heap, key) {
                    if let Some(GcKind::Array(elems)) = heap.get_mut(obj_ref) {
                        if idx < elems.len() {
                            elems[idx] = Value::UNDEFINED;
                        }
                    }
                    true
                } else {
                    let atom = value_to_atom(heap, key);
                    heap.interner.get(atom) != "length"
                }
            }
            Some(GcKind::Object(_)) => {
                let atom = value_to_atom(heap, key);
                heap.delete_prop(obj_ref, atom)
            }
            _ => true,
        }
    } else {
        true
    };
    if !deleted && is_strict {
        return Err(VmError::TypeError("Cannot delete property".into()));
    }
    Ok(deleted)
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use super::super::compiler;
    use super::super::{lex_spanned_with_deadline, Parser};
    use super::*;

    struct TestHost {
        globals: HashMap<AtomId, Value>,
        steps: usize,
        max_steps: usize,
    }

    impl TestHost {
        fn new(max_steps: usize) -> Self {
            Self {
                globals: HashMap::new(),
                steps: 0,
                max_steps,
            }
        }

        fn get_named(&self, heap: &GcHeap, name: &str) -> Option<Value> {
            let atom = heap.interner.lookup(name)?;
            self.globals.get(&atom).copied()
        }
    }

    impl VmHost for TestHost {
        fn get_global(&mut self, heap: &mut GcHeap, name: AtomId) -> Result<Value, VmError> {
            self.globals
                .get(&name)
                .copied()
                .ok_or_else(|| {
                    VmError::ReferenceError(format!("{} is not defined", heap.interner.get(name)))
                })
        }

        fn set_global(
            &mut self,
            heap: &mut GcHeap,
            name: AtomId,
            val: Value,
        ) -> Result<(), VmError> {
            if let Some(old) = self.globals.insert(name, val) {
                if let Some(old_ref) = old.as_gc() {
                    heap.remove_root(old_ref);
                }
            }
            if let Some(new_ref) = val.as_gc() {
                heap.add_root(new_ref);
            }
            Ok(())
        }

        fn call_host(
            &mut self,
            _heap: &mut GcHeap,
            _callee: Value,
            _this_val: Value,
            _args: &[Value],
        ) -> Result<Value, VmError> {
            Err(VmError::TypeError("Host callee is not a function".into()))
        }

        fn get_host_prop(
            &mut self,
            _heap: &mut GcHeap,
            _obj: Value,
            _key: AtomId,
        ) -> Result<Value, VmError> {
            Ok(Value::UNDEFINED)
        }

        fn set_host_prop(
            &mut self,
            _heap: &mut GcHeap,
            _obj: Value,
            _key: AtomId,
            _val: Value,
        ) -> Result<(), VmError> {
            Ok(())
        }

        fn check_budget(&mut self, step_inc: usize) -> Result<(), VmError> {
            self.steps = self.steps.saturating_add(step_inc);
            if self.steps > self.max_steps {
                return Err(VmError::BudgetExceeded(format!(
                    "Step budget {} exceeded",
                    self.max_steps
                )));
            }
            Ok(())
        }

        fn has_global(&self, _heap: &GcHeap, name: AtomId) -> bool {
            self.globals.contains_key(&name)
        }
    }

    fn compile_js(heap: &mut GcHeap, pool: &mut ChunkPool, src: &str) -> u32 {
        let tokens = lex_spanned_with_deadline(src, 0, None).expect("lex failed");
        let stmts = Parser::with_source(tokens, src)
            .parse_program()
            .expect("parse failed");
        compiler::try_compile_script(heap, pool, &stmts).expect("bytecode compile failed")
    }

    #[test]
    fn phase3b_vm_executes_loops_closures_upvalues_try_catch_and_ics() {
        let mut heap = GcHeap::new();
        let mut pool = ChunkPool::new();
        let mut host = TestHost::new(5_000_000);
        let mut vm = Vm::new();

        let src = r#"
            let fns = [];
            for (let i = 0; i < 6; i++) {
                let doubled = i * 2;
                let make = function(delta) {
                    return function() {
                        return i + doubled + delta;
                    };
                };
                fns.push(make(10));
            }
            var closure_sum = 0;
            for (let j = 0; j < fns.length; j++) {
                closure_sum += fns[j]();
            }

            function risky(x) {
                if (x < 0) {
                    throw "neg:" + x;
                }
                return x * 3;
            }
            var caught_msg = "";
            var ok_val = 0;
            try {
                ok_val = risky(4);
                risky(-7);
            } catch (e) {
                caught_msg = e;
            }

            function runProps() {
                let total = 0;
                for (let i = 0; i < 200; i++) {
                    let p = { x: i, y: i + 1 };
                    p.x = p.x + 2;
                    total += p.x + p.y;
                }
                return total;
            }
            var prop_total = runProps();

            function runMethods() {
                let acc = {
                    val: 0,
                    add: function(n) {
                        this.val = this.val + n;
                        return this.val;
                    }
                };
                let arr = [];
                for (let i = 1; i <= 50; i++) {
                    arr.push(acc.add(i));
                }
                return arr[49] + arr.pop() + arr.length;
            }
            var method_total = runMethods();

            function fib(n) {
                if (n <= 1) return n;
                return fib(n - 1) + fib(n - 2);
            }
            var fib20 = fib(20);
            fib20;
        "#;

        let chunk_id = compile_js(&mut heap, &mut pool, src);
        let completion = vm
            .execute_chunk(&mut heap, &mut pool, &mut host, chunk_id, Value::UNDEFINED, &[])
            .expect("script execution failed");

        assert_eq!(completion, Value::from_i32(6765));
        assert_eq!(host.get_named(&heap, "fib20"), Some(Value::from_i32(6765)));
        assert_eq!(
            host.get_named(&heap, "closure_sum"),
            Some(Value::from_i32(105))
        );
        assert_eq!(host.get_named(&heap, "ok_val"), Some(Value::from_i32(12)));
        let caught = host.get_named(&heap, "caught_msg").expect("caught_msg missing");
        assert_eq!(heap.get_str(caught), Some("neg:-7"));
        assert_eq!(
            host.get_named(&heap, "prop_total"),
            Some(Value::from_i32(40_400))
        );
        assert_eq!(
            host.get_named(&heap, "method_total"),
            Some(Value::from_i32(2599))
        );
        assert!(vm.step_count() > 0);

        let mut get_hits = 0u64;
        let mut get_misses = 0u64;
        let mut set_hits = 0u64;
        let mut set_misses = 0u64;
        let mut call_hits = 0u64;
        let mut call_misses = 0u64;
        let mut cid = 0u32;
        while let Some(chunk) = pool.get(cid) {
            for ic in &chunk.get_ics {
                get_hits += ic.hits();
                get_misses += ic.misses();
            }
            for ic in &chunk.set_ics {
                set_hits += ic.hits();
                set_misses += ic.misses();
            }
            for ic in &chunk.call_ics {
                call_hits += ic.hits();
                call_misses += ic.misses();
            }
            cid += 1;
        }

        let get_total = get_hits + get_misses;
        let set_total = set_hits + set_misses;
        let call_total = call_hits + call_misses;
        assert!(get_total > 0, "expected GetPropIC activity");
        assert!(set_total > 0, "expected SetPropIC activity");
        assert!(call_total > 0, "expected CallIC activity");
        assert!(
            get_hits * 100 > get_total * 90,
            "expected GetPropIC hit rate > 90%, got {get_hits}/{get_total}"
        );
        assert!(
            set_hits * 100 > set_total * 90,
            "expected SetPropIC hit rate > 90%, got {set_hits}/{set_total}"
        );
        assert!(
            call_hits * 100 > call_total * 90,
            "expected CallIC hit rate > 90%, got {call_hits}/{call_total}"
        );
    }

    #[test]
    fn phase3b_vm_gc_reclaims_garbage_during_long_loop() {
        let mut heap = GcHeap::new();
        let mut pool = ChunkPool::new();
        let mut host = TestHost::new(2_000_000);
        let mut vm = Vm::new();

        let src = r#"
            let count = 0;
            for (let i = 0; i < 5000; i++) {
                let a = {};
                let b = {};
                a.peer = b;
                b.peer = a;
                a.id = i;
                count = count + 1;
            }
            count;
        "#;

        let chunk_id = compile_js(&mut heap, &mut pool, src);
        let result = vm
            .execute_chunk(&mut heap, &mut pool, &mut host, chunk_id, Value::UNDEFINED, &[])
            .expect("gc loop execution failed");

        assert_eq!(result, Value::from_i32(5000));
        let during = heap.stats();
        assert!(
            during.total_allocated >= 10_000,
            "expected >= 10,000 allocated objects, got {}",
            during.total_allocated
        );
        assert!(
            during.collections >= 1,
            "expected >= 1 GC collection during loop, got {}",
            during.collections
        );
        assert!(
            during.live_objects <= 1100,
            "expected live objects bounded during loop, got {}",
            during.live_objects
        );

        heap.collect(&[]);
        let after = heap.stats();
        assert!(
            after.live_objects < 200,
            "expected < 200 live objects after loop finishes, got {}",
            after.live_objects
        );
    }

    #[test]
    fn phase3b_vm_enforces_stack_depth_and_step_budget() {
        let mut heap = GcHeap::new();
        let mut pool = ChunkPool::new();
        let mut host = TestHost::new(1_000_000);
        let mut vm = Vm::new();

        let rec_src = r#"
            function recurse(n) {
                return recurse(n + 1);
            }
            recurse(0);
        "#;
        let rec_chunk = compile_js(&mut heap, &mut pool, rec_src);
        let rec_res =
            vm.execute_chunk(&mut heap, &mut pool, &mut host, rec_chunk, Value::UNDEFINED, &[]);
        assert!(
            matches!(rec_res, Err(VmError::RangeError(_))),
            "expected RangeError on infinite recursion, got {rec_res:?}"
        );

        let mut loop_host = TestHost::new(5_000);
        let loop_src = r#"
            let x = 0;
            while (true) {
                x = x + 1;
            }
        "#;
        let loop_chunk = compile_js(&mut heap, &mut pool, loop_src);
        let loop_res = vm.execute_chunk(
            &mut heap,
            &mut pool,
            &mut loop_host,
            loop_chunk,
            Value::UNDEFINED,
            &[],
        );
        assert!(
            matches!(loop_res, Err(VmError::BudgetExceeded(_))),
            "expected BudgetExceeded on infinite loop, got {loop_res:?}"
        );

        let mut try_host = TestHost::new(5_000);
        let try_loop_src = r#"
            try {
                while (true) {}
            } catch (e) {
                42;
            }
        "#;
        let try_chunk = compile_js(&mut heap, &mut pool, try_loop_src);
        let try_res = vm.execute_chunk(
            &mut heap,
            &mut pool,
            &mut try_host,
            try_chunk,
            Value::UNDEFINED,
            &[],
        );
        assert!(
            matches!(try_res, Err(VmError::BudgetExceeded(_))),
            "expected BudgetExceeded to bypass JS try/catch, got {try_res:?}"
        );
    }
}
