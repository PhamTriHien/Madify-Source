#![allow(dead_code)]

use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};
use std::ffi::c_void;

use super::bytecode::{BytecodeChunk, ChunkPool, Op, UpvalueDesc};
use super::gc::{GcClosure, GcHeap, GcKind, GcUpvalue, UpvalueLoc, OBJ_FLAG_IS_ARGUMENTS};
use super::jit_x64::{
    self, JitCode, JitCtxEntryFn, JitEntryFn, JitRuntimeCtx, JIT_CMP_EQ, JIT_CMP_GE, JIT_CMP_GT,
    JIT_CMP_LE, JIT_CMP_LT, JIT_CMP_NE, JIT_CMP_STRICT_EQ, JIT_CMP_STRICT_NE,
    JIT_CTX_STEP_BUDGET, JIT_DEOPT_SENTINEL, JIT_ERR_SENTINEL, JIT_NUM_BIT_AND, JIT_NUM_BIT_NOT,
    JIT_NUM_BIT_OR, JIT_NUM_BIT_XOR, JIT_NUM_DIV, JIT_NUM_INC, JIT_NUM_MOD, JIT_NUM_MUL,
    JIT_NUM_NEG, JIT_NUM_POS, JIT_NUM_POW, JIT_NUM_SHL, JIT_NUM_SHR, JIT_NUM_SUB, JIT_NUM_USHR,
    JIT_STEP_BUDGET, JIT_TIER_UP_THRESHOLD,
};
use super::shape::{
    OBJ_FLAG_EXOTIC, OBJ_FLAG_HAS_ACCESSORS, PROP_CONFIGURABLE, PROP_ENUMERABLE, PROP_WRITABLE,
};
use super::value::{AtomId, GcRef, Value};

const MAX_VM_FRAMES: usize = 256;
const MAX_JIT_CACHE_ENTRIES: usize = 256;
#[cfg(debug_assertions)]
const MAX_JIT_CALL_DEPTH: usize = 12;
#[cfg(not(debug_assertions))]
const MAX_JIT_CALL_DEPTH: usize = 64;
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

#[derive(Debug, Default)]
pub struct VmCore {
    pub heap: GcHeap,
    pub pool: ChunkPool,
    pub vm: Vm,
}

impl VmCore {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn collect_gc_idle(&mut self) {
        if !self.vm.is_idle() {
            return;
        }
        let mut roots = Vec::new();
        self.pool.trace_consts(&mut roots);
        let _collected = self.heap.collect(&roots);
        if self.heap.last_collect_dropped_proto() {
            self.heap.shapes.bump_epoch();
        }
        if !self.vm.closure_envs.is_empty() {
            self.vm.closure_envs.retain(|r, _| self.heap.is_live(*r));
        }
        if !self.vm.bridged_closures.is_empty() {
            self.vm.bridged_closures.retain(|r, _| self.heap.is_live(*r));
        }
    }
}

pub trait VmHost {
    fn get_global(
        &mut self,
        core: &mut Option<Box<VmCore>>,
        env_id: u32,
        name: AtomId,
    ) -> Result<Value, VmError>;
    fn set_global(
        &mut self,
        core: &mut Option<Box<VmCore>>,
        env_id: u32,
        name: AtomId,
        val: Value,
    ) -> Result<(), VmError>;
    fn call_host(
        &mut self,
        core: &mut Option<Box<VmCore>>,
        callee: Value,
        this_val: Value,
        args: &[Value],
    ) -> Result<Value, VmError>;
    fn get_host_prop(
        &mut self,
        core: &mut Option<Box<VmCore>>,
        obj: Value,
        key: AtomId,
    ) -> Result<Value, VmError>;
    fn set_host_prop(
        &mut self,
        core: &mut Option<Box<VmCore>>,
        obj: Value,
        key: AtomId,
        val: Value,
    ) -> Result<(), VmError>;
    fn check_budget(&mut self, step_inc: usize) -> Result<(), VmError>;

    fn get_global_by_str(
        &mut self,
        core: &mut Option<Box<VmCore>>,
        env_id: u32,
        name: &str,
    ) -> Result<Value, VmError> {
        let atom = core_mut(core)?.heap.interner.intern(name);
        self.get_global(core, env_id, atom)
    }

    fn has_global(&self, _heap: &GcHeap, _env_id: u32, _name: AtomId) -> bool {
        false
    }

    fn typeof_host(&self, _heap: &GcHeap, _val: Value) -> &'static str {
        "object"
    }

    fn get_host_elem(
        &mut self,
        core: &mut Option<Box<VmCore>>,
        obj: Value,
        key: Value,
    ) -> Result<Value, VmError> {
        let needs_host = {
            let heap = &core
                .as_deref()
                .ok_or_else(|| VmError::Internal("Missing VM core".into()))?
                .heap;
            needs_host_to_primitive(heap, key)
        };
        let atom = if needs_host {
            let s =
                with_temp_roots(core, &[obj, key], |core| self.to_primitive_string(core, key))?;
            core_mut(core)?.heap.interner.intern(&s)
        } else {
            let heap = &mut core_mut(core)?.heap;
            value_to_atom(heap, key)
        };
        self.get_host_prop(core, obj, atom)
    }

    fn set_host_elem(
        &mut self,
        core: &mut Option<Box<VmCore>>,
        obj: Value,
        key: Value,
        val: Value,
    ) -> Result<(), VmError> {
        let needs_host = {
            let heap = &core
                .as_deref()
                .ok_or_else(|| VmError::Internal("Missing VM core".into()))?
                .heap;
            needs_host_to_primitive(heap, key)
        };
        let atom = if needs_host {
            let s = with_temp_roots(core, &[obj, key, val], |core| {
                self.to_primitive_string(core, key)
            })?;
            core_mut(core)?.heap.interner.intern(&s)
        } else {
            let heap = &mut core_mut(core)?.heap;
            value_to_atom(heap, key)
        };
        self.set_host_prop(core, obj, atom, val)
    }

    fn has_host_prop(
        &mut self,
        core: &mut Option<Box<VmCore>>,
        obj: Value,
        key: Value,
    ) -> Result<bool, VmError> {
        Ok(!self.get_host_elem(core, obj, key)?.is_undefined())
    }

    fn delete_host_prop(
        &mut self,
        _core: &mut Option<Box<VmCore>>,
        _obj: Value,
        _key: Value,
    ) -> Result<bool, VmError> {
        Ok(true)
    }

    fn instance_of(
        &mut self,
        _core: &mut Option<Box<VmCore>>,
        _lhs: Value,
        _rhs: Value,
    ) -> Result<bool, VmError> {
        Ok(false)
    }

    fn construct_host(
        &mut self,
        _core: &mut Option<Box<VmCore>>,
        _callee: Value,
        _args: &[Value],
    ) -> Result<Value, VmError> {
        Err(VmError::TypeError("Value is not a constructor".into()))
    }

    fn new_regexp(
        &mut self,
        _core: &mut Option<Box<VmCore>>,
        _pattern: &str,
        _flags: &str,
    ) -> Result<Value, VmError> {
        Err(VmError::Internal("RegExp host hook unavailable".into()))
    }

    fn iter_to_array(
        &mut self,
        _core: &mut Option<Box<VmCore>>,
        _val: Value,
    ) -> Result<Vec<Value>, VmError> {
        Err(VmError::TypeError("Value is not iterable".into()))
    }

    fn for_in_keys(
        &mut self,
        _core: &mut Option<Box<VmCore>>,
        _val: Value,
    ) -> Result<Vec<Value>, VmError> {
        Ok(Vec::new())
    }

    fn copy_data_props(
        &mut self,
        _core: &mut Option<Box<VmCore>>,
        _dst: Value,
        _src: Value,
    ) -> Result<(), VmError> {
        Ok(())
    }

    fn object_rest(
        &mut self,
        _core: &mut Option<Box<VmCore>>,
        _src: Value,
        _excluded: &[Value],
    ) -> Result<Value, VmError> {
        Err(VmError::Internal("ObjectRest host hook unavailable".into()))
    }

    fn to_primitive_string(
        &mut self,
        _core: &mut Option<Box<VmCore>>,
        _val: Value,
    ) -> Result<String, VmError> {
        Ok("[object Object]".into())
    }

    fn to_primitive_number(
        &mut self,
        _core: &mut Option<Box<VmCore>>,
        _val: Value,
    ) -> Result<f64, VmError> {
        Ok(f64::NAN)
    }

    fn make_host_error(
        &mut self,
        _core: &mut Option<Box<VmCore>>,
        _name: &str,
        _msg: &str,
    ) -> Option<Value> {
        None
    }

    fn closure_has_own_prop(&self, _heap: &GcHeap, _closure_ref: GcRef, _name: AtomId) -> bool {
        false
    }
}

#[derive(Clone, Copy, Debug)]
struct CallFrame {
    chunk_id: u32,
    ip: usize,
    base: usize,
    local_count: usize,
    closure: Option<GcRef>,
    host_env: u32,
    this_val: Value,
    args_val: Option<Value>,
    is_strict: bool,
    try_base: usize,
    construct_instance: Option<Value>,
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

enum JitCompiledHandle {
    Pure(JitEntryFn, usize, *const u64),
    Ctx(JitCtxEntryFn, usize, *const u64, bool),
}

impl JitCache {
    fn clear(&mut self) {
        self.entries.clear();
        self.pool_high_water = 0;
    }

    fn is_unsupported(&self, pool: &ChunkPool, chunk_id: u32) -> bool {
        if pool.len() < self.pool_high_water {
            return false;
        }
        let Some(chunk) = pool.get(chunk_id) else {
            return true;
        };
        self.entries.get(&chunk_id).is_some_and(|slot| {
            slot.code_len == chunk.code.len()
                && slot.consts_len == chunk.consts.len()
                && slot.local_count == chunk.local_count
                && matches!(slot.entry, JitEntry::Unsupported)
        })
    }

    fn compile_preferred(chunk: &BytecodeChunk) -> Option<JitCode> {
        jit_x64::compile_chunk(chunk).or_else(|| jit_x64::compile_chunk_ctx(chunk))
    }

    fn get_or_compile_slot(
        &mut self,
        pool: &ChunkPool,
        chunk_id: u32,
        compiled_chunks: &mut u64,
    ) -> Option<JitCompiledHandle> {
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

        if !self.entries.contains_key(&chunk_id) && self.entries.len() >= MAX_JIT_CACHE_ENTRIES {
            return None;
        }

        let slot = self.entries.entry(chunk_id).or_insert_with(|| {
            let entry = match Self::compile_preferred(chunk) {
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
            JitEntry::Compiled(code) if !code.uses_ctx() => Some(JitCompiledHandle::Pure(
                code.entry(),
                code.local_count(),
                chunk.consts.as_ptr().cast::<u64>(),
            )),
            JitEntry::Compiled(code) => Some(JitCompiledHandle::Ctx(
                code.entry_ctx(),
                code.local_count(),
                chunk.consts.as_ptr().cast::<u64>(),
                code.has_side_effects(),
            )),
            JitEntry::Unsupported => None,
        }
    }

    fn get_or_compile(
        &mut self,
        pool: &ChunkPool,
        chunk_id: u32,
        compiled_chunks: &mut u64,
    ) -> Option<(JitEntryFn, usize, *const u64)> {
        match self.get_or_compile_slot(pool, chunk_id, compiled_chunks) {
            Some(JitCompiledHandle::Pure(entry_fn, local_count, consts_ptr)) => {
                Some((entry_fn, local_count, consts_ptr))
            }
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug)]
struct JitFrameRoots {
    ctx_ptr: *mut JitRuntimeCtx,
    locals_ptr: *mut u64,
    locals_len: usize,
    this_val: u64,
    closure: Option<GcRef>,
}

#[derive(Debug, Default)]
pub struct Vm {
    frames: Vec<CallFrame>,
    stack: Vec<Value>,
    open_upvalues: Vec<(usize, GcRef)>,
    try_stack: Vec<TryHandler>,
    closure_envs: HashMap<GcRef, u32>,
    bridged_closures: HashMap<GcRef, u32>,
    temp_roots: Vec<Value>,
    step_count: u64,
    pending_budget_steps: usize,
    jit_cache: JitCache,
    jit_locals: Vec<u64>,
    jit_frames: Vec<JitFrameRoots>,
    jit_pending_error: Option<VmError>,
    jit_compiled_chunks: u64,
    jit_executions: u64,
    jit_deopts: u64,
}

struct CoreRestoreGuard<'a> {
    vm: &'a mut Vm,
    heap: &'a mut GcHeap,
    pool: &'a mut ChunkPool,
    core: Option<Box<VmCore>>,
}

impl Drop for CoreRestoreGuard<'_> {
    fn drop(&mut self) {
        if let Some(boxed) = self.core.take() {
            let VmCore { heap, pool, vm } = *boxed;
            *self.vm = vm;
            *self.heap = heap;
            *self.pool = pool;
        }
    }
}

#[inline]
fn core_mut(core: &mut Option<Box<VmCore>>) -> Result<&mut VmCore, VmError> {
    core.as_deref_mut()
        .ok_or_else(|| VmError::Internal("Missing VM core".into()))
}

fn with_temp_roots<T>(
    core: &mut Option<Box<VmCore>>,
    roots: &[Value],
    f: impl FnOnce(&mut Option<Box<VmCore>>) -> Result<T, VmError>,
) -> Result<T, VmError> {
    let saved = {
        let c = core_mut(core)?;
        let saved = c.vm.temp_roots.len();
        for &v in roots {
            if v.is_gc() {
                c.vm.temp_roots.push(v);
            }
        }
        saved
    };
    let res = f(core);
    if let Some(c) = core.as_deref_mut() {
        c.vm.temp_roots.truncate(saved);
    }
    res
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

    pub fn live_env_ids(&self, out: &mut HashSet<u32>) {
        for frame in &self.frames {
            if frame.host_env != 0 {
                out.insert(frame.host_env);
            }
        }
        for jf in &self.jit_frames {
            if !jf.ctx_ptr.is_null() {
                let he = unsafe { (*jf.ctx_ptr).host_env };
                if he != 0 {
                    out.insert(he);
                }
            }
        }
        for &env_id in self.closure_envs.values() {
            if env_id != 0 {
                out.insert(env_id);
            }
        }
    }

    #[inline]
    pub fn is_idle(&self) -> bool {
        self.frames.is_empty()
            && self.jit_frames.is_empty()
            && self.stack.is_empty()
            && self.open_upvalues.is_empty()
            && self.temp_roots.is_empty()
    }

    #[inline]
    pub fn has_env_closures(&self) -> bool {
        !self.closure_envs.is_empty()
    }

    pub fn mark_closure_bridged(&mut self, closure_ref: GcRef, host_idx: u32) {
        self.bridged_closures.insert(closure_ref, host_idx);
    }

    pub fn unmark_closure_bridged(&mut self, closure_ref: GcRef) {
        self.bridged_closures.remove(&closure_ref);
    }

    pub fn closure_host_bridge(&self, closure_ref: GcRef) -> Option<u32> {
        self.bridged_closures.get(&closure_ref).copied()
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

    pub fn gc_safepoint(&mut self, heap: &mut GcHeap, pool: &ChunkPool) {
        if !heap.should_collect() {
            return;
        }
        let mut roots = Vec::with_capacity(
            self.stack.len()
                + self.temp_roots.len()
                + self.frames.len() * 3
                + self.open_upvalues.len()
                + 32,
        );
        for &v in &self.stack {
            if v.is_gc() {
                roots.push(v);
            }
        }
        for &v in &self.temp_roots {
            if v.is_gc() {
                roots.push(v);
            }
        }
        for frame in &self.frames {
            if frame.this_val.is_gc() {
                roots.push(frame.this_val);
            }
            if let Some(args_v) = frame.args_val {
                if args_v.is_gc() {
                    roots.push(args_v);
                }
            }
            if let Some(cl) = frame.closure {
                roots.push(Value::from_gc(cl));
            }
            if let Some(inst) = frame.construct_instance {
                if inst.is_gc() {
                    roots.push(inst);
                }
            }
        }
        // Root all live JIT frames (locals, operand stack, this, closure).
        for jf in &self.jit_frames {
            let this_v = jit_x64::value_from_bits(jf.this_val);
            if this_v.is_gc() {
                roots.push(this_v);
            }
            if let Some(cl) = jf.closure {
                roots.push(Value::from_gc(cl));
            }
            if !jf.locals_ptr.is_null() && jf.locals_len > 0 {
                let locals = unsafe { std::slice::from_raw_parts(jf.locals_ptr, jf.locals_len) };
                for &bits in locals {
                    let v = jit_x64::value_from_bits(bits);
                    if v.is_gc() {
                        roots.push(v);
                    }
                }
            }
            if !jf.ctx_ptr.is_null() {
                let (sb, sp) = unsafe { ((*jf.ctx_ptr).stack_base, (*jf.ctx_ptr).sp_val) };
                if !sb.is_null() && !sp.is_null() && sp >= sb {
                    let count = (sp as usize - sb as usize) / std::mem::size_of::<u64>();
                    let jstack = unsafe { std::slice::from_raw_parts(sb, count) };
                    for &bits in jstack {
                        let v = jit_x64::value_from_bits(bits);
                        if v.is_gc() {
                            roots.push(v);
                        }
                    }
                }
            }
        }
        for &(_, uv_ref) in &self.open_upvalues {
            roots.push(Value::from_gc(uv_ref));
        }
        pool.trace_consts(&mut roots);
        let _collected = heap.collect(&roots);
        if heap.last_collect_dropped_proto() {
            heap.shapes.bump_epoch();
        }
        if !self.closure_envs.is_empty() {
            self.closure_envs.retain(|r, _| heap.is_live(*r));
        }
        if !self.bridged_closures.is_empty() {
            self.bridged_closures.retain(|r, _| heap.is_live(*r));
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
        let boxed = Box::new(VmCore {
            heap: std::mem::take(heap),
            pool: std::mem::take(pool),
            vm: std::mem::take(self),
        });
        let mut guard = CoreRestoreGuard {
            vm: self,
            heap,
            pool,
            core: Some(boxed),
        };
        VmCore::execute_chunk_with_env(&mut guard.core, host, chunk_id, 0, this_val, args)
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
        let boxed = Box::new(VmCore {
            heap: std::mem::take(heap),
            pool: std::mem::take(pool),
            vm: std::mem::take(self),
        });
        let mut guard = CoreRestoreGuard {
            vm: self,
            heap,
            pool,
            core: Some(boxed),
        };
        VmCore::call_closure_reentrant(&mut guard.core, host, closure_ref, this_val, args)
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
        let effective_ret = match frame.construct_instance {
            Some(inst) if !is_object_like(heap, ret_val) => inst,
            _ => ret_val,
        };
        self.close_upvalues_from(heap, frame.base);
        self.try_stack.truncate(frame.try_base);
        self.stack.truncate(frame.base);
        if self.frames.len() == entry_frame_depth {
            Some(effective_ret)
        } else {
            self.stack.push(effective_ret);
            None
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn push_closure_call(
        &mut self,
        heap: &mut GcHeap,
        pool: &mut ChunkPool,
        host: &mut dyn VmHost,
        cl_ref: GcRef,
        cl_chunk_id: u32,
        this_val: Value,
        call_base: usize,
        args_start: usize,
        argc: usize,
        construct_instance: Option<Value>,
    ) -> Result<(), VmError> {
        if self.frames.len() + self.jit_frames.len() >= MAX_VM_FRAMES {
            return Err(VmError::RangeError(
                "Maximum call stack size exceeded".into(),
            ));
        }
        let (arity, rest_slot, local_count, is_strict, needs_arguments, hot_count) = {
            let chunk = pool.get_mut(cl_chunk_id).ok_or_else(|| {
                VmError::Internal(format!("Invalid closure chunk id {cl_chunk_id}"))
            })?;
            chunk.hot_count = chunk.hot_count.saturating_add(1);
            (
                chunk.arity as usize,
                chunk.rest_slot,
                chunk_local_slots(chunk),
                chunk.is_strict,
                chunk.needs_arguments,
                chunk.hot_count,
            )
        };

        if construct_instance.is_none()
            && rest_slot.is_none()
            && !needs_arguments
            && hot_count >= JIT_TIER_UP_THRESHOLD
        {
            if let Some((entry_fn, jit_locals_n, consts_ptr)) =
                self.jit_cache
                    .get_or_compile(pool, cl_chunk_id, &mut self.jit_compiled_chunks)
            {
                let copy_n = argc.min(arity).min(jit_locals_n);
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

        let args_val = if needs_arguments {
            Some(alloc_arguments_object(
                heap,
                &self.stack[args_start..args_start + argc],
            ))
        } else {
            None
        };

        let rest_val = if rest_slot.is_some() {
            let rest_elems = if argc > arity {
                self.stack[args_start + arity..args_start + argc].to_vec()
            } else {
                Vec::new()
            };
            Some(Value::from_gc(heap.alloc_array(rest_elems)))
        } else {
            None
        };

        let copy_n = argc.min(arity).min(local_count);
        if copy_n > 0 && args_start != call_base {
            self.stack
                .copy_within(args_start..args_start + copy_n, call_base);
        }
        self.stack.truncate(call_base + copy_n);
        if local_count > copy_n {
            self.stack
                .resize(call_base + local_count, Value::UNDEFINED);
        }
        if let (Some(rslot), Some(rval)) = (rest_slot, rest_val) {
            self.stack[call_base + rslot as usize] = rval;
        }

        let host_env = self.closure_envs.get(&cl_ref).copied().unwrap_or(0);
        let try_base = self.try_stack.len();
        self.frames.push(CallFrame {
            chunk_id: cl_chunk_id,
            ip: 0,
            base: call_base,
            local_count,
            closure: Some(cl_ref),
            host_env,
            this_val,
            args_val,
            is_strict,
            try_base,
            construct_instance,
        });
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn push_closure_call_slice(
        &mut self,
        heap: &mut GcHeap,
        pool: &mut ChunkPool,
        host: &mut dyn VmHost,
        cl_ref: GcRef,
        cl_chunk_id: u32,
        this_val: Value,
        call_base: usize,
        args: &[Value],
        construct_instance: Option<Value>,
    ) -> Result<(), VmError> {
        if self.frames.len() + self.jit_frames.len() >= MAX_VM_FRAMES {
            return Err(VmError::RangeError(
                "Maximum call stack size exceeded".into(),
            ));
        }
        let (arity, rest_slot, local_count, is_strict, needs_arguments, hot_count) = {
            let chunk = pool.get_mut(cl_chunk_id).ok_or_else(|| {
                VmError::Internal(format!("Invalid closure chunk id {cl_chunk_id}"))
            })?;
            chunk.hot_count = chunk.hot_count.saturating_add(1);
            (
                chunk.arity as usize,
                chunk.rest_slot,
                chunk_local_slots(chunk),
                chunk.is_strict,
                chunk.needs_arguments,
                chunk.hot_count,
            )
        };

        if construct_instance.is_none()
            && rest_slot.is_none()
            && !needs_arguments
            && hot_count >= JIT_TIER_UP_THRESHOLD
        {
            if let Some((entry_fn, jit_locals_n, consts_ptr)) =
                self.jit_cache
                    .get_or_compile(pool, cl_chunk_id, &mut self.jit_compiled_chunks)
            {
                let copy_n = args.len().min(arity).min(jit_locals_n);
                self.jit_locals.clear();
                self.jit_locals
                    .extend(args[..copy_n].iter().map(|v| v.raw_bits()));
                self.jit_locals
                    .resize(jit_locals_n, Value::UNDEFINED.raw_bits());
                if let Some(val) = self.run_jit_prepared(entry_fn, consts_ptr, host)? {
                    self.stack.truncate(call_base);
                    self.stack.push(val);
                    return Ok(());
                }
            }
        }

        let args_val = if needs_arguments {
            Some(alloc_arguments_object(heap, args))
        } else {
            None
        };

        let rest_val = if rest_slot.is_some() {
            let rest_elems = if args.len() > arity {
                args[arity..].to_vec()
            } else {
                Vec::new()
            };
            Some(Value::from_gc(heap.alloc_array(rest_elems)))
        } else {
            None
        };

        let copy_n = args.len().min(arity).min(local_count);
        self.stack.truncate(call_base);
        self.stack.reserve(local_count);
        self.stack.extend_from_slice(&args[..copy_n]);
        if local_count > copy_n {
            self.stack
                .resize(call_base + local_count, Value::UNDEFINED);
        }
        if let (Some(rslot), Some(rval)) = (rest_slot, rest_val) {
            self.stack[call_base + rslot as usize] = rval;
        }

        let host_env = self.closure_envs.get(&cl_ref).copied().unwrap_or(0);
        let try_base = self.try_stack.len();
        self.frames.push(CallFrame {
            chunk_id: cl_chunk_id,
            ip: 0,
            base: call_base,
            local_count,
            closure: Some(cl_ref),
            host_env,
            this_val,
            args_val,
            is_strict,
            try_base,
            construct_instance,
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
        if frame.host_env != 0 {
            self.closure_envs.insert(cl_ref, frame.host_env);
        }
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
        entry_temp_roots_len: usize,
    ) {
        self.close_upvalues_from(heap, entry_stack_len);
        self.frames.truncate(entry_frame_depth);
        self.stack.truncate(entry_stack_len);
        self.try_stack.truncate(entry_try_len);
        self.temp_roots.truncate(entry_temp_roots_len);
    }
}

pub fn closure_meta(heap: &GcHeap, pool: &ChunkPool, r: GcRef) -> Option<(String, usize, bool)> {
    let GcKind::Closure(cl) = heap.get(r)? else {
        return None;
    };
    let chunk = pool.get(cl.chunk_id)?;
    let name = if chunk.name.is_valid() {
        heap.interner.get(chunk.name).to_owned()
    } else {
        String::new()
    };
    Some((name, chunk.arity as usize, chunk.is_arrow))
}

impl VmCore {
    #[allow(clippy::too_many_arguments)]
    fn unwind_or_fail_with_host(
        core: &mut Option<Box<Self>>,
        host: &mut dyn VmHost,
        entry_frame_depth: usize,
        entry_stack_len: usize,
        entry_try_len: usize,
        entry_temp_roots_len: usize,
        frame_idx: usize,
        ip: usize,
        err: VmError,
    ) -> Option<VmError> {
        let pending = {
            let Some(c) = core.as_deref_mut() else {
                return Some(err);
            };
            if let Some(f) = c.vm.frames.get_mut(frame_idx) {
                f.ip = ip;
            }
            if matches!(err, VmError::BudgetExceeded(_) | VmError::Internal(_)) {
                c.vm.rollback_to_entry(
                    &mut c.heap,
                    entry_frame_depth,
                    entry_stack_len,
                    entry_try_len,
                    entry_temp_roots_len,
                );
                return Some(err);
            }
            let has_handler = c
                .vm
                .try_stack
                .last()
                .is_some_and(|h| h.frame_idx >= entry_frame_depth);
            if !has_handler {
                c.vm.rollback_to_entry(
                    &mut c.heap,
                    entry_frame_depth,
                    entry_stack_len,
                    entry_try_len,
                    entry_temp_roots_len,
                );
                return Some(err);
            }
            match &err {
                VmError::Throw(v) => Ok(*v),
                VmError::TypeError(msg) => Err(("TypeError", msg.clone())),
                VmError::ReferenceError(msg) => Err(("ReferenceError", msg.clone())),
                VmError::RangeError(msg) => Err(("RangeError", msg.clone())),
                VmError::BudgetExceeded(_) | VmError::Internal(_) => unreachable!(),
            }
        };

        let thrown_val = match pending {
            Ok(v) => v,
            Err((name, msg)) => {
                if let Some(host_err) = host.make_host_error(core, name, &msg) {
                    host_err
                } else {
                    let Some(c) = core.as_deref_mut() else {
                        return Some(err);
                    };
                    alloc_error_object(&mut c.heap, name, &msg)
                }
            }
        };

        let Some(c) = core.as_deref_mut() else {
            return Some(err);
        };
        let handler = c.vm.try_stack.pop().unwrap();
        while c.vm.frames.len() > handler.frame_idx + 1 {
            if let Some(f) = c.vm.frames.pop() {
                c.vm.close_upvalues_from(&mut c.heap, f.base);
            }
        }
        c.vm.close_upvalues_from(&mut c.heap, handler.stack_len);
        c.vm.stack.truncate(handler.stack_len);
        c.vm.stack.push(thrown_val);
        c.vm.frames[handler.frame_idx].ip = handler.catch_ip;
        None
    }

    pub fn execute_chunk_with_env(
        core: &mut Option<Box<Self>>,
        host: &mut dyn VmHost,
        chunk_id: u32,
        host_env: u32,
        this_val: Value,
        args: &[Value],
    ) -> Result<Value, VmError> {
        Self::enter_frame(core, host, chunk_id, None, host_env, this_val, args, None)
    }

    pub fn call_closure_reentrant(
        core: &mut Option<Box<Self>>,
        host: &mut dyn VmHost,
        closure_ref: GcRef,
        this_val: Value,
        args: &[Value],
    ) -> Result<Value, VmError> {
        let (chunk_id, host_env) = {
            let c = core_mut(core)?;
            let chunk_id = match c.heap.get(closure_ref) {
                Some(GcKind::Closure(cl)) => cl.chunk_id,
                _ => return Err(VmError::TypeError("Value is not a function".into())),
            };
            let host_env = c.vm.closure_envs.get(&closure_ref).copied().unwrap_or(0);
            (chunk_id, host_env)
        };
        Self::enter_frame(
            core,
            host,
            chunk_id,
            Some(closure_ref),
            host_env,
            this_val,
            args,
            None,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn enter_frame(
        core: &mut Option<Box<Self>>,
        host: &mut dyn VmHost,
        chunk_id: u32,
        closure: Option<GcRef>,
        host_env: u32,
        this_val: Value,
        args: &[Value],
        construct_instance: Option<Value>,
    ) -> Result<Value, VmError> {
        let (entry_frame_depth, entry_stack_len, entry_try_len, entry_temp_roots_len) = {
            let c = core_mut(core)?;
            if c.vm.frames.len() + c.vm.jit_frames.len() >= MAX_VM_FRAMES {
                return Err(VmError::RangeError(
                    "Maximum call stack size exceeded".into(),
                ));
            }
            let (arity, rest_slot, local_count, is_strict, needs_arguments, hot_count) = {
                let chunk = c.pool.get_mut(chunk_id).ok_or_else(|| {
                    VmError::Internal(format!("Invalid bytecode chunk id {chunk_id}"))
                })?;
                chunk.hot_count = chunk.hot_count.saturating_add(1);
                (
                    chunk.arity as usize,
                    chunk.rest_slot,
                    chunk_local_slots(chunk),
                    chunk.is_strict,
                    chunk.needs_arguments,
                    chunk.hot_count,
                )
            };

            let try_jit = construct_instance.is_none()
                && rest_slot.is_none()
                && !needs_arguments
                && hot_count >= JIT_TIER_UP_THRESHOLD;
            if try_jit {
                if let Some(val) = Self::try_run_jit_ctx(
                    core,
                    host,
                    chunk_id,
                    arity,
                    is_strict,
                    closure,
                    host_env,
                    this_val,
                    args,
                )? {
                    return Ok(val);
                }
            }

            let c = core_mut(core)?;
            let entry_frame_depth = c.vm.frames.len();
            let entry_stack_len = c.vm.stack.len();
            let entry_try_len = c.vm.try_stack.len();
            let entry_temp_roots_len = c.vm.temp_roots.len();

            let args_val = if needs_arguments {
                Some(alloc_arguments_object(&mut c.heap, args))
            } else {
                None
            };

            let rest_val = if rest_slot.is_some() {
                let rest_elems = if args.len() > arity {
                    args[arity..].to_vec()
                } else {
                    Vec::new()
                };
                Some(Value::from_gc(c.heap.alloc_array(rest_elems)))
            } else {
                None
            };

            let copy_n = args.len().min(arity).min(local_count);
            c.vm.stack.reserve(local_count);
            c.vm.stack.extend_from_slice(&args[..copy_n]);
            if local_count > copy_n {
                c.vm.stack
                    .resize(entry_stack_len + local_count, Value::UNDEFINED);
            }
            if let (Some(rslot), Some(rval)) = (rest_slot, rest_val) {
                c.vm.stack[entry_stack_len + rslot as usize] = rval;
            }

            c.vm.frames.push(CallFrame {
                chunk_id,
                ip: 0,
                base: entry_stack_len,
                local_count,
                closure,
                host_env,
                this_val,
                args_val,
                is_strict,
                try_base: entry_try_len,
                construct_instance,
            });
            (
                entry_frame_depth,
                entry_stack_len,
                entry_try_len,
                entry_temp_roots_len,
            )
        };

        Self::run_loop(
            core,
            host,
            entry_frame_depth,
            entry_stack_len,
            entry_try_len,
            entry_temp_roots_len,
        )
    }

    fn run_loop(
        core: &mut Option<Box<Self>>,
        host: &mut dyn VmHost,
        entry_frame_depth: usize,
        entry_stack_len: usize,
        entry_try_len: usize,
        entry_temp_roots_len: usize,
    ) -> Result<Value, VmError> {
        macro_rules! rollback_in {
            ($c:expr, $err:expr) => {{
                $c.vm.rollback_to_entry(
                    &mut $c.heap,
                    entry_frame_depth,
                    entry_stack_len,
                    entry_try_len,
                    entry_temp_roots_len,
                );
                return Err($err);
            }};
        }

        macro_rules! unwind_vm {
            ($err:expr, $frame_idx:expr, $ip:expr) => {{
                if let Some(fatal) = Self::unwind_or_fail_with_host(
                    core,
                    host,
                    entry_frame_depth,
                    entry_stack_len,
                    entry_try_len,
                    entry_temp_roots_len,
                    $frame_idx,
                    $ip,
                    $err,
                ) {
                    return Err(fatal);
                }
                continue;
            }};
        }

        macro_rules! try_vm_in {
            ($c:expr, $expr:expr, $frame_idx:expr, $ip:expr) => {
                match $expr {
                    Ok(v) => v,
                    Err(err) => {
                        unwind_vm!(err, $frame_idx, $ip);
                    }
                }
            };
        }

        macro_rules! try_vm {
            ($expr:expr, $frame_idx:expr, $ip:expr) => {
                match $expr {
                    Ok(v) => v,
                    Err(err) => {
                        unwind_vm!(err, $frame_idx, $ip);
                    }
                }
            };
        }

        loop {
            let (frame_idx, frame, op, mut ip) = {
                let c = core_mut(core)?;
                let frame_idx = c.vm.frames.len() - 1;
                let frame = c.vm.frames[frame_idx];
                let mut ip = frame.ip;
                let op = {
                    let Some(chunk) = c.pool.get(frame.chunk_id) else {
                        rollback_in!(
                            c,
                            VmError::Internal(format!(
                                "Missing bytecode chunk id {}",
                                frame.chunk_id
                            ))
                        );
                    };
                    if ip >= chunk.code.len() {
                        if let Some(ret_val) =
                            c.vm.finish_frame(&mut c.heap, entry_frame_depth, Value::UNDEFINED)
                        {
                            return Ok(ret_val);
                        }
                        continue;
                    }
                    chunk.code[ip]
                };
                ip += 1;
                c.vm.frames[frame_idx].ip = ip;

                c.vm.step_count = c.vm.step_count.wrapping_add(1);
                c.vm.pending_budget_steps += 1;
                if c.vm.pending_budget_steps >= BUDGET_BATCH_STRIDE {
                    let inc = c.vm.pending_budget_steps;
                    c.vm.pending_budget_steps = 0;
                    if let Err(err) = host.check_budget(inc) {
                        rollback_in!(c, err);
                    }
                }
                (frame_idx, frame, op, ip)
            };
            let next_ip = ip;

            let chunk_id = frame.chunk_id;
            let base = frame.base;
            let local_end = base + frame.local_count;
            let is_strict = frame.is_strict;
            let host_env = frame.host_env;

            match op {
                Op::LoadConst(idx) => {
                    let c = core_mut(core)?;
                    let val = {
                        let Some(chunk) = c.pool.get(chunk_id) else {
                            rollback_in!(c, VmError::Internal("Missing chunk".into()));
                        };
                        match chunk.consts.get(idx as usize).copied() {
                            Some(v) => v,
                            None => {
                                rollback_in!(
                                    c,
                                    VmError::Internal(format!(
                                        "Constant index {idx} out of bounds"
                                    ))
                                );
                            }
                        }
                    };
                    c.vm.stack.push(val);
                }
                Op::LoadUndef => core_mut(core)?.vm.stack.push(Value::UNDEFINED),
                Op::LoadNull => core_mut(core)?.vm.stack.push(Value::NULL),
                Op::LoadTrue => core_mut(core)?.vm.stack.push(Value::TRUE),
                Op::LoadFalse => core_mut(core)?.vm.stack.push(Value::FALSE),
                Op::LoadI32(v) => core_mut(core)?.vm.stack.push(Value::from_i32(v)),
                Op::LoadThis => core_mut(core)?.vm.stack.push(frame.this_val),
                Op::LoadArguments => {
                    let v = frame.args_val.unwrap_or(Value::UNDEFINED);
                    core_mut(core)?.vm.stack.push(v);
                }
                Op::Pop => {
                    let c = core_mut(core)?;
                    try_vm_in!(c, c.vm.pop_operand(local_end), frame_idx, ip);
                }
                Op::Dup => {
                    let c = core_mut(core)?;
                    let val = try_vm_in!(c, c.vm.peek_operand(local_end), frame_idx, ip);
                    c.vm.stack.push(val);
                }
                Op::Swap => {
                    let c = core_mut(core)?;
                    let len = c.vm.stack.len();
                    if len < local_end + 2 {
                        rollback_in!(c, VmError::Internal("Stack underflow on Swap".into()));
                    }
                    c.vm.stack.swap(len - 1, len - 2);
                }

                Op::LoadLocal(slot) => {
                    let c = core_mut(core)?;
                    let abs = base + slot as usize;
                    if abs >= local_end {
                        rollback_in!(
                            c,
                            VmError::Internal(format!("Local slot {slot} out of bounds"))
                        );
                    }
                    let val = c.vm.stack[abs];
                    c.vm.stack.push(val);
                }
                Op::StoreLocal(slot) => {
                    let c = core_mut(core)?;
                    let val = try_vm_in!(c, c.vm.peek_operand(local_end), frame_idx, ip);
                    let abs = base + slot as usize;
                    if abs >= local_end {
                        rollback_in!(
                            c,
                            VmError::Internal(format!("Local slot {slot} out of bounds"))
                        );
                    }
                    c.vm.stack[abs] = val;
                }
                Op::IncLocal(slot, delta) => {
                    let slow = {
                        let c = core_mut(core)?;
                        let abs = base + slot as usize;
                        if abs >= local_end {
                            rollback_in!(
                                c,
                                VmError::Internal(format!("Local slot {slot} out of bounds"))
                            );
                        }
                        let cur = c.vm.stack[abs];
                        if let Some(i) = cur.as_i32() {
                            let next = match i.checked_add(delta as i32) {
                                Some(n) => Value::from_i32(n),
                                None => Value::from_f64(i as f64 + delta as f64),
                            };
                            c.vm.stack[abs] = next;
                            c.vm.stack.push(next);
                            None
                        } else if !needs_host_to_primitive(&c.heap, cur) {
                            let n = try_vm_in!(c, to_number(&c.heap, cur), frame_idx, ip);
                            let next = Value::from_number(n + delta as f64);
                            c.vm.stack[abs] = next;
                            c.vm.stack.push(next);
                            None
                        } else {
                            c.vm.frames[frame_idx].ip = ip;
                            Some((abs, cur))
                        }
                    };
                    if let Some((abs, cur)) = slow {
                        let n = try_vm!(to_number_single(core, host, cur), frame_idx, ip);
                        let next = Value::from_number(n + delta as f64);
                        let c = core_mut(core)?;
                        c.vm.stack[abs] = next;
                        c.vm.stack.push(next);
                    }
                }
                Op::PostIncLocal(slot, delta) => {
                    let slow = {
                        let c = core_mut(core)?;
                        let abs = base + slot as usize;
                        if abs >= local_end {
                            rollback_in!(
                                c,
                                VmError::Internal(format!("Local slot {slot} out of bounds"))
                            );
                        }
                        let cur = c.vm.stack[abs];
                        if let Some(i) = cur.as_i32() {
                            let next = match i.checked_add(delta as i32) {
                                Some(n) => Value::from_i32(n),
                                None => Value::from_f64(i as f64 + delta as f64),
                            };
                            c.vm.stack[abs] = next;
                            c.vm.stack.push(cur);
                            None
                        } else if !needs_host_to_primitive(&c.heap, cur) {
                            let n = try_vm_in!(c, to_number(&c.heap, cur), frame_idx, ip);
                            let old_val = Value::from_number(n);
                            let next = Value::from_number(n + delta as f64);
                            c.vm.stack[abs] = next;
                            c.vm.stack.push(old_val);
                            None
                        } else {
                            c.vm.frames[frame_idx].ip = ip;
                            Some((abs, cur))
                        }
                    };
                    if let Some((abs, cur)) = slow {
                        let n = try_vm!(to_number_single(core, host, cur), frame_idx, ip);
                        let old_val = Value::from_number(n);
                        let next = Value::from_number(n + delta as f64);
                        let c = core_mut(core)?;
                        c.vm.stack[abs] = next;
                        c.vm.stack.push(old_val);
                    }
                }
                Op::LoadUpvalue(idx) => {
                    let c = core_mut(core)?;
                    let val = try_vm_in!(
                        c,
                        c.vm.read_upvalue(&c.heap, frame.closure, idx),
                        frame_idx,
                        ip
                    );
                    c.vm.stack.push(val);
                }
                Op::StoreUpvalue(idx) => {
                    let c = core_mut(core)?;
                    let val = try_vm_in!(c, c.vm.peek_operand(local_end), frame_idx, ip);
                    try_vm_in!(
                        c,
                        c.vm.write_upvalue(&mut c.heap, frame.closure, idx, val),
                        frame_idx,
                        ip
                    );
                }
                Op::CloseUpvalue(slot) => {
                    let c = core_mut(core)?;
                    c.vm.close_upvalue_at(&mut c.heap, base + slot as usize);
                }

                Op::LoadGlobal(atom_raw) => {
                    core_mut(core)?.vm.frames[frame_idx].ip = ip;
                    let val = try_vm!(
                        host.get_global(core, host_env, AtomId(atom_raw)),
                        frame_idx,
                        ip
                    );
                    core_mut(core)?.vm.stack.push(val);
                }
                Op::StoreGlobal(atom_raw) => {
                    let val = {
                        let c = core_mut(core)?;
                        let val = try_vm_in!(c, c.vm.peek_operand(local_end), frame_idx, ip);
                        c.vm.frames[frame_idx].ip = ip;
                        val
                    };
                    try_vm!(
                        with_temp_roots(core, &[val], |core| {
                            host.set_global(core, host_env, AtomId(atom_raw), val)
                        }),
                        frame_idx,
                        ip
                    );
                }
                Op::TypeOfGlobal(atom_raw) => {
                    core_mut(core)?.vm.frames[frame_idx].ip = ip;
                    let atom = AtomId(atom_raw);
                    let val = match host.get_global(core, host_env, atom) {
                        Ok(v) => v,
                        Err(VmError::ReferenceError(_)) => Value::UNDEFINED,
                        Err(err) => {
                            unwind_vm!(err, frame_idx, ip);
                        }
                    };
                    let c = core_mut(core)?;
                    let tag = typeof_str(&c.heap, host, val);
                    let tag_atom = c
                        .heap
                        .atoms
                        .typeof_atom(tag)
                        .unwrap_or_else(|| c.heap.interner.intern(tag));
                    c.vm.stack.push(Value::from_atom(tag_atom));
                }

                Op::Add => {
                    let slow = {
                        let c = core_mut(core)?;
                        let b = try_vm_in!(c, c.vm.pop_operand(local_end), frame_idx, ip);
                        let a = try_vm_in!(c, c.vm.pop_operand(local_end), frame_idx, ip);
                        if !needs_host_to_primitive(&c.heap, a)
                            && !needs_host_to_primitive(&c.heap, b)
                        {
                            let out = try_vm_in!(c, eval_add(&mut c.heap, a, b), frame_idx, ip);
                            c.vm.stack.push(out);
                            None
                        } else {
                            c.vm.frames[frame_idx].ip = ip;
                            Some((a, b))
                        }
                    };
                    if let Some((a, b)) = slow {
                        let out = try_vm!(eval_add_host(core, host, a, b), frame_idx, ip);
                        core_mut(core)?.vm.stack.push(out);
                    }
                }
                Op::Sub => {
                    let slow = {
                        let c = core_mut(core)?;
                        let b = try_vm_in!(c, c.vm.pop_operand(local_end), frame_idx, ip);
                        let a = try_vm_in!(c, c.vm.pop_operand(local_end), frame_idx, ip);
                        if let (Some(ai), Some(bi)) = (a.as_i32(), b.as_i32()) {
                            let out = match ai.checked_sub(bi) {
                                Some(r) => Value::from_i32(r),
                                None => Value::from_f64(ai as f64 - bi as f64),
                            };
                            c.vm.stack.push(out);
                            None
                        } else if !needs_host_to_primitive(&c.heap, a)
                            && !needs_host_to_primitive(&c.heap, b)
                        {
                            let af = try_vm_in!(c, to_number(&c.heap, a), frame_idx, ip);
                            let bf = try_vm_in!(c, to_number(&c.heap, b), frame_idx, ip);
                            c.vm.stack.push(Value::from_number(af - bf));
                            None
                        } else {
                            c.vm.frames[frame_idx].ip = ip;
                            Some((a, b))
                        }
                    };
                    if let Some((a, b)) = slow {
                        let (af, bf) = try_vm!(to_number_pair(core, host, a, b), frame_idx, ip);
                        core_mut(core)?.vm.stack.push(Value::from_number(af - bf));
                    }
                }
                Op::Mul => {
                    let slow = {
                        let c = core_mut(core)?;
                        let b = try_vm_in!(c, c.vm.pop_operand(local_end), frame_idx, ip);
                        let a = try_vm_in!(c, c.vm.pop_operand(local_end), frame_idx, ip);
                        if let (Some(ai), Some(bi)) = (a.as_i32(), b.as_i32()) {
                            let out = if (ai == 0 && bi < 0) || (bi == 0 && ai < 0) {
                                Value::from_f64(-0.0)
                            } else {
                                match ai.checked_mul(bi) {
                                    Some(r) => Value::from_i32(r),
                                    None => Value::from_f64(ai as f64 * bi as f64),
                                }
                            };
                            c.vm.stack.push(out);
                            None
                        } else if !needs_host_to_primitive(&c.heap, a)
                            && !needs_host_to_primitive(&c.heap, b)
                        {
                            let af = try_vm_in!(c, to_number(&c.heap, a), frame_idx, ip);
                            let bf = try_vm_in!(c, to_number(&c.heap, b), frame_idx, ip);
                            c.vm.stack.push(Value::from_number(af * bf));
                            None
                        } else {
                            c.vm.frames[frame_idx].ip = ip;
                            Some((a, b))
                        }
                    };
                    if let Some((a, b)) = slow {
                        let (af, bf) = try_vm!(to_number_pair(core, host, a, b), frame_idx, ip);
                        core_mut(core)?.vm.stack.push(Value::from_number(af * bf));
                    }
                }
                Op::Div => {
                    let slow = {
                        let c = core_mut(core)?;
                        let b = try_vm_in!(c, c.vm.pop_operand(local_end), frame_idx, ip);
                        let a = try_vm_in!(c, c.vm.pop_operand(local_end), frame_idx, ip);
                        if !needs_host_to_primitive(&c.heap, a)
                            && !needs_host_to_primitive(&c.heap, b)
                        {
                            let af = try_vm_in!(c, to_number(&c.heap, a), frame_idx, ip);
                            let bf = try_vm_in!(c, to_number(&c.heap, b), frame_idx, ip);
                            c.vm.stack.push(Value::from_number(af / bf));
                            None
                        } else {
                            c.vm.frames[frame_idx].ip = ip;
                            Some((a, b))
                        }
                    };
                    if let Some((a, b)) = slow {
                        let (af, bf) = try_vm!(to_number_pair(core, host, a, b), frame_idx, ip);
                        core_mut(core)?.vm.stack.push(Value::from_number(af / bf));
                    }
                }
                Op::Mod => {
                    let slow = {
                        let c = core_mut(core)?;
                        let b = try_vm_in!(c, c.vm.pop_operand(local_end), frame_idx, ip);
                        let a = try_vm_in!(c, c.vm.pop_operand(local_end), frame_idx, ip);
                        match (a.as_i32(), b.as_i32()) {
                            (Some(ai), Some(bi)) if ai > 0 && bi > 0 => {
                                c.vm.stack.push(Value::from_i32(ai % bi));
                                None
                            }
                            _ if !needs_host_to_primitive(&c.heap, a)
                                && !needs_host_to_primitive(&c.heap, b) =>
                            {
                                let af = try_vm_in!(c, to_number(&c.heap, a), frame_idx, ip);
                                let bf = try_vm_in!(c, to_number(&c.heap, b), frame_idx, ip);
                                c.vm.stack.push(Value::from_number(af % bf));
                                None
                            }
                            _ => {
                                c.vm.frames[frame_idx].ip = ip;
                                Some((a, b))
                            }
                        }
                    };
                    if let Some((a, b)) = slow {
                        let (af, bf) = try_vm!(to_number_pair(core, host, a, b), frame_idx, ip);
                        core_mut(core)?.vm.stack.push(Value::from_number(af % bf));
                    }
                }
                Op::Pow => {
                    let slow = {
                        let c = core_mut(core)?;
                        let b = try_vm_in!(c, c.vm.pop_operand(local_end), frame_idx, ip);
                        let a = try_vm_in!(c, c.vm.pop_operand(local_end), frame_idx, ip);
                        if !needs_host_to_primitive(&c.heap, a)
                            && !needs_host_to_primitive(&c.heap, b)
                        {
                            let af = try_vm_in!(c, to_number(&c.heap, a), frame_idx, ip);
                            let bf = try_vm_in!(c, to_number(&c.heap, b), frame_idx, ip);
                            c.vm.stack.push(eval_pow_f64(af, bf));
                            None
                        } else {
                            c.vm.frames[frame_idx].ip = ip;
                            Some((a, b))
                        }
                    };
                    if let Some((a, b)) = slow {
                        let (af, bf) = try_vm!(to_number_pair(core, host, a, b), frame_idx, ip);
                        core_mut(core)?.vm.stack.push(eval_pow_f64(af, bf));
                    }
                }
                Op::Neg => {
                    let slow = {
                        let c = core_mut(core)?;
                        let a = try_vm_in!(c, c.vm.pop_operand(local_end), frame_idx, ip);
                        if let Some(i) = a.as_i32() {
                            let out = if i == 0 {
                                Value::from_f64(-0.0)
                            } else if i == i32::MIN {
                                Value::from_f64(-(i as f64))
                            } else {
                                Value::from_i32(-i)
                            };
                            c.vm.stack.push(out);
                            None
                        } else if !needs_host_to_primitive(&c.heap, a) {
                            let af = try_vm_in!(c, to_number(&c.heap, a), frame_idx, ip);
                            c.vm.stack.push(Value::from_number(-af));
                            None
                        } else {
                            c.vm.frames[frame_idx].ip = ip;
                            Some(a)
                        }
                    };
                    if let Some(a) = slow {
                        let af = try_vm!(to_number_single(core, host, a), frame_idx, ip);
                        core_mut(core)?.vm.stack.push(Value::from_number(-af));
                    }
                }
                Op::Pos => {
                    let slow = {
                        let c = core_mut(core)?;
                        let a = try_vm_in!(c, c.vm.pop_operand(local_end), frame_idx, ip);
                        if a.is_number() {
                            c.vm.stack.push(a);
                            None
                        } else if !needs_host_to_primitive(&c.heap, a) {
                            let af = try_vm_in!(c, to_number(&c.heap, a), frame_idx, ip);
                            c.vm.stack.push(Value::from_number(af));
                            None
                        } else {
                            c.vm.frames[frame_idx].ip = ip;
                            Some(a)
                        }
                    };
                    if let Some(a) = slow {
                        let af = try_vm!(to_number_single(core, host, a), frame_idx, ip);
                        core_mut(core)?.vm.stack.push(Value::from_number(af));
                    }
                }
                Op::Not => {
                    let c = core_mut(core)?;
                    let a = try_vm_in!(c, c.vm.pop_operand(local_end), frame_idx, ip);
                    let b = !is_truthy(&c.heap, a);
                    c.vm.stack.push(Value::from_bool(b));
                }
                Op::BitNot => {
                    let slow = {
                        let c = core_mut(core)?;
                        let a = try_vm_in!(c, c.vm.pop_operand(local_end), frame_idx, ip);
                        if let Some(i) = a.as_i32() {
                            c.vm.stack.push(Value::from_i32(!i));
                            None
                        } else if !needs_host_to_primitive(&c.heap, a) {
                            let af = try_vm_in!(c, to_number(&c.heap, a), frame_idx, ip);
                            c.vm.stack.push(Value::from_i32(!to_int32(af)));
                            None
                        } else {
                            c.vm.frames[frame_idx].ip = ip;
                            Some(a)
                        }
                    };
                    if let Some(a) = slow {
                        let af = try_vm!(to_number_single(core, host, a), frame_idx, ip);
                        core_mut(core)?.vm.stack.push(Value::from_i32(!to_int32(af)));
                    }
                }
                Op::TypeOf => {
                    let c = core_mut(core)?;
                    let a = try_vm_in!(c, c.vm.pop_operand(local_end), frame_idx, ip);
                    let tag = typeof_str(&c.heap, host, a);
                    let tag_atom = c
                        .heap
                        .atoms
                        .typeof_atom(tag)
                        .unwrap_or_else(|| c.heap.interner.intern(tag));
                    c.vm.stack.push(Value::from_atom(tag_atom));
                }
                Op::Void => {
                    let c = core_mut(core)?;
                    try_vm_in!(c, c.vm.pop_operand(local_end), frame_idx, ip);
                    c.vm.stack.push(Value::UNDEFINED);
                }

                Op::BitAnd => {
                    let slow = {
                        let c = core_mut(core)?;
                        let b = try_vm_in!(c, c.vm.pop_operand(local_end), frame_idx, ip);
                        let a = try_vm_in!(c, c.vm.pop_operand(local_end), frame_idx, ip);
                        if let (Some(ai), Some(bi)) = (a.as_i32(), b.as_i32()) {
                            c.vm.stack.push(Value::from_i32(ai & bi));
                            None
                        } else if !needs_host_to_primitive(&c.heap, a)
                            && !needs_host_to_primitive(&c.heap, b)
                        {
                            let ai = to_int32(try_vm_in!(c, to_number(&c.heap, a), frame_idx, ip));
                            let bi = to_int32(try_vm_in!(c, to_number(&c.heap, b), frame_idx, ip));
                            c.vm.stack.push(Value::from_i32(ai & bi));
                            None
                        } else {
                            c.vm.frames[frame_idx].ip = ip;
                            Some((a, b))
                        }
                    };
                    if let Some((a, b)) = slow {
                        let (af, bf) = try_vm!(to_number_pair(core, host, a, b), frame_idx, ip);
                        core_mut(core)?
                            .vm
                            .stack
                            .push(Value::from_i32(to_int32(af) & to_int32(bf)));
                    }
                }
                Op::BitOr => {
                    let slow = {
                        let c = core_mut(core)?;
                        let b = try_vm_in!(c, c.vm.pop_operand(local_end), frame_idx, ip);
                        let a = try_vm_in!(c, c.vm.pop_operand(local_end), frame_idx, ip);
                        if let (Some(ai), Some(bi)) = (a.as_i32(), b.as_i32()) {
                            c.vm.stack.push(Value::from_i32(ai | bi));
                            None
                        } else if !needs_host_to_primitive(&c.heap, a)
                            && !needs_host_to_primitive(&c.heap, b)
                        {
                            let ai = to_int32(try_vm_in!(c, to_number(&c.heap, a), frame_idx, ip));
                            let bi = to_int32(try_vm_in!(c, to_number(&c.heap, b), frame_idx, ip));
                            c.vm.stack.push(Value::from_i32(ai | bi));
                            None
                        } else {
                            c.vm.frames[frame_idx].ip = ip;
                            Some((a, b))
                        }
                    };
                    if let Some((a, b)) = slow {
                        let (af, bf) = try_vm!(to_number_pair(core, host, a, b), frame_idx, ip);
                        core_mut(core)?
                            .vm
                            .stack
                            .push(Value::from_i32(to_int32(af) | to_int32(bf)));
                    }
                }
                Op::BitXor => {
                    let slow = {
                        let c = core_mut(core)?;
                        let b = try_vm_in!(c, c.vm.pop_operand(local_end), frame_idx, ip);
                        let a = try_vm_in!(c, c.vm.pop_operand(local_end), frame_idx, ip);
                        if let (Some(ai), Some(bi)) = (a.as_i32(), b.as_i32()) {
                            c.vm.stack.push(Value::from_i32(ai ^ bi));
                            None
                        } else if !needs_host_to_primitive(&c.heap, a)
                            && !needs_host_to_primitive(&c.heap, b)
                        {
                            let ai = to_int32(try_vm_in!(c, to_number(&c.heap, a), frame_idx, ip));
                            let bi = to_int32(try_vm_in!(c, to_number(&c.heap, b), frame_idx, ip));
                            c.vm.stack.push(Value::from_i32(ai ^ bi));
                            None
                        } else {
                            c.vm.frames[frame_idx].ip = ip;
                            Some((a, b))
                        }
                    };
                    if let Some((a, b)) = slow {
                        let (af, bf) = try_vm!(to_number_pair(core, host, a, b), frame_idx, ip);
                        core_mut(core)?
                            .vm
                            .stack
                            .push(Value::from_i32(to_int32(af) ^ to_int32(bf)));
                    }
                }
                Op::Shl => {
                    let slow = {
                        let c = core_mut(core)?;
                        let b = try_vm_in!(c, c.vm.pop_operand(local_end), frame_idx, ip);
                        let a = try_vm_in!(c, c.vm.pop_operand(local_end), frame_idx, ip);
                        if let (Some(ai), Some(bi)) = (a.as_i32(), b.as_i32()) {
                            c.vm.stack.push(Value::from_i32(ai.wrapping_shl((bi as u32) & 31)));
                            None
                        } else if !needs_host_to_primitive(&c.heap, a)
                            && !needs_host_to_primitive(&c.heap, b)
                        {
                            let ai = to_int32(try_vm_in!(c, to_number(&c.heap, a), frame_idx, ip));
                            let bu =
                                to_uint32(try_vm_in!(c, to_number(&c.heap, b), frame_idx, ip))
                                    & 31;
                            c.vm.stack.push(Value::from_i32(ai.wrapping_shl(bu)));
                            None
                        } else {
                            c.vm.frames[frame_idx].ip = ip;
                            Some((a, b))
                        }
                    };
                    if let Some((a, b)) = slow {
                        let (af, bf) = try_vm!(to_number_pair(core, host, a, b), frame_idx, ip);
                        let out = to_int32(af).wrapping_shl(to_uint32(bf) & 31);
                        core_mut(core)?.vm.stack.push(Value::from_i32(out));
                    }
                }
                Op::Shr => {
                    let slow = {
                        let c = core_mut(core)?;
                        let b = try_vm_in!(c, c.vm.pop_operand(local_end), frame_idx, ip);
                        let a = try_vm_in!(c, c.vm.pop_operand(local_end), frame_idx, ip);
                        if let (Some(ai), Some(bi)) = (a.as_i32(), b.as_i32()) {
                            c.vm.stack.push(Value::from_i32(ai.wrapping_shr((bi as u32) & 31)));
                            None
                        } else if !needs_host_to_primitive(&c.heap, a)
                            && !needs_host_to_primitive(&c.heap, b)
                        {
                            let ai = to_int32(try_vm_in!(c, to_number(&c.heap, a), frame_idx, ip));
                            let bu =
                                to_uint32(try_vm_in!(c, to_number(&c.heap, b), frame_idx, ip))
                                    & 31;
                            c.vm.stack.push(Value::from_i32(ai.wrapping_shr(bu)));
                            None
                        } else {
                            c.vm.frames[frame_idx].ip = ip;
                            Some((a, b))
                        }
                    };
                    if let Some((a, b)) = slow {
                        let (af, bf) = try_vm!(to_number_pair(core, host, a, b), frame_idx, ip);
                        let out = to_int32(af).wrapping_shr(to_uint32(bf) & 31);
                        core_mut(core)?.vm.stack.push(Value::from_i32(out));
                    }
                }
                Op::Ushr => {
                    let slow = {
                        let c = core_mut(core)?;
                        let b = try_vm_in!(c, c.vm.pop_operand(local_end), frame_idx, ip);
                        let a = try_vm_in!(c, c.vm.pop_operand(local_end), frame_idx, ip);
                        if !needs_host_to_primitive(&c.heap, a)
                            && !needs_host_to_primitive(&c.heap, b)
                        {
                            let au = if let Some(ai) = a.as_i32() {
                                ai as u32
                            } else {
                                to_uint32(try_vm_in!(c, to_number(&c.heap, a), frame_idx, ip))
                            };
                            let bu = if let Some(bi) = b.as_i32() {
                                (bi as u32) & 31
                            } else {
                                to_uint32(try_vm_in!(c, to_number(&c.heap, b), frame_idx, ip)) & 31
                            };
                            let res = au.wrapping_shr(bu);
                            let out = if res <= i32::MAX as u32 {
                                Value::from_i32(res as i32)
                            } else {
                                Value::from_f64(res as f64)
                            };
                            c.vm.stack.push(out);
                            None
                        } else {
                            c.vm.frames[frame_idx].ip = ip;
                            Some((a, b))
                        }
                    };
                    if let Some((a, b)) = slow {
                        let (af, bf) = try_vm!(to_number_pair(core, host, a, b), frame_idx, ip);
                        let res = to_uint32(af).wrapping_shr(to_uint32(bf) & 31);
                        let out = if res <= i32::MAX as u32 {
                            Value::from_i32(res as i32)
                        } else {
                            Value::from_f64(res as f64)
                        };
                        core_mut(core)?.vm.stack.push(out);
                    }
                }

                Op::StrictEq => {
                    let c = core_mut(core)?;
                    let b = try_vm_in!(c, c.vm.pop_operand(local_end), frame_idx, ip);
                    let a = try_vm_in!(c, c.vm.pop_operand(local_end), frame_idx, ip);
                    let eq = strict_eq(&c.heap, a, b);
                    c.vm.stack.push(Value::from_bool(eq));
                }
                Op::StrictNe => {
                    let c = core_mut(core)?;
                    let b = try_vm_in!(c, c.vm.pop_operand(local_end), frame_idx, ip);
                    let a = try_vm_in!(c, c.vm.pop_operand(local_end), frame_idx, ip);
                    let eq = strict_eq(&c.heap, a, b);
                    c.vm.stack.push(Value::from_bool(!eq));
                }
                Op::Eq => {
                    let slow = {
                        let c = core_mut(core)?;
                        let b = try_vm_in!(c, c.vm.pop_operand(local_end), frame_idx, ip);
                        let a = try_vm_in!(c, c.vm.pop_operand(local_end), frame_idx, ip);
                        if !needs_host_to_primitive(&c.heap, a)
                            && !needs_host_to_primitive(&c.heap, b)
                        {
                            let eq = loose_eq(&c.heap, a, b);
                            c.vm.stack.push(Value::from_bool(eq));
                            None
                        } else {
                            c.vm.frames[frame_idx].ip = ip;
                            Some((a, b))
                        }
                    };
                    if let Some((a, b)) = slow {
                        let eq = try_vm!(loose_eq_host(core, host, a, b), frame_idx, ip);
                        core_mut(core)?.vm.stack.push(Value::from_bool(eq));
                    }
                }
                Op::Ne => {
                    let slow = {
                        let c = core_mut(core)?;
                        let b = try_vm_in!(c, c.vm.pop_operand(local_end), frame_idx, ip);
                        let a = try_vm_in!(c, c.vm.pop_operand(local_end), frame_idx, ip);
                        if !needs_host_to_primitive(&c.heap, a)
                            && !needs_host_to_primitive(&c.heap, b)
                        {
                            let eq = loose_eq(&c.heap, a, b);
                            c.vm.stack.push(Value::from_bool(!eq));
                            None
                        } else {
                            c.vm.frames[frame_idx].ip = ip;
                            Some((a, b))
                        }
                    };
                    if let Some((a, b)) = slow {
                        let eq = try_vm!(loose_eq_host(core, host, a, b), frame_idx, ip);
                        core_mut(core)?.vm.stack.push(Value::from_bool(!eq));
                    }
                }
                Op::Lt => {
                    let slow = {
                        let c = core_mut(core)?;
                        let b = try_vm_in!(c, c.vm.pop_operand(local_end), frame_idx, ip);
                        let a = try_vm_in!(c, c.vm.pop_operand(local_end), frame_idx, ip);
                        if !needs_host_to_primitive(&c.heap, a)
                            && !needs_host_to_primitive(&c.heap, b)
                        {
                            let res = try_vm_in!(c, eval_lt(&c.heap, a, b), frame_idx, ip);
                            c.vm.stack.push(Value::from_bool(res));
                            None
                        } else {
                            c.vm.frames[frame_idx].ip = ip;
                            Some((a, b))
                        }
                    };
                    if let Some((a, b)) = slow {
                        let (af, bf) = try_vm!(to_number_pair(core, host, a, b), frame_idx, ip);
                        core_mut(core)?.vm.stack.push(Value::from_bool(af < bf));
                    }
                }
                Op::Le => {
                    let slow = {
                        let c = core_mut(core)?;
                        let b = try_vm_in!(c, c.vm.pop_operand(local_end), frame_idx, ip);
                        let a = try_vm_in!(c, c.vm.pop_operand(local_end), frame_idx, ip);
                        if !needs_host_to_primitive(&c.heap, a)
                            && !needs_host_to_primitive(&c.heap, b)
                        {
                            let res = try_vm_in!(c, eval_le(&c.heap, a, b), frame_idx, ip);
                            c.vm.stack.push(Value::from_bool(res));
                            None
                        } else {
                            c.vm.frames[frame_idx].ip = ip;
                            Some((a, b))
                        }
                    };
                    if let Some((a, b)) = slow {
                        let (af, bf) = try_vm!(to_number_pair(core, host, a, b), frame_idx, ip);
                        core_mut(core)?.vm.stack.push(Value::from_bool(af <= bf));
                    }
                }
                Op::Gt => {
                    let slow = {
                        let c = core_mut(core)?;
                        let b = try_vm_in!(c, c.vm.pop_operand(local_end), frame_idx, ip);
                        let a = try_vm_in!(c, c.vm.pop_operand(local_end), frame_idx, ip);
                        if !needs_host_to_primitive(&c.heap, a)
                            && !needs_host_to_primitive(&c.heap, b)
                        {
                            let res = try_vm_in!(c, eval_lt(&c.heap, b, a), frame_idx, ip);
                            c.vm.stack.push(Value::from_bool(res));
                            None
                        } else {
                            c.vm.frames[frame_idx].ip = ip;
                            Some((a, b))
                        }
                    };
                    if let Some((a, b)) = slow {
                        let (af, bf) = try_vm!(to_number_pair(core, host, a, b), frame_idx, ip);
                        core_mut(core)?.vm.stack.push(Value::from_bool(af > bf));
                    }
                }
                Op::Ge => {
                    let slow = {
                        let c = core_mut(core)?;
                        let b = try_vm_in!(c, c.vm.pop_operand(local_end), frame_idx, ip);
                        let a = try_vm_in!(c, c.vm.pop_operand(local_end), frame_idx, ip);
                        if !needs_host_to_primitive(&c.heap, a)
                            && !needs_host_to_primitive(&c.heap, b)
                        {
                            let res = try_vm_in!(c, eval_le(&c.heap, b, a), frame_idx, ip);
                            c.vm.stack.push(Value::from_bool(res));
                            None
                        } else {
                            c.vm.frames[frame_idx].ip = ip;
                            Some((a, b))
                        }
                    };
                    if let Some((a, b)) = slow {
                        let (af, bf) = try_vm!(to_number_pair(core, host, a, b), frame_idx, ip);
                        core_mut(core)?.vm.stack.push(Value::from_bool(af >= bf));
                    }
                }
                Op::In => {
                    let (lhs, rhs) = {
                        let c = core_mut(core)?;
                        let rhs = try_vm_in!(c, c.vm.pop_operand(local_end), frame_idx, ip);
                        let lhs = try_vm_in!(c, c.vm.pop_operand(local_end), frame_idx, ip);
                        c.vm.frames[frame_idx].ip = ip;
                        (lhs, rhs)
                    };
                    let found = try_vm!(eval_in(core, host, lhs, rhs), frame_idx, ip);
                    core_mut(core)?.vm.stack.push(Value::from_bool(found));
                }
                Op::InstanceOf => {
                    let (lhs, rhs) = {
                        let c = core_mut(core)?;
                        let rhs = try_vm_in!(c, c.vm.pop_operand(local_end), frame_idx, ip);
                        let lhs = try_vm_in!(c, c.vm.pop_operand(local_end), frame_idx, ip);
                        c.vm.frames[frame_idx].ip = ip;
                        (lhs, rhs)
                    };
                    let fast_match = {
                        let c = core_mut(core)?;
                        check_vm_instance_of(&c.vm, &c.heap, lhs, rhs)
                    };
                    let res = if fast_match {
                        true
                    } else {
                        try_vm!(
                            with_temp_roots(core, &[lhs, rhs], |core| {
                                host.instance_of(core, lhs, rhs)
                            }),
                            frame_idx,
                            ip
                        )
                    };
                    core_mut(core)?.vm.stack.push(Value::from_bool(res));
                }

                Op::Jump(off) => {
                    ip = try_vm!(apply_jump(ip, off), frame_idx, ip);
                }
                Op::JumpIfFalse(off) => {
                    let c = core_mut(core)?;
                    let cond = try_vm_in!(c, c.vm.pop_operand(local_end), frame_idx, ip);
                    if !is_truthy(&c.heap, cond) {
                        ip = try_vm_in!(c, apply_jump(ip, off), frame_idx, ip);
                    }
                }
                Op::JumpIfTrue(off) => {
                    let c = core_mut(core)?;
                    let cond = try_vm_in!(c, c.vm.pop_operand(local_end), frame_idx, ip);
                    if is_truthy(&c.heap, cond) {
                        ip = try_vm_in!(c, apply_jump(ip, off), frame_idx, ip);
                    }
                }
                Op::JumpIfFalseKeep(off) => {
                    let c = core_mut(core)?;
                    let cond = try_vm_in!(c, c.vm.peek_operand(local_end), frame_idx, ip);
                    if !is_truthy(&c.heap, cond) {
                        ip = try_vm_in!(c, apply_jump(ip, off), frame_idx, ip);
                    } else {
                        c.vm.stack.pop();
                    }
                }
                Op::JumpIfTrueKeep(off) => {
                    let c = core_mut(core)?;
                    let cond = try_vm_in!(c, c.vm.peek_operand(local_end), frame_idx, ip);
                    if is_truthy(&c.heap, cond) {
                        ip = try_vm_in!(c, apply_jump(ip, off), frame_idx, ip);
                    } else {
                        c.vm.stack.pop();
                    }
                }
                Op::JumpIfNotNullishKeep(off) => {
                    let c = core_mut(core)?;
                    let val = try_vm_in!(c, c.vm.peek_operand(local_end), frame_idx, ip);
                    if !val.is_nullish() {
                        ip = try_vm_in!(c, apply_jump(ip, off), frame_idx, ip);
                    } else {
                        c.vm.stack.pop();
                    }
                }
                Op::JumpIfNullishUndef(off) => {
                    let c = core_mut(core)?;
                    let val = try_vm_in!(c, c.vm.peek_operand(local_end), frame_idx, ip);
                    if val.is_nullish() {
                        if let Some(top) = c.vm.stack.last_mut() {
                            *top = Value::UNDEFINED;
                        }
                        ip = try_vm_in!(c, apply_jump(ip, off), frame_idx, ip);
                    }
                }
                Op::LoopCheck => {
                    let c = core_mut(core)?;
                    c.vm.frames[frame_idx].ip = ip;
                    let inc = c.vm.pending_budget_steps.max(1);
                    c.vm.pending_budget_steps = 0;
                    if let Err(err) = host.check_budget(inc) {
                        rollback_in!(c, err);
                    }
                    if c.heap.should_collect() {
                        c.vm.gc_safepoint(&mut c.heap, &c.pool);
                    }
                }

                Op::NewObject => {
                    let c = core_mut(core)?;
                    let obj_ref = c.heap.alloc_object(None);
                    c.vm.stack.push(Value::from_gc(obj_ref));
                }
                Op::NewArray(count) => {
                    let c = core_mut(core)?;
                    let n = count as usize;
                    if c.vm.stack.len() < local_end + n {
                        rollback_in!(c, VmError::Internal("Stack underflow on NewArray".into()));
                    }
                    let start = c.vm.stack.len() - n;
                    let elems: Vec<Value> = c.vm.stack.drain(start..).collect();
                    let arr_ref = c.heap.alloc_array(elems);
                    c.vm.stack.push(Value::from_gc(arr_ref));
                }
                Op::ArrayPush => {
                    let c = core_mut(core)?;
                    if c.vm.stack.len() < local_end + 2 {
                        rollback_in!(c, VmError::Internal("Stack underflow on ArrayPush".into()));
                    }
                    let val = c.vm.stack.pop().unwrap_or(Value::UNDEFINED);
                    let arr = *c.vm.stack.last().unwrap_or(&Value::UNDEFINED);
                    let Some(arr_ref) = arr.as_gc() else {
                        rollback_in!(c, VmError::Internal("ArrayPush target is not an array".into()));
                    };
                    match c.heap.get_mut(arr_ref) {
                        Some(GcKind::Array(elems)) => elems.push(val),
                        _ => {
                            rollback_in!(
                                c,
                                VmError::Internal("ArrayPush target is not an array".into())
                            );
                        }
                    }
                }
                Op::ArrayPushSpread => {
                    let iterable = {
                        let c = core_mut(core)?;
                        if c.vm.stack.len() < local_end + 2 {
                            rollback_in!(
                                c,
                                VmError::Internal("Stack underflow on ArrayPushSpread".into())
                            );
                        }
                        let iterable = c.vm.stack.pop().unwrap_or(Value::UNDEFINED);
                        c.vm.frames[frame_idx].ip = ip;
                        iterable
                    };
                    let items = try_vm!(collect_iterable(core, host, iterable), frame_idx, ip);
                    let c = core_mut(core)?;
                    let arr = try_vm_in!(c, c.vm.peek_operand(local_end), frame_idx, ip);
                    let Some(arr_ref) = arr.as_gc() else {
                        rollback_in!(
                            c,
                            VmError::Internal("ArrayPushSpread target is not an array".into())
                        );
                    };
                    match c.heap.get_mut(arr_ref) {
                        Some(GcKind::Array(elems)) => elems.extend_from_slice(&items),
                        _ => {
                            rollback_in!(
                                c,
                                VmError::Internal("ArrayPushSpread target is not an array".into())
                            );
                        }
                    }
                }
                Op::ArraySlice(start) => {
                    let c = core_mut(core)?;
                    let arr = try_vm_in!(c, c.vm.pop_operand(local_end), frame_idx, ip);
                    let sliced = if let Some(r) = arr.as_gc() {
                        match c.heap.get(r) {
                            Some(GcKind::Array(elems)) => {
                                let s = start as usize;
                                if s < elems.len() {
                                    elems[s..]
                                        .iter()
                                        .map(|&v| if v.is_hole() { Value::UNDEFINED } else { v })
                                        .collect()
                                } else {
                                    Vec::new()
                                }
                            }
                            _ => Vec::new(),
                        }
                    } else {
                        Vec::new()
                    };
                    let new_ref = c.heap.alloc_array(sliced);
                    c.vm.stack.push(Value::from_gc(new_ref));
                }
                Op::CopyDataProps => {
                    let (dst, src) = {
                        let c = core_mut(core)?;
                        if c.vm.stack.len() < local_end + 2 {
                            rollback_in!(
                                c,
                                VmError::Internal("Stack underflow on CopyDataProps".into())
                            );
                        }
                        let src = c.vm.stack.pop().unwrap_or(Value::UNDEFINED);
                        let dst = *c.vm.stack.last().unwrap_or(&Value::UNDEFINED);
                        c.vm.frames[frame_idx].ip = ip;
                        (dst, src)
                    };
                    try_vm!(exec_copy_data_props(core, host, dst, src), frame_idx, ip);
                }
                Op::ObjectRest(excl_count) => {
                    let n = excl_count as usize;
                    let (base_pos, src) = {
                        let c = core_mut(core)?;
                        if c.vm.stack.len() < local_end + n + 1 {
                            rollback_in!(
                                c,
                                VmError::Internal("Stack underflow on ObjectRest".into())
                            );
                        }
                        let base_pos = c.vm.stack.len() - n - 1;
                        let src = c.vm.stack[base_pos];
                        c.vm.frames[frame_idx].ip = ip;
                        (base_pos, src)
                    };
                    if src.is_nullish() {
                        core_mut(core)?.vm.stack.truncate(base_pos);
                        unwind_vm!(
                            VmError::TypeError(
                                "Cannot destructure property of null or undefined".into()
                            ),
                            frame_idx,
                            ip
                        );
                    }
                    let (src_host_only, mut excl_slice) = {
                        let c = core_mut(core)?;
                        let host_only = src.is_node()
                            || src.as_gc().is_some_and(|r| match c.heap.get(r) {
                                Some(GcKind::HostBridge(_)) => true,
                                Some(GcKind::Closure(_)) => c.vm.closure_host_bridge(r).is_some(),
                                _ => false,
                            });
                        (host_only, c.vm.stack[base_pos + 1..].to_vec())
                    };
                    if !src_host_only {
                        for k in &mut excl_slice {
                            let needs = {
                                let c = core_mut(core)?;
                                !k.is_symbol() && needs_host_to_primitive(&c.heap, *k)
                            };
                            if needs {
                                let atom = try_vm!(
                                    value_to_atom_with_host(core, host, *k, &[]),
                                    frame_idx,
                                    ip
                                );
                                *k = Value::from_atom(atom);
                            }
                        }
                    }
                    let native_res = if src_host_only {
                        None
                    } else {
                        let c = core_mut(core)?;
                        try_native_object_rest(&c.vm, &mut c.heap, src, &excl_slice)
                    };
                    let out = match native_res {
                        Some(v) => {
                            core_mut(core)?.vm.stack.truncate(base_pos);
                            v
                        }
                        None => {
                            let res = host.object_rest(core, src, &excl_slice);
                            core_mut(core)?.vm.stack.truncate(base_pos);
                            try_vm!(res, frame_idx, ip)
                        }
                    };
                    core_mut(core)?.vm.stack.push(out);
                }
                Op::IterToArray => {
                    let iterable = {
                        let c = core_mut(core)?;
                        let v = try_vm_in!(c, c.vm.peek_operand(local_end), frame_idx, ip);
                        c.vm.frames[frame_idx].ip = ip;
                        v
                    };
                    let items = try_vm!(collect_iterable(core, host, iterable), frame_idx, ip);
                    let c = core_mut(core)?;
                    let arr_ref = c.heap.alloc_array(items);
                    if let Some(top) = c.vm.stack.last_mut() {
                        *top = Value::from_gc(arr_ref);
                    }
                }
                Op::ForInKeys => {
                    let target = {
                        let c = core_mut(core)?;
                        let v = try_vm_in!(c, c.vm.peek_operand(local_end), frame_idx, ip);
                        c.vm.frames[frame_idx].ip = ip;
                        v
                    };
                    let keys = try_vm!(collect_for_in_keys(core, host, target), frame_idx, ip);
                    let c = core_mut(core)?;
                    let arr_ref = c.heap.alloc_array(keys);
                    if let Some(top) = c.vm.stack.last_mut() {
                        *top = Value::from_gc(arr_ref);
                    }
                }
                Op::NewRegExp(pat_c, flags_c) => {
                    let (pat, flags) = {
                        let c = core_mut(core)?;
                        c.vm.frames[frame_idx].ip = ip;
                        let Some(chunk) = c.pool.get(chunk_id) else {
                            rollback_in!(c, VmError::Internal("Missing chunk".into()));
                        };
                        let Some(&pat_val) = chunk.consts.get(pat_c as usize) else {
                            rollback_in!(
                                c,
                                VmError::Internal(format!(
                                    "RegExp pattern const {pat_c} out of bounds"
                                ))
                            );
                        };
                        let Some(&flags_val) = chunk.consts.get(flags_c as usize) else {
                            rollback_in!(
                                c,
                                VmError::Internal(format!(
                                    "RegExp flags const {flags_c} out of bounds"
                                ))
                            );
                        };
                        let pat = c
                            .heap
                            .get_str(pat_val)
                            .map(str::to_owned)
                            .unwrap_or_else(|| value_to_string(&c.heap, pat_val));
                        let flags = c
                            .heap
                            .get_str(flags_val)
                            .map(str::to_owned)
                            .unwrap_or_else(|| value_to_string(&c.heap, flags_val));
                        (pat, flags)
                    };
                    let val = try_vm!(host.new_regexp(core, &pat, &flags), frame_idx, ip);
                    core_mut(core)?.vm.stack.push(val);
                }

                Op::GetPropIC(atom_raw, ic_idx) => {
                    let obj = {
                        let c = core_mut(core)?;
                        let obj = try_vm_in!(c, c.vm.pop_operand(local_end), frame_idx, ip);
                        c.vm.frames[frame_idx].ip = ip;
                        obj
                    };
                    let val = try_vm!(
                        exec_get_prop_ic(core, host, chunk_id, ic_idx, AtomId(atom_raw), obj, false),
                        frame_idx,
                        ip
                    );
                    core_mut(core)?.vm.stack.push(val);
                }
                Op::GetPropOptIC(atom_raw, ic_idx) => {
                    let obj = {
                        let c = core_mut(core)?;
                        let obj = try_vm_in!(c, c.vm.pop_operand(local_end), frame_idx, ip);
                        c.vm.frames[frame_idx].ip = ip;
                        obj
                    };
                    let val = try_vm!(
                        exec_get_prop_ic(core, host, chunk_id, ic_idx, AtomId(atom_raw), obj, true),
                        frame_idx,
                        ip
                    );
                    core_mut(core)?.vm.stack.push(val);
                }
                Op::SetPropIC(atom_raw, ic_idx) => {
                    let (obj, val) = {
                        let c = core_mut(core)?;
                        let val = try_vm_in!(c, c.vm.pop_operand(local_end), frame_idx, ip);
                        let obj = try_vm_in!(c, c.vm.pop_operand(local_end), frame_idx, ip);
                        c.vm.frames[frame_idx].ip = ip;
                        (obj, val)
                    };
                    try_vm!(
                        exec_set_prop_ic(
                            core,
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
                    core_mut(core)?.vm.stack.push(val);
                }
                Op::GetElem => {
                    let (obj, key) = {
                        let c = core_mut(core)?;
                        let key = try_vm_in!(c, c.vm.pop_operand(local_end), frame_idx, ip);
                        let obj = try_vm_in!(c, c.vm.pop_operand(local_end), frame_idx, ip);
                        c.vm.frames[frame_idx].ip = ip;
                        (obj, key)
                    };
                    let val = try_vm!(exec_get_elem(core, host, obj, key), frame_idx, ip);
                    core_mut(core)?.vm.stack.push(val);
                }
                Op::SetElem => {
                    let (obj, key, val) = {
                        let c = core_mut(core)?;
                        let val = try_vm_in!(c, c.vm.pop_operand(local_end), frame_idx, ip);
                        let key = try_vm_in!(c, c.vm.pop_operand(local_end), frame_idx, ip);
                        let obj = try_vm_in!(c, c.vm.pop_operand(local_end), frame_idx, ip);
                        c.vm.frames[frame_idx].ip = ip;
                        (obj, key, val)
                    };
                    try_vm!(
                        exec_set_elem(core, host, obj, key, val, is_strict),
                        frame_idx,
                        ip
                    );
                    core_mut(core)?.vm.stack.push(val);
                }
                Op::DeleteProp(atom_raw) => {
                    let obj = {
                        let c = core_mut(core)?;
                        let obj = try_vm_in!(c, c.vm.pop_operand(local_end), frame_idx, ip);
                        c.vm.frames[frame_idx].ip = ip;
                        obj
                    };
                    let deleted = try_vm!(
                        exec_delete_prop(core, host, obj, AtomId(atom_raw), is_strict),
                        frame_idx,
                        ip
                    );
                    core_mut(core)?.vm.stack.push(Value::from_bool(deleted));
                }
                Op::DeleteElem => {
                    let (obj, key) = {
                        let c = core_mut(core)?;
                        let key = try_vm_in!(c, c.vm.pop_operand(local_end), frame_idx, ip);
                        let obj = try_vm_in!(c, c.vm.pop_operand(local_end), frame_idx, ip);
                        c.vm.frames[frame_idx].ip = ip;
                        (obj, key)
                    };
                    let deleted = try_vm!(
                        exec_delete_elem(core, host, obj, key, is_strict),
                        frame_idx,
                        ip
                    );
                    core_mut(core)?.vm.stack.push(Value::from_bool(deleted));
                }

                Op::CreateClosure(child_chunk_id) => {
                    let c = core_mut(core)?;
                    let cl_ref = try_vm_in!(
                        c,
                        c.vm.create_closure(&mut c.heap, &c.pool, frame, child_chunk_id),
                        frame_idx,
                        ip
                    );
                    c.vm.stack.push(Value::from_gc(cl_ref));
                }
                Op::Call(argc) => {
                    let argc = argc as usize;
                    let (call_base, callee, closure_info) = {
                        let c = core_mut(core)?;
                        if c.vm.stack.len() < local_end + argc + 1 {
                            rollback_in!(c, VmError::Internal("Stack underflow on Call".into()));
                        }
                        c.vm.frames[frame_idx].ip = ip;
                        let inc = c.vm.pending_budget_steps.max(1);
                        c.vm.pending_budget_steps = 0;
                        if let Err(err) = host.check_budget(inc) {
                            rollback_in!(c, err);
                        }
                        if c.heap.should_collect() {
                            c.vm.gc_safepoint(&mut c.heap, &c.pool);
                        }
                        let call_base = c.vm.stack.len() - argc - 1;
                        let callee = c.vm.stack[call_base];
                        let closure_info = extract_closure(&c.heap, callee);
                        (call_base, callee, closure_info)
                    };

                    if let Some((cl_ref, cl_chunk_id, cl_is_arrow)) = closure_info {
                        let this_val = if cl_is_arrow {
                            frame.this_val
                        } else {
                            Value::UNDEFINED
                        };
                        let maybe_jit = {
                            let c = core_mut(core)?;
                            let (arity, rest_slot, needs_arguments, cl_is_strict, hot_count) =
                                match c.pool.get_mut(cl_chunk_id) {
                                    Some(ch) => {
                                        ch.hot_count = ch.hot_count.saturating_add(1);
                                        (
                                            ch.arity as usize,
                                            ch.rest_slot,
                                            ch.needs_arguments,
                                            ch.is_strict,
                                            ch.hot_count,
                                        )
                                    }
                                    None => (0, None, false, false, 0),
                                };
                            if rest_slot.is_none()
                                && !needs_arguments
                                && hot_count >= JIT_TIER_UP_THRESHOLD
                                && !c.vm.jit_cache.is_unsupported(&c.pool, cl_chunk_id)
                            {
                                let args_copy: Vec<Value> = c.vm.stack[call_base + 1..].to_vec();
                                let cl_env = c.vm.closure_envs.get(&cl_ref).copied().unwrap_or(0);
                                Some((arity, cl_is_strict, cl_env, args_copy))
                            } else {
                                None
                            }
                        };
                        if let Some((arity, cl_is_strict, cl_env, args_copy)) = maybe_jit {
                            let jit_res = Self::try_run_jit_ctx(
                                core,
                                host,
                                cl_chunk_id,
                                arity,
                                cl_is_strict,
                                Some(cl_ref),
                                cl_env,
                                this_val,
                                &args_copy,
                            );
                            match jit_res {
                                Ok(Some(ret_val)) => {
                                    let c = core_mut(core)?;
                                    c.vm.stack.truncate(call_base);
                                    c.vm.stack.push(ret_val);
                                    continue;
                                }
                                Ok(None) => {}
                                Err(err) => {
                                    core_mut(core)?.vm.stack.truncate(call_base);
                                    unwind_vm!(err, frame_idx, ip);
                                }
                            }
                        }
                        let c = core_mut(core)?;
                        try_vm_in!(
                            c,
                            c.vm.push_closure_call(
                                &mut c.heap,
                                &mut c.pool,
                                host,
                                cl_ref,
                                cl_chunk_id,
                                this_val,
                                call_base,
                                call_base + 1,
                                argc,
                                None,
                            ),
                            frame_idx,
                            ip
                        );
                        continue;
                    }

                    let args_copy: Vec<Value> = core_mut(core)?.vm.stack[call_base + 1..].to_vec();
                    let res = host.call_host(core, callee, Value::UNDEFINED, &args_copy);
                    core_mut(core)?.vm.stack.truncate(call_base);
                    let ret = try_vm!(res, frame_idx, ip);
                    core_mut(core)?.vm.stack.push(ret);
                }
                Op::CallApply => {
                    let (call_base, callee, args_vec, closure_info) = {
                        let c = core_mut(core)?;
                        if c.vm.stack.len() < local_end + 2 {
                            rollback_in!(
                                c,
                                VmError::Internal("Stack underflow on CallApply".into())
                            );
                        }
                        c.vm.frames[frame_idx].ip = ip;
                        let inc = c.vm.pending_budget_steps.max(1);
                        c.vm.pending_budget_steps = 0;
                        if let Err(err) = host.check_budget(inc) {
                            rollback_in!(c, err);
                        }
                        if c.heap.should_collect() {
                            c.vm.gc_safepoint(&mut c.heap, &c.pool);
                        }
                        let call_base = c.vm.stack.len() - 2;
                        let callee = c.vm.stack[call_base];
                        let args_arr = c.vm.stack[call_base + 1];
                        let args_vec = try_vm_in!(
                            c,
                            extract_args_array(&c.heap, args_arr),
                            frame_idx,
                            ip
                        );
                        let closure_info = extract_closure(&c.heap, callee);
                        (call_base, callee, args_vec, closure_info)
                    };

                    if let Some((cl_ref, cl_chunk_id, cl_is_arrow)) = closure_info {
                        let this_val = if cl_is_arrow {
                            frame.this_val
                        } else {
                            Value::UNDEFINED
                        };
                        let c = core_mut(core)?;
                        try_vm_in!(
                            c,
                            c.vm.push_closure_call_slice(
                                &mut c.heap,
                                &mut c.pool,
                                host,
                                cl_ref,
                                cl_chunk_id,
                                this_val,
                                call_base,
                                &args_vec,
                                None,
                            ),
                            frame_idx,
                            ip
                        );
                        continue;
                    }

                    let res = host.call_host(core, callee, Value::UNDEFINED, &args_vec);
                    core_mut(core)?.vm.stack.truncate(call_base);
                    let ret = try_vm!(res, frame_idx, ip);
                    core_mut(core)?.vm.stack.push(ret);
                }
                Op::CallMethodIC(atom_raw, ic_idx, argc) => {
                    let argc = argc as usize;
                    let key = AtomId(atom_raw);
                    let (call_base, receiver) = {
                        let c = core_mut(core)?;
                        if c.vm.stack.len() < local_end + argc + 1 {
                            rollback_in!(
                                c,
                                VmError::Internal("Stack underflow on CallMethodIC".into())
                            );
                        }
                        c.vm.frames[frame_idx].ip = ip;
                        let inc = c.vm.pending_budget_steps.max(1);
                        c.vm.pending_budget_steps = 0;
                        if let Err(err) = host.check_budget(inc) {
                            rollback_in!(c, err);
                        }
                        if c.heap.should_collect() {
                            c.vm.gc_safepoint(&mut c.heap, &c.pool);
                        }
                        let call_base = c.vm.stack.len() - argc - 1;
                        let receiver = c.vm.stack[call_base];
                        (call_base, receiver)
                    };

                    if receiver.is_nullish() {
                        let err = {
                            let c = core_mut(core)?;
                            c.vm.stack.truncate(call_base);
                            VmError::TypeError(format!(
                                "Cannot read properties of {} (reading '{}')",
                                if receiver.is_null() {
                                    "null"
                                } else {
                                    "undefined"
                                },
                                c.heap.interner.get(key)
                            ))
                        };
                        unwind_vm!(err, frame_idx, ip);
                    }

                    let fast_method_res = try_fast_array_or_string_method(
                        core,
                        host,
                        receiver,
                        frame.this_val,
                        key,
                        call_base,
                    );
                    match fast_method_res {
                        Ok(Some(ret_val)) => {
                            let c = core_mut(core)?;
                            c.vm.stack.truncate(call_base);
                            c.vm.stack.push(ret_val);
                            continue;
                        }
                        Ok(None) => {}
                        Err(err) => {
                            core_mut(core)?.vm.stack.truncate(call_base);
                            unwind_vm!(err, frame_idx, ip);
                        }
                    }

                    let direct_closure = {
                        let c = core_mut(core)?;
                        resolve_direct_closure_method(&c.vm, &c.heap, host, receiver, key)
                    };
                    match direct_closure {
                        Some(ClosureDirectMethod::Call {
                            cl_ref,
                            cl_chunk_id,
                            cl_is_arrow,
                        }) => {
                            let c = core_mut(core)?;
                            let target_this = if argc >= 1 {
                                c.vm.stack[call_base + 1]
                            } else {
                                Value::UNDEFINED
                            };
                            let this_val = if cl_is_arrow {
                                frame.this_val
                            } else {
                                target_this
                            };
                            let forward_argc = argc.saturating_sub(1);
                            let args_start = if forward_argc > 0 {
                                call_base + 2
                            } else {
                                call_base + 1
                            };
                            try_vm_in!(
                                c,
                                c.vm.push_closure_call(
                                    &mut c.heap,
                                    &mut c.pool,
                                    host,
                                    cl_ref,
                                    cl_chunk_id,
                                    this_val,
                                    call_base,
                                    args_start,
                                    forward_argc,
                                    None,
                                ),
                                frame_idx,
                                ip
                            );
                            continue;
                        }
                        Some(ClosureDirectMethod::Apply {
                            cl_ref,
                            cl_chunk_id,
                            cl_is_arrow,
                        }) => {
                            let direct_apply = {
                                let c = core_mut(core)?;
                                let target_this = if argc >= 1 {
                                    c.vm.stack[call_base + 1]
                                } else {
                                    Value::UNDEFINED
                                };
                                let arg_array = if argc >= 2 {
                                    c.vm.stack[call_base + 2]
                                } else {
                                    Value::UNDEFINED
                                };
                                extract_direct_apply_args(&c.heap, arg_array)
                                    .map(|forward_args| (target_this, forward_args))
                            };
                            if let Some((target_this, forward_args)) = direct_apply {
                                let this_val = if cl_is_arrow {
                                    frame.this_val
                                } else {
                                    target_this
                                };
                                let c = core_mut(core)?;
                                try_vm_in!(
                                    c,
                                    c.vm.push_closure_call_slice(
                                        &mut c.heap,
                                        &mut c.pool,
                                        host,
                                        cl_ref,
                                        cl_chunk_id,
                                        this_val,
                                        call_base,
                                        &forward_args,
                                        None,
                                    ),
                                    frame_idx,
                                    ip
                                );
                                continue;
                            }
                        }
                        None => {}
                    }

                    let callee = match resolve_method_ic(core, host, chunk_id, ic_idx, key, receiver)
                    {
                        Ok(callee) => callee,
                        Err(err) => {
                            core_mut(core)?.vm.stack.truncate(call_base);
                            unwind_vm!(err, frame_idx, ip);
                        }
                    };

                    let closure_info = extract_closure(&core_mut(core)?.heap, callee);
                    if let Some((cl_ref, cl_chunk_id, cl_is_arrow)) = closure_info {
                        let this_val = if cl_is_arrow {
                            frame.this_val
                        } else {
                            receiver
                        };
                        let c = core_mut(core)?;
                        try_vm_in!(
                            c,
                            c.vm.push_closure_call(
                                &mut c.heap,
                                &mut c.pool,
                                host,
                                cl_ref,
                                cl_chunk_id,
                                this_val,
                                call_base,
                                call_base + 1,
                                argc,
                                None,
                            ),
                            frame_idx,
                            ip
                        );
                        continue;
                    }

                    if callee.is_undefined() {
                        let err = {
                            let c = core_mut(core)?;
                            c.vm.stack.truncate(call_base);
                            VmError::TypeError(format!(
                                "'{}' is not a function",
                                c.heap.interner.get(key)
                            ))
                        };
                        unwind_vm!(err, frame_idx, ip);
                    }

                    let args_copy: Vec<Value> = core_mut(core)?.vm.stack[call_base + 1..].to_vec();
                    let res = with_temp_roots(core, &[callee], |core| {
                        host.call_host(core, callee, receiver, &args_copy)
                    });
                    core_mut(core)?.vm.stack.truncate(call_base);
                    let ret = try_vm!(res, frame_idx, ip);
                    core_mut(core)?.vm.stack.push(ret);
                }
                Op::CallMethodApply(atom_raw, ic_idx) => {
                    let key = AtomId(atom_raw);
                    let (call_base, receiver, args_vec) = {
                        let c = core_mut(core)?;
                        if c.vm.stack.len() < local_end + 2 {
                            rollback_in!(
                                c,
                                VmError::Internal("Stack underflow on CallMethodApply".into())
                            );
                        }
                        c.vm.frames[frame_idx].ip = ip;
                        let inc = c.vm.pending_budget_steps.max(1);
                        c.vm.pending_budget_steps = 0;
                        if let Err(err) = host.check_budget(inc) {
                            rollback_in!(c, err);
                        }
                        if c.heap.should_collect() {
                            c.vm.gc_safepoint(&mut c.heap, &c.pool);
                        }
                        let call_base = c.vm.stack.len() - 2;
                        let receiver = c.vm.stack[call_base];
                        let args_arr = c.vm.stack[call_base + 1];
                        let args_vec = try_vm_in!(
                            c,
                            extract_args_array(&c.heap, args_arr),
                            frame_idx,
                            ip
                        );
                        (call_base, receiver, args_vec)
                    };

                    if receiver.is_nullish() {
                        let err = {
                            let c = core_mut(core)?;
                            c.vm.stack.truncate(call_base);
                            VmError::TypeError(format!(
                                "Cannot read properties of {} (reading '{}')",
                                if receiver.is_null() {
                                    "null"
                                } else {
                                    "undefined"
                                },
                                c.heap.interner.get(key)
                            ))
                        };
                        unwind_vm!(err, frame_idx, ip);
                    }

                    let fast_arr_done = {
                        let c = core_mut(core)?;
                        if let Some(arr_ref) = receiver.as_gc() {
                            if matches!(c.heap.get(arr_ref), Some(GcKind::Array(_))) {
                                match c.heap.interner.get(key) {
                                    "push" => {
                                        let new_len = if let Some(GcKind::Array(elems)) =
                                            c.heap.get_mut(arr_ref)
                                        {
                                            elems.extend_from_slice(&args_vec);
                                            elems.len()
                                        } else {
                                            0
                                        };
                                        c.vm.stack.truncate(call_base);
                                        c.vm.stack.push(Value::from_number(new_len as f64));
                                        true
                                    }
                                    "pop" => {
                                        let popped = if let Some(GcKind::Array(elems)) =
                                            c.heap.get_mut(arr_ref)
                                        {
                                            let v = elems.pop().unwrap_or(Value::UNDEFINED);
                                            if v.is_hole() {
                                                Value::UNDEFINED
                                            } else {
                                                v
                                            }
                                        } else {
                                            Value::UNDEFINED
                                        };
                                        c.vm.stack.truncate(call_base);
                                        c.vm.stack.push(popped);
                                        true
                                    }
                                    _ => false,
                                }
                            } else {
                                false
                            }
                        } else {
                            false
                        }
                    };
                    if fast_arr_done {
                        continue;
                    }

                    let direct_closure = {
                        let c = core_mut(core)?;
                        resolve_direct_closure_method(&c.vm, &c.heap, host, receiver, key)
                    };
                    match direct_closure {
                        Some(ClosureDirectMethod::Call {
                            cl_ref,
                            cl_chunk_id,
                            cl_is_arrow,
                        }) => {
                            let target_this = args_vec.first().copied().unwrap_or(Value::UNDEFINED);
                            let forward_args = if args_vec.len() > 1 {
                                &args_vec[1..]
                            } else {
                                &[]
                            };
                            let this_val = if cl_is_arrow {
                                frame.this_val
                            } else {
                                target_this
                            };
                            let c = core_mut(core)?;
                            try_vm_in!(
                                c,
                                c.vm.push_closure_call_slice(
                                    &mut c.heap,
                                    &mut c.pool,
                                    host,
                                    cl_ref,
                                    cl_chunk_id,
                                    this_val,
                                    call_base,
                                    forward_args,
                                    None,
                                ),
                                frame_idx,
                                ip
                            );
                            continue;
                        }
                        Some(ClosureDirectMethod::Apply {
                            cl_ref,
                            cl_chunk_id,
                            cl_is_arrow,
                        }) => {
                            let target_this = args_vec.first().copied().unwrap_or(Value::UNDEFINED);
                            let arg_array = args_vec.get(1).copied().unwrap_or(Value::UNDEFINED);
                            let direct_apply = {
                                let c = core_mut(core)?;
                                extract_direct_apply_args(&c.heap, arg_array)
                            };
                            if let Some(forward_args) = direct_apply {
                                let this_val = if cl_is_arrow {
                                    frame.this_val
                                } else {
                                    target_this
                                };
                                let c = core_mut(core)?;
                                try_vm_in!(
                                    c,
                                    c.vm.push_closure_call_slice(
                                        &mut c.heap,
                                        &mut c.pool,
                                        host,
                                        cl_ref,
                                        cl_chunk_id,
                                        this_val,
                                        call_base,
                                        &forward_args,
                                        None,
                                    ),
                                    frame_idx,
                                    ip
                                );
                                continue;
                            }
                        }
                        None => {}
                    }

                    let callee = match resolve_method_ic(core, host, chunk_id, ic_idx, key, receiver)
                    {
                        Ok(callee) => callee,
                        Err(err) => {
                            core_mut(core)?.vm.stack.truncate(call_base);
                            unwind_vm!(err, frame_idx, ip);
                        }
                    };

                    let closure_info = extract_closure(&core_mut(core)?.heap, callee);
                    if let Some((cl_ref, cl_chunk_id, cl_is_arrow)) = closure_info {
                        let this_val = if cl_is_arrow {
                            frame.this_val
                        } else {
                            receiver
                        };
                        let c = core_mut(core)?;
                        try_vm_in!(
                            c,
                            c.vm.push_closure_call_slice(
                                &mut c.heap,
                                &mut c.pool,
                                host,
                                cl_ref,
                                cl_chunk_id,
                                this_val,
                                call_base,
                                &args_vec,
                                None,
                            ),
                            frame_idx,
                            ip
                        );
                        continue;
                    }

                    if callee.is_undefined() {
                        let err = {
                            let c = core_mut(core)?;
                            c.vm.stack.truncate(call_base);
                            VmError::TypeError(format!(
                                "'{}' is not a function",
                                c.heap.interner.get(key)
                            ))
                        };
                        unwind_vm!(err, frame_idx, ip);
                    }

                    let res = with_temp_roots(core, &[callee], |core| {
                        host.call_host(core, callee, receiver, &args_vec)
                    });
                    core_mut(core)?.vm.stack.truncate(call_base);
                    let ret = try_vm!(res, frame_idx, ip);
                    core_mut(core)?.vm.stack.push(ret);
                }
                Op::CallWithThis(argc) => {
                    let argc = argc as usize;
                    let (call_base, receiver, callee, closure_info) = {
                        let c = core_mut(core)?;
                        if c.vm.stack.len() < local_end + argc + 2 {
                            rollback_in!(
                                c,
                                VmError::Internal("Stack underflow on CallWithThis".into())
                            );
                        }
                        c.vm.frames[frame_idx].ip = ip;
                        let inc = c.vm.pending_budget_steps.max(1);
                        c.vm.pending_budget_steps = 0;
                        if let Err(err) = host.check_budget(inc) {
                            rollback_in!(c, err);
                        }
                        if c.heap.should_collect() {
                            c.vm.gc_safepoint(&mut c.heap, &c.pool);
                        }
                        let call_base = c.vm.stack.len() - argc - 2;
                        let receiver = c.vm.stack[call_base];
                        let callee = c.vm.stack[call_base + 1];
                        let closure_info = extract_closure(&c.heap, callee);
                        (call_base, receiver, callee, closure_info)
                    };

                    if let Some((cl_ref, cl_chunk_id, cl_is_arrow)) = closure_info {
                        let this_val = if cl_is_arrow {
                            frame.this_val
                        } else {
                            receiver
                        };
                        let c = core_mut(core)?;
                        try_vm_in!(
                            c,
                            c.vm.push_closure_call(
                                &mut c.heap,
                                &mut c.pool,
                                host,
                                cl_ref,
                                cl_chunk_id,
                                this_val,
                                call_base,
                                call_base + 2,
                                argc,
                                None,
                            ),
                            frame_idx,
                            ip
                        );
                        continue;
                    }

                    let args_copy: Vec<Value> = core_mut(core)?.vm.stack[call_base + 2..].to_vec();
                    let res = host.call_host(core, callee, receiver, &args_copy);
                    core_mut(core)?.vm.stack.truncate(call_base);
                    let ret = try_vm!(res, frame_idx, ip);
                    core_mut(core)?.vm.stack.push(ret);
                }
                Op::CallWithThisApply => {
                    let (call_base, receiver, callee, args_vec, closure_info) = {
                        let c = core_mut(core)?;
                        if c.vm.stack.len() < local_end + 3 {
                            rollback_in!(
                                c,
                                VmError::Internal("Stack underflow on CallWithThisApply".into())
                            );
                        }
                        c.vm.frames[frame_idx].ip = ip;
                        let inc = c.vm.pending_budget_steps.max(1);
                        c.vm.pending_budget_steps = 0;
                        if let Err(err) = host.check_budget(inc) {
                            rollback_in!(c, err);
                        }
                        if c.heap.should_collect() {
                            c.vm.gc_safepoint(&mut c.heap, &c.pool);
                        }
                        let call_base = c.vm.stack.len() - 3;
                        let receiver = c.vm.stack[call_base];
                        let callee = c.vm.stack[call_base + 1];
                        let args_arr = c.vm.stack[call_base + 2];
                        let args_vec = try_vm_in!(
                            c,
                            extract_args_array(&c.heap, args_arr),
                            frame_idx,
                            ip
                        );
                        let closure_info = extract_closure(&c.heap, callee);
                        (call_base, receiver, callee, args_vec, closure_info)
                    };

                    if let Some((cl_ref, cl_chunk_id, cl_is_arrow)) = closure_info {
                        let this_val = if cl_is_arrow {
                            frame.this_val
                        } else {
                            receiver
                        };
                        let c = core_mut(core)?;
                        try_vm_in!(
                            c,
                            c.vm.push_closure_call_slice(
                                &mut c.heap,
                                &mut c.pool,
                                host,
                                cl_ref,
                                cl_chunk_id,
                                this_val,
                                call_base,
                                &args_vec,
                                None,
                            ),
                            frame_idx,
                            ip
                        );
                        continue;
                    }

                    let res = host.call_host(core, callee, receiver, &args_vec);
                    core_mut(core)?.vm.stack.truncate(call_base);
                    let ret = try_vm!(res, frame_idx, ip);
                    core_mut(core)?.vm.stack.push(ret);
                }
                Op::Construct(argc) => {
                    let argc = argc as usize;
                    let (call_base, callee, closure_info) = {
                        let c = core_mut(core)?;
                        if c.vm.stack.len() < local_end + argc + 1 {
                            rollback_in!(
                                c,
                                VmError::Internal("Stack underflow on Construct".into())
                            );
                        }
                        c.vm.frames[frame_idx].ip = ip;
                        let inc = c.vm.pending_budget_steps.max(1);
                        c.vm.pending_budget_steps = 0;
                        if let Err(err) = host.check_budget(inc) {
                            rollback_in!(c, err);
                        }
                        if c.heap.should_collect() {
                            c.vm.gc_safepoint(&mut c.heap, &c.pool);
                        }
                        let call_base = c.vm.stack.len() - argc - 1;
                        let callee = c.vm.stack[call_base];
                        let closure_info = extract_closure(&c.heap, callee);
                        (call_base, callee, closure_info)
                    };

                    if let Some((cl_ref, cl_chunk_id, cl_is_arrow)) = closure_info {
                        if cl_is_arrow {
                            core_mut(core)?.vm.stack.truncate(call_base);
                            unwind_vm!(
                                VmError::TypeError("Value is not a constructor".into()),
                                frame_idx,
                                ip
                            );
                        }
                        let native_inst = {
                            let c = core_mut(core)?;
                            prepare_vm_construct_instance(&c.vm, &mut c.heap, cl_ref)
                        };
                        if let Some(inst) = native_inst {
                            let c = core_mut(core)?;
                            try_vm_in!(
                                c,
                                c.vm.push_closure_call(
                                    &mut c.heap,
                                    &mut c.pool,
                                    host,
                                    cl_ref,
                                    cl_chunk_id,
                                    inst,
                                    call_base,
                                    call_base + 1,
                                    argc,
                                    Some(inst),
                                ),
                                frame_idx,
                                ip
                            );
                            continue;
                        }
                    }

                    let args_copy: Vec<Value> = core_mut(core)?.vm.stack[call_base + 1..].to_vec();
                    let res = host.construct_host(core, callee, &args_copy);
                    core_mut(core)?.vm.stack.truncate(call_base);
                    let ret = try_vm!(res, frame_idx, ip);
                    core_mut(core)?.vm.stack.push(ret);
                }
                Op::ConstructApply => {
                    let (call_base, callee, args_vec, closure_info) = {
                        let c = core_mut(core)?;
                        if c.vm.stack.len() < local_end + 2 {
                            rollback_in!(
                                c,
                                VmError::Internal("Stack underflow on ConstructApply".into())
                            );
                        }
                        c.vm.frames[frame_idx].ip = ip;
                        let inc = c.vm.pending_budget_steps.max(1);
                        c.vm.pending_budget_steps = 0;
                        if let Err(err) = host.check_budget(inc) {
                            rollback_in!(c, err);
                        }
                        if c.heap.should_collect() {
                            c.vm.gc_safepoint(&mut c.heap, &c.pool);
                        }
                        let call_base = c.vm.stack.len() - 2;
                        let callee = c.vm.stack[call_base];
                        let args_arr = c.vm.stack[call_base + 1];
                        let args_vec = try_vm_in!(
                            c,
                            extract_args_array(&c.heap, args_arr),
                            frame_idx,
                            ip
                        );
                        let closure_info = extract_closure(&c.heap, callee);
                        (call_base, callee, args_vec, closure_info)
                    };

                    if let Some((cl_ref, cl_chunk_id, cl_is_arrow)) = closure_info {
                        if cl_is_arrow {
                            core_mut(core)?.vm.stack.truncate(call_base);
                            unwind_vm!(
                                VmError::TypeError("Value is not a constructor".into()),
                                frame_idx,
                                ip
                            );
                        }
                        let native_inst = {
                            let c = core_mut(core)?;
                            prepare_vm_construct_instance(&c.vm, &mut c.heap, cl_ref)
                        };
                        if let Some(inst) = native_inst {
                            let c = core_mut(core)?;
                            try_vm_in!(
                                c,
                                c.vm.push_closure_call_slice(
                                    &mut c.heap,
                                    &mut c.pool,
                                    host,
                                    cl_ref,
                                    cl_chunk_id,
                                    inst,
                                    call_base,
                                    &args_vec,
                                    Some(inst),
                                ),
                                frame_idx,
                                ip
                            );
                            continue;
                        }
                    }

                    let res = host.construct_host(core, callee, &args_vec);
                    core_mut(core)?.vm.stack.truncate(call_base);
                    let ret = try_vm!(res, frame_idx, ip);
                    core_mut(core)?.vm.stack.push(ret);
                }

                Op::Return => {
                    let c = core_mut(core)?;
                    let ret_val = if c.vm.stack.len() > local_end {
                        c.vm.stack.pop().unwrap_or(Value::UNDEFINED)
                    } else {
                        Value::UNDEFINED
                    };
                    if let Some(final_val) =
                        c.vm.finish_frame(&mut c.heap, entry_frame_depth, ret_val)
                    {
                        return Ok(final_val);
                    }
                    continue;
                }

                Op::TryPush(catch_ip) => {
                    let c = core_mut(core)?;
                    let stack_len = c.vm.stack.len();
                    c.vm.try_stack.push(TryHandler {
                        frame_idx,
                        stack_len,
                        catch_ip: catch_ip as usize,
                    });
                }
                Op::TryPop => {
                    let c = core_mut(core)?;
                    if c.vm.try_stack.len() > frame.try_base {
                        c.vm.try_stack.pop();
                    }
                }
                Op::Throw => {
                    let val = {
                        let c = core_mut(core)?;
                        try_vm_in!(c, c.vm.pop_operand(local_end), frame_idx, ip)
                    };
                    unwind_vm!(VmError::Throw(val), frame_idx, ip);
                }
            }

            if ip != next_ip {
                core_mut(core)?.vm.frames[frame_idx].ip = ip;
            }
        }
    }
}

#[inline]
fn chunk_local_slots(chunk: &BytecodeChunk) -> usize {
    let mut slots = (chunk.local_count as usize).max(chunk.arity as usize);
    if let Some(rslot) = chunk.rest_slot {
        slots = slots.max(rslot as usize + 1);
    }
    slots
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
fn typeof_str(heap: &GcHeap, host: &dyn VmHost, val: Value) -> &'static str {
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
            Some(GcKind::HostBridge(_)) => host.typeof_host(heap, val),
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
    Value::from_gc(heap.alloc_string_boxed(s.into_boxed_str()))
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

#[inline]
fn has_own_prop(heap: &GcHeap, obj_ref: GcRef, key: AtomId) -> bool {
    let Some(obj) = heap.get_object(obj_ref) else {
        return false;
    };
    if let Some(ref dict) = obj.dict {
        dict.contains_key(key)
    } else {
        heap.shapes.lookup(obj.shape, key).is_some()
    }
}

#[inline]
fn has_host_proto(heap: &GcHeap, obj_ref: GcRef) -> bool {
    let mut cur = heap.get_object(obj_ref).and_then(|o| o.proto);
    for _ in 0..64 {
        let Some(p) = cur else {
            return false;
        };
        match heap.get(p) {
            Some(GcKind::HostBridge(_)) => return true,
            Some(GcKind::Object(o)) => cur = o.proto,
            _ => return false,
        }
    }
    false
}

fn needs_host_to_primitive(heap: &GcHeap, val: Value) -> bool {
    let Some(r) = val.as_gc() else {
        return false;
    };
    match heap.get(r) {
        Some(GcKind::HostBridge(_)) => true,
        Some(GcKind::Object(_)) => {
            if let Some(k) = heap.interner.lookup("toString") {
                if heap.get_prop(r, k).is_some() {
                    return true;
                }
            }
            if let Some(k) = heap.interner.lookup("valueOf") {
                if heap.get_prop(r, k).is_some() {
                    return true;
                }
            }
            has_host_proto(heap, r)
        }
        _ => false,
    }
}

#[inline]
fn eval_pow_f64(af: f64, bf: f64) -> Value {
    if bf.is_nan() {
        Value::NAN
    } else if bf == 0.0 {
        Value::from_i32(1)
    } else if af.abs() == 1.0 && bf.is_infinite() {
        Value::NAN
    } else {
        Value::from_number(af.powf(bf))
    }
}

#[inline]
fn to_number_single(
    core: &mut Option<Box<VmCore>>,
    host: &mut dyn VmHost,
    val: Value,
) -> Result<f64, VmError> {
    let fast = {
        let c = core_mut(core)?;
        if !needs_host_to_primitive(&c.heap, val) {
            Some(to_number(&c.heap, val)?)
        } else {
            None
        }
    };
    match fast {
        Some(n) => Ok(n),
        None => with_temp_roots(core, &[val], |core| host.to_primitive_number(core, val)),
    }
}

#[inline]
fn to_number_pair(
    core: &mut Option<Box<VmCore>>,
    host: &mut dyn VmHost,
    a: Value,
    b: Value,
) -> Result<(f64, f64), VmError> {
    let af = {
        let c = core_mut(core)?;
        if !needs_host_to_primitive(&c.heap, a) {
            Some(to_number(&c.heap, a)?)
        } else {
            None
        }
    };
    let af = match af {
        Some(n) => n,
        None => with_temp_roots(core, &[a, b], |core| host.to_primitive_number(core, a))?,
    };
    let bf = {
        let c = core_mut(core)?;
        if !needs_host_to_primitive(&c.heap, b) {
            Some(to_number(&c.heap, b)?)
        } else {
            None
        }
    };
    let bf = match bf {
        Some(n) => n,
        None => with_temp_roots(core, &[b], |core| host.to_primitive_number(core, b))?,
    };
    Ok((af, bf))
}

fn to_number_with_host(
    core: &mut Option<Box<VmCore>>,
    host: &mut dyn VmHost,
    val: Value,
    extra_roots: &[Value],
) -> Result<f64, VmError> {
    let fast = {
        let c = core_mut(core)?;
        if !needs_host_to_primitive(&c.heap, val) {
            Some(to_number(&c.heap, val)?)
        } else {
            None
        }
    };
    if let Some(n) = fast {
        return Ok(n);
    }
    if extra_roots.is_empty() {
        with_temp_roots(core, &[val], |core| host.to_primitive_number(core, val))
    } else {
        let mut roots = Vec::with_capacity(extra_roots.len() + 1);
        roots.push(val);
        roots.extend_from_slice(extra_roots);
        with_temp_roots(core, &roots, |core| host.to_primitive_number(core, val))
    }
}

fn value_to_string_with_host(
    core: &mut Option<Box<VmCore>>,
    host: &mut dyn VmHost,
    val: Value,
    extra_root: Option<Value>,
) -> Result<String, VmError> {
    let fast = {
        let c = core_mut(core)?;
        if !needs_host_to_primitive(&c.heap, val) {
            Some(value_to_string(&c.heap, val))
        } else {
            None
        }
    };
    match fast {
        Some(s) => Ok(s),
        None => match extra_root {
            Some(other) => with_temp_roots(core, &[val, other], |core| {
                host.to_primitive_string(core, val)
            }),
            None => with_temp_roots(core, &[val], |core| host.to_primitive_string(core, val)),
        },
    }
}

fn value_to_atom_with_host(
    core: &mut Option<Box<VmCore>>,
    host: &mut dyn VmHost,
    key: Value,
    extra_roots: &[Value],
) -> Result<AtomId, VmError> {
    let fast = {
        let c = core_mut(core)?;
        if !needs_host_to_primitive(&c.heap, key) {
            Some(value_to_atom(&mut c.heap, key))
        } else {
            None
        }
    };
    if let Some(atom) = fast {
        return Ok(atom);
    }
    let s = if extra_roots.is_empty() {
        with_temp_roots(core, &[key], |core| host.to_primitive_string(core, key))?
    } else {
        let mut roots = Vec::with_capacity(extra_roots.len() + 1);
        roots.push(key);
        roots.extend_from_slice(extra_roots);
        with_temp_roots(core, &roots, |core| host.to_primitive_string(core, key))?
    };
    let c = core_mut(core)?;
    Ok(c.heap.interner.intern(&s))
}

fn eval_add_host(
    core: &mut Option<Box<VmCore>>,
    host: &mut dyn VmHost,
    a: Value,
    b: Value,
) -> Result<Value, VmError> {
    if a.is_symbol() || b.is_symbol() {
        return Err(VmError::TypeError(
            "Cannot convert a Symbol value to a primitive".into(),
        ));
    }
    let sa = value_to_string_with_host(core, host, a, Some(b))?;
    let sb = value_to_string_with_host(core, host, b, None)?;
    let mut out = String::with_capacity(sa.len() + sb.len());
    out.push_str(&sa);
    out.push_str(&sb);
    let c = core_mut(core)?;
    Ok(alloc_concat_str(&mut c.heap, out))
}

fn loose_eq_host(
    core: &mut Option<Box<VmCore>>,
    host: &mut dyn VmHost,
    a: Value,
    b: Value,
) -> Result<bool, VmError> {
    enum EqPlan {
        Done(bool),
        ObjStr { obj: Value, str_val: Value },
        ObjNum { obj: Value, num: f64 },
    }

    let plan = {
        let c = core_mut(core)?;
        if a.raw_bits() == b.raw_bits() {
            EqPlan::Done(a != Value::NAN)
        } else if a.is_nullish() || b.is_nullish() {
            EqPlan::Done(false)
        } else if is_object_like(&c.heap, a) && is_object_like(&c.heap, b) {
            EqPlan::Done(false)
        } else if a.is_symbol() || b.is_symbol() {
            EqPlan::Done(false)
        } else if needs_host_to_primitive(&c.heap, a) {
            if is_string(&c.heap, b) {
                EqPlan::ObjStr { obj: a, str_val: b }
            } else if let Some(bf) = b.as_f64() {
                EqPlan::ObjNum { obj: a, num: bf }
            } else if let Some(bb) = b.as_bool() {
                EqPlan::ObjNum {
                    obj: a,
                    num: if bb { 1.0 } else { 0.0 },
                }
            } else {
                EqPlan::Done(false)
            }
        } else if needs_host_to_primitive(&c.heap, b) {
            if is_string(&c.heap, a) {
                EqPlan::ObjStr { obj: b, str_val: a }
            } else if let Some(af) = a.as_f64() {
                EqPlan::ObjNum { obj: b, num: af }
            } else if let Some(ab) = a.as_bool() {
                EqPlan::ObjNum {
                    obj: b,
                    num: if ab { 1.0 } else { 0.0 },
                }
            } else {
                EqPlan::Done(false)
            }
        } else {
            EqPlan::Done(loose_eq(&c.heap, a, b))
        }
    };

    match plan {
        EqPlan::Done(res) => Ok(res),
        EqPlan::ObjStr { obj, str_val } => {
            let s_obj = with_temp_roots(core, &[obj, str_val], |core| {
                host.to_primitive_string(core, obj)
            })?;
            let c = core_mut(core)?;
            Ok(s_obj == c.heap.get_str(str_val).unwrap_or(""))
        }
        EqPlan::ObjNum { obj, num } => {
            let n_obj =
                with_temp_roots(core, &[obj], |core| host.to_primitive_number(core, obj))?;
            Ok(n_obj == num)
        }
    }
}

fn try_set_object_proto(
    heap: &mut GcHeap,
    obj_ref: GcRef,
    val: Value,
) -> Result<bool, VmError> {
    if val.is_null() {
        if !heap.set_proto(obj_ref, None) {
            return Err(VmError::TypeError(
                "Cannot set prototype of non-extensible object".into(),
            ));
        }
        return Ok(true);
    }
    if val.is_node() {
        return Ok(false);
    }
    let Some(proto_ref) = val.as_gc() else {
        return Ok(true);
    };
    if matches!(heap.get(proto_ref), Some(GcKind::String(_)) | None) {
        return Ok(true);
    }
    let mut cur = Some(proto_ref);
    for _ in 0..64 {
        let Some(p) = cur else {
            break;
        };
        if p == obj_ref {
            return Err(VmError::TypeError("Cyclic __proto__ value".into()));
        }
        cur = heap.get_object(p).and_then(|o| o.proto);
    }
    if !heap.set_proto(obj_ref, Some(proto_ref)) {
        return Err(VmError::TypeError(
            "Cannot set prototype of non-extensible object".into(),
        ));
    }
    Ok(true)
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

fn extract_args_array(heap: &GcHeap, val: Value) -> Result<Vec<Value>, VmError> {
    if let Some(r) = val.as_gc() {
        if let Some(GcKind::Array(elems)) = heap.get(r) {
            return Ok(elems
                .iter()
                .map(|&v| if v.is_hole() { Value::UNDEFINED } else { v })
                .collect());
        }
    }
    Err(VmError::Internal(
        "Expected arguments array for apply opcode".into(),
    ))
}

#[derive(Clone, Copy)]
enum ClosureDirectMethod {
    Call {
        cl_ref: GcRef,
        cl_chunk_id: u32,
        cl_is_arrow: bool,
    },
    Apply {
        cl_ref: GcRef,
        cl_chunk_id: u32,
        cl_is_arrow: bool,
    },
}

#[inline]
fn resolve_direct_closure_method(
    vm: &Vm,
    heap: &GcHeap,
    host: &dyn VmHost,
    receiver: Value,
    key: AtomId,
) -> Option<ClosureDirectMethod> {
    let cl_ref = receiver.as_gc()?;
    let GcKind::Closure(cl) = heap.get(cl_ref)? else {
        return None;
    };
    let is_call = if key == heap.atoms.call {
        true
    } else if key == heap.atoms.apply {
        false
    } else {
        return None;
    };
    if cl.props.is_some_and(|p_ref| has_own_prop(heap, p_ref, key)) {
        return None;
    }
    if vm.closure_host_bridge(cl_ref).is_some() && host.closure_has_own_prop(heap, cl_ref, key) {
        return None;
    }
    if is_call {
        Some(ClosureDirectMethod::Call {
            cl_ref,
            cl_chunk_id: cl.chunk_id,
            cl_is_arrow: cl.is_arrow,
        })
    } else {
        Some(ClosureDirectMethod::Apply {
            cl_ref,
            cl_chunk_id: cl.chunk_id,
            cl_is_arrow: cl.is_arrow,
        })
    }
}

#[inline]
fn extract_direct_apply_args(heap: &GcHeap, arg_array: Value) -> Option<Vec<Value>> {
    if arg_array.is_nullish() {
        return Some(Vec::new());
    }
    let r = arg_array.as_gc()?;
    match heap.get(r) {
        Some(GcKind::Array(elems)) => Some(
            elems
                .iter()
                .map(|&v| if v.is_hole() { Value::UNDEFINED } else { v })
                .collect(),
        ),
        _ => None,
    }
}

fn ensure_closure_prototype(heap: &mut GcHeap, cl_ref: GcRef) -> Value {
    let proto_atom = heap.interner.intern("prototype");
    let existing_props = match heap.get(cl_ref) {
        Some(GcKind::Closure(cl)) => cl.props,
        _ => return Value::UNDEFINED,
    };
    if let Some(p_ref) = existing_props {
        if let Some(val) = heap.get_prop(p_ref, proto_atom) {
            return val;
        }
    }
    let proto_obj = heap.alloc_object(None);
    let ctor_atom = heap.interner.intern("constructor");
    heap.set_prop_detailed(proto_obj, ctor_atom, Value::from_gc(cl_ref));
    let proto_val = Value::from_gc(proto_obj);
    let props_ref = match existing_props {
        Some(p) => p,
        None => {
            let p = heap.alloc_object(None);
            if let Some(GcKind::Closure(cl_mut)) = heap.get_mut(cl_ref) {
                cl_mut.props = Some(p);
            }
            p
        }
    };
    heap.set_prop_detailed(props_ref, proto_atom, proto_val);
    proto_val
}

fn prepare_vm_construct_instance(vm: &Vm, heap: &mut GcHeap, cl_ref: GcRef) -> Option<Value> {
    if vm.closure_host_bridge(cl_ref).is_some() {
        return None;
    }
    let proto_val = ensure_closure_prototype(heap, cl_ref);
    if let Some(proto_ref) = proto_val.as_gc() {
        if matches!(heap.get(proto_ref), Some(GcKind::Object(_))) {
            return Some(Value::from_gc(heap.alloc_object(Some(proto_ref))));
        }
        return None;
    }
    if !is_object_like(heap, proto_val) {
        return Some(Value::from_gc(heap.alloc_object(None)));
    }
    None
}

fn check_vm_instance_of(vm: &Vm, heap: &GcHeap, lhs: Value, rhs: Value) -> bool {
    let (Some(lhs_ref), Some(rhs_ref)) = (lhs.as_gc(), rhs.as_gc()) else {
        return false;
    };
    if !matches!(heap.get(lhs_ref), Some(GcKind::Object(_))) {
        return false;
    }
    let Some(GcKind::Closure(cl)) = heap.get(rhs_ref) else {
        return false;
    };
    if cl.is_arrow || vm.closure_host_bridge(rhs_ref).is_some() {
        return false;
    }
    let Some(props_ref) = cl.props else {
        return false;
    };
    let Some(proto_atom) = heap.interner.lookup("prototype") else {
        return false;
    };
    let Some(target_proto) = heap
        .get_prop(props_ref, proto_atom)
        .and_then(Value::as_gc)
    else {
        return false;
    };
    if !matches!(heap.get(target_proto), Some(GcKind::Object(_))) {
        return false;
    }
    let mut cur = heap.get_object(lhs_ref).and_then(|o| o.proto);
    for _ in 0..64 {
        let Some(p) = cur else {
            break;
        };
        if p == target_proto {
            return true;
        }
        cur = heap.get_object(p).and_then(|o| o.proto);
    }
    false
}

#[inline]
fn parse_array_index_str(s: &str) -> Option<u32> {
    let bytes = s.as_bytes();
    if bytes.is_empty() || !bytes[0].is_ascii_digit() {
        return None;
    }
    if bytes.len() > 1 && bytes[0] == b'0' {
        return None;
    }
    let n = s.parse::<u32>().ok()?;
    (n < u32::MAX).then_some(n)
}

fn sort_prop_entries_indices_first<T>(heap: &GcHeap, entries: &mut Vec<(AtomId, T)>) {
    let has_idx = entries
        .iter()
        .any(|(k, _)| parse_array_index_str(heap.interner.get(*k)).is_some());
    if !has_idx {
        return;
    }
    let mut indexed: Vec<(u32, AtomId, T)> = Vec::new();
    let mut named: Vec<(AtomId, T)> = Vec::with_capacity(entries.len());
    for (k, v) in entries.drain(..) {
        if let Some(idx) = parse_array_index_str(heap.interner.get(k)) {
            indexed.push((idx, k, v));
        } else {
            named.push((k, v));
        }
    }
    indexed.sort_by_key(|(idx, _, _)| *idx);
    entries.extend(indexed.into_iter().map(|(_, k, v)| (k, v)));
    entries.extend(named);
}

fn collect_own_enumerable_props(heap: &mut GcHeap, obj_ref: GcRef) -> Option<Vec<(AtomId, Value)>> {
    let (flags, has_elements, is_dict, shape) = {
        let obj = heap.get_object(obj_ref)?;
        (
            obj.flags,
            !obj.elements.is_empty(),
            obj.dict.is_some(),
            obj.shape,
        )
    };
    if (flags & (OBJ_FLAG_HAS_ACCESSORS | OBJ_FLAG_EXOTIC)) != 0 {
        return None;
    }
    let mut out = Vec::new();
    if has_elements {
        let elems: Vec<(usize, Value)> = heap
            .get_object(obj_ref)?
            .elements
            .iter()
            .enumerate()
            .filter_map(|(i, &v)| (!v.is_hole()).then_some((i, v)))
            .collect();
        for (i, v) in elems {
            let k = heap.interner.intern(&i.to_string());
            out.push((k, v));
        }
    }
    if is_dict {
        let obj = heap.get_object(obj_ref)?;
        if let Some(ref dict) = obj.dict {
            for (k, v, attrs) in dict.iter_live() {
                if (attrs & PROP_ENUMERABLE) != 0 {
                    out.push((k, v));
                }
            }
        }
    } else {
        let ordered = heap.shapes.keys_in_order(shape);
        let obj = heap.get_object(obj_ref)?;
        for (k, slot) in ordered {
            if (slot.attrs & PROP_ENUMERABLE) != 0 {
                let v = obj
                    .slots
                    .get(slot.offset as usize)
                    .copied()
                    .unwrap_or(Value::UNDEFINED);
                out.push((k, v));
            }
        }
    }
    sort_prop_entries_indices_first(heap, &mut out);
    Some(out)
}

fn collect_iterable(
    core: &mut Option<Box<VmCore>>,
    host: &mut dyn VmHost,
    val: Value,
) -> Result<Vec<Value>, VmError> {
    if val.is_nullish() {
        return Err(VmError::TypeError("Value is not iterable".into()));
    }
    let native = {
        let c = core_mut(core)?;
        if let Some(atom) = val.as_atom() {
            let owned = c.heap.interner.get(atom).to_owned();
            let mut out = Vec::with_capacity(owned.len());
            let mut buf = [0u8; 4];
            for ch in owned.chars() {
                let s = ch.encode_utf8(&mut buf);
                out.push(Value::from_atom(c.heap.interner.intern(s)));
            }
            Some(out)
        } else if let Some(r) = val.as_gc() {
            match c.heap.get(r) {
                Some(GcKind::Array(elems)) => Some(
                    elems
                        .iter()
                        .map(|&v| if v.is_hole() { Value::UNDEFINED } else { v })
                        .collect(),
                ),
                Some(GcKind::String(s)) => {
                    let owned = s.to_owned();
                    let mut out = Vec::with_capacity(owned.len());
                    let mut buf = [0u8; 4];
                    for ch in owned.chars() {
                        let cs = ch.encode_utf8(&mut buf);
                        out.push(Value::from_atom(c.heap.interner.intern(cs)));
                    }
                    Some(out)
                }
                Some(GcKind::Set(set)) => Some(set.iter().collect()),
                Some(GcKind::Map(map)) => {
                    let pairs: Vec<(Value, Value)> = map.iter().collect();
                    let mut out = Vec::with_capacity(pairs.len());
                    for (k, v) in pairs {
                        let pair_ref = c.heap.alloc_array(vec![k, v]);
                        out.push(Value::from_gc(pair_ref));
                    }
                    Some(out)
                }
                Some(GcKind::Object(obj)) if (obj.flags & OBJ_FLAG_IS_ARGUMENTS) != 0 => {
                    let len_key = c.heap.atoms.length;
                    let len_opt = c
                        .heap
                        .get_prop(r, len_key)
                        .and_then(|v| to_number(&c.heap, v).ok())
                        .filter(|n| n.is_finite() && *n >= 0.0)
                        .map(|n| n.trunc() as usize);
                    match len_opt {
                        Some(len) if len <= MAX_ARRAY_AUTO_EXTEND => {
                            let mut out = Vec::with_capacity(len);
                            for i in 0..len {
                                let v = c
                                    .heap
                                    .interner
                                    .lookup(&i.to_string())
                                    .and_then(|k| c.heap.get_prop(r, k))
                                    .unwrap_or(Value::UNDEFINED);
                                out.push(v);
                            }
                            Some(out)
                        }
                        _ => None,
                    }
                }
                _ => None,
            }
        } else {
            None
        }
    };
    if let Some(items) = native {
        return Ok(items);
    }
    with_temp_roots(core, &[val], |core| host.iter_to_array(core, val))
}

fn collect_for_in_keys(
    core: &mut Option<Box<VmCore>>,
    host: &mut dyn VmHost,
    val: Value,
) -> Result<Vec<Value>, VmError> {
    if val.is_nullish() {
        return Ok(Vec::new());
    }
    let native = {
        let c = core_mut(core)?;
        if val.is_bool() || val.is_number() || val.is_symbol() {
            Some(Vec::new())
        } else if let Some(atom) = val.as_atom() {
            let len = utf16_len(c.heap.interner.get(atom));
            let mut out = Vec::with_capacity(len);
            for i in 0..len {
                out.push(Value::from_atom(c.heap.interner.intern(&i.to_string())));
            }
            Some(out)
        } else if let Some(r) = val.as_gc() {
            match c.heap.get(r) {
                Some(GcKind::Array(elems)) => {
                    let indices: Vec<usize> = elems
                        .iter()
                        .enumerate()
                        .filter_map(|(i, v)| (!v.is_hole()).then_some(i))
                        .collect();
                    let mut out = Vec::with_capacity(indices.len());
                    for i in indices {
                        out.push(Value::from_atom(c.heap.interner.intern(&i.to_string())));
                    }
                    Some(out)
                }
                Some(GcKind::String(s)) => {
                    let len = utf16_len(s);
                    let mut out = Vec::with_capacity(len);
                    for i in 0..len {
                        out.push(Value::from_atom(c.heap.interner.intern(&i.to_string())));
                    }
                    Some(out)
                }
                Some(GcKind::Object(_)) => {
                    let mut seen = HashSet::new();
                    let mut out = Vec::new();
                    let mut cur = Some(r);
                    let mut ok = true;
                    for _ in 0..64 {
                        let Some(obj_ref) = cur else {
                            break;
                        };
                        let Some((flags, proto, is_dict, shape, elem_indices)) =
                            c.heap.get_object(obj_ref).map(|o| {
                                let ei: Vec<usize> = o
                                    .elements
                                    .iter()
                                    .enumerate()
                                    .filter_map(|(i, v)| (!v.is_hole()).then_some(i))
                                    .collect();
                                (o.flags, o.proto, o.dict.is_some(), o.shape, ei)
                            })
                        else {
                            ok = false;
                            break;
                        };
                        if (flags & (OBJ_FLAG_HAS_ACCESSORS | OBJ_FLAG_EXOTIC)) != 0 {
                            ok = false;
                            break;
                        }
                        let mut level: Vec<(AtomId, bool)> = Vec::new();
                        for idx in elem_indices {
                            let k = c.heap.interner.intern(&idx.to_string());
                            level.push((k, true));
                        }
                        if is_dict {
                            if let Some(obj) = c.heap.get_object(obj_ref) {
                                if let Some(ref dict) = obj.dict {
                                    for (k, _, attrs) in dict.iter_live() {
                                        level.push((k, (attrs & PROP_ENUMERABLE) != 0));
                                    }
                                }
                            }
                        } else {
                            for (k, slot) in c.heap.shapes.keys_in_order(shape) {
                                level.push((k, (slot.attrs & PROP_ENUMERABLE) != 0));
                            }
                        }
                        sort_prop_entries_indices_first(&c.heap, &mut level);
                        for (k, is_enum) in level {
                            if seen.insert(k) && is_enum {
                                out.push(Value::from_atom(k));
                            }
                        }
                        cur = proto;
                    }
                    ok.then_some(out)
                }
                _ => None,
            }
        } else {
            None
        }
    };
    if let Some(keys) = native {
        return Ok(keys);
    }
    with_temp_roots(core, &[val], |core| host.for_in_keys(core, val))
}

fn exec_copy_data_props(
    core: &mut Option<Box<VmCore>>,
    host: &mut dyn VmHost,
    dst: Value,
    src: Value,
) -> Result<(), VmError> {
    if src.is_nullish() {
        return Ok(());
    }
    let handled = {
        let c = core_mut(core)?;
        if let Some(dst_ref) = dst.as_gc() {
            if matches!(c.heap.get(dst_ref), Some(GcKind::Object(_))) {
                if src.is_bool() || src.is_number() || src.is_symbol() {
                    true
                } else if let Some(atom) = src.as_atom() {
                    let owned = c.heap.interner.get(atom).to_owned();
                    let len = utf16_len(&owned);
                    for i in 0..len {
                        let k = c.heap.interner.intern(&i.to_string());
                        let ch = utf16_char_at(&mut c.heap, &owned, i);
                        c.heap.set_prop_detailed(dst_ref, k, ch);
                    }
                    true
                } else if let Some(src_ref) = src.as_gc() {
                    match c.heap.get(src_ref) {
                        Some(GcKind::Object(_)) => {
                            if let Some(props) = collect_own_enumerable_props(&mut c.heap, src_ref)
                            {
                                for (k, v) in props {
                                    c.heap.set_prop_detailed(dst_ref, k, v);
                                }
                                true
                            } else {
                                false
                            }
                        }
                        Some(GcKind::Array(elems)) => {
                            let pairs: Vec<(usize, Value)> = elems
                                .iter()
                                .enumerate()
                                .filter_map(|(i, &v)| (!v.is_hole()).then_some((i, v)))
                                .collect();
                            for (i, v) in pairs {
                                let k = c.heap.interner.intern(&i.to_string());
                                c.heap.set_prop_detailed(dst_ref, k, v);
                            }
                            true
                        }
                        Some(GcKind::String(s)) => {
                            let owned = s.to_owned();
                            let len = utf16_len(&owned);
                            for i in 0..len {
                                let k = c.heap.interner.intern(&i.to_string());
                                let ch = utf16_char_at(&mut c.heap, &owned, i);
                                c.heap.set_prop_detailed(dst_ref, k, ch);
                            }
                            true
                        }
                        Some(GcKind::Closure(cl)) => {
                            if c.vm.closure_host_bridge(src_ref).is_some() {
                                false
                            } else {
                                let props_opt = cl.props;
                                if let Some(p_ref) = props_opt {
                                    if let Some(props) =
                                        collect_own_enumerable_props(&mut c.heap, p_ref)
                                    {
                                        for (k, v) in props {
                                            c.heap.set_prop_detailed(dst_ref, k, v);
                                        }
                                        true
                                    } else {
                                        false
                                    }
                                } else {
                                    true
                                }
                            }
                        }
                        _ => false,
                    }
                } else {
                    false
                }
            } else {
                false
            }
        } else {
            false
        }
    };
    if handled {
        return Ok(());
    }
    with_temp_roots(core, &[dst, src], |core| {
        host.copy_data_props(core, dst, src)
    })
}

fn try_native_object_rest(
    vm: &Vm,
    heap: &mut GcHeap,
    src: Value,
    excluded: &[Value],
) -> Option<Value> {
    if src.is_bool() || src.is_number() || src.is_symbol() {
        return Some(Value::from_gc(heap.alloc_object(None)));
    }
    let build_excluded = |heap: &mut GcHeap| -> HashSet<AtomId> {
        let mut set = HashSet::with_capacity(excluded.len());
        for &k in excluded {
            if !k.is_symbol() {
                set.insert(value_to_atom(heap, k));
            }
        }
        set
    };
    if let Some(atom) = src.as_atom() {
        let excl = build_excluded(heap);
        let owned = heap.interner.get(atom).to_owned();
        let len = utf16_len(&owned);
        let dst = heap.alloc_object(None);
        for i in 0..len {
            let k = heap.interner.intern(&i.to_string());
            if !excl.contains(&k) {
                let ch = utf16_char_at(heap, &owned, i);
                heap.set_prop_detailed(dst, k, ch);
            }
        }
        return Some(Value::from_gc(dst));
    }
    let src_ref = src.as_gc()?;
    match heap.get(src_ref) {
        Some(GcKind::Object(_)) => {
            let props = collect_own_enumerable_props(heap, src_ref)?;
            let excl = build_excluded(heap);
            let dst = heap.alloc_object(None);
            for (k, v) in props {
                if !excl.contains(&k) {
                    heap.set_prop_detailed(dst, k, v);
                }
            }
            Some(Value::from_gc(dst))
        }
        Some(GcKind::Array(elems)) => {
            let pairs: Vec<(usize, Value)> = elems
                .iter()
                .enumerate()
                .filter_map(|(i, &v)| (!v.is_hole()).then_some((i, v)))
                .collect();
            let excl = build_excluded(heap);
            let dst = heap.alloc_object(None);
            for (i, v) in pairs {
                let k = heap.interner.intern(&i.to_string());
                if !excl.contains(&k) {
                    heap.set_prop_detailed(dst, k, v);
                }
            }
            Some(Value::from_gc(dst))
        }
        Some(GcKind::String(s)) => {
            let owned = s.to_owned();
            let excl = build_excluded(heap);
            let len = utf16_len(&owned);
            let dst = heap.alloc_object(None);
            for i in 0..len {
                let k = heap.interner.intern(&i.to_string());
                if !excl.contains(&k) {
                    let ch = utf16_char_at(heap, &owned, i);
                    heap.set_prop_detailed(dst, k, ch);
                }
            }
            Some(Value::from_gc(dst))
        }
        Some(GcKind::Closure(cl)) => {
            if vm.closure_host_bridge(src_ref).is_some() {
                return None;
            }
            let props_opt = cl.props;
            let dst = heap.alloc_object(None);
            if let Some(p_ref) = props_opt {
                let props = collect_own_enumerable_props(heap, p_ref)?;
                let excl = build_excluded(heap);
                for (k, v) in props {
                    if !excl.contains(&k) {
                        heap.set_prop_detailed(dst, k, v);
                    }
                }
            }
            Some(Value::from_gc(dst))
        }
        _ => None,
    }
}

fn eval_in(
    core: &mut Option<Box<VmCore>>,
    host: &mut dyn VmHost,
    mut lhs: Value,
    rhs: Value,
) -> Result<bool, VmError> {
    let (direct_host, coerce_lhs) = {
        let c = core_mut(core)?;
        if !is_object_like(&c.heap, rhs) {
            return Err(VmError::TypeError(
                "Cannot use 'in' operator to search in a non-object".into(),
            ));
        }
        if lhs.is_symbol() {
            (true, false)
        } else {
            let direct = rhs.is_node()
                || rhs.as_gc().is_some_and(|r| match c.heap.get(r) {
                    Some(GcKind::HostBridge(_)) => true,
                    Some(GcKind::Closure(_)) => c.vm.closure_host_bridge(r).is_some(),
                    _ => false,
                });
            (direct, !direct && needs_host_to_primitive(&c.heap, lhs))
        }
    };
    if direct_host {
        return with_temp_roots(core, &[lhs, rhs], |core| host.has_host_prop(core, rhs, lhs));
    }
    if coerce_lhs {
        let atom = value_to_atom_with_host(core, host, lhs, &[rhs])?;
        lhs = Value::from_atom(atom);
    }

    let fast = {
        let c = core_mut(core)?;
        if let Some(r) = rhs.as_gc() {
            match c.heap.get(r) {
                Some(GcKind::Object(_)) => {
                    let key = value_to_atom(&mut c.heap, lhs);
                    if c.heap.get_prop(r, key).is_some() {
                        Some(true)
                    } else {
                        None
                    }
                }
                Some(GcKind::Array(elems)) => {
                    if let Some(idx) = value_as_array_index(&c.heap, lhs) {
                        Some(elems.get(idx).is_some_and(|v| !v.is_hole()))
                    } else {
                        let key = value_to_atom(&mut c.heap, lhs);
                        if c.heap.interner.get(key) == "length" {
                            Some(true)
                        } else {
                            None
                        }
                    }
                }
                Some(GcKind::Closure(cl)) => {
                    if c.vm.closure_host_bridge(r).is_some() {
                        None
                    } else {
                        let props = cl.props;
                        let is_arrow = cl.is_arrow;
                        let key = value_to_atom(&mut c.heap, lhs);
                        let name = c.heap.interner.get(key);
                        if name == "length" || name == "name" || (!is_arrow && name == "prototype")
                        {
                            Some(true)
                        } else if let Some(p_ref) = props {
                            if c.heap.get_prop(p_ref, key).is_some() {
                                Some(true)
                            } else {
                                None
                            }
                        } else {
                            None
                        }
                    }
                }
                _ => None,
            }
        } else {
            None
        }
    };
    if let Some(found) = fast {
        return Ok(found);
    }
    with_temp_roots(core, &[lhs, rhs], |core| host.has_host_prop(core, rhs, lhs))
}

#[allow(clippy::too_many_arguments)]
fn exec_get_prop_ic(
    core: &mut Option<Box<VmCore>>,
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
        let c = core_mut(core)?;
        return Err(VmError::TypeError(format!(
            "Cannot read properties of {} (reading '{}')",
            if obj.is_null() { "null" } else { "undefined" },
            c.heap.interner.get(key)
        )));
    }

    let fast = {
        let c = core_mut(core)?;
        if let Some(obj_ref) = obj.as_gc() {
            match c.heap.get(obj_ref) {
                Some(GcKind::Object(_)) => {
                    if let Some(chunk) = c.pool.get_mut(chunk_id) {
                        if let Some(ic) = chunk.get_ics.get_mut(ic_idx as usize) {
                            ic.get(&c.heap, obj_ref, key)
                        } else {
                            c.heap.get_prop(obj_ref, key)
                        }
                    } else {
                        c.heap.get_prop(obj_ref, key)
                    }
                }
                Some(GcKind::Array(elems)) => {
                    if c.heap.interner.get(key) == "length" {
                        Some(Value::from_number(elems.len() as f64))
                    } else {
                        None
                    }
                }
                Some(GcKind::String(s)) => {
                    if c.heap.interner.get(key) == "length" {
                        Some(Value::from_number(utf16_len(s) as f64))
                    } else {
                        None
                    }
                }
                Some(GcKind::Closure(cl)) => {
                    if c.vm.closure_host_bridge(obj_ref).is_some() {
                        None
                    } else {
                        let arity = cl.arity;
                        let name = cl.name;
                        let props = cl.props;
                        let is_arrow = cl.is_arrow;
                        let special = if key == c.heap.atoms.length {
                            1u8
                        } else if key == c.heap.atoms.name {
                            2u8
                        } else if !is_arrow && key == c.heap.atoms.prototype {
                            3u8
                        } else {
                            0u8
                        };
                        match special {
                            1 => Some(Value::from_i32(arity as i32)),
                            2 => Some(if name.is_valid() {
                                Value::from_atom(name)
                            } else {
                                Value::from_atom(c.heap.atoms.empty)
                            }),
                            3 => Some(ensure_closure_prototype(&mut c.heap, obj_ref)),
                            _ => props.and_then(|p_ref| c.heap.get_prop(p_ref, key)),
                        }
                    }
                }
                Some(GcKind::Map(m)) => {
                    if key == c.heap.atoms.size {
                        Some(Value::from_number(m.len() as f64))
                    } else {
                        None
                    }
                }
                Some(GcKind::Set(s)) => {
                    if key == c.heap.atoms.size {
                        Some(Value::from_number(s.len() as f64))
                    } else {
                        None
                    }
                }
                _ => None,
            }
        } else if let Some(atom) = obj.as_atom() {
            if key == c.heap.atoms.length {
                let len = utf16_len(c.heap.interner.get(atom));
                Some(Value::from_number(len as f64))
            } else {
                None
            }
        } else {
            None
        }
    };

    if let Some(val) = fast {
        return Ok(val);
    }
    with_temp_roots(core, &[obj], |core| host.get_host_prop(core, obj, key))
}

fn resolve_method_ic(
    core: &mut Option<Box<VmCore>>,
    host: &mut dyn VmHost,
    chunk_id: u32,
    ic_idx: u16,
    key: AtomId,
    receiver: Value,
) -> Result<Value, VmError> {
    let fast = {
        let c = core_mut(core)?;
        if let Some(obj_ref) = receiver.as_gc() {
            match c.heap.get(obj_ref) {
                Some(GcKind::Object(_)) => {
                    if let Some(chunk) = c.pool.get_mut(chunk_id) {
                        if let Some(ic) = chunk.call_ics.get_mut(ic_idx as usize) {
                            ic.lookup(&c.heap, obj_ref, key)
                        } else {
                            c.heap.get_prop(obj_ref, key)
                        }
                    } else {
                        c.heap.get_prop(obj_ref, key)
                    }
                }
                Some(GcKind::Closure(cl)) => {
                    if c.vm.closure_host_bridge(obj_ref).is_some() {
                        None
                    } else {
                        cl.props.and_then(|p_ref| c.heap.get_prop(p_ref, key))
                    }
                }
                _ => None,
            }
        } else {
            None
        }
    };
    if let Some(val) = fast {
        return Ok(val);
    }
    with_temp_roots(core, &[receiver], |core| {
        host.get_host_prop(core, receiver, key)
    })
}

#[allow(clippy::too_many_arguments)]
fn exec_set_prop_ic(
    core: &mut Option<Box<VmCore>>,
    host: &mut dyn VmHost,
    chunk_id: u32,
    ic_idx: u16,
    key: AtomId,
    obj: Value,
    val: Value,
    is_strict: bool,
) -> Result<(), VmError> {
    if obj.is_nullish() {
        let c = core_mut(core)?;
        return Err(VmError::TypeError(format!(
            "Cannot set properties of {} (setting '{}')",
            if obj.is_null() { "null" } else { "undefined" },
            c.heap.interner.get(key)
        )));
    }

    enum SetPropAction {
        Done,
        ArrayLength(GcRef),
        HostProp,
    }

    let action = {
        let c = core_mut(core)?;
        if let Some(obj_ref) = obj.as_gc() {
            match c.heap.get(obj_ref) {
                Some(GcKind::Object(_)) => {
                    if c.heap.interner.get(key) == "__proto__" {
                        if try_set_object_proto(&mut c.heap, obj_ref, val)? {
                            SetPropAction::Done
                        } else {
                            SetPropAction::HostProp
                        }
                    } else if has_host_proto(&c.heap, obj_ref)
                        && !has_own_prop(&c.heap, obj_ref, key)
                    {
                        SetPropAction::HostProp
                    } else {
                        let ok = if let Some(chunk) = c.pool.get_mut(chunk_id) {
                            if let Some(ic) = chunk.set_ics.get_mut(ic_idx as usize) {
                                ic.set(&mut c.heap, obj_ref, key, val)
                            } else {
                                c.heap.set_prop_detailed(obj_ref, key, val).0
                            }
                        } else {
                            c.heap.set_prop_detailed(obj_ref, key, val).0
                        };
                        if !ok && is_strict {
                            return Err(VmError::TypeError(format!(
                                "Cannot assign to read-only or non-extensible property '{}'",
                                c.heap.interner.get(key)
                            )));
                        }
                        SetPropAction::Done
                    }
                }
                Some(GcKind::Array(_)) => {
                    if c.heap.interner.get(key) == "length" {
                        SetPropAction::ArrayLength(obj_ref)
                    } else {
                        SetPropAction::HostProp
                    }
                }
                Some(GcKind::Closure(cl)) => {
                    if c.vm.closure_host_bridge(obj_ref).is_some() {
                        SetPropAction::HostProp
                    } else {
                        let existing_props = cl.props;
                        let props_ref = match existing_props {
                            Some(p) => p,
                            None => {
                                let p = c.heap.alloc_object(None);
                                if let Some(GcKind::Closure(cl_mut)) = c.heap.get_mut(obj_ref) {
                                    cl_mut.props = Some(p);
                                }
                                p
                            }
                        };
                        let ok = c.heap.set_prop_detailed(props_ref, key, val).0;
                        if !ok && is_strict {
                            return Err(VmError::TypeError(format!(
                                "Cannot assign to property '{}'",
                                c.heap.interner.get(key)
                            )));
                        }
                        SetPropAction::Done
                    }
                }
                _ => SetPropAction::HostProp,
            }
        } else if obj.is_node() {
            SetPropAction::HostProp
        } else if is_strict {
            return Err(VmError::TypeError(format!(
                "Cannot create property '{}' on primitive",
                c.heap.interner.get(key)
            )));
        } else {
            SetPropAction::HostProp
        }
    };

    match action {
        SetPropAction::Done => Ok(()),
        SetPropAction::ArrayLength(arr_ref) => set_array_length(core, host, arr_ref, val),
        SetPropAction::HostProp => with_temp_roots(core, &[obj, val], |core| {
            host.set_host_prop(core, obj, key, val)
        }),
    }
}

fn set_array_length(
    core: &mut Option<Box<VmCore>>,
    host: &mut dyn VmHost,
    arr_ref: GcRef,
    val: Value,
) -> Result<(), VmError> {
    let n = to_number_with_host(core, host, val, &[Value::from_gc(arr_ref)])?;
    if !n.is_finite() || n < 0.0 || n.fract() != 0.0 || n > u32::MAX as f64 {
        return Err(VmError::RangeError("Invalid array length".into()));
    }
    let new_len = n as usize;
    if new_len > MAX_ARRAY_AUTO_EXTEND {
        return Err(VmError::RangeError("Invalid array length".into()));
    }
    let c = core_mut(core)?;
    if let Some(GcKind::Array(elems)) = c.heap.get_mut(arr_ref) {
        elems.resize(new_len, Value::UNDEFINED);
    }
    Ok(())
}

fn exec_get_elem(
    core: &mut Option<Box<VmCore>>,
    host: &mut dyn VmHost,
    obj: Value,
    mut key: Value,
) -> Result<Value, VmError> {
    if obj.is_nullish() {
        return Err(VmError::TypeError(format!(
            "Cannot read properties of {}",
            if obj.is_null() { "null" } else { "undefined" }
        )));
    }

    if key.is_symbol() {
        return with_temp_roots(core, &[obj, key], |core| host.get_host_elem(core, obj, key));
    }

    let (direct_host_elem, coerce_key) = {
        let c = core_mut(core)?;
        let direct = obj.is_node()
            || obj.as_gc().is_some_and(|obj_ref| match c.heap.get(obj_ref) {
                Some(GcKind::HostBridge(_)) => true,
                Some(GcKind::Closure(_)) => c.vm.closure_host_bridge(obj_ref).is_some(),
                _ => false,
            });
        (direct, !direct && needs_host_to_primitive(&c.heap, key))
    };
    if direct_host_elem {
        return with_temp_roots(core, &[obj, key], |core| host.get_host_elem(core, obj, key));
    }
    if coerce_key {
        let atom = value_to_atom_with_host(core, host, key, &[obj])?;
        key = Value::from_atom(atom);
    }

    enum GetElemAction {
        Value(Value),
        HostProp(AtomId),
        HostElem,
    }

    let action = {
        let c = core_mut(core)?;
        if let Some(obj_ref) = obj.as_gc() {
            match c.heap.get(obj_ref) {
                Some(GcKind::Array(elems)) => {
                    if let Some(idx) = key.as_i32() {
                        if idx >= 0 {
                            let v = elems.get(idx as usize).copied().unwrap_or(Value::UNDEFINED);
                            GetElemAction::Value(if v.is_hole() { Value::UNDEFINED } else { v })
                        } else {
                            GetElemAction::HostProp(value_to_atom(&mut c.heap, key))
                        }
                    } else if let Some(idx) = value_as_array_index(&c.heap, key) {
                        let v = elems.get(idx).copied().unwrap_or(Value::UNDEFINED);
                        GetElemAction::Value(if v.is_hole() { Value::UNDEFINED } else { v })
                    } else {
                        let atom = value_to_atom(&mut c.heap, key);
                        if c.heap.interner.get(atom) == "length" {
                            if let Some(GcKind::Array(elems)) = c.heap.get(obj_ref) {
                                GetElemAction::Value(Value::from_number(elems.len() as f64))
                            } else {
                                GetElemAction::HostProp(atom)
                            }
                        } else {
                            GetElemAction::HostProp(atom)
                        }
                    }
                }
                Some(GcKind::Object(_)) => {
                    let atom = value_to_atom(&mut c.heap, key);
                    if let Some(val) = c.heap.get_prop(obj_ref, atom) {
                        GetElemAction::Value(val)
                    } else {
                        GetElemAction::HostProp(atom)
                    }
                }
                Some(GcKind::String(s)) => {
                    if let Some(idx) = value_as_array_index(&c.heap, key) {
                        let owned = s.to_owned();
                        GetElemAction::Value(utf16_char_at(&mut c.heap, &owned, idx))
                    } else {
                        let atom = value_to_atom(&mut c.heap, key);
                        if c.heap.interner.get(atom) == "length" {
                            if let Some(GcKind::String(s)) = c.heap.get(obj_ref) {
                                GetElemAction::Value(Value::from_number(utf16_len(s) as f64))
                            } else {
                                GetElemAction::HostProp(atom)
                            }
                        } else {
                            GetElemAction::HostProp(atom)
                        }
                    }
                }
                Some(GcKind::Closure(cl)) => {
                    if c.vm.closure_host_bridge(obj_ref).is_some() {
                        GetElemAction::HostElem
                    } else {
                        let arity = cl.arity;
                        let name = cl.name;
                        let props = cl.props;
                        let is_arrow = cl.is_arrow;
                        let atom = value_to_atom(&mut c.heap, key);
                        let special = match c.heap.interner.get(atom) {
                            "length" => 1u8,
                            "name" => 2u8,
                            "prototype" if !is_arrow => 3u8,
                            _ => 0u8,
                        };
                        match special {
                            1 => GetElemAction::Value(Value::from_i32(arity as i32)),
                            2 => GetElemAction::Value(if name.is_valid() {
                                Value::from_atom(name)
                            } else {
                                Value::from_atom(c.heap.interner.intern(""))
                            }),
                            3 => GetElemAction::Value(ensure_closure_prototype(
                                &mut c.heap,
                                obj_ref,
                            )),
                            _ => {
                                if let Some(val) = props.and_then(|p| c.heap.get_prop(p, atom)) {
                                    GetElemAction::Value(val)
                                } else {
                                    GetElemAction::HostProp(atom)
                                }
                            }
                        }
                    }
                }
                Some(GcKind::HostBridge(_)) => GetElemAction::HostElem,
                _ => GetElemAction::HostProp(value_to_atom(&mut c.heap, key)),
            }
        } else if let Some(str_atom) = obj.as_atom() {
            if let Some(idx) = value_as_array_index(&c.heap, key) {
                let owned = c.heap.interner.get(str_atom).to_owned();
                GetElemAction::Value(utf16_char_at(&mut c.heap, &owned, idx))
            } else {
                let atom = value_to_atom(&mut c.heap, key);
                if c.heap.interner.get(atom) == "length" {
                    let len = utf16_len(c.heap.interner.get(str_atom));
                    GetElemAction::Value(Value::from_number(len as f64))
                } else {
                    GetElemAction::HostProp(atom)
                }
            }
        } else if obj.is_node() {
            GetElemAction::HostElem
        } else {
            GetElemAction::HostProp(value_to_atom(&mut c.heap, key))
        }
    };

    match action {
        GetElemAction::Value(v) => Ok(v),
        GetElemAction::HostProp(atom) => {
            with_temp_roots(core, &[obj], |core| host.get_host_prop(core, obj, atom))
        }
        GetElemAction::HostElem => {
            with_temp_roots(core, &[obj, key], |core| host.get_host_elem(core, obj, key))
        }
    }
}

fn exec_set_elem(
    core: &mut Option<Box<VmCore>>,
    host: &mut dyn VmHost,
    obj: Value,
    mut key: Value,
    val: Value,
    is_strict: bool,
) -> Result<(), VmError> {
    if obj.is_nullish() {
        return Err(VmError::TypeError(format!(
            "Cannot set properties of {}",
            if obj.is_null() { "null" } else { "undefined" }
        )));
    }

    if key.is_symbol() {
        return with_temp_roots(core, &[obj, key, val], |core| {
            host.set_host_elem(core, obj, key, val)
        });
    }

    let (direct_host_elem, coerce_key) = {
        let c = core_mut(core)?;
        let direct = obj.is_node()
            || obj.as_gc().is_some_and(|obj_ref| match c.heap.get(obj_ref) {
                Some(GcKind::HostBridge(_)) => true,
                Some(GcKind::Closure(_)) => c.vm.closure_host_bridge(obj_ref).is_some(),
                _ => false,
            });
        (direct, !direct && needs_host_to_primitive(&c.heap, key))
    };
    if direct_host_elem {
        return with_temp_roots(core, &[obj, key, val], |core| {
            host.set_host_elem(core, obj, key, val)
        });
    }
    if coerce_key {
        let atom = value_to_atom_with_host(core, host, key, &[obj, val])?;
        key = Value::from_atom(atom);
    }

    enum SetElemAction {
        Done,
        ArrayLength(GcRef),
        HostProp(AtomId),
        HostElem,
    }

    let action = {
        let c = core_mut(core)?;
        if let Some(obj_ref) = obj.as_gc() {
            match c.heap.get(obj_ref) {
                Some(GcKind::Array(_)) => {
                    if let Some(idx) = value_as_array_index(&c.heap, key) {
                        if idx >= MAX_ARRAY_AUTO_EXTEND {
                            return Err(VmError::RangeError("Invalid array length".into()));
                        }
                        if let Some(GcKind::Array(elems)) = c.heap.get_mut(obj_ref) {
                            if idx >= elems.len() {
                                elems.resize(idx + 1, Value::UNDEFINED);
                            }
                            elems[idx] = val;
                        }
                        SetElemAction::Done
                    } else {
                        let atom = value_to_atom(&mut c.heap, key);
                        if c.heap.interner.get(atom) == "length" {
                            SetElemAction::ArrayLength(obj_ref)
                        } else {
                            SetElemAction::HostProp(atom)
                        }
                    }
                }
                Some(GcKind::Object(_)) => {
                    let atom = value_to_atom(&mut c.heap, key);
                    if c.heap.interner.get(atom) == "__proto__" {
                        if try_set_object_proto(&mut c.heap, obj_ref, val)? {
                            SetElemAction::Done
                        } else {
                            SetElemAction::HostProp(atom)
                        }
                    } else if has_host_proto(&c.heap, obj_ref)
                        && !has_own_prop(&c.heap, obj_ref, atom)
                    {
                        SetElemAction::HostProp(atom)
                    } else {
                        let ok = c.heap.set_prop_detailed(obj_ref, atom, val).0;
                        if !ok && is_strict {
                            return Err(VmError::TypeError(format!(
                                "Cannot assign to read-only or non-extensible property '{}'",
                                c.heap.interner.get(atom)
                            )));
                        }
                        SetElemAction::Done
                    }
                }
                Some(GcKind::Closure(cl)) => {
                    if c.vm.closure_host_bridge(obj_ref).is_some() {
                        SetElemAction::HostElem
                    } else {
                        let existing_props = cl.props;
                        let atom = value_to_atom(&mut c.heap, key);
                        let props_ref = match existing_props {
                            Some(p) => p,
                            None => {
                                let p = c.heap.alloc_object(None);
                                if let Some(GcKind::Closure(cl_mut)) = c.heap.get_mut(obj_ref) {
                                    cl_mut.props = Some(p);
                                }
                                p
                            }
                        };
                        let ok = c.heap.set_prop_detailed(props_ref, atom, val).0;
                        if !ok && is_strict {
                            return Err(VmError::TypeError(format!(
                                "Cannot assign to property '{}'",
                                c.heap.interner.get(atom)
                            )));
                        }
                        SetElemAction::Done
                    }
                }
                Some(GcKind::HostBridge(_)) => SetElemAction::HostElem,
                _ => SetElemAction::HostProp(value_to_atom(&mut c.heap, key)),
            }
        } else if obj.is_node() {
            SetElemAction::HostElem
        } else if is_strict {
            return Err(VmError::TypeError(
                "Cannot create property on primitive".into(),
            ));
        } else {
            SetElemAction::HostProp(value_to_atom(&mut c.heap, key))
        }
    };

    match action {
        SetElemAction::Done => Ok(()),
        SetElemAction::ArrayLength(arr_ref) => set_array_length(core, host, arr_ref, val),
        SetElemAction::HostProp(atom) => with_temp_roots(core, &[obj, val], |core| {
            host.set_host_prop(core, obj, atom, val)
        }),
        SetElemAction::HostElem => with_temp_roots(core, &[obj, key, val], |core| {
            host.set_host_elem(core, obj, key, val)
        }),
    }
}

fn exec_delete_prop(
    core: &mut Option<Box<VmCore>>,
    host: &mut dyn VmHost,
    obj: Value,
    key: AtomId,
    is_strict: bool,
) -> Result<bool, VmError> {
    if obj.is_nullish() {
        return Err(VmError::TypeError(
            "Cannot convert undefined or null to object".into(),
        ));
    }
    let native = {
        let c = core_mut(core)?;
        if let Some(obj_ref) = obj.as_gc() {
            match c.heap.get(obj_ref) {
                Some(GcKind::Object(_)) => Some(c.heap.delete_prop(obj_ref, key)),
                Some(GcKind::Array(_)) => Some(c.heap.interner.get(key) != "length"),
                Some(GcKind::Closure(cl)) => {
                    if c.vm.closure_host_bridge(obj_ref).is_some() {
                        None
                    } else {
                        let props = cl.props;
                        let is_arrow = cl.is_arrow;
                        let (is_proto, is_len_or_name) = {
                            let key_str = c.heap.interner.get(key);
                            (
                                !is_arrow && key_str == "prototype",
                                matches!(key_str, "length" | "name"),
                            )
                        };
                        if is_proto {
                            Some(false)
                        } else {
                            match props {
                                Some(p_ref) => Some(c.heap.delete_prop(p_ref, key)),
                                None => Some(!is_len_or_name),
                            }
                        }
                    }
                }
                Some(GcKind::String(_)) => Some(c.heap.interner.get(key) != "length"),
                _ => None,
            }
        } else if obj.is_node() {
            None
        } else if obj.is_atom() {
            Some(c.heap.interner.get(key) != "length")
        } else {
            Some(true)
        }
    };
    let deleted = match native {
        Some(d) => d,
        None => with_temp_roots(core, &[obj], |core| {
            host.delete_host_prop(core, obj, Value::from_atom(key))
        })?,
    };
    if !deleted && is_strict {
        let c = core_mut(core)?;
        return Err(VmError::TypeError(format!(
            "Cannot delete property '{}'",
            c.heap.interner.get(key)
        )));
    }
    Ok(deleted)
}

fn exec_delete_elem(
    core: &mut Option<Box<VmCore>>,
    host: &mut dyn VmHost,
    obj: Value,
    mut key: Value,
    is_strict: bool,
) -> Result<bool, VmError> {
    if obj.is_nullish() {
        return Err(VmError::TypeError(
            "Cannot convert undefined or null to object".into(),
        ));
    }
    let deleted = if key.is_symbol() {
        with_temp_roots(core, &[obj, key], |core| {
            host.delete_host_prop(core, obj, key)
        })?
    } else {
        let (direct_host, coerce_key) = {
            let c = core_mut(core)?;
            let direct = obj.is_node()
                || obj.as_gc().is_some_and(|obj_ref| match c.heap.get(obj_ref) {
                    Some(GcKind::HostBridge(_)) => true,
                    Some(GcKind::Closure(_)) => c.vm.closure_host_bridge(obj_ref).is_some(),
                    _ => false,
                });
            (direct, !direct && needs_host_to_primitive(&c.heap, key))
        };
        if direct_host {
            with_temp_roots(core, &[obj, key], |core| {
                host.delete_host_prop(core, obj, key)
            })?
        } else {
            if coerce_key {
                let atom = value_to_atom_with_host(core, host, key, &[obj])?;
                key = Value::from_atom(atom);
            }
            let native = {
                let c = core_mut(core)?;
                if let Some(obj_ref) = obj.as_gc() {
                    match c.heap.get(obj_ref) {
                        Some(GcKind::Array(_)) => {
                            if let Some(idx) = value_as_array_index(&c.heap, key) {
                                if let Some(GcKind::Array(elems)) = c.heap.get_mut(obj_ref) {
                                    if idx < elems.len() {
                                        elems[idx] = Value::HOLE;
                                    }
                                }
                                Some(true)
                            } else {
                                let atom = value_to_atom(&mut c.heap, key);
                                if c.heap.interner.get(atom) == "length" {
                                    Some(false)
                                } else {
                                    None
                                }
                            }
                        }
                        Some(GcKind::Object(_)) => {
                            let atom = value_to_atom(&mut c.heap, key);
                            Some(c.heap.delete_prop(obj_ref, atom))
                        }
                        Some(GcKind::Closure(cl)) => {
                            if c.vm.closure_host_bridge(obj_ref).is_some() {
                                None
                            } else {
                                let props = cl.props;
                                let is_arrow = cl.is_arrow;
                                let atom = value_to_atom(&mut c.heap, key);
                                let (is_proto, is_len_or_name) = {
                                    let key_str = c.heap.interner.get(atom);
                                    (
                                        !is_arrow && key_str == "prototype",
                                        matches!(key_str, "length" | "name"),
                                    )
                                };
                                if is_proto {
                                    Some(false)
                                } else {
                                    match props {
                                        Some(p_ref) => Some(c.heap.delete_prop(p_ref, atom)),
                                        None => Some(!is_len_or_name),
                                    }
                                }
                            }
                        }
                        Some(GcKind::String(_)) => Some(true),
                        _ => None,
                    }
                } else if obj.is_node() {
                    None
                } else {
                    Some(true)
                }
            };
            match native {
                Some(d) => d,
                None => with_temp_roots(core, &[obj, key], |core| {
                    host.delete_host_prop(core, obj, key)
                })?,
            }
        }
    };
    if !deleted && is_strict {
        return Err(VmError::TypeError("Cannot delete property".into()));
    }
    Ok(deleted)
}

#[inline]
fn alloc_arguments_object(heap: &mut GcHeap, args: &[Value]) -> Value {
    let obj_ref = heap.alloc_object(None);
    if let Some(obj) = heap.get_object_mut(obj_ref) {
        obj.flags |= OBJ_FLAG_IS_ARGUMENTS;
    }
    let len_key = heap.atoms.length;
    for (i, &arg) in args.iter().enumerate() {
        let key_str = i.to_string();
        let key_atom = heap.interner.intern(&key_str);
        heap.set_prop_with_meta(obj_ref, key_atom, arg);
    }
    heap.set_prop_detailed_attrs(
        obj_ref,
        len_key,
        Value::from_number(args.len() as f64),
        PROP_WRITABLE | PROP_CONFIGURABLE,
    );
    Value::from_gc(obj_ref)
}

#[inline]
fn to_int_or_inf_clamped(heap: &GcHeap, val: Value, default: f64) -> Option<f64> {
    if val.is_undefined() {
        return Some(default);
    }
    if needs_host_to_primitive(heap, val) {
        return None;
    }
    let n = to_number(heap, val).ok()?;
    if n.is_nan() || n == 0.0 {
        Some(0.0)
    } else {
        Some(n.trunc())
    }
}

#[inline]
fn resolve_rel_index(raw: f64, len: usize) -> usize {
    let l = len as f64;
    if raw < 0.0 {
        (l + raw).max(0.0) as usize
    } else {
        raw.min(l) as usize
    }
}

fn try_fast_array_or_string_method(
    core: &mut Option<Box<VmCore>>,
    host: &mut dyn VmHost,
    receiver: Value,
    caller_this: Value,
    key: AtomId,
    call_base: usize,
) -> Result<Option<Value>, VmError> {
    // Check for VM-native Array methods.
    enum ArrayFastAction {
        Done(Value),
        Callback {
            kind: u8, // 0 = forEach, 1 = map, 2 = filter
            arr_ref: GcRef,
            cl_ref: GcRef,
            cl_chunk_id: u32,
            cl_is_arrow: bool,
            this_arg: Value,
            len: usize,
        },
        None,
    }

    let arr_action = {
        let c = core_mut(core)?;
        let atoms = c.heap.atoms;
        if let Some(arr_ref) = receiver.as_gc() {
            if matches!(c.heap.get(arr_ref), Some(GcKind::Array(_))) {
                let argc = c.vm.stack.len().saturating_sub(call_base + 1);
                if key == atoms.push {
                    let new_len = {
                        let args_slice = &c.vm.stack[call_base + 1..];
                        if let Some(GcKind::Array(elems)) = c.heap.get_mut(arr_ref) {
                            elems.extend_from_slice(args_slice);
                            elems.len()
                        } else {
                            0
                        }
                    };
                    ArrayFastAction::Done(Value::from_number(new_len as f64))
                } else if key == atoms.pop {
                    let popped = if let Some(GcKind::Array(elems)) = c.heap.get_mut(arr_ref) {
                        let v = elems.pop().unwrap_or(Value::UNDEFINED);
                        if v.is_hole() {
                            Value::UNDEFINED
                        } else {
                            v
                        }
                    } else {
                        Value::UNDEFINED
                    };
                    ArrayFastAction::Done(popped)
                } else if key == atoms.shift {
                    let first = if let Some(GcKind::Array(elems)) = c.heap.get_mut(arr_ref) {
                        if elems.is_empty() {
                            Value::UNDEFINED
                        } else {
                            let v = elems.remove(0);
                            if v.is_hole() {
                                Value::UNDEFINED
                            } else {
                                v
                            }
                        }
                    } else {
                        Value::UNDEFINED
                    };
                    ArrayFastAction::Done(first)
                } else if key == atoms.unshift {
                    let new_len = {
                        let args_slice = &c.vm.stack[call_base + 1..];
                        if let Some(GcKind::Array(elems)) = c.heap.get_mut(arr_ref) {
                            if !args_slice.is_empty() {
                                let old_len = elems.len();
                                elems.resize(old_len + args_slice.len(), Value::UNDEFINED);
                                elems.copy_within(0..old_len, args_slice.len());
                                elems[..args_slice.len()].copy_from_slice(args_slice);
                            }
                            elems.len()
                        } else {
                            0
                        }
                    };
                    ArrayFastAction::Done(Value::from_number(new_len as f64))
                } else if key == atoms.slice {
                    let arg0 = if argc >= 1 {
                        c.vm.stack[call_base + 1]
                    } else {
                        Value::UNDEFINED
                    };
                    let arg1 = if argc >= 2 {
                        c.vm.stack[call_base + 2]
                    } else {
                        Value::UNDEFINED
                    };
                    let slice_out = if let Some(GcKind::Array(elems)) = c.heap.get(arr_ref) {
                        let len = elems.len();
                        match (
                            to_int_or_inf_clamped(&c.heap, arg0, 0.0),
                            to_int_or_inf_clamped(&c.heap, arg1, len as f64),
                        ) {
                            (Some(s_raw), Some(e_raw)) => {
                                let s = resolve_rel_index(s_raw, len);
                                let e = resolve_rel_index(e_raw, len);
                                if e <= s {
                                    Some(Vec::new())
                                } else if elems[s..e].iter().any(|v| v.is_hole()) {
                                    None
                                } else {
                                    Some(elems[s..e].to_vec())
                                }
                            }
                            _ => None,
                        }
                    } else {
                        None
                    };
                    match slice_out {
                        Some(v) => ArrayFastAction::Done(Value::from_gc(c.heap.alloc_array(v))),
                        None => ArrayFastAction::None,
                    }
                } else if key == atoms.index_of || key == atoms.includes {
                    let is_includes = key == atoms.includes;
                    let search = if argc >= 1 {
                        c.vm.stack[call_base + 1]
                    } else {
                        Value::UNDEFINED
                    };
                    let from_arg = if argc >= 2 {
                        c.vm.stack[call_base + 2]
                    } else {
                        Value::UNDEFINED
                    };
                    let out = if let Some(GcKind::Array(elems)) = c.heap.get(arr_ref) {
                        let len = elems.len();
                        if let Some(f_raw) = to_int_or_inf_clamped(&c.heap, from_arg, 0.0) {
                            let start = if f_raw < 0.0 {
                                (len as f64 + f_raw).max(0.0) as usize
                            } else if f_raw >= len as f64 {
                                len
                            } else {
                                f_raw as usize
                            };
                            let mut found = None;
                            for (i, &el) in elems.iter().enumerate().skip(start) {
                                if is_includes {
                                    let effective = if el.is_hole() { Value::UNDEFINED } else { el };
                                    if effective.same_value_zero(search)
                                        || c.heap.eq_val_key(effective, search)
                                    {
                                        found = Some(i);
                                        break;
                                    }
                                } else if !el.is_hole() && strict_eq(&c.heap, el, search) {
                                    found = Some(i);
                                    break;
                                }
                            }
                            if is_includes {
                                Some(Value::from_bool(found.is_some()))
                            } else {
                                Some(Value::from_i32(found.map_or(-1, |i| i as i32)))
                            }
                        } else {
                            None
                        }
                    } else {
                        None
                    };
                    match out {
                        Some(v) => ArrayFastAction::Done(v),
                        None => ArrayFastAction::None,
                    }
                } else if key == atoms.join {
                    let sep_arg = if argc >= 1 {
                        c.vm.stack[call_base + 1]
                    } else {
                        Value::UNDEFINED
                    };
                    let joined = if sep_arg.is_undefined() || !needs_host_to_primitive(&c.heap, sep_arg)
                    {
                        let sep = if sep_arg.is_undefined() {
                            ",".to_string()
                        } else if sep_arg.is_null() {
                            "null".to_string()
                        } else {
                            value_to_string(&c.heap, sep_arg)
                        };
                        if let Some(GcKind::Array(elems)) = c.heap.get(arr_ref) {
                            let all_prim = elems.iter().all(|&el| {
                                el.is_undefined()
                                    || el.is_null()
                                    || el.is_hole()
                                    || el.is_bool()
                                    || el.is_number()
                                    || is_string(&c.heap, el)
                            });
                            if all_prim {
                                let mut buf = String::new();
                                for (i, &el) in elems.iter().enumerate() {
                                    if i > 0 {
                                        buf.push_str(&sep);
                                    }
                                    if el.is_undefined() || el.is_null() || el.is_hole() {
                                        continue;
                                    }
                                    if let Some(s) = c.heap.get_str(el) {
                                        buf.push_str(s);
                                    } else {
                                        buf.push_str(&value_to_string(&c.heap, el));
                                    }
                                }
                                Some(buf)
                            } else {
                                None
                            }
                        } else {
                            None
                        }
                    } else {
                        None
                    };
                    match joined {
                        Some(s) => ArrayFastAction::Done(alloc_concat_str(&mut c.heap, s)),
                        None => ArrayFastAction::None,
                    }
                } else if key == atoms.for_each || key == atoms.map || key == atoms.filter {
                    let kind = if key == atoms.for_each {
                        0u8
                    } else if key == atoms.map {
                        1u8
                    } else {
                        2u8
                    };
                    let cb = if argc >= 1 {
                        c.vm.stack[call_base + 1]
                    } else {
                        Value::UNDEFINED
                    };
                    let this_arg = if argc >= 2 {
                        c.vm.stack[call_base + 2]
                    } else {
                        Value::UNDEFINED
                    };
                    let has_holes = matches!(
                        c.heap.get(arr_ref),
                        Some(GcKind::Array(elems)) if elems.iter().any(|v| v.is_hole())
                    );
                    if !has_holes {
                        if let Some((cl_ref, cl_chunk_id, cl_is_arrow)) =
                            extract_closure(&c.heap, cb)
                        {
                            if c.vm.closure_host_bridge(cl_ref).is_none() {
                                let len = match c.heap.get(arr_ref) {
                                    Some(GcKind::Array(elems)) => elems.len(),
                                    _ => 0,
                                };
                                ArrayFastAction::Callback {
                                    kind,
                                    arr_ref,
                                    cl_ref,
                                    cl_chunk_id,
                                    cl_is_arrow,
                                    this_arg,
                                    len,
                                }
                            } else {
                                ArrayFastAction::None
                            }
                        } else {
                            ArrayFastAction::None
                        }
                    } else {
                        ArrayFastAction::None
                    }
                } else {
                    ArrayFastAction::None
                }
            } else {
                ArrayFastAction::None
            }
        } else {
            ArrayFastAction::None
        }
    };

    match arr_action {
        ArrayFastAction::Done(val) => return Ok(Some(val)),
        ArrayFastAction::Callback {
            kind,
            arr_ref,
            cl_ref,
            cl_chunk_id,
            cl_is_arrow,
            this_arg,
            len,
        } => {
            let result_ref = if kind == 1 || kind == 2 {
                Some(core_mut(core)?.heap.alloc_array(Vec::with_capacity(if kind == 1 {
                    len
                } else {
                    0
                })))
            } else {
                None
            };
            let mut roots = vec![
                Value::from_gc(arr_ref),
                Value::from_gc(cl_ref),
                this_arg,
            ];
            if cl_is_arrow && caller_this.is_gc() {
                roots.push(caller_this);
            }
            if let Some(rr) = result_ref {
                roots.push(Value::from_gc(rr));
            }
            let effective_this = if cl_is_arrow {
                caller_this
            } else {
                this_arg
            };
            let ret = with_temp_roots(core, &roots, |core| {
                for i in 0..len {
                    let elem_opt = {
                        let c = core_mut(core)?;
                        match c.heap.get(arr_ref) {
                            Some(GcKind::Array(elems)) => {
                                elems.get(i).copied().filter(|v| !v.is_hole())
                            }
                            _ => None,
                        }
                    };
                    let Some(elem) = elem_opt else {
                        continue;
                    };
                    let cb_ret = VmCore::invoke_closure_sync(
                        core,
                        host,
                        cl_ref,
                        cl_chunk_id,
                        effective_this,
                        &[elem, Value::from_number(i as f64), Value::from_gc(arr_ref)],
                    )?;
                    if let Some(rr) = result_ref {
                        let c = core_mut(core)?;
                        if kind == 1 {
                            if let Some(GcKind::Array(out)) = c.heap.get_mut(rr) {
                                out.push(cb_ret);
                            }
                        } else if is_truthy(&c.heap, cb_ret) {
                            if let Some(GcKind::Array(out)) = c.heap.get_mut(rr) {
                                out.push(elem);
                            }
                        }
                    }
                }
                Ok(result_ref.map_or(Value::UNDEFINED, Value::from_gc))
            })?;
            return Ok(Some(ret));
        }
        ArrayFastAction::None => {}
    }

    // Check for VM-native String methods (ASCII fast path for 100% exact UTF-16 semantics).
    let str_res = {
        let c = core_mut(core)?;
        let atoms = c.heap.atoms;
        let recv_str = c.heap.get_str(receiver).map(|s| s.to_owned());
        let Some(s) = recv_str else {
            return Ok(None);
        };
        let argc = c.vm.stack.len().saturating_sub(call_base + 1);
        let arg = |i: usize| -> Value {
            if argc > i {
                c.vm.stack[call_base + 1 + i]
            } else {
                Value::UNDEFINED
            }
        };

        if key == atoms.trim {
            Some(alloc_concat_str(&mut c.heap, s.trim().to_string()))
        } else if !s.is_ascii() {
            None
        } else if key == atoms.to_lower_case {
            Some(alloc_concat_str(&mut c.heap, s.to_ascii_lowercase()))
        } else if key == atoms.slice {
            let len = s.len();
            match (
                to_int_or_inf_clamped(&c.heap, arg(0), 0.0),
                to_int_or_inf_clamped(&c.heap, arg(1), len as f64),
            ) {
                (Some(s_raw), Some(e_raw)) => {
                    let st = resolve_rel_index(s_raw, len);
                    let en = resolve_rel_index(e_raw, len);
                    let out = if en <= st { "" } else { &s[st..en] };
                    Some(alloc_concat_str(&mut c.heap, out.to_string()))
                }
                _ => None,
            }
        } else if key == atoms.substring {
            let len = s.len();
            match (
                to_int_or_inf_clamped(&c.heap, arg(0), 0.0),
                to_int_or_inf_clamped(&c.heap, arg(1), len as f64),
            ) {
                (Some(s_raw), Some(e_raw)) => {
                    let a = s_raw.clamp(0.0, len as f64) as usize;
                    let b = e_raw.clamp(0.0, len as f64) as usize;
                    let (st, en) = if a <= b { (a, b) } else { (b, a) };
                    Some(alloc_concat_str(&mut c.heap, s[st..en].to_string()))
                }
                _ => None,
            }
        } else if key == atoms.char_code_at {
            match to_int_or_inf_clamped(&c.heap, arg(0), 0.0) {
                Some(idx_raw) => {
                    if idx_raw < 0.0 || idx_raw >= s.len() as f64 {
                        Some(Value::NAN)
                    } else {
                        Some(Value::from_i32(s.as_bytes()[idx_raw as usize] as i32))
                    }
                }
                None => None,
            }
        } else if key == atoms.char_at {
            match to_int_or_inf_clamped(&c.heap, arg(0), 0.0) {
                Some(idx_raw) => {
                    if idx_raw < 0.0 || idx_raw >= s.len() as f64 {
                        Some(Value::from_atom(atoms.empty))
                    } else {
                        let i = idx_raw as usize;
                        Some(alloc_concat_str(&mut c.heap, s[i..i + 1].to_string()))
                    }
                }
                None => None,
            }
        } else if key == atoms.index_of || key == atoms.starts_with || key == atoms.ends_with {
            let needle_val = arg(0);
            if needs_host_to_primitive(&c.heap, needle_val) {
                None
            } else {
                let needle = if let Some(ns) = c.heap.get_str(needle_val) {
                    ns.to_string()
                } else {
                    value_to_string(&c.heap, needle_val)
                };
                if !needle.is_ascii() {
                    None
                } else if key == atoms.index_of {
                    to_int_or_inf_clamped(&c.heap, arg(1), 0.0).map(|pos_raw| {
                        let pos = pos_raw.clamp(0.0, s.len() as f64) as usize;
                        let found = s[pos..].find(&needle).map_or(-1, |rel| (pos + rel) as i32);
                        Value::from_i32(found)
                    })
                } else if key == atoms.starts_with {
                    to_int_or_inf_clamped(&c.heap, arg(1), 0.0).map(|pos_raw| {
                        let pos = pos_raw.clamp(0.0, s.len() as f64) as usize;
                        Value::from_bool(s[pos..].starts_with(&needle))
                    })
                } else {
                    to_int_or_inf_clamped(&c.heap, arg(1), s.len() as f64).map(|end_raw| {
                        let end = end_raw.clamp(0.0, s.len() as f64) as usize;
                        Value::from_bool(s[..end].ends_with(&needle))
                    })
                }
            }
        } else if key == atoms.split {
            let sep_val = arg(0);
            let lim_val = arg(1);
            if sep_val.is_undefined() {
                let v = alloc_concat_str(&mut c.heap, s);
                Some(Value::from_gc(c.heap.alloc_array(vec![v])))
            } else if is_string(&c.heap, sep_val)
                && (lim_val.is_undefined() || !needs_host_to_primitive(&c.heap, lim_val))
            {
                let sep = c.heap.get_str(sep_val).unwrap_or("").to_string();
                let limit = if lim_val.is_undefined() {
                    usize::MAX
                } else {
                    to_int_or_inf_clamped(&c.heap, lim_val, 0.0)
                        .map(|n| n.max(0.0) as u32 as usize)
                        .unwrap_or(0)
                };
                if limit == 0 {
                    Some(Value::from_gc(c.heap.alloc_array(Vec::new())))
                } else if !sep.is_ascii() {
                    None
                } else {
                    let mut parts = Vec::new();
                    if sep.is_empty() {
                        for b in s.bytes().take(limit) {
                            parts.push(alloc_concat_str(
                                &mut c.heap,
                                (b as char).to_string(),
                            ));
                        }
                    } else {
                        for part in s.split(&sep).take(limit) {
                            parts.push(alloc_concat_str(&mut c.heap, part.to_string()));
                        }
                    }
                    Some(Value::from_gc(c.heap.alloc_array(parts)))
                }
            } else {
                None
            }
        } else {
            None
        }
    };
    Ok(str_res)
}

#[repr(C)]
#[derive(Clone, Copy)]
struct HostFatPtr {
    data: *mut c_void,
    vtable: *mut c_void,
}

#[inline]
unsafe fn host_from_jit_ctx<'a>(ctx: *mut JitRuntimeCtx) -> &'a mut dyn VmHost {
    let raw: *mut dyn VmHost = std::mem::transmute(HostFatPtr {
        data: (*ctx).host_data,
        vtable: (*ctx).host_vtable,
    });
    &mut *raw
}

#[inline]
unsafe fn core_from_jit_ctx<'a>(ctx: *mut JitRuntimeCtx) -> &'a mut Option<Box<VmCore>> {
    &mut *((*ctx).core.cast::<Option<Box<VmCore>>>())
}

#[inline]
unsafe fn jit_fail(ctx: *mut JitRuntimeCtx, core: &mut Option<Box<VmCore>>, err: VmError) -> u64 {
    (*ctx).error_flag = 1;
    if let Some(c) = core.as_deref_mut() {
        c.vm.jit_pending_error = Some(err);
    }
    JIT_ERR_SENTINEL
}

impl VmCore {
    #[allow(clippy::too_many_arguments)]
    fn invoke_closure_sync(
        core: &mut Option<Box<Self>>,
        host: &mut dyn VmHost,
        cl_ref: GcRef,
        cl_chunk_id: u32,
        this_val: Value,
        args: &[Value],
    ) -> Result<Value, VmError> {
        let (entry_frame_depth, entry_stack_len, entry_try_len, entry_temp_roots_len) = {
            let c = core_mut(core)?;
            let efd = c.vm.frames.len();
            let esl = c.vm.stack.len();
            let etl = c.vm.try_stack.len();
            let etrl = c.vm.temp_roots.len();
            c.vm.push_closure_call_slice(
                &mut c.heap,
                &mut c.pool,
                host,
                cl_ref,
                cl_chunk_id,
                this_val,
                esl,
                args,
                None,
            )?;
            if c.vm.frames.len() == efd {
                let ret = c.vm.stack.pop().unwrap_or(Value::UNDEFINED);
                c.vm.stack.truncate(esl);
                return Ok(ret);
            }
            (efd, esl, etl, etrl)
        };
        Self::run_loop(
            core,
            host,
            entry_frame_depth,
            entry_stack_len,
            entry_try_len,
            entry_temp_roots_len,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn try_run_jit_ctx(
        core: &mut Option<Box<Self>>,
        host: &mut dyn VmHost,
        chunk_id: u32,
        arity: usize,
        is_strict: bool,
        closure: Option<GcRef>,
        host_env: u32,
        this_val: Value,
        args: &[Value],
    ) -> Result<Option<Value>, VmError> {
        let (handle, empty_atom_bits) = {
            let c = core_mut(core)?;
            if c.vm.frames.len() + c.vm.jit_frames.len() >= MAX_VM_FRAMES {
                return Err(VmError::RangeError(
                    "Maximum call stack size exceeded".into(),
                ));
            }
            let empty_bits = Value::from_atom(c.heap.atoms.empty).raw_bits();
            let Some(handle) = c
                .vm
                .jit_cache
                .get_or_compile_slot(&c.pool, chunk_id, &mut c.vm.jit_compiled_chunks)
            else {
                return Ok(None);
            };
            (handle, empty_bits)
        };

        let (entry_ctx, jit_locals_n, consts_ptr, has_side_effects) = match handle {
            JitCompiledHandle::Pure(entry_fn, jit_locals_n, consts_ptr) => {
                let c = core_mut(core)?;
                let copy_n = args.len().min(arity).min(jit_locals_n);
                c.vm.jit_locals.clear();
                c.vm.jit_locals
                    .extend(args[..copy_n].iter().map(|v| v.raw_bits()));
                c.vm.jit_locals
                    .resize(jit_locals_n, Value::UNDEFINED.raw_bits());
                return c.vm.run_jit_prepared(entry_fn, consts_ptr, host);
            }
            JitCompiledHandle::Ctx(entry_ctx, jit_locals_n, consts_ptr, has_side_effects) => {
                let c = core_mut(core)?;
                if c.vm.jit_frames.len() >= MAX_JIT_CALL_DEPTH {
                    return Ok(None);
                }
                (entry_ctx, jit_locals_n, consts_ptr, has_side_effects)
            }
        };

        let (mut locals, restore_locals) = {
            let c = core_mut(core)?;
            let copy_n = args.len().min(arity).min(jit_locals_n);
            if c.vm.jit_frames.is_empty() {
                let mut buf = std::mem::take(&mut c.vm.jit_locals);
                buf.clear();
                buf.extend(args[..copy_n].iter().map(|v| v.raw_bits()));
                buf.resize(jit_locals_n, Value::UNDEFINED.raw_bits());
                (buf, true)
            } else {
                let mut buf = vec![Value::UNDEFINED.raw_bits(); jit_locals_n];
                for (slot, arg) in buf[..copy_n].iter_mut().zip(args[..copy_n].iter()) {
                    *slot = arg.raw_bits();
                }
                (buf, false)
            }
        };
        let mut budget = JIT_CTX_STEP_BUDGET;
        let host_fat: HostFatPtr = unsafe { std::mem::transmute(host as *mut dyn VmHost) };
        let core_ptr = (core as *mut Option<Box<Self>>).cast::<c_void>();

        let mut ctx = JitRuntimeCtx {
            core: core_ptr,
            host_data: host_fat.data,
            host_vtable: host_fat.vtable,
            locals: locals.as_mut_ptr(),
            consts: consts_ptr,
            step_budget: &mut budget,
            stack_base: std::ptr::null_mut(),
            sp_val: std::ptr::null_mut(),
            this_val: this_val.raw_bits(),
            empty_atom_bits,
            closure_ref: closure.map_or(GcRef::INVALID.0, |r| r.0),
            chunk_id,
            host_env,
            is_strict: u8::from(is_strict),
            error_flag: 0,
            _pad: 0,
            tramp_get_prop_ic: jit_tramp_get_prop_ic,
            tramp_get_prop_opt_ic: jit_tramp_get_prop_opt_ic,
            tramp_set_prop_ic: jit_tramp_set_prop_ic,
            tramp_get_elem: jit_tramp_get_elem,
            tramp_set_elem: jit_tramp_set_elem,
            tramp_load_upvalue: jit_tramp_load_upvalue,
            tramp_store_upvalue: jit_tramp_store_upvalue,
            tramp_load_global: jit_tramp_load_global,
            tramp_store_global: jit_tramp_store_global,
            tramp_call: jit_tramp_call,
            tramp_call_method_ic: jit_tramp_call_method_ic,
            tramp_new_object: jit_tramp_new_object,
            tramp_new_array: jit_tramp_new_array,
            tramp_create_closure: jit_tramp_create_closure,
            tramp_add_slow: jit_tramp_add_slow,
            tramp_num_op: jit_tramp_num_op,
            tramp_rel_slow: jit_tramp_rel_slow,
            tramp_is_truthy_gc: jit_tramp_is_truthy_gc,
            tramp_typeof: jit_tramp_typeof,
            tramp_loop_safepoint: jit_tramp_loop_safepoint,
        };

        struct RawPopGuard(*mut Option<Box<VmCore>>);
        impl Drop for RawPopGuard {
            fn drop(&mut self) {
                unsafe {
                    if let Some(c) = (*self.0).as_deref_mut() {
                        c.vm.jit_frames.pop();
                    }
                }
            }
        }

        let ctx_ptr = &mut ctx as *mut JitRuntimeCtx;
        unsafe {
            if let Some(c) = (*core_ptr.cast::<Option<Box<Self>>>()).as_deref_mut() {
                c.vm.jit_frames.push(JitFrameRoots {
                    ctx_ptr,
                    locals_ptr: locals.as_mut_ptr(),
                    locals_len: locals.len(),
                    this_val: this_val.raw_bits(),
                    closure,
                });
            }
        }
        let _pop_guard = RawPopGuard(core_ptr.cast::<Option<Box<Self>>>());

        let ret_bits = unsafe { entry_ctx(ctx_ptr) };
        drop(_pop_guard);

        let steps_used = JIT_CTX_STEP_BUDGET.saturating_sub(budget).max(1);
        let c = core_mut(core)?;
        if restore_locals
            && c.vm.jit_frames.is_empty()
            && locals.capacity() >= c.vm.jit_locals.capacity()
        {
            c.vm.jit_locals = locals;
        }
        c.vm.step_count = c.vm.step_count.wrapping_add(steps_used);
        let budget_charge = c
            .vm
            .pending_budget_steps
            .saturating_add(steps_used as usize);
        c.vm.pending_budget_steps = 0;

        if ctx.error_flag != 0 || ret_bits == JIT_ERR_SENTINEL {
            let err = c
                .vm
                .jit_pending_error
                .take()
                .unwrap_or_else(|| VmError::Internal("JIT trampoline error".into()));
            return Err(err);
        }

        if ret_bits == JIT_DEOPT_SENTINEL {
            if has_side_effects {
                return Err(VmError::Internal(
                    "Unexpected JIT deopt on side-effecting chunk".into(),
                ));
            }
            c.vm.jit_deopts = c.vm.jit_deopts.saturating_add(1);
            host.check_budget(budget_charge)?;
            return Ok(None);
        }

        host.check_budget(budget_charge)?;
        c.vm.jit_executions = c.vm.jit_executions.saturating_add(1);
        Ok(Some(jit_x64::value_from_bits(ret_bits)))
    }
}

unsafe extern "win64" fn jit_tramp_get_prop_ic(
    ctx: *mut JitRuntimeCtx,
    packed: u64,
    obj_bits: u64,
) -> u64 {
    let core = core_from_jit_ctx(ctx);
    let host = host_from_jit_ctx(ctx);
    let atom = AtomId(packed as u32);
    let ic_idx = (packed >> 32) as u16;
    let obj = jit_x64::value_from_bits(obj_bits);
    match exec_get_prop_ic(core, host, (*ctx).chunk_id, ic_idx, atom, obj, false) {
        Ok(v) => v.raw_bits(),
        Err(e) => jit_fail(ctx, core, e),
    }
}

unsafe extern "win64" fn jit_tramp_get_prop_opt_ic(
    ctx: *mut JitRuntimeCtx,
    packed: u64,
    obj_bits: u64,
) -> u64 {
    let core = core_from_jit_ctx(ctx);
    let host = host_from_jit_ctx(ctx);
    let atom = AtomId(packed as u32);
    let ic_idx = (packed >> 32) as u16;
    let obj = jit_x64::value_from_bits(obj_bits);
    match exec_get_prop_ic(core, host, (*ctx).chunk_id, ic_idx, atom, obj, true) {
        Ok(v) => v.raw_bits(),
        Err(e) => jit_fail(ctx, core, e),
    }
}

unsafe extern "win64" fn jit_tramp_set_prop_ic(
    ctx: *mut JitRuntimeCtx,
    packed: u64,
    obj_bits: u64,
    val_bits: u64,
) -> u64 {
    let core = core_from_jit_ctx(ctx);
    let host = host_from_jit_ctx(ctx);
    let atom = AtomId(packed as u32);
    let ic_idx = (packed >> 32) as u16;
    let obj = jit_x64::value_from_bits(obj_bits);
    let val = jit_x64::value_from_bits(val_bits);
    match exec_set_prop_ic(
        core,
        host,
        (*ctx).chunk_id,
        ic_idx,
        atom,
        obj,
        val,
        (*ctx).is_strict != 0,
    ) {
        Ok(()) => val_bits,
        Err(e) => jit_fail(ctx, core, e),
    }
}

unsafe extern "win64" fn jit_tramp_get_elem(
    ctx: *mut JitRuntimeCtx,
    obj_bits: u64,
    key_bits: u64,
) -> u64 {
    let core = core_from_jit_ctx(ctx);
    let host = host_from_jit_ctx(ctx);
    let obj = jit_x64::value_from_bits(obj_bits);
    let key = jit_x64::value_from_bits(key_bits);
    match exec_get_elem(core, host, obj, key) {
        Ok(v) => v.raw_bits(),
        Err(e) => jit_fail(ctx, core, e),
    }
}

unsafe extern "win64" fn jit_tramp_set_elem(
    ctx: *mut JitRuntimeCtx,
    obj_bits: u64,
    key_bits: u64,
    val_bits: u64,
) -> u64 {
    let core = core_from_jit_ctx(ctx);
    let host = host_from_jit_ctx(ctx);
    let obj = jit_x64::value_from_bits(obj_bits);
    let key = jit_x64::value_from_bits(key_bits);
    let val = jit_x64::value_from_bits(val_bits);
    match exec_set_elem(core, host, obj, key, val, (*ctx).is_strict != 0) {
        Ok(()) => val_bits,
        Err(e) => jit_fail(ctx, core, e),
    }
}

unsafe extern "win64" fn jit_tramp_load_upvalue(ctx: *mut JitRuntimeCtx, idx: u64) -> u64 {
    let core = core_from_jit_ctx(ctx);
    let cl = ((*ctx).closure_ref != GcRef::INVALID.0).then_some(GcRef((*ctx).closure_ref));
    let res = core_mut(core).and_then(|c| c.vm.read_upvalue(&c.heap, cl, idx as u16));
    match res {
        Ok(v) => v.raw_bits(),
        Err(e) => jit_fail(ctx, core, e),
    }
}

unsafe extern "win64" fn jit_tramp_store_upvalue(
    ctx: *mut JitRuntimeCtx,
    idx: u64,
    val_bits: u64,
) -> u64 {
    let core = core_from_jit_ctx(ctx);
    let cl = ((*ctx).closure_ref != GcRef::INVALID.0).then_some(GcRef((*ctx).closure_ref));
    let val = jit_x64::value_from_bits(val_bits);
    let res = core_mut(core).and_then(|c| c.vm.write_upvalue(&mut c.heap, cl, idx as u16, val));
    match res {
        Ok(()) => val_bits,
        Err(e) => jit_fail(ctx, core, e),
    }
}

unsafe extern "win64" fn jit_tramp_load_global(ctx: *mut JitRuntimeCtx, atom_raw: u64) -> u64 {
    let core = core_from_jit_ctx(ctx);
    let host = host_from_jit_ctx(ctx);
    match host.get_global(core, (*ctx).host_env, AtomId(atom_raw as u32)) {
        Ok(v) => v.raw_bits(),
        Err(e) => jit_fail(ctx, core, e),
    }
}

unsafe extern "win64" fn jit_tramp_store_global(
    ctx: *mut JitRuntimeCtx,
    atom_raw: u64,
    val_bits: u64,
) -> u64 {
    let core = core_from_jit_ctx(ctx);
    let host = host_from_jit_ctx(ctx);
    let val = jit_x64::value_from_bits(val_bits);
    match with_temp_roots(core, &[val], |core| {
        host.set_global(core, (*ctx).host_env, AtomId(atom_raw as u32), val)
    }) {
        Ok(()) => val_bits,
        Err(e) => jit_fail(ctx, core, e),
    }
}

unsafe extern "win64" fn jit_tramp_new_object(ctx: *mut JitRuntimeCtx) -> u64 {
    let core = core_from_jit_ctx(ctx);
    let res = core_mut(core).map(|c| {
        if c.heap.should_collect() {
            c.vm.gc_safepoint(&mut c.heap, &c.pool);
        }
        Value::from_gc(c.heap.alloc_object(None))
    });
    match res {
        Ok(v) => v.raw_bits(),
        Err(e) => jit_fail(ctx, core, e),
    }
}

unsafe extern "win64" fn jit_tramp_new_array(
    ctx: *mut JitRuntimeCtx,
    count: u64,
    elems_ptr: u64,
) -> u64 {
    let core = core_from_jit_ctx(ctx);
    let n = count as usize;
    let elems: Vec<Value> = if n == 0 {
        Vec::new()
    } else {
        std::slice::from_raw_parts(elems_ptr as *const u64, n)
            .iter()
            .map(|&b| jit_x64::value_from_bits(b))
            .collect()
    };
    let res = core_mut(core).map(|c| {
        if c.heap.should_collect() {
            let saved = c.vm.temp_roots.len();
            for &v in &elems {
                if v.is_gc() {
                    c.vm.temp_roots.push(v);
                }
            }
            c.vm.gc_safepoint(&mut c.heap, &c.pool);
            c.vm.temp_roots.truncate(saved);
        }
        Value::from_gc(c.heap.alloc_array(elems))
    });
    match res {
        Ok(v) => v.raw_bits(),
        Err(e) => jit_fail(ctx, core, e),
    }
}

unsafe extern "win64" fn jit_tramp_create_closure(
    ctx: *mut JitRuntimeCtx,
    child_chunk_id: u64,
) -> u64 {
    let core = core_from_jit_ctx(ctx);
    let cl = ((*ctx).closure_ref != GcRef::INVALID.0).then_some(GcRef((*ctx).closure_ref));
    let synth_frame = CallFrame {
        chunk_id: (*ctx).chunk_id,
        ip: 0,
        base: 0,
        local_count: 0,
        closure: cl,
        host_env: (*ctx).host_env,
        this_val: jit_x64::value_from_bits((*ctx).this_val),
        args_val: None,
        is_strict: (*ctx).is_strict != 0,
        try_base: 0,
        construct_instance: None,
    };
    let res = core_mut(core).and_then(|c| {
        if c.heap.should_collect() {
            c.vm.gc_safepoint(&mut c.heap, &c.pool);
        }
        c.vm.create_closure(&mut c.heap, &c.pool, synth_frame, child_chunk_id as u32)
            .map(Value::from_gc)
    });
    match res {
        Ok(v) => v.raw_bits(),
        Err(e) => jit_fail(ctx, core, e),
    }
}

unsafe extern "win64" fn jit_tramp_call(
    ctx: *mut JitRuntimeCtx,
    argc: u64,
    call_base_ptr: u64,
) -> u64 {
    let core = core_from_jit_ctx(ctx);
    let host = host_from_jit_ctx(ctx);
    let n = argc as usize;
    let slice = std::slice::from_raw_parts(call_base_ptr as *const u64, n + 1);
    let callee = jit_x64::value_from_bits(slice[0]);
    let args: Vec<Value> = slice[1..]
        .iter()
        .map(|&b| jit_x64::value_from_bits(b))
        .collect();
    if let Err(err) = host.check_budget(1) {
        return jit_fail(ctx, core, err);
    }
    let closure_info = match core_mut(core) {
        Ok(c) => {
            if c.heap.should_collect() {
                c.vm.gc_safepoint(&mut c.heap, &c.pool);
            }
            extract_closure(&c.heap, callee)
        }
        Err(e) => return jit_fail(ctx, core, e),
    };
    let res = if let Some((cl_ref, cl_chunk_id, cl_is_arrow)) = closure_info {
        let this_val = if cl_is_arrow {
            jit_x64::value_from_bits((*ctx).this_val)
        } else {
            Value::UNDEFINED
        };
        VmCore::invoke_closure_sync(core, host, cl_ref, cl_chunk_id, this_val, &args)
    } else {
        host.call_host(core, callee, Value::UNDEFINED, &args)
    };
    match res {
        Ok(v) => v.raw_bits(),
        Err(e) => jit_fail(ctx, core, e),
    }
}

unsafe extern "win64" fn jit_tramp_call_method_ic(
    ctx: *mut JitRuntimeCtx,
    packed: u64,
    argc: u64,
    call_base_ptr: u64,
) -> u64 {
    let core = core_from_jit_ctx(ctx);
    let host = host_from_jit_ctx(ctx);
    let key = AtomId(packed as u32);
    let ic_idx = (packed >> 32) as u16;
    let n = argc as usize;
    let slice = std::slice::from_raw_parts(call_base_ptr as *const u64, n + 1);
    let receiver = jit_x64::value_from_bits(slice[0]);
    let args: Vec<Value> = slice[1..]
        .iter()
        .map(|&b| jit_x64::value_from_bits(b))
        .collect();
    if let Err(err) = host.check_budget(1) {
        return jit_fail(ctx, core, err);
    }
    if receiver.is_nullish() {
        let prop_name = core
            .as_deref()
            .map(|c| c.heap.interner.get(key).to_string())
            .unwrap_or_default();
        return jit_fail(
            ctx,
            core,
            VmError::TypeError(format!(
                "Cannot read properties of {} (reading '{prop_name}')",
                if receiver.is_null() {
                    "null"
                } else {
                    "undefined"
                }
            )),
        );
    }
    // Check VM-native Array/String methods by temporarily pushing receiver+args on VM stack.
    let saved_len = match core_mut(core) {
        Ok(c) => {
            if c.heap.should_collect() {
                c.vm.gc_safepoint(&mut c.heap, &c.pool);
            }
            let base = c.vm.stack.len();
            c.vm.stack.push(receiver);
            c.vm.stack.extend_from_slice(&args);
            base
        }
        Err(e) => return jit_fail(ctx, core, e),
    };
    let caller_this = jit_x64::value_from_bits((*ctx).this_val);
    let fast_res =
        try_fast_array_or_string_method(core, host, receiver, caller_this, key, saved_len);
    if let Ok(c) = core_mut(core) {
        c.vm.stack.truncate(saved_len);
    }
    match fast_res {
        Ok(Some(v)) => return v.raw_bits(),
        Ok(None) => {}
        Err(e) => return jit_fail(ctx, core, e),
    }

    let direct_closure = match core_mut(core) {
        Ok(c) => resolve_direct_closure_method(&c.vm, &c.heap, host, receiver, key),
        Err(e) => return jit_fail(ctx, core, e),
    };
    match direct_closure {
        Some(ClosureDirectMethod::Call {
            cl_ref,
            cl_chunk_id,
            cl_is_arrow,
        }) => {
            let target_this = args.first().copied().unwrap_or(Value::UNDEFINED);
            let this_val = if cl_is_arrow {
                caller_this
            } else {
                target_this
            };
            let forward_args = if args.len() > 1 { &args[1..] } else { &[] };
            let res = with_temp_roots(core, &[Value::from_gc(cl_ref)], |core| {
                VmCore::invoke_closure_sync(core, host, cl_ref, cl_chunk_id, this_val, forward_args)
            });
            return match res {
                Ok(v) => v.raw_bits(),
                Err(e) => jit_fail(ctx, core, e),
            };
        }
        Some(ClosureDirectMethod::Apply {
            cl_ref,
            cl_chunk_id,
            cl_is_arrow,
        }) => {
            let target_this = args.first().copied().unwrap_or(Value::UNDEFINED);
            let arg_array = args.get(1).copied().unwrap_or(Value::UNDEFINED);
            let direct_apply = match core_mut(core) {
                Ok(c) => extract_direct_apply_args(&c.heap, arg_array),
                Err(e) => return jit_fail(ctx, core, e),
            };
            if let Some(forward_args) = direct_apply {
                let this_val = if cl_is_arrow {
                    caller_this
                } else {
                    target_this
                };
                let res = with_temp_roots(core, &[Value::from_gc(cl_ref)], |core| {
                    VmCore::invoke_closure_sync(
                        core,
                        host,
                        cl_ref,
                        cl_chunk_id,
                        this_val,
                        &forward_args,
                    )
                });
                return match res {
                    Ok(v) => v.raw_bits(),
                    Err(e) => jit_fail(ctx, core, e),
                };
            }
        }
        None => {}
    }

    let callee = match resolve_method_ic(core, host, (*ctx).chunk_id, ic_idx, key, receiver) {
        Ok(v) => v,
        Err(e) => return jit_fail(ctx, core, e),
    };
    let closure_info = match core_mut(core) {
        Ok(c) => extract_closure(&c.heap, callee),
        Err(e) => return jit_fail(ctx, core, e),
    };
    let res = with_temp_roots(core, &[callee], |core| {
        if let Some((cl_ref, cl_chunk_id, cl_is_arrow)) = closure_info {
            let this_val = if cl_is_arrow { caller_this } else { receiver };
            VmCore::invoke_closure_sync(core, host, cl_ref, cl_chunk_id, this_val, &args)
        } else {
            host.call_host(core, callee, receiver, &args)
        }
    });
    match res {
        Ok(v) => v.raw_bits(),
        Err(e) => jit_fail(ctx, core, e),
    }
}

unsafe extern "win64" fn jit_tramp_add_slow(
    ctx: *mut JitRuntimeCtx,
    a_bits: u64,
    b_bits: u64,
) -> u64 {
    let core = core_from_jit_ctx(ctx);
    let host = host_from_jit_ctx(ctx);
    let a = jit_x64::value_from_bits(a_bits);
    let b = jit_x64::value_from_bits(b_bits);
    if a.is_symbol() || b.is_symbol() {
        return jit_fail(
            ctx,
            core,
            VmError::TypeError("Cannot convert a Symbol value to a string".into()),
        );
    }
    let res = (|| -> Result<Value, VmError> {
        let (sa_opt, sb_opt, need_host) = {
            let c = core_mut(core)?;
            if let (Some(sa), Some(sb)) = (c.heap.get_str(a), c.heap.get_str(b)) {
                (Some(sa.to_string()), Some(sb.to_string()), false)
            } else {
                (
                    None,
                    None,
                    needs_host_to_primitive(&c.heap, a) || needs_host_to_primitive(&c.heap, b),
                )
            }
        };
        if let (Some(mut sa), Some(sb)) = (sa_opt, sb_opt) {
            sa.push_str(&sb);
            return Ok(alloc_concat_str(&mut core_mut(core)?.heap, sa));
        }
        if !need_host {
            let c = core_mut(core)?;
            if is_string(&c.heap, a) || is_string(&c.heap, b) {
                let mut s = value_to_string(&c.heap, a);
                s.push_str(&value_to_string(&c.heap, b));
                return Ok(alloc_concat_str(&mut c.heap, s));
            }
            let af = to_number(&c.heap, a)?;
            let bf = to_number(&c.heap, b)?;
            return Ok(Value::from_number(af + bf));
        }
        let pa = with_temp_roots(core, &[a, b], |core| host.to_primitive_string(core, a))?;
        let pb = with_temp_roots(core, &[a, b], |core| host.to_primitive_string(core, b))?;
        let mut s = pa;
        s.push_str(&pb);
        Ok(alloc_concat_str(&mut core_mut(core)?.heap, s))
    })();
    match res {
        Ok(v) => v.raw_bits(),
        Err(e) => jit_fail(ctx, core, e),
    }
}

unsafe extern "win64" fn jit_tramp_num_op(
    ctx: *mut JitRuntimeCtx,
    op_code: u64,
    a_bits: u64,
    b_bits: u64,
) -> u64 {
    let core = core_from_jit_ctx(ctx);
    let host = host_from_jit_ctx(ctx);
    let a = jit_x64::value_from_bits(a_bits);
    let b = jit_x64::value_from_bits(b_bits);
    let res = (|| -> Result<Value, VmError> {
        match op_code {
            JIT_NUM_NEG => {
                let n = to_number_single(core, host, a)?;
                Ok(Value::from_number(-n))
            }
            JIT_NUM_POS => {
                let n = to_number_single(core, host, a)?;
                Ok(Value::from_number(n))
            }
            JIT_NUM_BIT_NOT => {
                let n = to_number_single(core, host, a)?;
                Ok(Value::from_i32(!to_int32(n)))
            }
            JIT_NUM_INC => {
                let (af, bf) = to_number_pair(core, host, a, b)?;
                Ok(Value::from_number(af + bf))
            }
            _ => {
                let (af, bf) = to_number_pair(core, host, a, b)?;
                Ok(match op_code {
                    JIT_NUM_SUB => Value::from_number(af - bf),
                    JIT_NUM_MUL => Value::from_number(af * bf),
                    JIT_NUM_DIV => Value::from_number(af / bf),
                    JIT_NUM_MOD => Value::from_number(af % bf),
                    JIT_NUM_POW => {
                        let r = if bf == 0.0 {
                            1.0
                        } else if af.is_nan() || bf.is_nan() {
                            f64::NAN
                        } else if af.abs() == 1.0 && bf.is_infinite() {
                            f64::NAN
                        } else {
                            af.powf(bf)
                        };
                        Value::from_number(r)
                    }
                    JIT_NUM_BIT_AND => Value::from_i32(to_int32(af) & to_int32(bf)),
                    JIT_NUM_BIT_OR => Value::from_i32(to_int32(af) | to_int32(bf)),
                    JIT_NUM_BIT_XOR => Value::from_i32(to_int32(af) ^ to_int32(bf)),
                    JIT_NUM_SHL => Value::from_i32(to_int32(af) << (to_uint32(bf) & 31)),
                    JIT_NUM_SHR => Value::from_i32(to_int32(af) >> (to_uint32(bf) & 31)),
                    JIT_NUM_USHR => {
                        Value::from_number((to_uint32(af) >> (to_uint32(bf) & 31)) as f64)
                    }
                    _ => return Err(VmError::Internal(format!("Unknown JIT num op {op_code}"))),
                })
            }
        }
    })();
    match res {
        Ok(v) => v.raw_bits(),
        Err(e) => jit_fail(ctx, core, e),
    }
}

unsafe extern "win64" fn jit_tramp_rel_slow(
    ctx: *mut JitRuntimeCtx,
    op_code: u64,
    a_bits: u64,
    b_bits: u64,
) -> u64 {
    let core = core_from_jit_ctx(ctx);
    let host = host_from_jit_ctx(ctx);
    let a = jit_x64::value_from_bits(a_bits);
    let b = jit_x64::value_from_bits(b_bits);
    let res = (|| -> Result<bool, VmError> {
        let need_host = {
            let c = core_mut(core)?;
            needs_host_to_primitive(&c.heap, a) || needs_host_to_primitive(&c.heap, b)
        };
        match op_code {
            JIT_CMP_LT | JIT_CMP_LE | JIT_CMP_GT | JIT_CMP_GE => {
                if need_host {
                    let (af, bf) = to_number_pair(core, host, a, b)?;
                    Ok(match op_code {
                        JIT_CMP_LT => af < bf,
                        JIT_CMP_LE => af <= bf,
                        JIT_CMP_GT => af > bf,
                        JIT_CMP_GE => af >= bf,
                        _ => unreachable!(),
                    })
                } else {
                    let c = core_mut(core)?;
                    match op_code {
                        JIT_CMP_LT => eval_lt(&c.heap, a, b),
                        JIT_CMP_LE => eval_le(&c.heap, a, b),
                        JIT_CMP_GT => eval_lt(&c.heap, b, a),
                        JIT_CMP_GE => eval_le(&c.heap, b, a),
                        _ => unreachable!(),
                    }
                }
            }
            JIT_CMP_EQ => {
                if need_host {
                    loose_eq_host(core, host, a, b)
                } else {
                    Ok(loose_eq(&core_mut(core)?.heap, a, b))
                }
            }
            JIT_CMP_NE => {
                if need_host {
                    Ok(!loose_eq_host(core, host, a, b)?)
                } else {
                    Ok(!loose_eq(&core_mut(core)?.heap, a, b))
                }
            }
            JIT_CMP_STRICT_EQ => Ok(strict_eq(&core_mut(core)?.heap, a, b)),
            JIT_CMP_STRICT_NE => Ok(!strict_eq(&core_mut(core)?.heap, a, b)),
            _ => Err(VmError::Internal(format!("Unknown JIT cmp op {op_code}"))),
        }
    })();
    match res {
        Ok(b) => u64::from(b),
        Err(e) => jit_fail(ctx, core, e),
    }
}

unsafe extern "win64" fn jit_tramp_is_truthy_gc(ctx: *mut JitRuntimeCtx, val_bits: u64) -> u64 {
    let core = core_from_jit_ctx(ctx);
    let val = jit_x64::value_from_bits(val_bits);
    let truthy = core
        .as_deref()
        .map_or(true, |c| is_truthy(&c.heap, val));
    u64::from(truthy)
}

unsafe extern "win64" fn jit_tramp_typeof(ctx: *mut JitRuntimeCtx, val_bits: u64) -> u64 {
    let core = core_from_jit_ctx(ctx);
    let host = host_from_jit_ctx(ctx);
    let val = jit_x64::value_from_bits(val_bits);
    let res = core_mut(core).map(|c| {
        let tag = typeof_str(&c.heap, host, val);
        let atom = c
            .heap
            .atoms
            .typeof_atom(tag)
            .unwrap_or_else(|| c.heap.interner.intern(tag));
        Value::from_atom(atom).raw_bits()
    });
    match res {
        Ok(bits) => bits,
        Err(e) => jit_fail(ctx, core, e),
    }
}

unsafe extern "win64" fn jit_tramp_loop_safepoint(ctx: *mut JitRuntimeCtx) -> u64 {
    let core = core_from_jit_ctx(ctx);
    let host = host_from_jit_ctx(ctx);
    if let Err(err) = host.check_budget(JIT_CTX_STEP_BUDGET as usize) {
        return jit_fail(ctx, core, err);
    }
    if let Ok(c) = core_mut(core) {
        c.vm.step_count = c.vm.step_count.wrapping_add(JIT_CTX_STEP_BUDGET);
        if c.heap.should_collect() {
            c.vm.gc_safepoint(&mut c.heap, &c.pool);
        }
    }
    *(*ctx).step_budget = JIT_CTX_STEP_BUDGET;
    0
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use super::super::compiler;
    use super::super::{lex_spanned_with_deadline, Parser};
    use super::*;

    struct TestHost {
        globals: HashMap<AtomId, Value>,
        env_globals: HashMap<(u32, AtomId), Value>,
        sym_props: HashMap<(u64, u32), Value>,
        host_fn_ids: HashSet<u32>,
        steps: usize,
        max_steps: usize,
    }

    impl TestHost {
        fn new(max_steps: usize) -> Self {
            Self {
                globals: HashMap::new(),
                env_globals: HashMap::new(),
                sym_props: HashMap::new(),
                host_fn_ids: HashSet::new(),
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
        fn get_global(
            &mut self,
            core: &mut Option<Box<VmCore>>,
            env_id: u32,
            name: AtomId,
        ) -> Result<Value, VmError> {
            if env_id != 0 {
                if let Some(&v) = self.env_globals.get(&(env_id, name)) {
                    return Ok(v);
                }
            }
            self.globals.get(&name).copied().ok_or_else(|| {
                let msg = core
                    .as_deref()
                    .map(|c| format!("{} is not defined", c.heap.interner.get(name)))
                    .unwrap_or_else(|| "Reference is not defined".into());
                VmError::ReferenceError(msg)
            })
        }

        fn set_global(
            &mut self,
            core: &mut Option<Box<VmCore>>,
            env_id: u32,
            name: AtomId,
            val: Value,
        ) -> Result<(), VmError> {
            let heap = &mut core_mut(core)?.heap;
            let old = if env_id != 0 && self.env_globals.contains_key(&(env_id, name)) {
                self.env_globals.insert((env_id, name), val)
            } else {
                self.globals.insert(name, val)
            };
            if let Some(old_val) = old {
                if let Some(old_ref) = old_val.as_gc() {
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
            core: &mut Option<Box<VmCore>>,
            callee: Value,
            _this_val: Value,
            args: &[Value],
        ) -> Result<Value, VmError> {
            let bridge_id = callee.as_gc().and_then(|r| {
                core.as_deref().and_then(|c| match c.heap.get(r) {
                    Some(GcKind::HostBridge(id)) => Some(*id),
                    _ => None,
                })
            });
            match bridge_id {
                Some(1) => {
                    // Re-entrant callback invoker: invoke(fn, ...args)
                    let cb = args.first().copied().unwrap_or(Value::UNDEFINED);
                    let cb_ref = cb
                        .as_gc()
                        .ok_or_else(|| VmError::TypeError("Callback is not a function".into()))?;
                    let cb_args = if args.len() > 1 { &args[1..] } else { &[] };
                    VmCore::call_closure_reentrant(core, self, cb_ref, Value::UNDEFINED, cb_args)
                }
                _ => Err(VmError::TypeError("Host callee is not a function".into())),
            }
        }

        fn get_host_prop(
            &mut self,
            _core: &mut Option<Box<VmCore>>,
            _obj: Value,
            _key: AtomId,
        ) -> Result<Value, VmError> {
            Ok(Value::UNDEFINED)
        }

        fn set_host_prop(
            &mut self,
            core: &mut Option<Box<VmCore>>,
            _obj: Value,
            _key: AtomId,
            _val: Value,
        ) -> Result<(), VmError> {
            // Force a GC check on host property writes when heap is hot to test temp_roots.
            if let Some(c) = core.as_deref_mut() {
                if c.heap.should_collect() {
                    c.vm.gc_safepoint(&mut c.heap, &c.pool);
                }
            }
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

        fn has_global(&self, _heap: &GcHeap, env_id: u32, name: AtomId) -> bool {
            (env_id != 0 && self.env_globals.contains_key(&(env_id, name)))
                || self.globals.contains_key(&name)
        }

        fn typeof_host(&self, heap: &GcHeap, val: Value) -> &'static str {
            if let Some(r) = val.as_gc() {
                if let Some(GcKind::HostBridge(id)) = heap.get(r) {
                    if self.host_fn_ids.contains(id) {
                        return "function";
                    }
                }
            }
            "object"
        }

        fn get_host_elem(
            &mut self,
            core: &mut Option<Box<VmCore>>,
            obj: Value,
            key: Value,
        ) -> Result<Value, VmError> {
            if let Some(sym_id) = key.as_symbol() {
                return Ok(self
                    .sym_props
                    .get(&(obj.raw_bits(), sym_id))
                    .copied()
                    .unwrap_or(Value::UNDEFINED));
            }
            let atom = {
                let heap = &mut core_mut(core)?.heap;
                value_to_atom(heap, key)
            };
            self.get_host_prop(core, obj, atom)
        }

        fn set_host_elem(
            &mut self,
            core: &mut Option<Box<VmCore>>,
            obj: Value,
            key: Value,
            val: Value,
        ) -> Result<(), VmError> {
            if let Some(sym_id) = key.as_symbol() {
                self.sym_props.insert((obj.raw_bits(), sym_id), val);
                return Ok(());
            }
            let atom = {
                let heap = &mut core_mut(core)?.heap;
                value_to_atom(heap, key)
            };
            self.set_host_prop(core, obj, atom, val)
        }

        fn delete_host_prop(
            &mut self,
            _core: &mut Option<Box<VmCore>>,
            obj: Value,
            key: Value,
        ) -> Result<bool, VmError> {
            if let Some(sym_id) = key.as_symbol() {
                self.sym_props.remove(&(obj.raw_bits(), sym_id));
            }
            Ok(true)
        }

        fn new_regexp(
            &mut self,
            core: &mut Option<Box<VmCore>>,
            pattern: &str,
            flags: &str,
        ) -> Result<Value, VmError> {
            let heap = &mut core_mut(core)?.heap;
            let obj = heap.alloc_object(None);
            let k_src = heap.interner.intern("source");
            let k_flags = heap.interner.intern("flags");
            let v_src = Value::from_gc(heap.alloc_string(pattern));
            let v_flags = Value::from_gc(heap.alloc_string(flags));
            heap.set_prop_detailed(obj, k_src, v_src);
            heap.set_prop_detailed(obj, k_flags, v_flags);
            Ok(Value::from_gc(obj))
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

    #[test]
    fn phase9a1_destructuring_rest_spread_optional_chaining_and_loops() {
        let mut heap = GcHeap::new();
        let mut pool = ChunkPool::new();
        let mut host = TestHost::new(5_000_000);
        let mut vm = Vm::new();

        let src = r#"
            function sumRest(base, ...nums) {
                let s = base;
                for (let n of nums) {
                    s += n;
                }
                return s;
            }
            var r1 = sumRest(10, 1, 2, 3, 4);

            function destructParam({ a, b = 5, ...rest }, [x, , y = 9, ...tail]) {
                return a + b + (rest.c ?? 0) + x + y + tail.length;
            }
            var r2 = destructParam({ a: 2, c: 7, d: 1 }, [3, 99, undefined, 8, 9]);

            const [h0, , h2] = [10, , 30];
            const arrSpread = [1, ...[2, 3], , 5];
            const baseObj = { a: 1, b: 2, c: 3 };
            const objSpread = { ...baseObj, b: 20, d: 4 };
            const { a: oa, ...oRest } = objSpread;

            let swA = 1;
            let swB = 2;
            [swA, swB] = [swB, swA];

            let sideEffects = 0;
            function bump() { sideEffects += 1; return 0; }
            const box = {
                v: 40,
                getV(d) { return this.v + d; },
                sub: { k: 7 },
                nil: null
            };
            const o1 = box?.getV(2);
            const o2 = box?.getV?.(5);
            const o3 = box.nil?.getV(bump());
            const o4 = box.nil?.[bump()];
            const o5 = box.missing?.(bump());
            const o6 = box?.["getV"](3);
            const fnVar = (x, y) => x * y;
            const o7 = fnVar?.(...[6, 7]);
            const o8 = box.getV(...[8]);

            let closures = [];
            for (let x of [1, 2, 3, 4]) {
                if (x === 2) continue;
                closures.push(() => x * 10);
            }
            let forOfClosureSum = 0;
            for (let fn of closures) {
                forOfClosureSum += fn();
            }

            let forInCount = 0;
            for (let k in objSpread) {
                if (k === "a" || k === "b" || k === "c" || k === "d") {
                    forInCount += 1;
                }
            }

            let labelSum = 0;
            outer: for (let i = 0; i < 4; i++) {
                for (let j = 0; j < 4; j++) {
                    if (j === 2) continue outer;
                    if (i === 3) break outer;
                    labelSum += 1;
                }
            }

            let blockBroken = 0;
            blk: {
                blockBroken = 1;
                break blk;
                blockBroken = 99;
            }

            let catchDestruct = 0;
            try {
                throw { code: 404, msg: "not found" };
            } catch ({ code }) {
                catchDestruct = code;
            }

            function Point(x, y) {
                this.x = x;
                this.y = y;
            }
            Point.prototype.sum = function() { return this.x + this.y; };
            const pt = new Point(...[11, 22]);
            const ptOk = (pt instanceof Point) ? pt.sum() : -1;

            const rx = /abc+/gi;
            const rxLen = rx.source.length + rx.flags.length;

            r1 + r2 + h0 + (h2 ?? 0) + arrSpread.length + oa + oRest.b + oRest.c + oRest.d
                + swA * 10 + swB + sideEffects + o1 + o2 + (o3 === undefined ? 1 : 0)
                + (o4 === undefined ? 1 : 0) + (o5 === undefined ? 1 : 0)
                + o6 + o7 + o8 + forOfClosureSum + forInCount + labelSum
                + blockBroken + catchDestruct + ptOk + rxLen;
        "#;

        let chunk_id = compile_js(&mut heap, &mut pool, src);
        let res = vm
            .execute_chunk(&mut heap, &mut pool, &mut host, chunk_id, Value::UNDEFINED, &[])
            .expect("phase9a1 script failed");

        // r1=20, r2=2+5+7+3+9+2=28, h0=10, h2=30, arrSpread.length=5, oa=1, oRest=20+3+4=27
        // swA*10+swB=21, sideEffects=0, o1=42, o2=45, o3/o4/o5=1+1+1=3, o6=43, o7=42, o8=48
        // forOfClosureSum=10+30+40=80, forInCount=4, labelSum=6, blockBroken=1,
        // catchDestruct=404, ptOk=33, rxLen=4+2=6
        let expected = 20 + 28 + 10 + 30 + 5 + 1 + 27 + 21 + 0 + 42 + 45 + 3 + 43 + 42 + 48
            + 80 + 4 + 6 + 1 + 404 + 33 + 6;
        assert_eq!(res, Value::from_i32(expected));
        assert!(vm.is_idle());
    }

    #[test]
    fn phase9a1_reentrant_vm_core_lexical_env_and_symbol_host_hooks() {
        let mut core = Some(Box::new(VmCore::new()));
        let mut host = TestHost::new(5_000_000);

        // Register host re-entrant bridge function `invoke` (bridge id 1), symbol `SYM`, and env 7 binding.
        {
            let c = core.as_deref_mut().unwrap();
            let invoke_atom = c.heap.interner.intern("invoke");
            let sym_atom = c.heap.interner.intern("SYM");
            let env_val_atom = c.heap.interner.intern("envSecret");

            let invoke_ref = c.heap.alloc(GcKind::HostBridge(1));
            c.heap.add_root(invoke_ref);
            host.host_fn_ids.insert(1);
            host.globals.insert(invoke_atom, Value::from_gc(invoke_ref));
            host.globals.insert(sym_atom, Value::from_symbol(42));
            host.env_globals
                .insert((7, env_val_atom), Value::from_i32(100));
        }

        let make_closure_src = r#"
            const make = (offset) => (x) => envSecret + offset + x;
            make(23);
        "#;
        let chunk_id = {
            let c = core.as_deref_mut().unwrap();
            compile_js(&mut c.heap, &mut c.pool, make_closure_src)
        };

        let clos_val = VmCore::execute_chunk_with_env(
            &mut core,
            &mut host,
            chunk_id,
            7,
            Value::UNDEFINED,
            &[],
        )
        .expect("execute_chunk_with_env failed");
        let clos_ref = clos_val.as_gc().expect("expected closure GcRef");

        {
            let c = core.as_deref().unwrap();
            assert!(c.vm.is_idle());
            assert!(c.vm.has_env_closures());
            let mut live_envs = HashSet::new();
            c.vm.live_env_ids(&mut live_envs);
            assert!(live_envs.contains(&7));
        }

        // Store closure as global `cb` and call it re-entrantly from inside another VM chunk via `invoke(cb, 5)`!
        let call_src = r#"
            const t = typeof invoke;
            const o = {};
            o[SYM] = 9;
            const symVal = o[SYM];
            delete o[SYM];
            const afterDel = o[SYM] === undefined ? 1 : 0;
            const reentrant = invoke(cb, 5);
            (t === "function" ? 1000 : 0) + symVal * 10 + afterDel + reentrant;
        "#;
        let call_chunk = {
            let c = core.as_deref_mut().unwrap();
            let cb_atom = c.heap.interner.intern("cb");
            c.heap.add_root(clos_ref);
            host.globals.insert(cb_atom, clos_val);
            compile_js(&mut c.heap, &mut c.pool, call_src)
        };

        let out = VmCore::execute_chunk_with_env(
            &mut core,
            &mut host,
            call_chunk,
            0,
            Value::UNDEFINED,
            &[],
        )
        .expect("reentrant execution failed");
        // t == "function" -> 1000, symVal*10 = 90, afterDel = 1, reentrant = 100 + 23 + 5 = 128
        assert_eq!(out, Value::from_i32(1000 + 90 + 1 + 128));

        // Remove closure root and trigger GC safepoint -> closure_envs must prune env 7!
        {
            let c = core.as_deref_mut().unwrap();
            let cb_atom = c.heap.interner.intern("cb");
            host.globals.remove(&cb_atom);
            c.heap.remove_root(clos_ref);
            for _ in 0..1200 {
                let _ = c.heap.alloc_object(None);
            }
            c.vm.gc_safepoint(&mut c.heap, &c.pool);
            assert!(!c.vm.has_env_closures());
            let mut live_envs = HashSet::new();
            c.vm.live_env_ids(&mut live_envs);
            assert!(live_envs.is_empty());
        }
    }

    #[test]
    fn vm_closure_methods_proto_meta_host_primitives_and_errors() {
        struct HookTestHost {
            globals: HashMap<AtomId, Value>,
            host_props: HashMap<(u64, AtomId), Value>,
            prim_strings: HashMap<u32, String>,
            prim_numbers: HashMap<u32, f64>,
            host_set_log: Vec<(u64, String)>,
            host_construct_count: usize,
            host_instanceof_count: usize,
            host_errors_created: Vec<(String, String)>,
            use_host_error: bool,
            steps: usize,
        }

        impl HookTestHost {
            fn new() -> Self {
                Self {
                    globals: HashMap::new(),
                    host_props: HashMap::new(),
                    prim_strings: HashMap::new(),
                    prim_numbers: HashMap::new(),
                    host_set_log: Vec::new(),
                    host_construct_count: 0,
                    host_instanceof_count: 0,
                    host_errors_created: Vec::new(),
                    use_host_error: true,
                    steps: 0,
                }
            }

            fn bridge_id(core: &Option<Box<VmCore>>, val: Value) -> Option<u32> {
                let r = val.as_gc()?;
                match core.as_deref()?.heap.get(r) {
                    Some(GcKind::HostBridge(id)) => Some(*id),
                    _ => None,
                }
            }
        }

        impl VmHost for HookTestHost {
            fn get_global(
                &mut self,
                core: &mut Option<Box<VmCore>>,
                _env_id: u32,
                name: AtomId,
            ) -> Result<Value, VmError> {
                self.globals.get(&name).copied().ok_or_else(|| {
                    let msg = core
                        .as_deref()
                        .map(|c| format!("{} is not defined", c.heap.interner.get(name)))
                        .unwrap_or_else(|| "Reference is not defined".into());
                    VmError::ReferenceError(msg)
                })
            }

            fn set_global(
                &mut self,
                core: &mut Option<Box<VmCore>>,
                _env_id: u32,
                name: AtomId,
                val: Value,
            ) -> Result<(), VmError> {
                let heap = &mut core_mut(core)?.heap;
                if let Some(old) = self.globals.insert(name, val) {
                    if let Some(r) = old.as_gc() {
                        heap.remove_root(r);
                    }
                }
                if let Some(r) = val.as_gc() {
                    heap.add_root(r);
                }
                Ok(())
            }

            fn call_host(
                &mut self,
                _core: &mut Option<Box<VmCore>>,
                _callee: Value,
                _this_val: Value,
                _args: &[Value],
            ) -> Result<Value, VmError> {
                Err(VmError::TypeError("Not callable".into()))
            }

            fn get_host_prop(
                &mut self,
                _core: &mut Option<Box<VmCore>>,
                obj: Value,
                key: AtomId,
            ) -> Result<Value, VmError> {
                Ok(self
                    .host_props
                    .get(&(obj.raw_bits(), key))
                    .copied()
                    .unwrap_or(Value::UNDEFINED))
            }

            fn set_host_prop(
                &mut self,
                core: &mut Option<Box<VmCore>>,
                obj: Value,
                key: AtomId,
                val: Value,
            ) -> Result<(), VmError> {
                let key_name = core_mut(core)?.heap.interner.get(key).to_owned();
                self.host_set_log.push((obj.raw_bits(), key_name));
                self.host_props.insert((obj.raw_bits(), key), val);
                Ok(())
            }

            fn check_budget(&mut self, step_inc: usize) -> Result<(), VmError> {
                self.steps = self.steps.saturating_add(step_inc);
                Ok(())
            }

            fn construct_host(
                &mut self,
                core: &mut Option<Box<VmCore>>,
                _callee: Value,
                _args: &[Value],
            ) -> Result<Value, VmError> {
                self.host_construct_count += 1;
                let obj = core_mut(core)?.heap.alloc_object(None);
                Ok(Value::from_gc(obj))
            }

            fn instance_of(
                &mut self,
                _core: &mut Option<Box<VmCore>>,
                _lhs: Value,
                _rhs: Value,
            ) -> Result<bool, VmError> {
                self.host_instanceof_count += 1;
                Ok(true)
            }

            fn to_primitive_string(
                &mut self,
                core: &mut Option<Box<VmCore>>,
                val: Value,
            ) -> Result<String, VmError> {
                if let Some(c) = core.as_deref_mut() {
                    if c.heap.should_collect() {
                        c.vm.gc_safepoint(&mut c.heap, &c.pool);
                    }
                }
                if let Some(id) = Self::bridge_id(core, val) {
                    if let Some(s) = self.prim_strings.get(&id) {
                        return Ok(s.clone());
                    }
                }
                Ok("[object Object]".into())
            }

            fn to_primitive_number(
                &mut self,
                core: &mut Option<Box<VmCore>>,
                val: Value,
            ) -> Result<f64, VmError> {
                if let Some(id) = Self::bridge_id(core, val) {
                    if let Some(&n) = self.prim_numbers.get(&id) {
                        return Ok(n);
                    }
                }
                Ok(f64::NAN)
            }

            fn make_host_error(
                &mut self,
                core: &mut Option<Box<VmCore>>,
                name: &str,
                msg: &str,
            ) -> Option<Value> {
                if !self.use_host_error {
                    return None;
                }
                self.host_errors_created
                    .push((name.to_owned(), msg.to_owned()));
                let heap = &mut core.as_deref_mut()?.heap;
                let obj = heap.alloc_object(None);
                let k_name = heap.interner.intern("name");
                let k_msg = heap.interner.intern("message");
                let k_host = heap.interner.intern("isHostError");
                let v_name = Value::from_atom(heap.interner.intern(name));
                let v_msg = Value::from_gc(heap.alloc_string(msg));
                heap.set_prop_detailed(obj, k_name, v_name);
                heap.set_prop_detailed(obj, k_msg, v_msg);
                heap.set_prop_detailed(obj, k_host, Value::TRUE);
                Some(Value::from_gc(obj))
            }
        }

        let mut core = Some(Box::new(VmCore::new()));
        let mut host = HookTestHost::new();

        // 1. Setup HostBridge primitives: urlObj -> "https://example.com", numObj -> 12 / "12",
        //    keyObj -> "alpha", hostProto (HostBridge prototype).
        let host_proto_val = {
            let c = core.as_deref_mut().unwrap();
            let url_ref = c.heap.alloc(GcKind::HostBridge(10));
            let num_ref = c.heap.alloc(GcKind::HostBridge(11));
            let key_ref = c.heap.alloc(GcKind::HostBridge(12));
            let proto_ref = c.heap.alloc(GcKind::HostBridge(13));
            for r in [url_ref, num_ref, key_ref, proto_ref] {
                c.heap.add_root(r);
            }
            host.prim_strings
                .insert(10, "https://example.com".to_owned());
            host.prim_strings.insert(11, "12".to_owned());
            host.prim_numbers.insert(11, 12.0);
            host.prim_strings.insert(12, "alpha".to_owned());

            for (name, val) in [
                ("urlObj", Value::from_gc(url_ref)),
                ("numObj", Value::from_gc(num_ref)),
                ("keyObj", Value::from_gc(key_ref)),
                ("hostProto", Value::from_gc(proto_ref)),
            ] {
                let a = c.heap.interner.intern(name);
                host.globals.insert(a, val);
            }
            Value::from_gc(proto_ref)
        };

        // 2. Test resolve_method_ic on GcClosure.props, __proto__ handling (SetPropIC + SetElem),
        //    HostBridge prototype setter delegation, HostBridge primitive coercions, and make_host_error.
        let src = r#"
            function req(id) { return id * 2; }
            req.r = function(x) { return x + 100; };
            req.d = function(a, b) { return this(a) + b; };
            var webpackRes = req.r(5) + req.d(3, 4);

            const base = { inherited: 77 };
            const child = { own: 1 };
            child.__proto__ = base;
            var protoHit = child.inherited;
            var ownKeysWithProto = 0;
            for (let k in child) {
                if (k === "__proto__") ownKeysWithProto += 1;
            }
            const spreadChild = { ...child };
            var spreadHasProto = "__proto__" in spreadChild ? 1 : 0;

            const child2 = {};
            child2["__proto__"] = base;
            var elemProtoHit = child2.inherited;
            child.__proto__ = null;
            var afterNullProto = child.inherited === undefined ? 1 : 0;

            var cyclicCaught = 0;
            try {
                child.__proto__ = child;
            } catch (e) {
                if (e.name === "TypeError" && e.isHostError === true) {
                    cyclicCaught = 1;
                }
            }

            const hostChild = {};
            hostChild.__proto__ = hostProto;
            hostChild.setterProp = 99;

            var strConcat = "" + urlObj + "/api";
            var tmplStr = `${urlObj}/v2`;
            var arithRes = (numObj - 2) + (numObj * 3) + (numObj / 4) + (+numObj) + (numObj | 3);
            var cmpOk = (numObj > 10 && numObj >= 12 && numObj < 20 && numObj <= 12) ? 1 : 0;
            var eqOk = (urlObj == "https://example.com" && numObj == 12 && numObj != 13 && numObj != null) ? 1 : 0;

            const dict = {};
            dict[keyObj] = 55;
            var elemGet = dict[keyObj];
            var inOk = (keyObj in dict) ? 1 : 0;
            delete dict[keyObj];
            var delOk = !(keyObj in dict) ? 1 : 0;

            var refErrHost = 0;
            try {
                let z = nonexistent_global_xyz;
            } catch (e) {
                if (e.name === "ReferenceError" && e.isHostError === true) {
                    refErrHost = 1;
                }
            }

            const namedFn = function myFn(a, b, c) { return a + b + c; };
            namedFn.hostMethod = function() { return 999; };
            const hostMethodReplacement = function() { return 42; };
            const arrowFn = (x, y) => x + y;
            var savedNamed = namedFn;
            var savedHostMethod = hostMethodReplacement;
            var savedArrow = arrowFn;
            var savedPlainChild = child;
            var savedChildObj = hostChild;
            webpackRes;
        "#;

        let chunk_id = {
            let c = core.as_deref_mut().unwrap();
            compile_js(&mut c.heap, &mut c.pool, src)
        };
        let ret = VmCore::execute_chunk_with_env(
            &mut core,
            &mut host,
            chunk_id,
            0,
            Value::UNDEFINED,
            &[],
        )
        .expect("vm feature test script failed");

        assert_eq!(ret, Value::from_i32(105 + 10));
        {
            let c = core.as_deref().unwrap();
            let g = |name: &str| {
                let a = c.heap.interner.lookup(name).unwrap();
                *host.globals.get(&a).unwrap()
            };
            assert_eq!(g("protoHit"), Value::from_i32(77));
            assert_eq!(g("ownKeysWithProto"), Value::from_i32(0));
            assert_eq!(g("spreadHasProto"), Value::from_i32(0));
            assert_eq!(g("elemProtoHit"), Value::from_i32(77));
            assert_eq!(g("afterNullProto"), Value::from_i32(1));
            assert_eq!(g("cyclicCaught"), Value::from_i32(1));
            assert_eq!(c.heap.get_str(g("strConcat")), Some("https://example.com/api"));
            assert_eq!(c.heap.get_str(g("tmplStr")), Some("https://example.com/v2"));
            // (12-2) + (12*3) + (12/4) + 12 + (12|3) = 10 + 36 + 3 + 12 + 15 = 76
            assert_eq!(g("arithRes"), Value::from_i32(76));
            assert_eq!(g("cmpOk"), Value::from_i32(1));
            assert_eq!(g("eqOk"), Value::from_i32(1));
            assert_eq!(g("elemGet"), Value::from_i32(55));
            assert_eq!(g("inOk"), Value::from_i32(1));
            assert_eq!(g("delOk"), Value::from_i32(1));
            assert_eq!(g("refErrHost"), Value::from_i32(1));
            assert_eq!(host.host_errors_created.len(), 2);

            let plain_child_ref = g("savedPlainChild").as_gc().unwrap();
            let proto_atom = c.heap.interner.lookup("__proto__").unwrap();
            assert!(!has_own_prop(&c.heap, plain_child_ref, proto_atom));
            assert_eq!(c.heap.get_object(plain_child_ref).unwrap().proto, None);

            // Verify hostChild.setterProp delegated to host.set_host_prop instead of bypassing HostBridge proto.
            let host_child_val = g("savedChildObj");
            assert_eq!(
                c.heap.get_object(host_child_val.as_gc().unwrap()).unwrap().proto,
                host_proto_val.as_gc()
            );
            assert!(
                host.host_set_log
                    .iter()
                    .any(|(bits, k)| *bits == host_child_val.raw_bits() && k == "setterProp"),
                "expected write on object with HostBridge proto to delegate to host.set_host_prop"
            );

            // Verify closure_meta returns exact (name, arity, is_arrow) and None for non-closures.
            let named_ref = g("savedNamed").as_gc().unwrap();
            let arrow_ref = g("savedArrow").as_gc().unwrap();
            assert_eq!(
                closure_meta(&c.heap, &c.pool, named_ref),
                Some(("myFn".to_owned(), 3, false))
            );
            assert_eq!(
                closure_meta(&c.heap, &c.pool, arrow_ref),
                Some(("".to_owned(), 2, true))
            );
            assert_eq!(
                closure_meta(&c.heap, &c.pool, host_child_val.as_gc().unwrap()),
                None
            );
        }

        // 3. Verify mark_closure_bridged delegates method/prop/construct/instanceof to host and prunes on GC.
        let named_val = {
            let c = core.as_deref_mut().unwrap();
            let a = c.heap.interner.lookup("savedNamed").unwrap();
            let v = *host.globals.get(&a).unwrap();
            let r = v.as_gc().unwrap();
            let hm_atom = c.heap.interner.lookup("savedHostMethod").unwrap();
            let hm_val = *host.globals.get(&hm_atom).unwrap();
            c.vm.mark_closure_bridged(r, 777);
            assert_eq!(c.vm.closure_host_bridge(r), Some(777));
            let k_tag = c.heap.interner.intern("hostTag");
            let k_method = c.heap.interner.intern("hostMethod");
            host.host_props
                .insert((v.raw_bits(), k_tag), Value::from_i32(321));
            host.host_props.insert((v.raw_bits(), k_method), hm_val);
            v
        };
        let bridge_src = r#"
            var bridgedProp = savedNamed.hostTag;
            var bridgedMethodRes = savedNamed.hostMethod();
            var bridgedInst = new savedNamed();
            var bridgedIsInst = (bridgedInst instanceof savedNamed) ? 1 : 0;
            bridgedProp + bridgedMethodRes + bridgedIsInst;
        "#;
        let bridge_chunk = {
            let c = core.as_deref_mut().unwrap();
            compile_js(&mut c.heap, &mut c.pool, bridge_src)
        };
        let bridge_ret = VmCore::execute_chunk_with_env(
            &mut core,
            &mut host,
            bridge_chunk,
            0,
            Value::UNDEFINED,
            &[],
        )
        .expect("bridged closure test failed");
        assert_eq!(bridge_ret, Value::from_i32(321 + 42 + 1));
        assert_eq!(host.host_construct_count, 1);
        assert_eq!(host.host_instanceof_count, 1);

        // Verify fallback to alloc_error_object when make_host_error returns None.
        host.use_host_error = false;
        let fallback_err_chunk = {
            let c = core.as_deref_mut().unwrap();
            compile_js(
                &mut c.heap,
                &mut c.pool,
                r#"
                    var fb = 0;
                    try {
                        let q = missing_fallback_var;
                    } catch (e) {
                        if (e.name === "ReferenceError" && e.isHostError === undefined) {
                            fb = 1;
                        }
                    }
                    fb;
                "#,
            )
        };
        let fb_ret = VmCore::execute_chunk_with_env(
            &mut core,
            &mut host,
            fallback_err_chunk,
            0,
            Value::UNDEFINED,
            &[],
        )
        .expect("fallback error test failed");
        assert_eq!(fb_ret, Value::from_i32(1));

        // Verify gc_safepoint prunes dead bridged_closures entries.
        {
            let c = core.as_deref_mut().unwrap();
            let r = named_val.as_gc().unwrap();
            let a = c.heap.interner.lookup("savedNamed").unwrap();
            host.globals.remove(&a);
            c.heap.remove_root(r);
            for _ in 0..1200 {
                let _ = c.heap.alloc_object(None);
            }
            c.vm.gc_safepoint(&mut c.heap, &c.pool);
            assert_eq!(c.vm.closure_host_bridge(r), None);
        }

        // 4. Verify nested arrow `this` inside a top-level VM-compiled arrow captures lexical `this`.
        let (top_arrow_chunk, this_obj) = {
            let c = core.as_deref_mut().unwrap();
            let fn_src = "function outer() { return () => this.v; }";
            let tokens = lex_spanned_with_deadline(fn_src, 0, None).unwrap();
            let stmts = Parser::with_source(tokens, fn_src).parse_program().unwrap();
            let body = match &stmts[0] {
                super::super::Stmt::FnDecl { body, .. } => body,
                other => panic!("expected FnDecl, got {other:?}"),
            };
            let top_arrow_chunk =
                compiler::try_compile_function(&mut c.heap, &mut c.pool, "outer", &[], body, true)
                    .expect("top-level arrow compile failed");
            let this_obj = c.heap.alloc_object(None);
            let k_v = c.heap.interner.intern("v");
            c.heap.set_prop_detailed(this_obj, k_v, Value::from_i32(888));
            c.heap.add_root(this_obj);
            (top_arrow_chunk, this_obj)
        };
        let inner_arrow = VmCore::execute_chunk_with_env(
            &mut core,
            &mut host,
            top_arrow_chunk,
            0,
            Value::from_gc(this_obj),
            &[],
        )
        .expect("top-level arrow execution failed");
        let inner_ref = inner_arrow.as_gc().expect("expected inner arrow closure");
        let out_v = VmCore::call_closure_reentrant(
            &mut core,
            &mut host,
            inner_ref,
            Value::UNDEFINED,
            &[],
        )
        .expect("inner arrow call failed");
        assert_eq!(out_v, Value::from_i32(888));
    }

    #[test]
    fn vm_direct_closure_call_and_apply_deep_chain() {
        struct DirectCallHost {
            globals: HashMap<AtomId, Value>,
            host_props: HashMap<(u64, AtomId), Value>,
            bridged_own_props: HashSet<(GcRef, AtomId)>,
            call_host_count: usize,
            get_host_prop_count: usize,
            steps: usize,
        }

        impl DirectCallHost {
            fn new() -> Self {
                Self {
                    globals: HashMap::new(),
                    host_props: HashMap::new(),
                    bridged_own_props: HashSet::new(),
                    call_host_count: 0,
                    get_host_prop_count: 0,
                    steps: 0,
                }
            }
        }

        impl VmHost for DirectCallHost {
            fn get_global(
                &mut self,
                core: &mut Option<Box<VmCore>>,
                _env_id: u32,
                name: AtomId,
            ) -> Result<Value, VmError> {
                self.globals.get(&name).copied().ok_or_else(|| {
                    let msg = core
                        .as_deref()
                        .map(|c| format!("{} is not defined", c.heap.interner.get(name)))
                        .unwrap_or_else(|| "Reference is not defined".into());
                    VmError::ReferenceError(msg)
                })
            }

            fn set_global(
                &mut self,
                core: &mut Option<Box<VmCore>>,
                _env_id: u32,
                name: AtomId,
                val: Value,
            ) -> Result<(), VmError> {
                let heap = &mut core_mut(core)?.heap;
                if let Some(old) = self.globals.insert(name, val) {
                    if let Some(r) = old.as_gc() {
                        heap.remove_root(r);
                    }
                }
                if let Some(r) = val.as_gc() {
                    heap.add_root(r);
                }
                Ok(())
            }

            fn call_host(
                &mut self,
                _core: &mut Option<Box<VmCore>>,
                _callee: Value,
                _this_val: Value,
                _args: &[Value],
            ) -> Result<Value, VmError> {
                self.call_host_count += 1;
                Err(VmError::TypeError("Unexpected host call".into()))
            }

            fn get_host_prop(
                &mut self,
                _core: &mut Option<Box<VmCore>>,
                obj: Value,
                key: AtomId,
            ) -> Result<Value, VmError> {
                self.get_host_prop_count += 1;
                Ok(self
                    .host_props
                    .get(&(obj.raw_bits(), key))
                    .copied()
                    .unwrap_or(Value::UNDEFINED))
            }

            fn set_host_prop(
                &mut self,
                _core: &mut Option<Box<VmCore>>,
                obj: Value,
                key: AtomId,
                val: Value,
            ) -> Result<(), VmError> {
                self.host_props.insert((obj.raw_bits(), key), val);
                Ok(())
            }

            fn check_budget(&mut self, step_inc: usize) -> Result<(), VmError> {
                self.steps = self.steps.saturating_add(step_inc);
                Ok(())
            }

            fn closure_has_own_prop(
                &self,
                _heap: &GcHeap,
                closure_ref: GcRef,
                name: AtomId,
            ) -> bool {
                self.bridged_own_props.contains(&(closure_ref, name))
            }
        }

        let mut core = Some(Box::new(VmCore::new()));
        let mut host = DirectCallHost::new();

        let src = r#"
            function sumCall(n) {
                if (n <= 0) return this.base;
                return this.step + sumCall.call(this, n - 1);
            }
            function sumApply(n) {
                if (n <= 0) return this.base;
                return this.step + sumApply.apply(this, [n - 1]);
            }
            function sumSpreadCall(n) {
                if (n <= 0) return this.base;
                const args = [this, n - 1];
                return this.step + sumSpreadCall.call(...args);
            }
            function sumSpreadApply(n) {
                if (n <= 0) return this.base;
                const args = [this, [n - 1]];
                return this.step + sumSpreadApply.apply(...args);
            }

            const ctxA = { base: 7, step: 2 };
            const ctxB = { base: 11, step: 3 };
            var resCall = sumCall.call(ctxA, 120);
            var resApply = sumApply.apply(ctxB, [120]);
            var resSpreadCall = sumSpreadCall.call(...[ctxA, 60]);
            var resSpreadApply = sumSpreadApply.apply(...[ctxB, [60]]);

            function countAndThis(a, b, ...rest) {
                return (this ? this.tag : 0)
                    + (a === undefined ? 100 : a)
                    + (b === undefined ? 10 : b)
                    + rest.length;
            }
            const tagCtx = { tag: 1000 };
            var applyNull = countAndThis.apply(tagCtx, null);
            var applyUndef = countAndThis.apply(tagCtx, undefined);
            var applyNoArg = countAndThis.apply(tagCtx);
            var callNoArg = countAndThis.call();
            var callWithRest = countAndThis.call(tagCtx, 1, 2, 3, 4);
            var spreadApplyNull = countAndThis.apply(...[tagCtx, null]);
            var spreadCallNoArg = countAndThis.call(...[]);

            const sparse = [5, 9, 4];
            delete sparse[1];
            var applySparse = countAndThis.apply(tagCtx, sparse);

            const holder = {
                v: 55,
                makeArrow: function() {
                    return (x) => this.v + x;
                }
            };
            const arrow = holder.makeArrow();
            var arrowCall = arrow.call({ v: 999 }, 5);
            var arrowApply = arrow.apply({ v: 999 }, [7]);

            function target(x) {
                return this.v + x;
            }
            target.call = () => 99;
            var overriddenCall = target.call({ v: 1 }, 2);
            var overriddenSpreadCall = target.call(...[{ v: 1 }, 2]);
            delete target.call;
            var restoredCall = target.call({ v: 10 }, 5);

            target.apply = () => 88;
            var overriddenApply = target.apply({ v: 1 }, [2]);
            var overriddenSpreadApply = target.apply(...[{ v: 1 }, [2]]);
            delete target.apply;
            var restoredApply = target.apply({ v: 10 }, [6]);

            var savedBridged = function(x) { return this.v + x; };
            var hostOverrideFn = function() { return 777; };
            resCall + resApply;
        "#;

        let chunk_id = {
            let c = core.as_deref_mut().unwrap();
            compile_js(&mut c.heap, &mut c.pool, src)
        };
        let ret = VmCore::execute_chunk_with_env(
            &mut core,
            &mut host,
            chunk_id,
            0,
            Value::UNDEFINED,
            &[],
        )
        .expect("vm direct call/apply test failed");

        assert_eq!(ret, Value::from_i32(247 + 371));
        assert_eq!(host.call_host_count, 0);
        assert_eq!(host.get_host_prop_count, 0);

        {
            let c = core.as_deref().unwrap();
            let g = |name: &str| {
                let a = c.heap.interner.lookup(name).unwrap();
                *host.globals.get(&a).unwrap()
            };
            assert_eq!(g("resCall"), Value::from_i32(247));
            assert_eq!(g("resApply"), Value::from_i32(371));
            assert_eq!(g("resSpreadCall"), Value::from_i32(127));
            assert_eq!(g("resSpreadApply"), Value::from_i32(191));
            assert_eq!(g("applyNull"), Value::from_i32(1110));
            assert_eq!(g("applyUndef"), Value::from_i32(1110));
            assert_eq!(g("applyNoArg"), Value::from_i32(1110));
            assert_eq!(g("callNoArg"), Value::from_i32(110));
            assert_eq!(g("callWithRest"), Value::from_i32(1005));
            assert_eq!(g("spreadApplyNull"), Value::from_i32(1110));
            assert_eq!(g("spreadCallNoArg"), Value::from_i32(110));
            assert_eq!(g("applySparse"), Value::from_i32(1016));
            assert_eq!(g("arrowCall"), Value::from_i32(60));
            assert_eq!(g("arrowApply"), Value::from_i32(62));
            assert_eq!(g("overriddenCall"), Value::from_i32(99));
            assert_eq!(g("overriddenSpreadCall"), Value::from_i32(99));
            assert_eq!(g("restoredCall"), Value::from_i32(15));
            assert_eq!(g("overriddenApply"), Value::from_i32(88));
            assert_eq!(g("overriddenSpreadApply"), Value::from_i32(88));
            assert_eq!(g("restoredApply"), Value::from_i32(16));
        }

        let (bridged_val, bridged_ref, override_val, k_call) = {
            let c = core.as_deref_mut().unwrap();
            let a_b = c.heap.interner.lookup("savedBridged").unwrap();
            let a_o = c.heap.interner.lookup("hostOverrideFn").unwrap();
            let bv = *host.globals.get(&a_b).unwrap();
            let ov = *host.globals.get(&a_o).unwrap();
            let br = bv.as_gc().unwrap();
            c.vm.mark_closure_bridged(br, 42);
            let k_call = c.heap.interner.intern("call");
            (bv, br, ov, k_call)
        };

        let bridged_direct_chunk = {
            let c = core.as_deref_mut().unwrap();
            compile_js(
                &mut c.heap,
                &mut c.pool,
                "savedBridged.call({ v: 30 }, 12) + savedBridged.apply({ v: 30 }, [12]);",
            )
        };
        let bridged_direct_ret = VmCore::execute_chunk_with_env(
            &mut core,
            &mut host,
            bridged_direct_chunk,
            0,
            Value::UNDEFINED,
            &[],
        )
        .expect("bridged direct call/apply failed");
        assert_eq!(bridged_direct_ret, Value::from_i32(84));
        assert_eq!(host.call_host_count, 0);
        assert_eq!(host.get_host_prop_count, 0);

        host.bridged_own_props.insert((bridged_ref, k_call));
        host.host_props
            .insert((bridged_val.raw_bits(), k_call), override_val);

        let bridged_override_chunk = {
            let c = core.as_deref_mut().unwrap();
            compile_js(
                &mut c.heap,
                &mut c.pool,
                "savedBridged.call({ v: 30 }, 12) + savedBridged.apply({ v: 30 }, [12]);",
            )
        };
        let bridged_override_ret = VmCore::execute_chunk_with_env(
            &mut core,
            &mut host,
            bridged_override_chunk,
            0,
            Value::UNDEFINED,
            &[],
        )
        .expect("bridged override call failed");
        assert_eq!(bridged_override_ret, Value::from_i32(777 + 42));
        assert_eq!(host.get_host_prop_count, 1);
        assert_eq!(host.call_host_count, 0);
    }

    #[test]
    fn phase10c_try_finally_arguments_and_native_array_string_methods() {
        struct CountingHost {
            inner: TestHost,
            call_host_count: usize,
        }
        impl VmHost for CountingHost {
            fn get_global(
                &mut self,
                core: &mut Option<Box<VmCore>>,
                env_id: u32,
                name: AtomId,
            ) -> Result<Value, VmError> {
                self.inner.get_global(core, env_id, name)
            }
            fn set_global(
                &mut self,
                core: &mut Option<Box<VmCore>>,
                env_id: u32,
                name: AtomId,
                val: Value,
            ) -> Result<(), VmError> {
                self.inner.set_global(core, env_id, name, val)
            }
            fn call_host(
                &mut self,
                core: &mut Option<Box<VmCore>>,
                callee: Value,
                this_val: Value,
                args: &[Value],
            ) -> Result<Value, VmError> {
                self.call_host_count += 1;
                self.inner.call_host(core, callee, this_val, args)
            }
            fn get_host_prop(
                &mut self,
                core: &mut Option<Box<VmCore>>,
                obj: Value,
                key: AtomId,
            ) -> Result<Value, VmError> {
                self.inner.get_host_prop(core, obj, key)
            }
            fn set_host_prop(
                &mut self,
                core: &mut Option<Box<VmCore>>,
                obj: Value,
                key: AtomId,
                val: Value,
            ) -> Result<(), VmError> {
                self.inner.set_host_prop(core, obj, key, val)
            }
            fn check_budget(&mut self, step_inc: usize) -> Result<(), VmError> {
                self.inner.check_budget(step_inc)
            }
        }

        let mut core = Some(Box::new(VmCore::new()));
        let mut host = CountingHost {
            inner: TestHost::new(100_000),
            call_host_count: 0,
        };

        let src = r#"
            function runAll() {
                let log = "";
                function tfNormal() {
                    try { log = log + "T"; } finally { log = log + "F"; }
                    return 10;
                }
                function tfReturn() {
                    let x = 1;
                    try { return x; } finally { x = 99; log = log + "R"; }
                }
                function tfOverride() {
                    try { return 1; } finally { return 42; }
                }
                function tfThrow() {
                    let caught = "";
                    try {
                        try { throw "boom"; } finally { log = log + "E"; }
                    } catch (e) {
                        caught = e;
                    }
                    return caught;
                }
                function argSum() {
                    let arrow = () => arguments[0] + arguments[1] + arguments.length;
                    return arrow() + arguments[2];
                }
                let r1 = tfNormal();
                let r2 = tfReturn();
                let r3 = tfOverride();
                let r4 = tfThrow();
                let r5 = argSum(10, 20, 5);

                let arr = [1, 2, 3, 4];
                let shifted = arr.shift();
                arr.unshift(0, 1);
                let sl = arr.slice(1, 4);
                let idx = sl.indexOf(2);
                let inc = sl.includes(3);
                let jn = sl.join("-");
                let mapped = sl.map(x => x * 2);
                let filtered = mapped.filter(x => x >= 4);
                let feSum = 0;
                filtered.forEach(x => { feSum = feSum + x; });

                let s = "  Hello World  ";
                let tr = s.trim();
                let lo = tr.toLowerCase();
                let ss = lo.slice(0, 5);
                let sub = lo.substring(11, 6);
                let sp = ss.split("");
                let sw = lo.startsWith("hello");
                let ew = lo.endsWith("world");
                let cc = ss.charCodeAt(0);
                let ca = ss.charAt(1);
                let si = lo.indexOf("world");

                return (
                    r1 === 10 && r2 === 1 && r3 === 42 && r4 === "boom" && r5 === 38 &&
                    log === "TFRE" &&
                    shifted === 1 && idx === 1 && inc === true && jn === "1-2-3" &&
                    feSum === 10 &&
                    tr === "Hello World" && lo === "hello world" && ss === "hello" &&
                    sub === "world" && sp.length === 5 && sw === true && ew === true &&
                    cc === 104 && ca === "e" && si === 6
                );
            }
            runAll();
        "#;

        let chunk_id = {
            let c = core.as_deref_mut().unwrap();
            compile_js(&mut c.heap, &mut c.pool, src)
        };
        let ret = VmCore::execute_chunk_with_env(
            &mut core,
            &mut host,
            chunk_id,
            0,
            Value::UNDEFINED,
            &[],
        )
        .expect("phase10c script failed");
        assert_eq!(ret, Value::TRUE);
        assert_eq!(
            host.call_host_count, 0,
            "VM-native Array/String methods must not call host"
        );
    }

    #[test]
    fn phase10_batch_a_gc_jit_and_arguments_regressions() {
        // 1. ...arguments spread preserves all args and length is non-enumerable;
        //    parameter named `arguments` shadows properly via JsEngine.
        {
            let mut core = Some(Box::new(VmCore::new()));
            let mut host = TestHost::new(100_000);
            let src = r#"
                function spreadArgs() {
                    let copy = [...arguments];
                    let enumCount = 0;
                    for (let k in arguments) {
                        enumCount = enumCount + 1;
                    }
                    return copy.length === 4 && copy[0] === 10 && copy[1] === 20 && copy[2] === 30 && copy[3] === 40 && enumCount === 4;
                }
                spreadArgs(10, 20, 30, 40);
            "#;
            let chunk_id = {
                let c = core.as_deref_mut().unwrap();
                compile_js(&mut c.heap, &mut c.pool, src)
            };
            let ret = VmCore::execute_chunk_with_env(
                &mut core,
                &mut host,
                chunk_id,
                0,
                Value::UNDEFINED,
                &[],
            )
            .expect("spreadArgs failed");
            assert_eq!(ret, Value::TRUE);

            let mut eng = super::super::JsEngine::new(None, "https://example.com/", None, None);
            let shadowed = eng
                .eval("function f(arguments) { return arguments; } f(42);")
                .expect("shadowed arguments eval failed");
            assert_eq!(shadowed.to_num(), 42.0);
        }

        // 2. is_idle() is false and live_env_ids() contains host_env inside a Stage-2 JIT trampoline callback.
        {
            struct EnvCheckHost {
                inner: TestHost,
                target_env: u32,
                saw_not_idle: bool,
                saw_host_env: bool,
            }
            impl VmHost for EnvCheckHost {
                fn get_global(
                    &mut self,
                    core: &mut Option<Box<VmCore>>,
                    env_id: u32,
                    name: AtomId,
                ) -> Result<Value, VmError> {
                    self.inner.get_global(core, env_id, name)
                }
                fn set_global(
                    &mut self,
                    core: &mut Option<Box<VmCore>>,
                    env_id: u32,
                    name: AtomId,
                    val: Value,
                ) -> Result<(), VmError> {
                    self.inner.set_global(core, env_id, name, val)
                }
                fn call_host(
                    &mut self,
                    core: &mut Option<Box<VmCore>>,
                    callee: Value,
                    this_val: Value,
                    args: &[Value],
                ) -> Result<Value, VmError> {
                    if let Some(c) = core.as_deref() {
                        if !c.vm.is_idle() {
                            self.saw_not_idle = true;
                        }
                        let mut envs = HashSet::new();
                        c.vm.live_env_ids(&mut envs);
                        if envs.contains(&self.target_env) {
                            self.saw_host_env = true;
                        }
                    }
                    let is_probe = callee.as_gc().and_then(|r| {
                        core.as_deref().and_then(|c| match c.heap.get(r) {
                            Some(GcKind::HostBridge(77)) => Some(true),
                            _ => None,
                        })
                    });
                    if is_probe == Some(true) {
                        return Ok(Value::from_i32(7));
                    }
                    self.inner.call_host(core, callee, this_val, args)
                }
                fn get_host_prop(
                    &mut self,
                    core: &mut Option<Box<VmCore>>,
                    obj: Value,
                    key: AtomId,
                ) -> Result<Value, VmError> {
                    self.inner.get_host_prop(core, obj, key)
                }
                fn set_host_prop(
                    &mut self,
                    core: &mut Option<Box<VmCore>>,
                    obj: Value,
                    key: AtomId,
                    val: Value,
                ) -> Result<(), VmError> {
                    self.inner.set_host_prop(core, obj, key, val)
                }
                fn check_budget(&mut self, step_inc: usize) -> Result<(), VmError> {
                    self.inner.check_budget(step_inc)
                }
            }

            let target_env = 42u32;
            let mut core = Some(Box::new(VmCore::new()));
            let mut host = EnvCheckHost {
                inner: TestHost::new(200_000),
                target_env,
                saw_not_idle: false,
                saw_host_env: false,
            };
            let fn_id = {
                let c = core.as_deref_mut().unwrap();
                let probe_ref = c.heap.alloc(GcKind::HostBridge(77));
                c.heap.add_root(probe_ref);
                let probe_atom = c.heap.interner.intern("probe");
                host.inner
                    .env_globals
                    .insert((target_env, probe_atom), Value::from_gc(probe_ref));
                let tokens = lex_spanned_with_deadline(
                    "function callProbe() { return probe(); }",
                    0,
                    None,
                )
                .expect("lex failed");
                let stmts = Parser::with_source(tokens, "function callProbe() { return probe(); }")
                    .parse_program()
                    .expect("parse failed");
                match stmts.first() {
                    Some(super::super::Stmt::FnDecl {
                        name,
                        params,
                        body,
                        is_async: false,
                        is_gen: false,
                        ..
                    }) => compiler::try_compile_function(&mut c.heap, &mut c.pool, name, params, body, false)
                        .expect("compile callProbe failed"),
                    other => panic!("expected FnDecl, got {other:?}"),
                }
            };
            for _ in 0..(JIT_TIER_UP_THRESHOLD + 2) {
                let r = VmCore::execute_chunk_with_env(
                    &mut core,
                    &mut host,
                    fn_id,
                    target_env,
                    Value::UNDEFINED,
                    &[],
                )
                .expect("callProbe failed");
                assert_eq!(r, Value::from_i32(7));
            }
            assert!(core.as_deref().unwrap().vm.jit_stats().1 >= 2);
            assert!(host.saw_not_idle, "VM must not report idle inside Stage-2 JIT trampoline");
            assert!(
                host.saw_host_env,
                "live_env_ids must include host_env inside Stage-2 JIT trampoline"
            );
        }

        // 3. Stage-2 JIT_CTX_STEP_BUDGET terminates an allocating infinite loop cleanly with BudgetExceeded.
        {
            let mut core = Some(Box::new(VmCore::new()));
            let mut host = TestHost::new(200_000);
            let spin_src = r#"
                function spinAlloc(flag) {
                    let a = [];
                    if (flag) {
                        while (true) {
                            a = [a];
                        }
                    }
                    return a.length;
                }
            "#;
            let spin_id = {
                let c = core.as_deref_mut().unwrap();
                let tokens = lex_spanned_with_deadline(spin_src, 0, None).expect("lex failed");
                let stmts = Parser::with_source(tokens, spin_src)
                    .parse_program()
                    .expect("parse failed");
                match stmts.first() {
                    Some(super::super::Stmt::FnDecl {
                        name,
                        params,
                        body,
                        is_async: false,
                        is_gen: false,
                        ..
                    }) => compiler::try_compile_function(&mut c.heap, &mut c.pool, name, params, body, false)
                        .expect("compile spinAlloc failed"),
                    other => panic!("expected FnDecl, got {other:?}"),
                }
            };
            for _ in 0..(JIT_TIER_UP_THRESHOLD + 2) {
                let r = VmCore::execute_chunk_with_env(
                    &mut core,
                    &mut host,
                    spin_id,
                    0,
                    Value::UNDEFINED,
                    &[Value::FALSE],
                )
                .expect("spinAlloc warmup failed");
                assert_eq!(r, Value::from_i32(0));
            }
            let deopts_before = core.as_deref().unwrap().vm.jit_stats().2;
            host.steps = 0;
            host.max_steps = 20_000;
            let res = VmCore::execute_chunk_with_env(
                &mut core,
                &mut host,
                spin_id,
                0,
                Value::UNDEFINED,
                &[Value::TRUE],
            );
            assert!(
                matches!(res, Err(VmError::BudgetExceeded(_))),
                "expected BudgetExceeded on allocating infinite loop, got {res:?}"
            );
            assert_eq!(
                core.as_deref().unwrap().vm.jit_stats().2,
                deopts_before,
                "Stage-2 loop safepoint should terminate with 0 deopts"
            );
            assert!(
                host.steps < 30_000,
                "expected Stage-2 JIT_CTX_STEP_BUDGET to trigger promptly, got steps={}",
                host.steps
            );
        }

        // 4. Hot Stage-1 numeric closure invoked via Array.prototype.map (invoke_closure_sync)
        // must return inline without underflowing frames (efd == 0 and efd > 0 inside Stage-2 JIT).
        let mut js = crate::web::js::JsEngine::new(None, "https://example.com/", None, None);
        let map_out = js
            .eval(
                r#"
                function dbl(x) { return x * 2 + 1; }
                const base = [1,2,3,4,5,6,7,8,9,10,11,12,13,14,15,16,17,18,19,20];
                const topMapped = base.map(dbl);
                function mapInJit(arr) {
                    const out = arr.map(dbl);
                    return out[0] + out[out.length - 1];
                }
                let sum = 0;
                for (let i = 0; i < 24; i++) {
                    sum += mapInJit(base);
                }
                topMapped[0] + "," + topMapped[19] + "," + sum;
                "#,
            )
            .expect("Stage-1 JIT closure via Array.map must not panic");
        assert_eq!(map_out.to_str_val(), format!("3,41,{}", 24 * 44));
    }
}
