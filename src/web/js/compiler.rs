#![allow(dead_code)]

use std::collections::HashSet;

use super::bytecode::{BytecodeChunk, ChunkPool, Op, UpvalueDesc};
use super::gc::GcHeap;
use super::value::{AtomId, Value};
use super::{ArrElem, CallArg, Expr, ObjPatKey, ObjProp, Param, PatElem, Pattern, Stmt};

const MAX_COMPILE_DEPTH: usize = 256;
const SHORT_STRING_INTERN_LIMIT: usize = 64;

#[derive(Clone, Debug)]
struct Local {
    name: String,
    slot: u16,
    depth: u32,
    is_const: bool,
    is_var: bool,
    is_fn_decl: bool,
    is_captured: bool,
    initialized: bool,
}

#[derive(Clone, Copy, Debug)]
struct UpvalueMeta {
    desc: UpvalueDesc,
    is_const: bool,
}

#[derive(Debug)]
struct LoopCtx {
    label: Option<String>,
    is_switch: bool,
    is_labeled_block: bool,
    continue_target: Option<usize>,
    continue_patches: Vec<usize>,
    break_patches: Vec<usize>,
    break_scope_depth: u32,
    continue_scope_depth: u32,
    try_depth: u32,
}

struct FinallyCtx {
    outer_try_depth: u32,
    scope_depth: u32,
    comp_kind_slot: u16,
    comp_val_slot: u16,
    return_patches: Vec<usize>,
    /// (comp_code, is_continue, loop_idx, jump_patches)
    abrupt_jumps: Vec<(i32, bool, usize, Vec<usize>)>,
}

struct FnCompiler {
    chunk: BytecodeChunk,
    locals: Vec<Local>,
    upvalues: Vec<UpvalueMeta>,
    scope_depth: u32,
    next_slot: usize,
    max_locals: usize,
    scope_slot_marks: Vec<usize>,
    loops: Vec<LoopCtx>,
    finally_stack: Vec<FinallyCtx>,
    try_depth: u32,
    try_captured: Vec<(usize, Vec<u16>)>,
    is_script: bool,
    completion_slot: Option<u16>,
    lexical_this_slot: Option<u16>,
    lexical_arguments_slot: Option<u16>,
}

impl FnCompiler {
    fn new(name: AtomId, arity: u16, is_arrow: bool, is_strict: bool, is_script: bool) -> Self {
        let mut chunk = BytecodeChunk::new(name, arity, is_arrow);
        chunk.is_strict = is_strict;
        Self {
            chunk,
            locals: Vec::new(),
            upvalues: Vec::new(),
            scope_depth: 0,
            next_slot: 0,
            max_locals: arity as usize,
            scope_slot_marks: Vec::new(),
            loops: Vec::new(),
            finally_stack: Vec::new(),
            try_depth: 0,
            try_captured: Vec::new(),
            is_script,
            completion_slot: None,
            lexical_this_slot: None,
            lexical_arguments_slot: None,
        }
    }

    fn alloc_slot(&mut self) -> Option<u16> {
        if self.next_slot >= u16::MAX as usize {
            return None;
        }
        let slot = self.next_slot as u16;
        self.next_slot += 1;
        if self.next_slot > self.max_locals {
            self.max_locals = self.next_slot;
        }
        Some(slot)
    }

    fn declare_local(
        &mut self,
        name: String,
        is_const: bool,
        is_var: bool,
        is_fn_decl: bool,
        initialized: bool,
    ) -> Option<(usize, u16)> {
        let slot = self.alloc_slot()?;
        let idx = self.locals.len();
        self.locals.push(Local {
            name,
            slot,
            depth: self.scope_depth,
            is_const,
            is_var,
            is_fn_decl,
            is_captured: false,
            initialized,
        });
        Some((idx, slot))
    }

    fn begin_scope(&mut self) {
        self.scope_slot_marks.push(self.next_slot);
        self.scope_depth += 1;
    }

    fn end_scope(&mut self) {
        while let Some(top) = self.locals.last() {
            if top.depth < self.scope_depth {
                break;
            }
            let local = self.locals.pop().unwrap();
            if local.is_captured {
                self.chunk.emit(Op::CloseUpvalue(local.slot));
            }
        }
        self.scope_depth -= 1;
        if let Some(mark) = self.scope_slot_marks.pop() {
            self.next_slot = mark;
        }
    }

    fn add_upvalue(&mut self, desc: UpvalueDesc, is_const: bool) -> Option<u16> {
        if let Some(pos) = self.upvalues.iter().position(|u| u.desc == desc) {
            return u16::try_from(pos).ok();
        }
        let idx = u16::try_from(self.upvalues.len()).ok()?;
        self.upvalues.push(UpvalueMeta { desc, is_const });
        self.chunk.upvalues.push(desc);
        Some(idx)
    }

    fn emit_close_above(&mut self, target_depth: u32) {
        let slots: Vec<u16> = self
            .locals
            .iter()
            .rev()
            .take_while(|l| l.depth > target_depth)
            .filter(|l| l.is_captured)
            .map(|l| l.slot)
            .collect();
        for slot in slots {
            self.chunk.emit(Op::CloseUpvalue(slot));
        }
    }

    fn emit_close_all_captured(&mut self) {
        let slots: Vec<u16> = self
            .locals
            .iter()
            .rev()
            .filter(|l| l.is_captured)
            .map(|l| l.slot)
            .collect();
        for slot in slots {
            self.chunk.emit(Op::CloseUpvalue(slot));
        }
    }

    fn finish(mut self) -> Option<BytecodeChunk> {
        self.chunk.local_count = u16::try_from(self.max_locals).ok()?;
        Some(self.chunk)
    }
}

#[derive(Clone, Copy, Debug)]
enum VarBinding {
    Local { slot: u16, is_const: bool },
    Upvalue { index: u16, is_const: bool },
    Global(AtomId),
}

#[derive(Clone, Copy, Debug)]
enum PatternBindMode {
    Var,
    LexDecl { is_const: bool },
    FreshLocal { is_const: bool },
}

enum ExcludedKey {
    Static(AtomId),
    Slot(u16),
}

#[derive(Clone, Copy)]
enum OptStep<'a> {
    Member(&'a str, bool),
    Index(&'a Expr, bool),
    Call(&'a [CallArg], bool),
}

struct Compiler<'a> {
    heap: &'a mut GcHeap,
    pool: &'a mut ChunkPool,
    frames: Vec<FnCompiler>,
    depth: usize,
}

impl<'a> Compiler<'a> {
    fn new(heap: &'a mut GcHeap, pool: &'a mut ChunkPool) -> Self {
        Self {
            heap,
            pool,
            frames: Vec::new(),
            depth: 0,
        }
    }

    #[inline]
    fn cur(&self) -> &FnCompiler {
        self.frames.last().expect("compiler frame stack empty")
    }

    #[inline]
    fn cur_mut(&mut self) -> &mut FnCompiler {
        self.frames.last_mut().expect("compiler frame stack empty")
    }

    fn enter_depth(&mut self) -> Option<()> {
        if self.depth >= MAX_COMPILE_DEPTH {
            return None;
        }
        self.depth += 1;
        Some(())
    }

    fn leave_depth(&mut self) {
        self.depth -= 1;
    }

    fn emit_jump_to(&mut self, target: usize) -> Option<()> {
        let idx = self.cur_mut().chunk.emit(Op::Jump(0));
        self.cur_mut().chunk.try_patch_jump_to(idx, target)
    }

    fn emit_jump_if_true_to(&mut self, target: usize) -> Option<()> {
        let idx = self.cur_mut().chunk.emit(Op::JumpIfTrue(0));
        self.cur_mut().chunk.try_patch_jump_to(idx, target)
    }

    fn patch_jump_here(&mut self, jump_idx: usize) -> Option<()> {
        let target = self.cur().chunk.code.len();
        self.cur_mut().chunk.try_patch_jump_to(jump_idx, target)
    }

    fn add_string_const(&mut self, s: &str) -> Option<u16> {
        let val = if s.len() <= SHORT_STRING_INTERN_LIMIT {
            let atom = self.heap.interner.intern(s);
            Value::from_atom(atom)
        } else {
            let r = self.heap.alloc_string(s);
            Value::from_gc(r)
        };
        self.cur_mut().chunk.try_add_const(val)
    }

    fn emit_string(&mut self, s: &str) -> Option<()> {
        let idx = self.add_string_const(s)?;
        self.cur_mut().chunk.emit(Op::LoadConst(idx));
        Some(())
    }

    fn emit_number(&mut self, n: f64) -> Option<()> {
        if !n.is_nan()
            && n.fract() == 0.0
            && n >= i32::MIN as f64
            && n <= i32::MAX as f64
            && !(n == 0.0 && n.is_sign_negative())
        {
            self.cur_mut().chunk.emit(Op::LoadI32(n as i32));
            return Some(());
        }
        let idx = self.cur_mut().chunk.try_add_const(Value::from_f64(n))?;
        self.cur_mut().chunk.emit(Op::LoadConst(idx));
        Some(())
    }

    fn resolve_var(&mut self, name: &str) -> Option<VarBinding> {
        if name == "arguments" {
            return None;
        }
        let frame_idx = self.frames.len() - 1;
        if let Some(loc) = self.frames[frame_idx]
            .locals
            .iter()
            .rev()
            .find(|l| l.name == name)
        {
            if !loc.initialized {
                return None;
            }
            return Some(VarBinding::Local {
                slot: loc.slot,
                is_const: loc.is_const,
            });
        }
        if let Some((uv_idx, is_const)) = self.resolve_upvalue(frame_idx, name)? {
            return Some(VarBinding::Upvalue {
                index: uv_idx,
                is_const,
            });
        }
        let atom = self.heap.interner.intern(name);
        Some(VarBinding::Global(atom))
    }

    fn resolve_upvalue(&mut self, frame_idx: usize, name: &str) -> Option<Option<(u16, bool)>> {
        if frame_idx == 0 {
            return Some(None);
        }
        let parent_idx = frame_idx - 1;
        if let Some(local_idx) = self.frames[parent_idx]
            .locals
            .iter()
            .rposition(|l| l.name == name)
        {
            self.frames[parent_idx].locals[local_idx].is_captured = true;
            let slot = self.frames[parent_idx].locals[local_idx].slot;
            let is_const = self.frames[parent_idx].locals[local_idx].is_const;
            for (slot_mark, captured) in &mut self.frames[parent_idx].try_captured {
                if (slot as usize) >= *slot_mark && !captured.contains(&slot) {
                    captured.push(slot);
                }
            }
            let uv_idx = self.frames[frame_idx]
                .add_upvalue(UpvalueDesc { is_local: true, index: slot }, is_const)?;
            return Some(Some((uv_idx, is_const)));
        }
        if let Some((parent_uv_idx, is_const)) = self.resolve_upvalue(parent_idx, name)? {
            let uv_idx = self.frames[frame_idx].add_upvalue(
                UpvalueDesc {
                    is_local: false,
                    index: parent_uv_idx,
                },
                is_const,
            )?;
            return Some(Some((uv_idx, is_const)));
        }
        Some(None)
    }

    fn resolve_lexical_this_upvalue(&mut self, frame_idx: usize) -> Option<Option<u16>> {
        if frame_idx == 0 {
            return Some(None);
        }
        let parent_idx = frame_idx - 1;
        if let Some(this_slot) = self.frames[parent_idx].lexical_this_slot {
            if let Some(local) = self.frames[parent_idx]
                .locals
                .iter_mut()
                .find(|l| l.slot == this_slot && l.name.is_empty())
            {
                local.is_captured = true;
            }
            let uv_idx = self.frames[frame_idx].add_upvalue(
                UpvalueDesc {
                    is_local: true,
                    index: this_slot,
                },
                true,
            )?;
            return Some(Some(uv_idx));
        }
        if self.frames[parent_idx].chunk.is_arrow {
            if let Some(parent_uv_idx) = self.resolve_lexical_this_upvalue(parent_idx)? {
                let uv_idx = self.frames[frame_idx].add_upvalue(
                    UpvalueDesc {
                        is_local: false,
                        index: parent_uv_idx,
                    },
                    true,
                )?;
                return Some(Some(uv_idx));
            }
        }
        Some(None)
    }

    fn resolve_lexical_arguments_upvalue(&mut self, frame_idx: usize) -> Option<Option<u16>> {
        if frame_idx == 0 {
            return Some(None);
        }
        let parent_idx = frame_idx - 1;
        if let Some(args_slot) = self.frames[parent_idx].lexical_arguments_slot {
            if let Some(local) = self.frames[parent_idx]
                .locals
                .iter_mut()
                .find(|l| l.slot == args_slot && l.name.is_empty())
            {
                local.is_captured = true;
            }
            let uv_idx = self.frames[frame_idx].add_upvalue(
                UpvalueDesc {
                    is_local: true,
                    index: args_slot,
                },
                true,
            )?;
            return Some(Some(uv_idx));
        }
        if self.frames[parent_idx].chunk.is_arrow {
            if let Some(parent_uv_idx) = self.resolve_lexical_arguments_upvalue(parent_idx)? {
                let uv_idx = self.frames[frame_idx].add_upvalue(
                    UpvalueDesc {
                        is_local: false,
                        index: parent_uv_idx,
                    },
                    true,
                )?;
                return Some(Some(uv_idx));
            }
        }
        Some(None)
    }

    fn emit_load_arguments(&mut self) -> Option<()> {
        let frame_idx = self.frames.len() - 1;
        if self.frames[frame_idx].is_script {
            let atom = self.heap.interner.intern("arguments");
            self.cur_mut().chunk.emit(Op::LoadGlobal(atom.0));
            return Some(());
        }
        if self.frames[frame_idx].chunk.is_arrow {
            let uv = self.resolve_lexical_arguments_upvalue(frame_idx)??;
            self.cur_mut().chunk.emit(Op::LoadUpvalue(uv));
            return Some(());
        }
        if let Some(args_slot) = self.frames[frame_idx].lexical_arguments_slot {
            self.cur_mut().chunk.emit(Op::LoadLocal(args_slot));
        } else {
            self.cur_mut().chunk.needs_arguments = true;
            self.cur_mut().chunk.emit(Op::LoadArguments);
        }
        Some(())
    }

    fn compile_function_frame(
        &mut self,
        name: &str,
        params: &[Param],
        body: &[Stmt],
        is_arrow: bool,
        parent_strict: bool,
    ) -> Option<u32> {
        let has_rest = params.last().is_some_and(|p| p.rest);
        let non_rest_count = if has_rest {
            params.len() - 1
        } else {
            params.len()
        };
        let arity = u16::try_from(non_rest_count).ok()?;
        self.enter_depth()?;
        let is_strict = parent_strict || has_use_strict_directive(body);
        let name_atom = self.heap.interner.intern(name);

        let mut param_set = HashSet::with_capacity(params.len());
        let mut has_complex_params = has_rest;
        let mut pat_names = Vec::new();
        for (i, p) in params.iter().enumerate() {
            if p.rest && i + 1 != params.len() {
                self.leave_depth();
                return None;
            }
            if p.rest && p.default.is_some() {
                self.leave_depth();
                return None;
            }
            if !matches!(p.pat, Pattern::Ident(_)) {
                has_complex_params = true;
            }
            if let Some(ref def_expr) = p.default {
                let _ = def_expr;
                has_complex_params = true;
            }
            pat_names.clear();
            if collect_pattern_names(&p.pat, &mut pat_names).is_none() {
                self.leave_depth();
                return None;
            }
            for pn in &pat_names {
                if !param_set.insert(pn.clone()) {
                    self.leave_depth();
                    return None;
                }
            }
        }

        let mut hoisted_vars = Vec::new();
        let mut hoisted_var_set = HashSet::new();
        if collect_hoisted_vars(body, &mut hoisted_vars, &mut hoisted_var_set).is_none() {
            self.leave_depth();
            return None;
        }
        if has_complex_params && hoisted_vars.iter().any(|v| param_set.contains(v)) {
            self.leave_depth();
            return None;
        }

        let needs_lexical_this =
            (self.frames.is_empty() || !is_arrow) && stmts_have_nested_arrow_this(body);
        let needs_lexical_args = !is_arrow && stmts_have_nested_arrow_arguments(body);
        self.frames
            .push(FnCompiler::new(name_atom, arity, is_arrow, is_strict, false));

        let body_ok = (|| -> Option<()> {
            let mut param_slots: Vec<(Option<usize>, u16)> = Vec::with_capacity(non_rest_count);
            for p in &params[..non_rest_count] {
                if let Pattern::Ident(ref pn) = p.pat {
                    let (idx, slot) = self.cur_mut().declare_local(
                        pn.clone(),
                        false,
                        true,
                        false,
                        !has_complex_params,
                    )?;
                    param_slots.push((Some(idx), slot));
                } else {
                    let (_, slot) =
                        self.cur_mut()
                            .declare_local(String::new(), false, false, false, true)?;
                    param_slots.push((None, slot));
                }
            }

            let rest_local = if has_rest {
                let rest_p = params.last()?;
                let pair = if let Pattern::Ident(ref rn) = rest_p.pat {
                    let (idx, rslot) = self.cur_mut().declare_local(
                        rn.clone(),
                        false,
                        true,
                        false,
                        !has_complex_params,
                    )?;
                    (Some(idx), rslot)
                } else {
                    let (_, rslot) =
                        self.cur_mut()
                            .declare_local(String::new(), false, false, false, true)?;
                    (None, rslot)
                };
                self.cur_mut().chunk.rest_slot = Some(pair.1);
                Some(pair)
            } else {
                None
            };

            if has_complex_params {
                for (i, p) in params[..non_rest_count].iter().enumerate() {
                    let (local_idx_opt, slot) = param_slots[i];
                    if let Some(ref def_expr) = p.default {
                        self.cur_mut().chunk.emit(Op::LoadLocal(slot));
                        self.cur_mut().chunk.emit(Op::LoadUndef);
                        self.cur_mut().chunk.emit(Op::StrictEq);
                        let skip = self.cur_mut().chunk.emit(Op::JumpIfFalse(0));
                        self.compile_expr(def_expr)?;
                        self.cur_mut().chunk.emit(Op::StoreLocal(slot));
                        self.cur_mut().chunk.emit(Op::Pop);
                        self.patch_jump_here(skip)?;
                    }
                    if let Some(idx) = local_idx_opt {
                        self.cur_mut().locals[idx].initialized = true;
                    } else {
                        self.cur_mut().chunk.emit(Op::LoadLocal(slot));
                        self.compile_pattern_bind(
                            &p.pat,
                            PatternBindMode::FreshLocal { is_const: false },
                        )?;
                    }
                }
                if let Some((rest_idx_opt, rslot)) = rest_local {
                    let rest_p = params.last()?;
                    if let Some(idx) = rest_idx_opt {
                        self.cur_mut().locals[idx].initialized = true;
                    } else {
                        self.cur_mut().chunk.emit(Op::LoadLocal(rslot));
                        self.compile_pattern_bind(
                            &rest_p.pat,
                            PatternBindMode::FreshLocal { is_const: false },
                        )?;
                    }
                }
            }

            if needs_lexical_this {
                let (_, this_slot) = self
                    .cur_mut()
                    .declare_local(String::new(), true, false, false, true)?;
                self.cur_mut().lexical_this_slot = Some(this_slot);
                self.cur_mut().chunk.emit(Op::LoadThis);
                self.cur_mut().chunk.emit(Op::StoreLocal(this_slot));
                self.cur_mut().chunk.emit(Op::Pop);
            }

            if needs_lexical_args {
                let (_, args_slot) = self
                    .cur_mut()
                    .declare_local(String::new(), true, false, false, true)?;
                self.cur_mut().lexical_arguments_slot = Some(args_slot);
                self.cur_mut().chunk.needs_arguments = true;
                self.cur_mut().chunk.emit(Op::LoadArguments);
                self.cur_mut().chunk.emit(Op::StoreLocal(args_slot));
                self.cur_mut().chunk.emit(Op::Pop);
            }

            for vname in &hoisted_vars {
                if !param_set.contains(vname) {
                    self.cur_mut()
                        .declare_local(vname.clone(), false, true, false, true)?;
                }
            }

            self.predeclare_block_bindings(body, false, None)?;
            self.hoist_block_fn_decls(body, false)?;
            for stmt in body {
                if matches!(stmt, Stmt::FnDecl { .. }) {
                    continue;
                }
                self.compile_stmt(stmt)?;
            }

            self.cur_mut().emit_close_all_captured();
            self.cur_mut().chunk.emit(Op::LoadUndef);
            self.cur_mut().chunk.emit(Op::Return);
            Some(())
        })();

        let frame = self.frames.pop();
        self.leave_depth();
        body_ok?;
        let finished = frame?.finish()?;
        Some(self.pool.push(finished))
    }

    fn compile_script_frame(&mut self, stmts: &[Stmt]) -> Option<u32> {
        self.enter_depth()?;
        let is_strict = has_use_strict_directive(stmts);
        let name_atom = self.heap.interner.intern("<script>");

        let mut hoisted_vars = Vec::new();
        let mut hoisted_var_set = HashSet::new();
        if collect_hoisted_vars(stmts, &mut hoisted_vars, &mut hoisted_var_set).is_none() {
            self.leave_depth();
            return None;
        }

        let needs_lexical_this = stmts_have_nested_arrow_this(stmts);
        self.frames
            .push(FnCompiler::new(name_atom, 0, false, is_strict, true));

        let body_ok = (|| -> Option<()> {
            let (_, cslot) = self
                .cur_mut()
                .declare_local(String::new(), false, false, false, true)?;
            self.cur_mut().completion_slot = Some(cslot);
            self.cur_mut().chunk.emit(Op::LoadUndef);
            self.cur_mut().chunk.emit(Op::StoreLocal(cslot));
            self.cur_mut().chunk.emit(Op::Pop);

            if needs_lexical_this {
                let (_, this_slot) = self
                    .cur_mut()
                    .declare_local(String::new(), true, false, false, true)?;
                self.cur_mut().lexical_this_slot = Some(this_slot);
                self.cur_mut().chunk.emit(Op::LoadThis);
                self.cur_mut().chunk.emit(Op::StoreLocal(this_slot));
                self.cur_mut().chunk.emit(Op::Pop);
            }

            self.predeclare_block_bindings(stmts, true, Some(&hoisted_var_set))?;

            for vname in &hoisted_vars {
                let atom = self.heap.interner.intern(vname);
                self.cur_mut().chunk.emit(Op::LoadUndef);
                self.cur_mut().chunk.emit(Op::StoreGlobal(atom.0));
                self.cur_mut().chunk.emit(Op::Pop);
            }

            self.hoist_block_fn_decls(stmts, true)?;

            for stmt in stmts {
                if matches!(stmt, Stmt::FnDecl { .. }) {
                    continue;
                }
                self.compile_stmt(stmt)?;
            }

            self.cur_mut().emit_close_all_captured();
            self.cur_mut().chunk.emit(Op::LoadLocal(cslot));
            self.cur_mut().chunk.emit(Op::Return);
            Some(())
        })();

        let frame = self.frames.pop();
        self.leave_depth();
        body_ok?;
        let finished = frame?.finish()?;
        Some(self.pool.push(finished))
    }

    fn predeclare_block_bindings(
        &mut self,
        stmts: &[Stmt],
        is_script_top: bool,
        script_vars: Option<&HashSet<String>>,
    ) -> Option<()> {
        let cur_depth = self.cur().scope_depth;
        for stmt in stmts {
            match stmt {
                Stmt::Decl {
                    pat,
                    is_const,
                    is_var,
                    ..
                } => {
                    let mut names = Vec::new();
                    collect_pattern_names(pat, &mut names)?;
                    if *is_var {
                        continue;
                    }
                    for name in names {
                        if is_script_top && script_vars.is_some_and(|sv| sv.contains(&name)) {
                            return None;
                        }
                        if self
                            .cur()
                            .locals
                            .iter()
                            .any(|l| l.depth == cur_depth && l.name == name)
                        {
                            return None;
                        }
                        self.cur_mut()
                            .declare_local(name, *is_const, false, false, false)?;
                    }
                }
                Stmt::Decls(ds) => {
                    self.predeclare_block_bindings(ds, is_script_top, script_vars)?;
                }
                Stmt::FnDecl {
                    name,
                    is_async,
                    is_gen,
                    ..
                } => {
                    if *is_async || *is_gen || name == "arguments" {
                        return None;
                    }
                    if is_script_top {
                        if self
                            .cur()
                            .locals
                            .iter()
                            .any(|l| l.depth == 0 && l.name == *name)
                        {
                            return None;
                        }
                    } else if let Some(existing) = self
                        .cur()
                        .locals
                        .iter()
                        .find(|l| l.depth == cur_depth && l.name == *name)
                    {
                        if cur_depth == 0 {
                            if !existing.is_var && !existing.is_fn_decl {
                                return None;
                            }
                        } else if !existing.is_fn_decl {
                            return None;
                        }
                    } else {
                        self.cur_mut()
                            .declare_local(name.clone(), false, false, true, true)?;
                    }
                }
                _ => {}
            }
        }
        Some(())
    }

    fn hoist_block_fn_decls(&mut self, stmts: &[Stmt], is_script_top: bool) -> Option<()> {
        let cur_depth = self.cur().scope_depth;
        let parent_strict = self.cur().chunk.is_strict;
        for stmt in stmts {
            if let Stmt::FnDecl {
                name,
                params,
                body,
                is_async,
                is_gen,
                ..
            } = stmt
            {
                if *is_async || *is_gen || name == "arguments" {
                    return None;
                }
                let chunk_id =
                    self.compile_function_frame(name, params, body, false, parent_strict)?;
                self.cur_mut().chunk.emit(Op::CreateClosure(chunk_id));
                if is_script_top {
                    let atom = self.heap.interner.intern(name);
                    self.cur_mut().chunk.emit(Op::StoreGlobal(atom.0));
                    self.cur_mut().chunk.emit(Op::Pop);
                } else {
                    let slot = self
                        .cur()
                        .locals
                        .iter()
                        .rev()
                        .find(|l| l.depth == cur_depth && l.name == *name)?
                        .slot;
                    self.cur_mut().chunk.emit(Op::StoreLocal(slot));
                    self.cur_mut().chunk.emit(Op::Pop);
                }
            }
        }
        Some(())
    }

    fn compile_block_stmts(&mut self, stmts: &[Stmt]) -> Option<()> {
        self.predeclare_block_bindings(stmts, false, None)?;
        self.hoist_block_fn_decls(stmts, false)?;
        for stmt in stmts {
            if matches!(stmt, Stmt::FnDecl { .. }) {
                continue;
            }
            self.compile_stmt(stmt)?;
        }
        Some(())
    }

    fn compile_stmt(&mut self, stmt: &Stmt) -> Option<()> {
        self.enter_depth()?;
        let res = self.compile_stmt_inner(stmt);
        self.leave_depth();
        res
    }

    fn compile_stmt_inner(&mut self, stmt: &Stmt) -> Option<()> {
        match stmt {
            Stmt::Empty => Some(()),
            Stmt::Block(stmts) => {
                self.cur_mut().begin_scope();
                let res = self.compile_block_stmts(stmts);
                self.cur_mut().end_scope();
                res
            }
            Stmt::Decls(decls) => {
                for d in decls {
                    self.compile_stmt(d)?;
                }
                Some(())
            }
            Stmt::Decl {
                pat,
                init,
                is_const,
                is_var,
            } => self.compile_decl(pat, init.as_ref(), *is_const, *is_var),
            Stmt::Expr(expr) => {
                self.compile_expr(expr)?;
                if let Some(cslot) = self.cur().completion_slot {
                    self.cur_mut().chunk.emit(Op::StoreLocal(cslot));
                }
                self.cur_mut().chunk.emit(Op::Pop);
                Some(())
            }
            Stmt::Return(expr_opt) => {
                if self.cur().is_script {
                    return None;
                }
                if let Some(expr) = expr_opt {
                    self.compile_expr(expr)?;
                } else {
                    self.cur_mut().chunk.emit(Op::LoadUndef);
                }
                self.emit_return_with_finally()?;
                Some(())
            }
            Stmt::If(cond, then_stmt, else_stmt) => {
                self.compile_expr(cond)?;
                let j_false = self.cur_mut().chunk.emit(Op::JumpIfFalse(0));
                self.compile_stmt(then_stmt)?;
                if let Some(else_s) = else_stmt {
                    let j_end = self.cur_mut().chunk.emit(Op::Jump(0));
                    self.patch_jump_here(j_false)?;
                    self.compile_stmt(else_s)?;
                    self.patch_jump_here(j_end)?;
                } else {
                    self.patch_jump_here(j_false)?;
                }
                Some(())
            }
            Stmt::While(cond, body) => self.compile_while(cond, body, None),
            Stmt::DoWhile(body, cond) => self.compile_do_while(body, cond, None),
            Stmt::For {
                init,
                cond,
                update,
                body,
            } => self.compile_for(init.as_deref(), cond.as_ref(), update.as_ref(), body, None),
            Stmt::ForOf {
                pat,
                assign_lhs,
                expr,
                body,
                is_in,
                is_var,
                is_await,
            } => {
                if *is_await {
                    return None;
                }
                self.compile_for_of(pat, assign_lhs.as_ref(), expr, body, *is_in, *is_var, None)
            }
            Stmt::Labeled(lbl, inner) => {
                if self
                    .cur()
                    .loops
                    .iter()
                    .any(|l| l.label.as_deref() == Some(lbl.as_str()))
                {
                    return None;
                }
                match inner.as_ref() {
                    Stmt::While(cond, body) => {
                        self.compile_while(cond, body, Some(lbl.clone()))
                    }
                    Stmt::DoWhile(body, cond) => {
                        self.compile_do_while(body, cond, Some(lbl.clone()))
                    }
                    Stmt::For {
                        init,
                        cond,
                        update,
                        body,
                    } => self.compile_for(
                        init.as_deref(),
                        cond.as_ref(),
                        update.as_ref(),
                        body,
                        Some(lbl.clone()),
                    ),
                    Stmt::ForOf {
                        pat,
                        assign_lhs,
                        expr,
                        body,
                        is_in,
                        is_var,
                        is_await: false,
                    } => self.compile_for_of(
                        pat,
                        assign_lhs.as_ref(),
                        expr,
                        body,
                        *is_in,
                        *is_var,
                        Some(lbl.clone()),
                    ),
                    _ => {
                        let cur_depth = self.cur().scope_depth;
                        let cur_try = self.cur().try_depth;
                        self.cur_mut().loops.push(LoopCtx {
                            label: Some(lbl.clone()),
                            is_switch: false,
                            is_labeled_block: true,
                            continue_target: None,
                            continue_patches: Vec::new(),
                            break_patches: Vec::new(),
                            break_scope_depth: cur_depth,
                            continue_scope_depth: cur_depth,
                            try_depth: cur_try,
                        });
                        let inner_res = self.compile_stmt(inner);
                        let loop_ctx = self.cur_mut().loops.pop()?;
                        inner_res?;
                        for bp in loop_ctx.break_patches {
                            self.patch_jump_here(bp)?;
                        }
                        Some(())
                    }
                }
            }
            Stmt::Switch(disc, cases) => self.compile_switch(disc, cases),
            Stmt::Try {
                body,
                catch_pat,
                catch_body,
                finally_body,
            } => self.compile_try(body, catch_pat.as_ref(), catch_body.as_deref(), finally_body.as_deref()),
            Stmt::Throw(expr) => {
                self.compile_expr(expr)?;
                self.cur_mut().chunk.emit(Op::Throw);
                Some(())
            }
            Stmt::Break(lbl_opt) => {
                let loop_idx = match lbl_opt {
                    None => self.cur().loops.iter().rposition(|l| !l.is_labeled_block)?,
                    Some(lbl) => self
                        .cur()
                        .loops
                        .iter()
                        .rposition(|l| l.label.as_deref() == Some(lbl.as_str()))?,
                };
                self.emit_abrupt_jump(false, loop_idx)
            }
            Stmt::Continue(lbl_opt) => {
                let loop_idx = match lbl_opt {
                    None => self
                        .cur()
                        .loops
                        .iter()
                        .rposition(|l| !l.is_switch && !l.is_labeled_block)?,
                    Some(lbl) => {
                        let idx = self
                            .cur()
                            .loops
                            .iter()
                            .rposition(|l| l.label.as_deref() == Some(lbl.as_str()))?;
                        let lctx = &self.cur().loops[idx];
                        if lctx.is_switch || lctx.is_labeled_block {
                            return None;
                        }
                        idx
                    }
                };
                self.emit_abrupt_jump(true, loop_idx)
            }
            Stmt::FnDecl { .. }
            | Stmt::With(..)
            | Stmt::ClassDecl { .. }
            | Stmt::AsyncWhile { .. }
            | Stmt::AwaitAssign { .. }
            | Stmt::YieldAssign { .. }
            | Stmt::Import { .. }
            | Stmt::ExportDefault(..)
            | Stmt::ExportNamed(..)
            | Stmt::ExportDecl(..)
            | Stmt::ExportReexport { .. } => None,
        }
    }

    fn compile_decl(
        &mut self,
        pat: &Pattern,
        init: Option<&Expr>,
        is_const: bool,
        is_var: bool,
    ) -> Option<()> {
        if let Pattern::Ident(name) = pat {
            if name == "arguments" {
                return None;
            }
            if is_var {
                if self
                    .cur()
                    .locals
                    .iter()
                    .any(|l| l.depth > 0 && l.name == *name)
                {
                    return None;
                }
                if self.cur().is_script {
                    if let Some(init_expr) = init {
                        self.compile_expr(init_expr)?;
                        let atom = self.heap.interner.intern(name);
                        self.cur_mut().chunk.emit(Op::StoreGlobal(atom.0));
                        self.cur_mut().chunk.emit(Op::Pop);
                    }
                    return Some(());
                }
                let slot = self
                    .cur()
                    .locals
                    .iter()
                    .find(|l| l.depth == 0 && l.name == *name)?
                    .slot;
                if let Some(init_expr) = init {
                    self.compile_expr(init_expr)?;
                    self.cur_mut().chunk.emit(Op::StoreLocal(slot));
                    self.cur_mut().chunk.emit(Op::Pop);
                }
                return Some(());
            }

            let cur_depth = self.cur().scope_depth;
            let (local_idx, slot) = if let Some(idx) = self
                .cur()
                .locals
                .iter()
                .rposition(|l| l.depth == cur_depth && l.name == *name)
            {
                (idx, self.cur().locals[idx].slot)
            } else {
                self.cur_mut()
                    .declare_local(name.clone(), is_const, false, false, false)?
            };

            if let Some(init_expr) = init {
                self.compile_expr(init_expr)?;
            } else {
                if is_const {
                    return None;
                }
                self.cur_mut().chunk.emit(Op::LoadUndef);
            }
            self.cur_mut().chunk.emit(Op::StoreLocal(slot));
            self.cur_mut().chunk.emit(Op::Pop);
            self.cur_mut().locals[local_idx].initialized = true;
            return Some(());
        }

        let init_expr = init?;
        self.compile_expr(init_expr)?;
        let mode = if is_var {
            PatternBindMode::Var
        } else {
            PatternBindMode::LexDecl { is_const }
        };
        self.compile_pattern_bind(pat, mode)
    }

    fn compile_pattern_bind(&mut self, pat: &Pattern, mode: PatternBindMode) -> Option<()> {
        self.enter_depth()?;
        let res = self.compile_pattern_bind_inner(pat, mode);
        self.leave_depth();
        res
    }

    fn compile_pattern_bind_inner(&mut self, pat: &Pattern, mode: PatternBindMode) -> Option<()> {
        match pat {
            Pattern::Ident(name) => {
                if name == "arguments" {
                    return None;
                }
                match mode {
                    PatternBindMode::Var => {
                        if self
                            .cur()
                            .locals
                            .iter()
                            .any(|l| l.depth > 0 && l.name == *name)
                        {
                            return None;
                        }
                        if self.cur().is_script {
                            let atom = self.heap.interner.intern(name);
                            self.cur_mut().chunk.emit(Op::StoreGlobal(atom.0));
                            self.cur_mut().chunk.emit(Op::Pop);
                            Some(())
                        } else {
                            let slot = self
                                .cur()
                                .locals
                                .iter()
                                .find(|l| l.depth == 0 && l.name == *name)?
                                .slot;
                            self.cur_mut().chunk.emit(Op::StoreLocal(slot));
                            self.cur_mut().chunk.emit(Op::Pop);
                            Some(())
                        }
                    }
                    PatternBindMode::LexDecl { is_const } => {
                        let cur_depth = self.cur().scope_depth;
                        let (local_idx, slot) = if let Some(idx) = self
                            .cur()
                            .locals
                            .iter()
                            .rposition(|l| l.depth == cur_depth && l.name == *name)
                        {
                            if self.cur().locals[idx].initialized {
                                return None;
                            }
                            (idx, self.cur().locals[idx].slot)
                        } else {
                            self.cur_mut()
                                .declare_local(name.clone(), is_const, false, false, false)?
                        };
                        self.cur_mut().chunk.emit(Op::StoreLocal(slot));
                        self.cur_mut().chunk.emit(Op::Pop);
                        self.cur_mut().locals[local_idx].initialized = true;
                        Some(())
                    }
                    PatternBindMode::FreshLocal { is_const } => {
                        let cur_depth = self.cur().scope_depth;
                        if self
                            .cur()
                            .locals
                            .iter()
                            .any(|l| l.depth == cur_depth && l.name == *name)
                        {
                            return None;
                        }
                        let (_, slot) = self
                            .cur_mut()
                            .declare_local(name.clone(), is_const, false, false, true)?;
                        self.cur_mut().chunk.emit(Op::StoreLocal(slot));
                        self.cur_mut().chunk.emit(Op::Pop);
                        Some(())
                    }
                }
            }
            Pattern::Arr(elems) => {
                self.cur_mut().chunk.emit(Op::IterToArray);
                if elems.is_empty() {
                    self.cur_mut().chunk.emit(Op::Pop);
                    return Some(());
                }
                let locals_before = self.cur().locals.len();
                let saved_slot = self.cur().next_slot;
                let res = (|| -> Option<()> {
                    let t_arr = self.cur_mut().alloc_slot()?;
                    self.cur_mut().chunk.emit(Op::StoreLocal(t_arr));
                    self.cur_mut().chunk.emit(Op::Pop);
                    for (i, el) in elems.iter().enumerate() {
                        match el {
                            PatElem::Hole => {}
                            PatElem::Rest(rname) => {
                                if i + 1 != elems.len() {
                                    return None;
                                }
                                let start = u16::try_from(i).ok()?;
                                self.cur_mut().chunk.emit(Op::LoadLocal(t_arr));
                                self.cur_mut().chunk.emit(Op::ArraySlice(start));
                                self.compile_pattern_bind(
                                    &Pattern::Ident(rname.clone()),
                                    mode,
                                )?;
                            }
                            PatElem::Item(sub, def_expr) => {
                                let idx_i32 = i32::try_from(i).ok()?;
                                self.cur_mut().chunk.emit(Op::LoadLocal(t_arr));
                                self.cur_mut().chunk.emit(Op::LoadI32(idx_i32));
                                self.cur_mut().chunk.emit(Op::GetElem);
                                if let Some(def) = def_expr {
                                    self.cur_mut().chunk.emit(Op::Dup);
                                    self.cur_mut().chunk.emit(Op::LoadUndef);
                                    self.cur_mut().chunk.emit(Op::StrictEq);
                                    let skip = self.cur_mut().chunk.emit(Op::JumpIfFalse(0));
                                    self.cur_mut().chunk.emit(Op::Pop);
                                    self.compile_expr(def)?;
                                    self.patch_jump_here(skip)?;
                                }
                                self.compile_pattern_bind(sub, mode)?;
                            }
                        }
                    }
                    Some(())
                })();
                if self.cur().locals.len() == locals_before {
                    self.cur_mut().next_slot = saved_slot;
                }
                res
            }
            Pattern::Obj(props, rest) => {
                if props.is_empty() && rest.is_none() {
                    self.cur_mut().chunk.emit(Op::ObjectRest(0));
                    self.cur_mut().chunk.emit(Op::Pop);
                    return Some(());
                }
                let locals_before = self.cur().locals.len();
                let saved_slot = self.cur().next_slot;
                let res = (|| -> Option<()> {
                    let t_obj = self.cur_mut().alloc_slot()?;
                    self.cur_mut().chunk.emit(Op::StoreLocal(t_obj));
                    self.cur_mut().chunk.emit(Op::Pop);

                    let mut excl_keys: Vec<ExcludedKey> = Vec::new();
                    for (key, sub, def_expr) in props {
                        match key {
                            ObjPatKey::Static(key_str) => {
                                let atom = self.heap.interner.intern(key_str);
                                if rest.is_some() {
                                    excl_keys.push(ExcludedKey::Static(atom));
                                }
                                self.cur_mut().chunk.emit(Op::LoadLocal(t_obj));
                                let ic = self.cur_mut().chunk.try_alloc_get_ic()?;
                                self.cur_mut().chunk.emit(Op::GetPropIC(atom.0, ic));
                            }
                            ObjPatKey::Computed(key_expr) => {
                                self.cur_mut().chunk.emit(Op::LoadLocal(t_obj));
                                self.compile_expr(key_expr)?;
                                if rest.is_some() {
                                    let k_slot = self.cur_mut().alloc_slot()?;
                                    self.cur_mut().chunk.emit(Op::StoreLocal(k_slot));
                                    excl_keys.push(ExcludedKey::Slot(k_slot));
                                }
                                self.cur_mut().chunk.emit(Op::GetElem);
                            }
                        }
                        if let Some(def) = def_expr {
                            self.cur_mut().chunk.emit(Op::Dup);
                            self.cur_mut().chunk.emit(Op::LoadUndef);
                            self.cur_mut().chunk.emit(Op::StrictEq);
                            let skip = self.cur_mut().chunk.emit(Op::JumpIfFalse(0));
                            self.cur_mut().chunk.emit(Op::Pop);
                            self.compile_expr(def)?;
                            self.patch_jump_here(skip)?;
                        }
                        self.compile_pattern_bind(sub, mode)?;
                    }

                    if let Some(rname) = rest {
                        let excl_count = u16::try_from(excl_keys.len()).ok()?;
                        self.cur_mut().chunk.emit(Op::LoadLocal(t_obj));
                        for ek in excl_keys {
                            match ek {
                                ExcludedKey::Static(atom) => {
                                    let c = self
                                        .cur_mut()
                                        .chunk
                                        .try_add_const(Value::from_atom(atom))?;
                                    self.cur_mut().chunk.emit(Op::LoadConst(c));
                                }
                                ExcludedKey::Slot(k_slot) => {
                                    self.cur_mut().chunk.emit(Op::LoadLocal(k_slot));
                                }
                            }
                        }
                        self.cur_mut().chunk.emit(Op::ObjectRest(excl_count));
                        self.compile_pattern_bind(&Pattern::Ident(rname.clone()), mode)?;
                    }
                    Some(())
                })();
                if self.cur().locals.len() == locals_before {
                    self.cur_mut().next_slot = saved_slot;
                }
                res
            }
        }
    }

    fn compile_assign_target(&mut self, lhs: &Expr) -> Option<()> {
        self.enter_depth()?;
        let res = self.compile_assign_target_inner(lhs);
        self.leave_depth();
        res
    }

    fn compile_assign_target_inner(&mut self, lhs: &Expr) -> Option<()> {
        match lhs {
            Expr::Ident(name) => {
                let binding = self.resolve_var(name)?;
                match binding {
                    VarBinding::Local { is_const: true, .. }
                    | VarBinding::Upvalue { is_const: true, .. } => return None,
                    _ => {}
                }
                self.emit_store_var(binding);
                self.cur_mut().chunk.emit(Op::Pop);
                Some(())
            }
            Expr::Member(obj, prop, false) => {
                if has_optional_chain(obj) {
                    return None;
                }
                let saved_slot = self.cur().next_slot;
                let res = (|| -> Option<()> {
                    let t_val = self.cur_mut().alloc_slot()?;
                    self.cur_mut().chunk.emit(Op::StoreLocal(t_val));
                    self.cur_mut().chunk.emit(Op::Pop);
                    self.compile_expr(obj)?;
                    self.cur_mut().chunk.emit(Op::LoadLocal(t_val));
                    let atom = self.heap.interner.intern(prop);
                    let ic = self.cur_mut().chunk.try_alloc_set_ic()?;
                    self.cur_mut().chunk.emit(Op::SetPropIC(atom.0, ic));
                    self.cur_mut().chunk.emit(Op::Pop);
                    Some(())
                })();
                self.cur_mut().next_slot = saved_slot;
                res
            }
            Expr::Index(obj, key, false) => {
                if has_optional_chain(obj) {
                    return None;
                }
                let saved_slot = self.cur().next_slot;
                let res = (|| -> Option<()> {
                    let t_val = self.cur_mut().alloc_slot()?;
                    self.cur_mut().chunk.emit(Op::StoreLocal(t_val));
                    self.cur_mut().chunk.emit(Op::Pop);
                    self.compile_expr(obj)?;
                    self.compile_expr(key)?;
                    self.cur_mut().chunk.emit(Op::LoadLocal(t_val));
                    self.cur_mut().chunk.emit(Op::SetElem);
                    self.cur_mut().chunk.emit(Op::Pop);
                    Some(())
                })();
                self.cur_mut().next_slot = saved_slot;
                res
            }
            Expr::Arr(elems) => {
                self.cur_mut().chunk.emit(Op::IterToArray);
                if elems.is_empty() {
                    self.cur_mut().chunk.emit(Op::Pop);
                    return Some(());
                }
                let saved_slot = self.cur().next_slot;
                let res = (|| -> Option<()> {
                    let t_arr = self.cur_mut().alloc_slot()?;
                    self.cur_mut().chunk.emit(Op::StoreLocal(t_arr));
                    self.cur_mut().chunk.emit(Op::Pop);
                    for (i, el) in elems.iter().enumerate() {
                        match el {
                            ArrElem::Hole => {}
                            ArrElem::Spread(target) => {
                                if i + 1 != elems.len() {
                                    return None;
                                }
                                let start = u16::try_from(i).ok()?;
                                self.cur_mut().chunk.emit(Op::LoadLocal(t_arr));
                                self.cur_mut().chunk.emit(Op::ArraySlice(start));
                                self.compile_assign_target(target)?;
                            }
                            ArrElem::Val(inner) => {
                                let idx_i32 = i32::try_from(i).ok()?;
                                self.cur_mut().chunk.emit(Op::LoadLocal(t_arr));
                                self.cur_mut().chunk.emit(Op::LoadI32(idx_i32));
                                self.cur_mut().chunk.emit(Op::GetElem);
                                if let Expr::Assign(op, tgt, def) = inner {
                                    if op == "=" {
                                        self.cur_mut().chunk.emit(Op::Dup);
                                        self.cur_mut().chunk.emit(Op::LoadUndef);
                                        self.cur_mut().chunk.emit(Op::StrictEq);
                                        let skip = self.cur_mut().chunk.emit(Op::JumpIfFalse(0));
                                        self.cur_mut().chunk.emit(Op::Pop);
                                        self.compile_expr(def)?;
                                        self.patch_jump_here(skip)?;
                                        self.compile_assign_target(tgt)?;
                                        continue;
                                    }
                                }
                                self.compile_assign_target(inner)?;
                            }
                        }
                    }
                    Some(())
                })();
                self.cur_mut().next_slot = saved_slot;
                res
            }
            Expr::Obj(props) => {
                if props.is_empty() {
                    self.cur_mut().chunk.emit(Op::ObjectRest(0));
                    self.cur_mut().chunk.emit(Op::Pop);
                    return Some(());
                }
                let has_rest = props.iter().any(|p| matches!(p, ObjProp::Spread(_)));
                let saved_slot = self.cur().next_slot;
                let res = (|| -> Option<()> {
                    let t_obj = self.cur_mut().alloc_slot()?;
                    self.cur_mut().chunk.emit(Op::StoreLocal(t_obj));
                    self.cur_mut().chunk.emit(Op::Pop);

                    let mut excl_keys: Vec<ExcludedKey> = Vec::new();
                    for (idx, prop) in props.iter().enumerate() {
                        match prop {
                            ObjProp::Prop(key_str, inner) => {
                                let atom = self.heap.interner.intern(key_str);
                                if has_rest {
                                    excl_keys.push(ExcludedKey::Static(atom));
                                }
                                self.cur_mut().chunk.emit(Op::LoadLocal(t_obj));
                                let ic = self.cur_mut().chunk.try_alloc_get_ic()?;
                                self.cur_mut().chunk.emit(Op::GetPropIC(atom.0, ic));
                                if let Expr::Assign(op, tgt, def) = inner {
                                    if op == "=" {
                                        self.cur_mut().chunk.emit(Op::Dup);
                                        self.cur_mut().chunk.emit(Op::LoadUndef);
                                        self.cur_mut().chunk.emit(Op::StrictEq);
                                        let skip = self.cur_mut().chunk.emit(Op::JumpIfFalse(0));
                                        self.cur_mut().chunk.emit(Op::Pop);
                                        self.compile_expr(def)?;
                                        self.patch_jump_here(skip)?;
                                        self.compile_assign_target(tgt)?;
                                        continue;
                                    }
                                }
                                self.compile_assign_target(inner)?;
                            }
                            ObjProp::Computed(key_expr, inner) => {
                                self.cur_mut().chunk.emit(Op::LoadLocal(t_obj));
                                self.compile_expr(key_expr)?;
                                if has_rest {
                                    let k_slot = self.cur_mut().alloc_slot()?;
                                    self.cur_mut().chunk.emit(Op::StoreLocal(k_slot));
                                    excl_keys.push(ExcludedKey::Slot(k_slot));
                                }
                                self.cur_mut().chunk.emit(Op::GetElem);
                                if let Expr::Assign(op, tgt, def) = inner {
                                    if op == "=" {
                                        self.cur_mut().chunk.emit(Op::Dup);
                                        self.cur_mut().chunk.emit(Op::LoadUndef);
                                        self.cur_mut().chunk.emit(Op::StrictEq);
                                        let skip = self.cur_mut().chunk.emit(Op::JumpIfFalse(0));
                                        self.cur_mut().chunk.emit(Op::Pop);
                                        self.compile_expr(def)?;
                                        self.patch_jump_here(skip)?;
                                        self.compile_assign_target(tgt)?;
                                        continue;
                                    }
                                }
                                self.compile_assign_target(inner)?;
                            }
                            ObjProp::Spread(target) => {
                                if idx + 1 != props.len() {
                                    return None;
                                }
                                let excl_count = u16::try_from(excl_keys.len()).ok()?;
                                self.cur_mut().chunk.emit(Op::LoadLocal(t_obj));
                                for ek in excl_keys.drain(..) {
                                    match ek {
                                        ExcludedKey::Static(atom) => {
                                            let c = self
                                                .cur_mut()
                                                .chunk
                                                .try_add_const(Value::from_atom(atom))?;
                                            self.cur_mut().chunk.emit(Op::LoadConst(c));
                                        }
                                        ExcludedKey::Slot(k_slot) => {
                                            self.cur_mut().chunk.emit(Op::LoadLocal(k_slot));
                                        }
                                    }
                                }
                                self.cur_mut().chunk.emit(Op::ObjectRest(excl_count));
                                self.compile_assign_target(target)?;
                            }
                            ObjProp::Getter(..)
                            | ObjProp::Setter(..)
                            | ObjProp::ComputedGetter(..)
                            | ObjProp::ComputedSetter(..) => return None,
                        }
                    }
                    Some(())
                })();
                self.cur_mut().next_slot = saved_slot;
                res
            }
            _ => None,
        }
    }

    fn compile_while(&mut self, cond: &Expr, body: &Stmt, label: Option<String>) -> Option<()> {
        let loop_start = self.cur().chunk.code.len();
        self.cur_mut().chunk.emit(Op::LoopCheck);
        self.compile_expr(cond)?;
        let j_exit = self.cur_mut().chunk.emit(Op::JumpIfFalse(0));

        let cur_depth = self.cur().scope_depth;
        let cur_try = self.cur().try_depth;
        self.cur_mut().loops.push(LoopCtx {
            label,
            is_switch: false,
            is_labeled_block: false,
            continue_target: Some(loop_start),
            continue_patches: Vec::new(),
            break_patches: Vec::new(),
            break_scope_depth: cur_depth,
            continue_scope_depth: cur_depth,
            try_depth: cur_try,
        });

        let body_res = self.compile_stmt(body);
        let loop_ctx = self.cur_mut().loops.pop()?;
        body_res?;
        self.emit_jump_to(loop_start)?;

        self.patch_jump_here(j_exit)?;
        for bp in loop_ctx.break_patches {
            self.patch_jump_here(bp)?;
        }
        Some(())
    }

    fn compile_do_while(&mut self, body: &Stmt, cond: &Expr, label: Option<String>) -> Option<()> {
        let loop_start = self.cur().chunk.code.len();
        self.cur_mut().chunk.emit(Op::LoopCheck);

        let cur_depth = self.cur().scope_depth;
        let cur_try = self.cur().try_depth;
        self.cur_mut().loops.push(LoopCtx {
            label,
            is_switch: false,
            is_labeled_block: false,
            continue_target: None,
            continue_patches: Vec::new(),
            break_patches: Vec::new(),
            break_scope_depth: cur_depth,
            continue_scope_depth: cur_depth,
            try_depth: cur_try,
        });

        let body_res = self.compile_stmt(body);
        if body_res.is_none() {
            self.cur_mut().loops.pop();
            return None;
        }

        let continue_patches =
            std::mem::take(&mut self.cur_mut().loops.last_mut()?.continue_patches);
        for cp in continue_patches {
            self.patch_jump_here(cp)?;
        }

        self.compile_expr(cond)?;
        self.emit_jump_if_true_to(loop_start)?;

        let loop_ctx = self.cur_mut().loops.pop()?;
        for bp in loop_ctx.break_patches {
            self.patch_jump_here(bp)?;
        }
        Some(())
    }

    #[allow(clippy::too_many_arguments)]
    fn compile_for_of(
        &mut self,
        pat: &Pattern,
        assign_lhs: Option<&Expr>,
        expr: &Expr,
        body: &Stmt,
        is_in: bool,
        is_var: bool,
        label: Option<String>,
    ) -> Option<()> {
        self.cur_mut().begin_scope();
        let res = (|| -> Option<()> {
            self.compile_expr(expr)?;
            self.cur_mut().chunk.emit(if is_in {
                Op::ForInKeys
            } else {
                Op::IterToArray
            });

            let arr_slot = self.cur_mut().alloc_slot()?;
            let idx_slot = self.cur_mut().alloc_slot()?;
            let len_slot = self.cur_mut().alloc_slot()?;
            self.cur_mut().chunk.emit(Op::StoreLocal(arr_slot));
            self.cur_mut().chunk.emit(Op::Pop);
            self.cur_mut().chunk.emit(Op::LoadI32(0));
            self.cur_mut().chunk.emit(Op::StoreLocal(idx_slot));
            self.cur_mut().chunk.emit(Op::Pop);
            self.cur_mut().chunk.emit(Op::LoadLocal(arr_slot));
            let len_atom = self.heap.interner.intern("length");
            let len_ic = self.cur_mut().chunk.try_alloc_get_ic()?;
            self.cur_mut().chunk.emit(Op::GetPropIC(len_atom.0, len_ic));
            self.cur_mut().chunk.emit(Op::StoreLocal(len_slot));
            self.cur_mut().chunk.emit(Op::Pop);

            let cond_start = self.cur().chunk.code.len();
            self.cur_mut().chunk.emit(Op::LoopCheck);
            self.cur_mut().chunk.emit(Op::LoadLocal(idx_slot));
            self.cur_mut().chunk.emit(Op::LoadLocal(len_slot));
            self.cur_mut().chunk.emit(Op::Lt);
            let j_exit = self.cur_mut().chunk.emit(Op::JumpIfFalse(0));

            let outer_depth = self.cur().scope_depth;
            let cur_try = self.cur().try_depth;
            self.cur_mut().loops.push(LoopCtx {
                label,
                is_switch: false,
                is_labeled_block: false,
                continue_target: None,
                continue_patches: Vec::new(),
                break_patches: Vec::new(),
                break_scope_depth: outer_depth,
                continue_scope_depth: outer_depth,
                try_depth: cur_try,
            });

            let body_res = if let Some(lhs) = assign_lhs {
                (|| -> Option<()> {
                    self.cur_mut().chunk.emit(Op::LoadLocal(arr_slot));
                    self.cur_mut().chunk.emit(Op::LoadLocal(idx_slot));
                    self.cur_mut().chunk.emit(Op::GetElem);
                    self.compile_assign_target(lhs)?;
                    self.compile_stmt(body)
                })()
            } else if is_var {
                (|| -> Option<()> {
                    self.cur_mut().chunk.emit(Op::LoadLocal(arr_slot));
                    self.cur_mut().chunk.emit(Op::LoadLocal(idx_slot));
                    self.cur_mut().chunk.emit(Op::GetElem);
                    self.compile_pattern_bind(pat, PatternBindMode::Var)?;
                    self.compile_stmt(body)
                })()
            } else {
                self.cur_mut().begin_scope();
                let iter_res = (|| -> Option<()> {
                    self.cur_mut().chunk.emit(Op::LoadLocal(arr_slot));
                    self.cur_mut().chunk.emit(Op::LoadLocal(idx_slot));
                    self.cur_mut().chunk.emit(Op::GetElem);
                    self.compile_pattern_bind(pat, PatternBindMode::FreshLocal { is_const: false })?;
                    self.compile_stmt(body)
                })();
                self.cur_mut().end_scope();
                iter_res
            };

            if body_res.is_none() {
                self.cur_mut().loops.pop();
                return None;
            }

            let continue_patches =
                std::mem::take(&mut self.cur_mut().loops.last_mut()?.continue_patches);
            for cp in continue_patches {
                self.patch_jump_here(cp)?;
            }

            self.cur_mut().chunk.emit(Op::IncLocal(idx_slot, 1));
            self.cur_mut().chunk.emit(Op::Pop);
            self.emit_jump_to(cond_start)?;

            let loop_ctx = self.cur_mut().loops.pop()?;
            self.patch_jump_here(j_exit)?;
            for bp in loop_ctx.break_patches {
                self.patch_jump_here(bp)?;
            }
            Some(())
        })();
        self.cur_mut().end_scope();
        res
    }

    fn compile_for(
        &mut self,
        init: Option<&Stmt>,
        cond: Option<&Expr>,
        update: Option<&Expr>,
        body: &Stmt,
        label: Option<String>,
    ) -> Option<()> {
        self.cur_mut().begin_scope();
        let res = (|| -> Option<()> {
            let locals_before = self.cur().locals.len();
            if let Some(init_stmt) = init {
                match init_stmt {
                    Stmt::Expr(e) => {
                        self.compile_expr(e)?;
                        self.cur_mut().chunk.emit(Op::Pop);
                    }
                    Stmt::Decl { .. } | Stmt::Decls(_) => {
                        self.compile_stmt(init_stmt)?;
                    }
                    _ => return None,
                }
            }
            let for_lex_locals: Vec<usize> = (locals_before..self.cur().locals.len()).collect();

            if !for_lex_locals.is_empty() && init.is_some_and(stmt_has_fn) {
                let init_close: Vec<u16> = for_lex_locals
                    .iter()
                    .filter_map(|&idx| {
                        let l = &self.cur().locals[idx];
                        l.is_captured.then_some(l.slot)
                    })
                    .collect();
                for slot in init_close {
                    self.cur_mut().chunk.emit(Op::CloseUpvalue(slot));
                }
            }

            let cond_start = self.cur().chunk.code.len();
            self.cur_mut().chunk.emit(Op::LoopCheck);

            let j_exit = if let Some(cond_expr) = cond {
                self.compile_expr(cond_expr)?;
                Some(self.cur_mut().chunk.emit(Op::JumpIfFalse(0)))
            } else {
                None
            };

            let cur_depth = self.cur().scope_depth;
            let cur_try = self.cur().try_depth;
            self.cur_mut().loops.push(LoopCtx {
                label,
                is_switch: false,
                is_labeled_block: false,
                continue_target: None,
                continue_patches: Vec::new(),
                break_patches: Vec::new(),
                break_scope_depth: cur_depth,
                continue_scope_depth: cur_depth,
                try_depth: cur_try,
            });

            self.compile_stmt(body)?;

            let continue_patches =
                std::mem::take(&mut self.cur_mut().loops.last_mut()?.continue_patches);
            for cp in continue_patches {
                self.patch_jump_here(cp)?;
            }

            let update_has_fn = update.is_some_and(expr_has_fn);
            if !for_lex_locals.is_empty() {
                let per_iter_close: Vec<u16> = for_lex_locals
                    .iter()
                    .filter_map(|&idx| {
                        let l = &self.cur().locals[idx];
                        (l.is_captured || update_has_fn).then_some(l.slot)
                    })
                    .collect();
                for slot in per_iter_close {
                    self.cur_mut().chunk.emit(Op::CloseUpvalue(slot));
                }
            }

            if let Some(update_expr) = update {
                self.compile_expr(update_expr)?;
                self.cur_mut().chunk.emit(Op::Pop);
                if update_has_fn && !for_lex_locals.is_empty() {
                    let post_update_close: Vec<u16> = for_lex_locals
                        .iter()
                        .filter_map(|&idx| {
                            let l = &self.cur().locals[idx];
                            l.is_captured.then_some(l.slot)
                        })
                        .collect();
                    for slot in post_update_close {
                        self.cur_mut().chunk.emit(Op::CloseUpvalue(slot));
                    }
                }
            }

            self.emit_jump_to(cond_start)?;

            let loop_ctx = self.cur_mut().loops.pop()?;
            if let Some(je) = j_exit {
                self.patch_jump_here(je)?;
            }
            for bp in loop_ctx.break_patches {
                self.patch_jump_here(bp)?;
            }
            Some(())
        })();
        self.cur_mut().end_scope();
        res
    }

    fn compile_switch(&mut self, disc: &Expr, cases: &[(Option<Expr>, Vec<Stmt>)]) -> Option<()> {
        self.cur_mut().begin_scope();
        let res = (|| -> Option<()> {
            let (_, disc_slot) = self
                .cur_mut()
                .declare_local(String::new(), false, false, false, true)?;
            self.compile_expr(disc)?;
            self.cur_mut().chunk.emit(Op::StoreLocal(disc_slot));
            self.cur_mut().chunk.emit(Op::Pop);

            let mut case_jumps: Vec<Option<usize>> = Vec::with_capacity(cases.len());
            let mut default_idx: Option<usize> = None;

            for (i, (label, _)) in cases.iter().enumerate() {
                if let Some(case_expr) = label {
                    self.cur_mut().chunk.emit(Op::LoadLocal(disc_slot));
                    self.compile_expr(case_expr)?;
                    self.cur_mut().chunk.emit(Op::StrictEq);
                    let j = self.cur_mut().chunk.emit(Op::JumpIfTrue(0));
                    case_jumps.push(Some(j));
                } else {
                    if default_idx.is_some() {
                        return None;
                    }
                    default_idx = Some(i);
                    case_jumps.push(None);
                }
            }

            let j_default_or_end = self.cur_mut().chunk.emit(Op::Jump(0));

            for (_, body) in cases {
                self.predeclare_block_bindings(body, false, None)?;
            }
            for (_, body) in cases {
                self.hoist_block_fn_decls(body, false)?;
            }

            let cur_depth = self.cur().scope_depth;
            let cur_try = self.cur().try_depth;
            self.cur_mut().loops.push(LoopCtx {
                label: None,
                is_switch: true,
                is_labeled_block: false,
                continue_target: None,
                continue_patches: Vec::new(),
                break_patches: Vec::new(),
                break_scope_depth: cur_depth,
                continue_scope_depth: cur_depth,
                try_depth: cur_try,
            });

            for (i, (_, body)) in cases.iter().enumerate() {
                if let Some(j) = case_jumps[i] {
                    self.patch_jump_here(j)?;
                }
                if default_idx == Some(i) {
                    self.patch_jump_here(j_default_or_end)?;
                }
                for stmt in body {
                    if matches!(stmt, Stmt::FnDecl { .. }) {
                        continue;
                    }
                    self.compile_stmt(stmt)?;
                }
            }

            if default_idx.is_none() {
                self.patch_jump_here(j_default_or_end)?;
            }

            let loop_ctx = self.cur_mut().loops.pop()?;
            for bp in loop_ctx.break_patches {
                self.patch_jump_here(bp)?;
            }
            Some(())
        })();
        self.cur_mut().end_scope();
        res
    }

    fn emit_return_with_finally(&mut self) -> Option<()> {
        if let Some((outer_try, scope_depth, comp_kind_slot, comp_val_slot)) =
            self.cur().finally_stack.last().map(|f| {
                (
                    f.outer_try_depth,
                    f.scope_depth,
                    f.comp_kind_slot,
                    f.comp_val_slot,
                )
            })
        {
            self.cur_mut().chunk.emit(Op::StoreLocal(comp_val_slot));
            self.cur_mut().chunk.emit(Op::Pop);
            self.cur_mut().chunk.emit(Op::LoadI32(2));
            self.cur_mut().chunk.emit(Op::StoreLocal(comp_kind_slot));
            self.cur_mut().chunk.emit(Op::Pop);
            let pops = self.cur().try_depth.checked_sub(outer_try)?;
            for _ in 0..pops {
                self.cur_mut().chunk.emit(Op::TryPop);
            }
            self.cur_mut().emit_close_above(scope_depth);
            let j = self.cur_mut().chunk.emit(Op::Jump(0));
            if let Some(f) = self.cur_mut().finally_stack.last_mut() {
                f.return_patches.push(j);
            }
            return Some(());
        }
        let try_depth = self.cur().try_depth;
        for _ in 0..try_depth {
            self.cur_mut().chunk.emit(Op::TryPop);
        }
        self.cur_mut().emit_close_all_captured();
        self.cur_mut().chunk.emit(Op::Return);
        Some(())
    }

    fn emit_abrupt_jump(&mut self, is_continue: bool, loop_idx: usize) -> Option<()> {
        let (target_depth, target_try, cont_target) = {
            let lctx = &self.cur().loops[loop_idx];
            if is_continue {
                (
                    lctx.continue_scope_depth,
                    lctx.try_depth,
                    lctx.continue_target,
                )
            } else {
                (lctx.break_scope_depth, lctx.try_depth, None)
            }
        };
        if let Some((outer_try, scope_depth, comp_kind_slot)) = self
            .cur()
            .finally_stack
            .last()
            .filter(|f| target_try <= f.outer_try_depth)
            .map(|f| (f.outer_try_depth, f.scope_depth, f.comp_kind_slot))
        {
            let code = {
                let f = self.cur_mut().finally_stack.last_mut()?;
                if let Some(pos) = f
                    .abrupt_jumps
                    .iter()
                    .position(|(_, ic, li, _)| *ic == is_continue && *li == loop_idx)
                {
                    f.abrupt_jumps[pos].0
                } else {
                    let c = 3i32.checked_add(i32::try_from(f.abrupt_jumps.len()).ok()?)?;
                    f.abrupt_jumps.push((c, is_continue, loop_idx, Vec::new()));
                    c
                }
            };
            self.cur_mut().chunk.emit(Op::LoadI32(code));
            self.cur_mut().chunk.emit(Op::StoreLocal(comp_kind_slot));
            self.cur_mut().chunk.emit(Op::Pop);
            let pops = self.cur().try_depth.checked_sub(outer_try)?;
            for _ in 0..pops {
                self.cur_mut().chunk.emit(Op::TryPop);
            }
            self.cur_mut().emit_close_above(scope_depth);
            let j = self.cur_mut().chunk.emit(Op::Jump(0));
            if let Some(f) = self.cur_mut().finally_stack.last_mut() {
                if let Some(entry) = f
                    .abrupt_jumps
                    .iter_mut()
                    .find(|(c, _, _, _)| *c == code)
                {
                    entry.3.push(j);
                }
            }
            return Some(());
        }

        let pops = self.cur().try_depth.checked_sub(target_try)?;
        for _ in 0..pops {
            self.cur_mut().chunk.emit(Op::TryPop);
        }
        self.cur_mut().emit_close_above(target_depth);
        if is_continue {
            if let Some(target) = cont_target {
                self.emit_jump_to(target)?;
            } else {
                let j = self.cur_mut().chunk.emit(Op::Jump(0));
                self.cur_mut().loops[loop_idx].continue_patches.push(j);
            }
        } else {
            let j = self.cur_mut().chunk.emit(Op::Jump(0));
            self.cur_mut().loops[loop_idx].break_patches.push(j);
        }
        Some(())
    }

    fn compile_try(
        &mut self,
        body: &[Stmt],
        catch_pat: Option<&Pattern>,
        catch_body: Option<&[Stmt]>,
        finally_body: Option<&[Stmt]>,
    ) -> Option<()> {
        if let Some(pat) = catch_pat {
            let mut names = Vec::new();
            collect_pattern_names(pat, &mut names)?;
        }

        let Some(finally_stmts) = finally_body else {
            let catch_stmts = catch_body?;
            let try_push_idx = self.cur_mut().chunk.emit(Op::TryPush(0));
            self.cur_mut().try_depth += 1;

            self.cur_mut().begin_scope();
            let try_slot_mark = self.cur().next_slot;
            self.cur_mut()
                .try_captured
                .push((try_slot_mark, Vec::new()));
            let body_res = self.compile_block_stmts(body);
            let try_captured_slots = self
                .cur_mut()
                .try_captured
                .pop()
                .map_or_else(Vec::new, |(_, slots)| slots);
            self.cur_mut().end_scope();
            self.cur_mut().try_depth -= 1;
            body_res?;

            self.cur_mut().chunk.emit(Op::TryPop);
            let j_end = self.cur_mut().chunk.emit(Op::Jump(0));

            let catch_ip = self.cur().chunk.code.len();
            self.cur_mut()
                .chunk
                .try_patch_try_push(try_push_idx, catch_ip)?;

            for slot in try_captured_slots {
                self.cur_mut().chunk.emit(Op::CloseUpvalue(slot));
            }

            self.cur_mut().begin_scope();
            let catch_res = (|| -> Option<()> {
                if let Some(pat) = catch_pat {
                    self.compile_pattern_bind(
                        pat,
                        PatternBindMode::FreshLocal { is_const: false },
                    )?;
                } else {
                    self.cur_mut().chunk.emit(Op::Pop);
                }
                self.compile_block_stmts(catch_stmts)
            })();
            self.cur_mut().end_scope();
            catch_res?;

            self.patch_jump_here(j_end)?;
            return Some(());
        };

        let comp_kind_slot = self.cur_mut().alloc_slot()?;
        let comp_val_slot = self.cur_mut().alloc_slot()?;
        self.cur_mut().chunk.emit(Op::LoadI32(0));
        self.cur_mut().chunk.emit(Op::StoreLocal(comp_kind_slot));
        self.cur_mut().chunk.emit(Op::Pop);

        let outer_try_depth = self.cur().try_depth;
        let outer_scope_depth = self.cur().scope_depth;
        let try_finally_push = self.cur_mut().chunk.emit(Op::TryPush(0));
        self.cur_mut().try_depth += 1;
        self.cur_mut().finally_stack.push(FinallyCtx {
            outer_try_depth,
            scope_depth: outer_scope_depth,
            comp_kind_slot,
            comp_val_slot,
            return_patches: Vec::new(),
            abrupt_jumps: Vec::new(),
        });

        let try_slot_mark = self.cur().next_slot;
        self.cur_mut()
            .try_captured
            .push((try_slot_mark, Vec::new()));

        let body_res = (|| -> Option<()> {
            if let Some(catch_stmts) = catch_body {
                let try_catch_push = self.cur_mut().chunk.emit(Op::TryPush(0));
                self.cur_mut().try_depth += 1;
                self.cur_mut().begin_scope();
                let inner_res = self.compile_block_stmts(body);
                self.cur_mut().end_scope();
                self.cur_mut().try_depth -= 1;
                inner_res?;

                self.cur_mut().chunk.emit(Op::TryPop);
                let j_after_catch = self.cur_mut().chunk.emit(Op::Jump(0));

                let catch_ip = self.cur().chunk.code.len();
                self.cur_mut()
                    .chunk
                    .try_patch_try_push(try_catch_push, catch_ip)?;

                self.cur_mut().begin_scope();
                let catch_res = (|| -> Option<()> {
                    if let Some(pat) = catch_pat {
                        self.compile_pattern_bind(
                            pat,
                            PatternBindMode::FreshLocal { is_const: false },
                        )?;
                    } else {
                        self.cur_mut().chunk.emit(Op::Pop);
                    }
                    self.compile_block_stmts(catch_stmts)
                })();
                self.cur_mut().end_scope();
                catch_res?;

                self.patch_jump_here(j_after_catch)?;
            } else {
                self.cur_mut().begin_scope();
                let inner_res = self.compile_block_stmts(body);
                self.cur_mut().end_scope();
                inner_res?;
            }
            Some(())
        })();

        let try_captured_slots = self
            .cur_mut()
            .try_captured
            .pop()
            .map_or_else(Vec::new, |(_, slots)| slots);
        self.cur_mut().try_depth -= 1;
        let fctx = self.cur_mut().finally_stack.pop()?;
        body_res?;

        self.cur_mut().chunk.emit(Op::TryPop);
        let j_normal_to_finally = self.cur_mut().chunk.emit(Op::Jump(0));

        let catch_finally_ip = self.cur().chunk.code.len();
        self.cur_mut()
            .chunk
            .try_patch_try_push(try_finally_push, catch_finally_ip)?;
        self.cur_mut().chunk.emit(Op::StoreLocal(comp_val_slot));
        self.cur_mut().chunk.emit(Op::Pop);
        self.cur_mut().chunk.emit(Op::LoadI32(1));
        self.cur_mut().chunk.emit(Op::StoreLocal(comp_kind_slot));
        self.cur_mut().chunk.emit(Op::Pop);

        let finally_ip = self.cur().chunk.code.len();
        self.patch_jump_here(j_normal_to_finally)?;
        for rp in fctx.return_patches {
            self.cur_mut().chunk.try_patch_jump_to(rp, finally_ip)?;
        }
        for (_, _, _, patches) in &fctx.abrupt_jumps {
            for &jp in patches {
                self.cur_mut().chunk.try_patch_jump_to(jp, finally_ip)?;
            }
        }
        for slot in try_captured_slots {
            self.cur_mut().chunk.emit(Op::CloseUpvalue(slot));
        }

        self.cur_mut().begin_scope();
        let fin_res = self.compile_block_stmts(finally_stmts);
        self.cur_mut().end_scope();
        fin_res?;

        // Normal completion: comp_kind == 0.
        self.cur_mut().chunk.emit(Op::LoadLocal(comp_kind_slot));
        self.cur_mut().chunk.emit(Op::LoadI32(0));
        self.cur_mut().chunk.emit(Op::StrictEq);
        let j_done = self.cur_mut().chunk.emit(Op::JumpIfTrue(0));

        // Throw completion: comp_kind == 1.
        self.cur_mut().chunk.emit(Op::LoadLocal(comp_kind_slot));
        self.cur_mut().chunk.emit(Op::LoadI32(1));
        self.cur_mut().chunk.emit(Op::StrictEq);
        let j_not_throw = self.cur_mut().chunk.emit(Op::JumpIfFalse(0));
        self.cur_mut().chunk.emit(Op::LoadLocal(comp_val_slot));
        self.cur_mut().chunk.emit(Op::Throw);
        self.patch_jump_here(j_not_throw)?;

        // Return completion: comp_kind == 2.
        self.cur_mut().chunk.emit(Op::LoadLocal(comp_kind_slot));
        self.cur_mut().chunk.emit(Op::LoadI32(2));
        self.cur_mut().chunk.emit(Op::StrictEq);
        let j_not_ret = self.cur_mut().chunk.emit(Op::JumpIfFalse(0));
        self.cur_mut().chunk.emit(Op::LoadLocal(comp_val_slot));
        self.emit_return_with_finally()?;
        self.patch_jump_here(j_not_ret)?;

        // Abrupt break/continue completions: comp_kind >= 3.
        for (code, is_continue, loop_idx, _) in fctx.abrupt_jumps {
            self.cur_mut().chunk.emit(Op::LoadLocal(comp_kind_slot));
            self.cur_mut().chunk.emit(Op::LoadI32(code));
            self.cur_mut().chunk.emit(Op::StrictEq);
            let j_skip = self.cur_mut().chunk.emit(Op::JumpIfFalse(0));
            self.emit_abrupt_jump(is_continue, loop_idx)?;
            self.patch_jump_here(j_skip)?;
        }

        self.patch_jump_here(j_done)?;
        Some(())
    }

    fn compile_expr(&mut self, expr: &Expr) -> Option<()> {
        self.enter_depth()?;
        let res = self.compile_expr_inner(expr);
        self.leave_depth();
        res
    }

    fn compile_expr_inner(&mut self, expr: &Expr) -> Option<()> {
        match expr {
            Expr::Undef => {
                self.cur_mut().chunk.emit(Op::LoadUndef);
                Some(())
            }
            Expr::Null => {
                self.cur_mut().chunk.emit(Op::LoadNull);
                Some(())
            }
            Expr::Bool(true) => {
                self.cur_mut().chunk.emit(Op::LoadTrue);
                Some(())
            }
            Expr::Bool(false) => {
                self.cur_mut().chunk.emit(Op::LoadFalse);
                Some(())
            }
            Expr::Num(n) => self.emit_number(*n),
            Expr::Str(s) => self.emit_string(s),
            Expr::Template(cooked, exprs) => {
                if exprs.is_empty() {
                    let s = cooked.first().map_or("", String::as_str);
                    return self.emit_string(s);
                }
                let head = cooked.first().map_or("", String::as_str);
                self.emit_string(head)?;
                for (i, e) in exprs.iter().enumerate() {
                    self.compile_expr(e)?;
                    self.cur_mut().chunk.emit(Op::Add);
                    if let Some(lit) = cooked.get(i + 1) {
                        if !lit.is_empty() {
                            self.emit_string(lit)?;
                            self.cur_mut().chunk.emit(Op::Add);
                        }
                    }
                }
                Some(())
            }
            Expr::Ident(name) => {
                if name == "arguments" {
                    let frame_idx = self.frames.len() - 1;
                    let local_slot = self.frames[frame_idx]
                        .locals
                        .iter()
                        .rev()
                        .find(|l| l.name == *name)
                        .map(|l| (l.initialized, l.slot));
                    if let Some((initialized, slot)) = local_slot {
                        if !initialized {
                            return None;
                        }
                        self.cur_mut().chunk.emit(Op::LoadLocal(slot));
                        return Some(());
                    }
                    if let Some((uv_idx, _)) = self.resolve_upvalue(frame_idx, name)? {
                        self.cur_mut().chunk.emit(Op::LoadUpvalue(uv_idx));
                        return Some(());
                    }
                    return self.emit_load_arguments();
                }
                match self.resolve_var(name)? {
                    VarBinding::Local { slot, .. } => {
                        self.cur_mut().chunk.emit(Op::LoadLocal(slot));
                    }
                    VarBinding::Upvalue { index, .. } => {
                        self.cur_mut().chunk.emit(Op::LoadUpvalue(index));
                    }
                    VarBinding::Global(atom) => {
                        if name == "undefined" {
                            self.cur_mut().chunk.emit(Op::LoadUndef);
                        } else {
                            self.cur_mut().chunk.emit(Op::LoadGlobal(atom.0));
                        }
                    }
                }
                Some(())
            }
            Expr::This => {
                let frame_idx = self.frames.len() - 1;
                if self.frames[frame_idx].chunk.is_arrow {
                    if let Some(uv) = self.resolve_lexical_this_upvalue(frame_idx)? {
                        self.cur_mut().chunk.emit(Op::LoadUpvalue(uv));
                        return Some(());
                    }
                }
                self.cur_mut().chunk.emit(Op::LoadThis);
                Some(())
            }
            Expr::Arr(elems) => {
                let has_spread = elems.iter().any(|e| matches!(e, ArrElem::Spread(_)));
                if !has_spread {
                    if let Ok(count) = u16::try_from(elems.len()) {
                        for el in elems {
                            match el {
                                ArrElem::Val(e) => self.compile_expr(e)?,
                                ArrElem::Hole => {
                                    self.cur_mut().chunk.emit(Op::LoadUndef);
                                }
                                ArrElem::Spread(_) => return None,
                            }
                        }
                        self.cur_mut().chunk.emit(Op::NewArray(count));
                        return Some(());
                    }
                }
                self.cur_mut().chunk.emit(Op::NewArray(0));
                for el in elems {
                    match el {
                        ArrElem::Val(e) => {
                            self.compile_expr(e)?;
                            self.cur_mut().chunk.emit(Op::ArrayPush);
                        }
                        ArrElem::Hole => {
                            self.cur_mut().chunk.emit(Op::LoadUndef);
                            self.cur_mut().chunk.emit(Op::ArrayPush);
                        }
                        ArrElem::Spread(e) => {
                            self.compile_expr(e)?;
                            self.cur_mut().chunk.emit(Op::ArrayPushSpread);
                        }
                    }
                }
                Some(())
            }
            Expr::Obj(props) => {
                self.cur_mut().chunk.emit(Op::NewObject);
                for prop in props {
                    match prop {
                        ObjProp::Prop(key, val_expr) => {
                            self.cur_mut().chunk.emit(Op::Dup);
                            self.compile_expr(val_expr)?;
                            let atom = self.heap.interner.intern(key);
                            let ic = self.cur_mut().chunk.try_alloc_set_ic()?;
                            self.cur_mut().chunk.emit(Op::SetPropIC(atom.0, ic));
                            self.cur_mut().chunk.emit(Op::Pop);
                        }
                        ObjProp::Computed(key_expr, val_expr) => {
                            self.cur_mut().chunk.emit(Op::Dup);
                            self.compile_expr(key_expr)?;
                            self.compile_expr(val_expr)?;
                            self.cur_mut().chunk.emit(Op::SetElem);
                            self.cur_mut().chunk.emit(Op::Pop);
                        }
                        ObjProp::Spread(src_expr) => {
                            self.compile_expr(src_expr)?;
                            self.cur_mut().chunk.emit(Op::CopyDataProps);
                        }
                        ObjProp::Getter(..)
                        | ObjProp::Setter(..)
                        | ObjProp::ComputedGetter(..)
                        | ObjProp::ComputedSetter(..) => return None,
                    }
                }
                Some(())
            }
            Expr::Regex(pat, flags) => {
                let pat_c = self.add_string_const(pat)?;
                let flags_c = self.add_string_const(flags)?;
                self.cur_mut().chunk.emit(Op::NewRegExp(pat_c, flags_c));
                Some(())
            }
            Expr::Fn {
                name,
                params,
                body,
                is_async,
                is_arrow,
                is_gen,
                ..
            } => {
                if *is_async || *is_gen {
                    return None;
                }
                let parent_strict = self.cur().chunk.is_strict;
                if let Some(fn_name) = name.as_deref() {
                    if fn_name == "arguments" {
                        return None;
                    }
                    let self_used = fn_name_used_free_in_body(fn_name, params, body);
                    if self_used {
                        if fn_name_assigned_in_stmts(fn_name, body)
                            || params.iter().any(|p| {
                                pat_assigns_ident(&p.pat, fn_name)
                                    || p.default
                                        .as_ref()
                                        .is_some_and(|e| expr_assigns_ident(e, fn_name))
                            })
                        {
                            return None;
                        }
                        self.cur_mut().begin_scope();
                        let res = (|| -> Option<()> {
                            let (_, self_slot) = self.cur_mut().declare_local(
                                fn_name.to_string(),
                                true,
                                false,
                                false,
                                true,
                            )?;
                            let chunk_id = self.compile_function_frame(
                                fn_name,
                                params,
                                body,
                                *is_arrow,
                                parent_strict,
                            )?;
                            self.cur_mut().chunk.emit(Op::LoadUndef);
                            self.cur_mut().chunk.emit(Op::StoreLocal(self_slot));
                            self.cur_mut().chunk.emit(Op::Pop);
                            self.cur_mut().chunk.emit(Op::CreateClosure(chunk_id));
                            self.cur_mut().chunk.emit(Op::StoreLocal(self_slot));
                            Some(())
                        })();
                        self.cur_mut().end_scope();
                        return res;
                    }
                }
                let fn_name = name.as_deref().unwrap_or("");
                let chunk_id = self.compile_function_frame(
                    fn_name,
                    params,
                    body,
                    *is_arrow,
                    parent_strict,
                )?;
                self.cur_mut().chunk.emit(Op::CreateClosure(chunk_id));
                Some(())
            }
            Expr::Member(obj, prop, opt) => {
                if *opt || has_optional_chain(obj) {
                    return self.compile_optional_chain(expr);
                }
                self.compile_expr(obj)?;
                let atom = self.heap.interner.intern(prop);
                let ic = self.cur_mut().chunk.try_alloc_get_ic()?;
                self.cur_mut().chunk.emit(Op::GetPropIC(atom.0, ic));
                Some(())
            }
            Expr::Index(obj, key, opt) => {
                if *opt || has_optional_chain(obj) {
                    return self.compile_optional_chain(expr);
                }
                self.compile_expr(obj)?;
                self.compile_expr(key)?;
                self.cur_mut().chunk.emit(Op::GetElem);
                Some(())
            }
            Expr::Call(callee, args, opt) => {
                if matches!(callee.as_ref(), Expr::Ident(n) if n == "eval") {
                    return None;
                }
                if *opt || has_optional_chain(callee) {
                    return self.compile_optional_chain(expr);
                }
                let has_spread = args.iter().any(|a| matches!(a, CallArg::Spread(_)));
                match callee.as_ref() {
                    Expr::Member(obj, prop, false) => {
                        self.compile_expr(obj)?;
                        let atom = self.heap.interner.intern(prop);
                        let ic = self.cur_mut().chunk.try_alloc_call_ic()?;
                        if !has_spread {
                            if let Ok(argc) = u16::try_from(args.len()) {
                                for arg in args {
                                    let CallArg::Val(e) = arg else {
                                        return None;
                                    };
                                    self.compile_expr(e)?;
                                }
                                self.cur_mut()
                                    .chunk
                                    .emit(Op::CallMethodIC(atom.0, ic, argc));
                                return Some(());
                            }
                        }
                        self.compile_args_array(args)?;
                        self.cur_mut().chunk.emit(Op::CallMethodApply(atom.0, ic));
                        Some(())
                    }
                    Expr::Index(obj, key, false) => {
                        self.compile_expr(obj)?;
                        self.cur_mut().chunk.emit(Op::Dup);
                        self.compile_expr(key)?;
                        self.cur_mut().chunk.emit(Op::GetElem);
                        if !has_spread {
                            if let Ok(argc) = u16::try_from(args.len()) {
                                for arg in args {
                                    let CallArg::Val(e) = arg else {
                                        return None;
                                    };
                                    self.compile_expr(e)?;
                                }
                                self.cur_mut().chunk.emit(Op::CallWithThis(argc));
                                return Some(());
                            }
                        }
                        self.compile_args_array(args)?;
                        self.cur_mut().chunk.emit(Op::CallWithThisApply);
                        Some(())
                    }
                    _ => {
                        self.compile_expr(callee)?;
                        if !has_spread {
                            if let Ok(argc) = u16::try_from(args.len()) {
                                for arg in args {
                                    let CallArg::Val(e) = arg else {
                                        return None;
                                    };
                                    self.compile_expr(e)?;
                                }
                                self.cur_mut().chunk.emit(Op::Call(argc));
                                return Some(());
                            }
                        }
                        self.compile_args_array(args)?;
                        self.cur_mut().chunk.emit(Op::CallApply);
                        Some(())
                    }
                }
            }
            Expr::New(callee, args) => {
                self.compile_expr(callee)?;
                let has_spread = args.iter().any(|a| matches!(a, CallArg::Spread(_)));
                if !has_spread {
                    if let Ok(argc) = u16::try_from(args.len()) {
                        for arg in args {
                            let CallArg::Val(e) = arg else {
                                return None;
                            };
                            self.compile_expr(e)?;
                        }
                        self.cur_mut().chunk.emit(Op::Construct(argc));
                        return Some(());
                    }
                }
                self.compile_args_array(args)?;
                self.cur_mut().chunk.emit(Op::ConstructApply);
                Some(())
            }
            Expr::Assign(op, lhs, rhs) => self.compile_assign(op, lhs, rhs),
            Expr::Unary(op, inner) => self.compile_unary(op, inner),
            Expr::PostInc(inner, is_inc) => self.compile_post_inc(inner, *is_inc),
            Expr::Binary(op, lhs, rhs) => self.compile_binary(op, lhs, rhs),
            Expr::Cond(cond, then_e, else_e) => {
                self.compile_expr(cond)?;
                let j_else = self.cur_mut().chunk.emit(Op::JumpIfFalse(0));
                self.compile_expr(then_e)?;
                let j_end = self.cur_mut().chunk.emit(Op::Jump(0));
                self.patch_jump_here(j_else)?;
                self.compile_expr(else_e)?;
                self.patch_jump_here(j_end)?;
                Some(())
            }
            Expr::Seq(exprs) => {
                if exprs.is_empty() {
                    self.cur_mut().chunk.emit(Op::LoadUndef);
                    return Some(());
                }
                for (i, e) in exprs.iter().enumerate() {
                    self.compile_expr(e)?;
                    if i + 1 < exprs.len() {
                        self.cur_mut().chunk.emit(Op::Pop);
                    }
                }
                Some(())
            }
            Expr::BigInt(_)
            | Expr::TaggedTemplate(..)
            | Expr::Super
            | Expr::NewTarget
            | Expr::Class { .. }
            | Expr::PrivateMember(..)
            | Expr::PrivateIn(..)
            | Expr::Await(..)
            | Expr::Yield(..)
            | Expr::DynImport(..)
            | Expr::ImportMeta => None,
        }
    }

    fn compile_args_array(&mut self, args: &[CallArg]) -> Option<()> {
        self.cur_mut().chunk.emit(Op::NewArray(0));
        for arg in args {
            match arg {
                CallArg::Val(e) => {
                    self.compile_expr(e)?;
                    self.cur_mut().chunk.emit(Op::ArrayPush);
                }
                CallArg::Spread(e) => {
                    self.compile_expr(e)?;
                    self.cur_mut().chunk.emit(Op::ArrayPushSpread);
                }
            }
        }
        Some(())
    }

    fn compile_optional_chain(&mut self, expr: &Expr) -> Option<()> {
        let mut steps: Vec<OptStep<'_>> = Vec::new();
        let mut base = expr;
        loop {
            match base {
                Expr::Member(b, prop, opt) => {
                    steps.push(OptStep::Member(prop.as_str(), *opt));
                    base = b.as_ref();
                }
                Expr::Index(b, key, opt) => {
                    steps.push(OptStep::Index(key.as_ref(), *opt));
                    base = b.as_ref();
                }
                Expr::Call(f, args, opt) => {
                    steps.push(OptStep::Call(args.as_slice(), *opt));
                    base = f.as_ref();
                }
                Expr::PrivateMember(..) | Expr::TaggedTemplate(..) => return None,
                _ => break,
            }
        }
        steps.reverse();
        if matches!(base, Expr::Ident(n) if n == "eval")
            && matches!(steps.first(), Some(OptStep::Call(..)))
        {
            return None;
        }

        let needs_recv_slot = steps.windows(2).any(|w| {
            matches!(
                (w[0], w[1]),
                (OptStep::Index(..), OptStep::Call(..))
                    | (OptStep::Member(..), OptStep::Call(_, true))
            )
        });

        let saved_slot = self.cur().next_slot;
        let res = (|| -> Option<()> {
            let t_recv = if needs_recv_slot {
                Some(self.cur_mut().alloc_slot()?)
            } else {
                None
            };

            self.compile_expr(base)?;
            let mut short_jumps: Vec<usize> = Vec::new();
            let mut i = 0usize;
            while i < steps.len() {
                match (steps[i], steps.get(i + 1).copied()) {
                    (OptStep::Member(prop, mem_opt), Some(OptStep::Call(args, false))) => {
                        if mem_opt {
                            short_jumps.push(
                                self.cur_mut().chunk.emit(Op::JumpIfNullishUndef(0)),
                            );
                        }
                        let atom = self.heap.interner.intern(prop);
                        let ic = self.cur_mut().chunk.try_alloc_call_ic()?;
                        let has_spread = args.iter().any(|a| matches!(a, CallArg::Spread(_)));
                        if !has_spread {
                            if let Ok(argc) = u16::try_from(args.len()) {
                                for arg in args {
                                    let CallArg::Val(e) = arg else {
                                        return None;
                                    };
                                    self.compile_expr(e)?;
                                }
                                self.cur_mut()
                                    .chunk
                                    .emit(Op::CallMethodIC(atom.0, ic, argc));
                                i += 2;
                                continue;
                            }
                        }
                        self.compile_args_array(args)?;
                        self.cur_mut().chunk.emit(Op::CallMethodApply(atom.0, ic));
                        i += 2;
                    }
                    (OptStep::Member(prop, mem_opt), Some(OptStep::Call(args, true))) => {
                        if mem_opt {
                            short_jumps.push(
                                self.cur_mut().chunk.emit(Op::JumpIfNullishUndef(0)),
                            );
                        }
                        let rslot = t_recv?;
                        self.cur_mut().chunk.emit(Op::StoreLocal(rslot));
                        let atom = self.heap.interner.intern(prop);
                        let ic = self.cur_mut().chunk.try_alloc_get_ic()?;
                        self.cur_mut().chunk.emit(Op::GetPropIC(atom.0, ic));
                        short_jumps.push(
                            self.cur_mut().chunk.emit(Op::JumpIfNullishUndef(0)),
                        );
                        self.cur_mut().chunk.emit(Op::LoadLocal(rslot));
                        self.cur_mut().chunk.emit(Op::Swap);
                        let has_spread = args.iter().any(|a| matches!(a, CallArg::Spread(_)));
                        if !has_spread {
                            if let Ok(argc) = u16::try_from(args.len()) {
                                for arg in args {
                                    let CallArg::Val(e) = arg else {
                                        return None;
                                    };
                                    self.compile_expr(e)?;
                                }
                                self.cur_mut().chunk.emit(Op::CallWithThis(argc));
                                i += 2;
                                continue;
                            }
                        }
                        self.compile_args_array(args)?;
                        self.cur_mut().chunk.emit(Op::CallWithThisApply);
                        i += 2;
                    }
                    (OptStep::Index(key_expr, idx_opt), Some(OptStep::Call(args, call_opt))) => {
                        if idx_opt {
                            short_jumps.push(
                                self.cur_mut().chunk.emit(Op::JumpIfNullishUndef(0)),
                            );
                        }
                        let rslot = t_recv?;
                        self.cur_mut().chunk.emit(Op::StoreLocal(rslot));
                        self.compile_expr(key_expr)?;
                        self.cur_mut().chunk.emit(Op::GetElem);
                        if call_opt {
                            short_jumps.push(
                                self.cur_mut().chunk.emit(Op::JumpIfNullishUndef(0)),
                            );
                        }
                        self.cur_mut().chunk.emit(Op::LoadLocal(rslot));
                        self.cur_mut().chunk.emit(Op::Swap);
                        let has_spread = args.iter().any(|a| matches!(a, CallArg::Spread(_)));
                        if !has_spread {
                            if let Ok(argc) = u16::try_from(args.len()) {
                                for arg in args {
                                    let CallArg::Val(e) = arg else {
                                        return None;
                                    };
                                    self.compile_expr(e)?;
                                }
                                self.cur_mut().chunk.emit(Op::CallWithThis(argc));
                                i += 2;
                                continue;
                            }
                        }
                        self.compile_args_array(args)?;
                        self.cur_mut().chunk.emit(Op::CallWithThisApply);
                        i += 2;
                    }
                    (OptStep::Member(prop, mem_opt), _) => {
                        if mem_opt {
                            short_jumps.push(
                                self.cur_mut().chunk.emit(Op::JumpIfNullishUndef(0)),
                            );
                        }
                        let atom = self.heap.interner.intern(prop);
                        let ic = self.cur_mut().chunk.try_alloc_get_ic()?;
                        self.cur_mut().chunk.emit(Op::GetPropIC(atom.0, ic));
                        i += 1;
                    }
                    (OptStep::Index(key_expr, idx_opt), _) => {
                        if idx_opt {
                            short_jumps.push(
                                self.cur_mut().chunk.emit(Op::JumpIfNullishUndef(0)),
                            );
                        }
                        self.compile_expr(key_expr)?;
                        self.cur_mut().chunk.emit(Op::GetElem);
                        i += 1;
                    }
                    (OptStep::Call(args, call_opt), _) => {
                        if call_opt {
                            short_jumps.push(
                                self.cur_mut().chunk.emit(Op::JumpIfNullishUndef(0)),
                            );
                        }
                        let has_spread = args.iter().any(|a| matches!(a, CallArg::Spread(_)));
                        if !has_spread {
                            if let Ok(argc) = u16::try_from(args.len()) {
                                for arg in args {
                                    let CallArg::Val(e) = arg else {
                                        return None;
                                    };
                                    self.compile_expr(e)?;
                                }
                                self.cur_mut().chunk.emit(Op::Call(argc));
                                i += 1;
                                continue;
                            }
                        }
                        self.compile_args_array(args)?;
                        self.cur_mut().chunk.emit(Op::CallApply);
                        i += 1;
                    }
                }
            }

            for j in short_jumps {
                self.patch_jump_here(j)?;
            }
            Some(())
        })();
        self.cur_mut().next_slot = saved_slot;
        res
    }

    fn compile_assign(&mut self, op: &str, lhs: &Expr, rhs: &Expr) -> Option<()> {
        let is_simple = op == "=";
        let is_logical = matches!(op, "&&=" | "||=" | "??=");
        let compound_op = if !is_simple && !is_logical {
            Some(compound_assign_to_op(op)?)
        } else {
            None
        };

        match lhs {
            Expr::Ident(name) => {
                let binding = self.resolve_var(name)?;
                match binding {
                    VarBinding::Local { is_const: true, .. }
                    | VarBinding::Upvalue { is_const: true, .. } => return None,
                    _ => {}
                }
                if is_simple {
                    self.compile_expr(rhs)?;
                    self.emit_store_var(binding);
                    return Some(());
                }
                if is_logical {
                    self.emit_load_var(binding);
                    let j_short = self.emit_logical_short_jump(op)?;
                    self.compile_expr(rhs)?;
                    self.emit_store_var(binding);
                    self.patch_jump_here(j_short)?;
                    return Some(());
                }
                self.emit_load_var(binding);
                self.compile_expr(rhs)?;
                self.cur_mut().chunk.emit(compound_op?);
                self.emit_store_var(binding);
                Some(())
            }
            Expr::Member(obj, prop, false) => {
                if has_optional_chain(obj) {
                    return None;
                }
                let atom = self.heap.interner.intern(prop);
                if is_simple {
                    self.compile_expr(obj)?;
                    self.compile_expr(rhs)?;
                    let set_ic = self.cur_mut().chunk.try_alloc_set_ic()?;
                    self.cur_mut().chunk.emit(Op::SetPropIC(atom.0, set_ic));
                    return Some(());
                }
                if is_logical {
                    self.compile_expr(obj)?;
                    self.cur_mut().chunk.emit(Op::Dup);
                    let get_ic = self.cur_mut().chunk.try_alloc_get_ic()?;
                    self.cur_mut().chunk.emit(Op::GetPropIC(atom.0, get_ic));
                    let j_short = self.emit_logical_short_jump(op)?;
                    self.compile_expr(rhs)?;
                    let set_ic = self.cur_mut().chunk.try_alloc_set_ic()?;
                    self.cur_mut().chunk.emit(Op::SetPropIC(atom.0, set_ic));
                    let j_end = self.cur_mut().chunk.emit(Op::Jump(0));
                    self.patch_jump_here(j_short)?;
                    self.cur_mut().chunk.emit(Op::Swap);
                    self.cur_mut().chunk.emit(Op::Pop);
                    self.patch_jump_here(j_end)?;
                    return Some(());
                }
                self.compile_expr(obj)?;
                self.cur_mut().chunk.emit(Op::Dup);
                let get_ic = self.cur_mut().chunk.try_alloc_get_ic()?;
                self.cur_mut().chunk.emit(Op::GetPropIC(atom.0, get_ic));
                self.compile_expr(rhs)?;
                self.cur_mut().chunk.emit(compound_op?);
                let set_ic = self.cur_mut().chunk.try_alloc_set_ic()?;
                self.cur_mut().chunk.emit(Op::SetPropIC(atom.0, set_ic));
                Some(())
            }
            Expr::Index(obj, key, false) => {
                if has_optional_chain(obj) {
                    return None;
                }
                if is_simple {
                    self.compile_expr(obj)?;
                    self.compile_expr(key)?;
                    self.compile_expr(rhs)?;
                    self.cur_mut().chunk.emit(Op::SetElem);
                    return Some(());
                }
                let saved_slot = self.cur().next_slot;
                let res = (|| -> Option<()> {
                    let t_obj = self.cur_mut().alloc_slot()?;
                    let t_key = self.cur_mut().alloc_slot()?;
                    if is_logical {
                        self.compile_expr(obj)?;
                        self.cur_mut().chunk.emit(Op::StoreLocal(t_obj));
                        self.cur_mut().chunk.emit(Op::Pop);
                        self.compile_expr(key)?;
                        self.cur_mut().chunk.emit(Op::StoreLocal(t_key));
                        self.cur_mut().chunk.emit(Op::Pop);
                        self.cur_mut().chunk.emit(Op::LoadLocal(t_obj));
                        self.cur_mut().chunk.emit(Op::LoadLocal(t_key));
                        self.cur_mut().chunk.emit(Op::GetElem);
                        let j_short = self.emit_logical_short_jump(op)?;
                        self.cur_mut().chunk.emit(Op::LoadLocal(t_obj));
                        self.cur_mut().chunk.emit(Op::LoadLocal(t_key));
                        self.compile_expr(rhs)?;
                        self.cur_mut().chunk.emit(Op::SetElem);
                        self.patch_jump_here(j_short)?;
                        return Some(());
                    }
                    self.compile_expr(obj)?;
                    self.cur_mut().chunk.emit(Op::StoreLocal(t_obj));
                    self.compile_expr(key)?;
                    self.cur_mut().chunk.emit(Op::StoreLocal(t_key));
                    self.cur_mut().chunk.emit(Op::LoadLocal(t_obj));
                    self.cur_mut().chunk.emit(Op::LoadLocal(t_key));
                    self.cur_mut().chunk.emit(Op::GetElem);
                    self.compile_expr(rhs)?;
                    self.cur_mut().chunk.emit(compound_op?);
                    self.cur_mut().chunk.emit(Op::SetElem);
                    Some(())
                })();
                self.cur_mut().next_slot = saved_slot;
                res
            }
            Expr::Arr(_) | Expr::Obj(_) if is_simple => {
                let saved_slot = self.cur().next_slot;
                let res = (|| -> Option<()> {
                    let t_rhs = self.cur_mut().alloc_slot()?;
                    self.compile_expr(rhs)?;
                    self.cur_mut().chunk.emit(Op::StoreLocal(t_rhs));
                    self.compile_assign_target(lhs)?;
                    self.cur_mut().chunk.emit(Op::LoadLocal(t_rhs));
                    Some(())
                })();
                self.cur_mut().next_slot = saved_slot;
                res
            }
            _ => None,
        }
    }

    fn emit_load_var(&mut self, binding: VarBinding) {
        match binding {
            VarBinding::Local { slot, .. } => {
                self.cur_mut().chunk.emit(Op::LoadLocal(slot));
            }
            VarBinding::Upvalue { index, .. } => {
                self.cur_mut().chunk.emit(Op::LoadUpvalue(index));
            }
            VarBinding::Global(atom) => {
                self.cur_mut().chunk.emit(Op::LoadGlobal(atom.0));
            }
        }
    }

    fn emit_store_var(&mut self, binding: VarBinding) {
        match binding {
            VarBinding::Local { slot, .. } => {
                self.cur_mut().chunk.emit(Op::StoreLocal(slot));
            }
            VarBinding::Upvalue { index, .. } => {
                self.cur_mut().chunk.emit(Op::StoreUpvalue(index));
            }
            VarBinding::Global(atom) => {
                self.cur_mut().chunk.emit(Op::StoreGlobal(atom.0));
            }
        }
    }

    fn emit_logical_short_jump(&mut self, op: &str) -> Option<usize> {
        let jump_op = match op {
            "&&=" => Op::JumpIfFalseKeep(0),
            "||=" => Op::JumpIfTrueKeep(0),
            "??=" => Op::JumpIfNotNullishKeep(0),
            _ => return None,
        };
        Some(self.cur_mut().chunk.emit(jump_op))
    }

    fn compile_unary(&mut self, op: &str, inner: &Expr) -> Option<()> {
        match op {
            "-" => {
                self.compile_expr(inner)?;
                self.cur_mut().chunk.emit(Op::Neg);
                Some(())
            }
            "+" => {
                self.compile_expr(inner)?;
                self.cur_mut().chunk.emit(Op::Pos);
                Some(())
            }
            "!" => {
                self.compile_expr(inner)?;
                self.cur_mut().chunk.emit(Op::Not);
                Some(())
            }
            "~" => {
                self.compile_expr(inner)?;
                self.cur_mut().chunk.emit(Op::BitNot);
                Some(())
            }
            "void" => {
                self.compile_expr(inner)?;
                self.cur_mut().chunk.emit(Op::Void);
                Some(())
            }
            "typeof" => {
                if let Expr::Ident(name) = inner {
                    if name == "arguments" {
                        self.emit_load_arguments()?;
                        self.cur_mut().chunk.emit(Op::TypeOf);
                        return Some(());
                    }
                    match self.resolve_var(name)? {
                        VarBinding::Local { slot, .. } => {
                            self.cur_mut().chunk.emit(Op::LoadLocal(slot));
                            self.cur_mut().chunk.emit(Op::TypeOf);
                        }
                        VarBinding::Upvalue { index, .. } => {
                            self.cur_mut().chunk.emit(Op::LoadUpvalue(index));
                            self.cur_mut().chunk.emit(Op::TypeOf);
                        }
                        VarBinding::Global(atom) => {
                            self.cur_mut().chunk.emit(Op::TypeOfGlobal(atom.0));
                        }
                    }
                    return Some(());
                }
                self.compile_expr(inner)?;
                self.cur_mut().chunk.emit(Op::TypeOf);
                Some(())
            }
            "delete" => match inner {
                Expr::Member(obj, prop, false) => {
                    if has_optional_chain(obj) {
                        return None;
                    }
                    self.compile_expr(obj)?;
                    let atom = self.heap.interner.intern(prop);
                    self.cur_mut().chunk.emit(Op::DeleteProp(atom.0));
                    Some(())
                }
                Expr::Index(obj, key, false) => {
                    if has_optional_chain(obj) {
                        return None;
                    }
                    self.compile_expr(obj)?;
                    self.compile_expr(key)?;
                    self.cur_mut().chunk.emit(Op::DeleteElem);
                    Some(())
                }
                Expr::Ident(_) | Expr::Member(_, _, true) | Expr::Index(_, _, true) => None,
                _ => {
                    self.compile_expr(inner)?;
                    self.cur_mut().chunk.emit(Op::Pop);
                    self.cur_mut().chunk.emit(Op::LoadTrue);
                    Some(())
                }
            },
            "++" | "--" => {
                let delta: i8 = if op == "++" { 1 } else { -1 };
                let arith_op = if op == "++" { Op::Add } else { Op::Sub };
                match inner {
                    Expr::Ident(name) => {
                        let binding = self.resolve_var(name)?;
                        match binding {
                            VarBinding::Local {
                                slot,
                                is_const: false,
                            } => {
                                self.cur_mut().chunk.emit(Op::IncLocal(slot, delta));
                                Some(())
                            }
                            VarBinding::Local { is_const: true, .. }
                            | VarBinding::Upvalue { is_const: true, .. } => None,
                            VarBinding::Upvalue {
                                index,
                                is_const: false,
                            } => {
                                self.cur_mut().chunk.emit(Op::LoadUpvalue(index));
                                self.cur_mut().chunk.emit(Op::Pos);
                                self.cur_mut().chunk.emit(Op::LoadI32(1));
                                self.cur_mut().chunk.emit(arith_op);
                                self.cur_mut().chunk.emit(Op::StoreUpvalue(index));
                                Some(())
                            }
                            VarBinding::Global(atom) => {
                                self.cur_mut().chunk.emit(Op::LoadGlobal(atom.0));
                                self.cur_mut().chunk.emit(Op::Pos);
                                self.cur_mut().chunk.emit(Op::LoadI32(1));
                                self.cur_mut().chunk.emit(arith_op);
                                self.cur_mut().chunk.emit(Op::StoreGlobal(atom.0));
                                Some(())
                            }
                        }
                    }
                    Expr::Member(obj, prop, false) => {
                        if has_optional_chain(obj) {
                            return None;
                        }
                        let atom = self.heap.interner.intern(prop);
                        self.compile_expr(obj)?;
                        self.cur_mut().chunk.emit(Op::Dup);
                        let get_ic = self.cur_mut().chunk.try_alloc_get_ic()?;
                        self.cur_mut().chunk.emit(Op::GetPropIC(atom.0, get_ic));
                        self.cur_mut().chunk.emit(Op::Pos);
                        self.cur_mut().chunk.emit(Op::LoadI32(1));
                        self.cur_mut().chunk.emit(arith_op);
                        let set_ic = self.cur_mut().chunk.try_alloc_set_ic()?;
                        self.cur_mut().chunk.emit(Op::SetPropIC(atom.0, set_ic));
                        Some(())
                    }
                    Expr::Index(obj, key, false) => {
                        if has_optional_chain(obj) {
                            return None;
                        }
                        let saved_slot = self.cur().next_slot;
                        let res = (|| -> Option<()> {
                            let t_obj = self.cur_mut().alloc_slot()?;
                            let t_key = self.cur_mut().alloc_slot()?;
                            self.compile_expr(obj)?;
                            self.cur_mut().chunk.emit(Op::StoreLocal(t_obj));
                            self.compile_expr(key)?;
                            self.cur_mut().chunk.emit(Op::StoreLocal(t_key));
                            self.cur_mut().chunk.emit(Op::LoadLocal(t_obj));
                            self.cur_mut().chunk.emit(Op::LoadLocal(t_key));
                            self.cur_mut().chunk.emit(Op::GetElem);
                            self.cur_mut().chunk.emit(Op::Pos);
                            self.cur_mut().chunk.emit(Op::LoadI32(1));
                            self.cur_mut().chunk.emit(arith_op);
                            self.cur_mut().chunk.emit(Op::SetElem);
                            Some(())
                        })();
                        self.cur_mut().next_slot = saved_slot;
                        res
                    }
                    _ => None,
                }
            }
            _ => None,
        }
    }

    fn compile_post_inc(&mut self, inner: &Expr, is_inc: bool) -> Option<()> {
        let delta: i8 = if is_inc { 1 } else { -1 };
        let arith_op = if is_inc { Op::Add } else { Op::Sub };
        match inner {
            Expr::Ident(name) => {
                let binding = self.resolve_var(name)?;
                match binding {
                    VarBinding::Local {
                        slot,
                        is_const: false,
                    } => {
                        self.cur_mut().chunk.emit(Op::PostIncLocal(slot, delta));
                        Some(())
                    }
                    VarBinding::Local { is_const: true, .. }
                    | VarBinding::Upvalue { is_const: true, .. } => None,
                    VarBinding::Upvalue {
                        index,
                        is_const: false,
                    } => {
                        self.cur_mut().chunk.emit(Op::LoadUpvalue(index));
                        self.cur_mut().chunk.emit(Op::Pos);
                        self.cur_mut().chunk.emit(Op::Dup);
                        self.cur_mut().chunk.emit(Op::LoadI32(1));
                        self.cur_mut().chunk.emit(arith_op);
                        self.cur_mut().chunk.emit(Op::StoreUpvalue(index));
                        self.cur_mut().chunk.emit(Op::Pop);
                        Some(())
                    }
                    VarBinding::Global(atom) => {
                        self.cur_mut().chunk.emit(Op::LoadGlobal(atom.0));
                        self.cur_mut().chunk.emit(Op::Pos);
                        self.cur_mut().chunk.emit(Op::Dup);
                        self.cur_mut().chunk.emit(Op::LoadI32(1));
                        self.cur_mut().chunk.emit(arith_op);
                        self.cur_mut().chunk.emit(Op::StoreGlobal(atom.0));
                        self.cur_mut().chunk.emit(Op::Pop);
                        Some(())
                    }
                }
            }
            Expr::Member(obj, prop, false) => {
                if has_optional_chain(obj) {
                    return None;
                }
                let atom = self.heap.interner.intern(prop);
                let saved_slot = self.cur().next_slot;
                let res = (|| -> Option<()> {
                    let t_old = self.cur_mut().alloc_slot()?;
                    self.compile_expr(obj)?;
                    self.cur_mut().chunk.emit(Op::Dup);
                    let get_ic = self.cur_mut().chunk.try_alloc_get_ic()?;
                    self.cur_mut().chunk.emit(Op::GetPropIC(atom.0, get_ic));
                    self.cur_mut().chunk.emit(Op::Pos);
                    self.cur_mut().chunk.emit(Op::StoreLocal(t_old));
                    self.cur_mut().chunk.emit(Op::LoadI32(1));
                    self.cur_mut().chunk.emit(arith_op);
                    let set_ic = self.cur_mut().chunk.try_alloc_set_ic()?;
                    self.cur_mut().chunk.emit(Op::SetPropIC(atom.0, set_ic));
                    self.cur_mut().chunk.emit(Op::Pop);
                    self.cur_mut().chunk.emit(Op::LoadLocal(t_old));
                    Some(())
                })();
                self.cur_mut().next_slot = saved_slot;
                res
            }
            Expr::Index(obj, key, false) => {
                if has_optional_chain(obj) {
                    return None;
                }
                let saved_slot = self.cur().next_slot;
                let res = (|| -> Option<()> {
                    let t_obj = self.cur_mut().alloc_slot()?;
                    let t_key = self.cur_mut().alloc_slot()?;
                    let t_old = self.cur_mut().alloc_slot()?;
                    self.compile_expr(obj)?;
                    self.cur_mut().chunk.emit(Op::StoreLocal(t_obj));
                    self.compile_expr(key)?;
                    self.cur_mut().chunk.emit(Op::StoreLocal(t_key));
                    self.cur_mut().chunk.emit(Op::LoadLocal(t_obj));
                    self.cur_mut().chunk.emit(Op::LoadLocal(t_key));
                    self.cur_mut().chunk.emit(Op::GetElem);
                    self.cur_mut().chunk.emit(Op::Pos);
                    self.cur_mut().chunk.emit(Op::StoreLocal(t_old));
                    self.cur_mut().chunk.emit(Op::LoadI32(1));
                    self.cur_mut().chunk.emit(arith_op);
                    self.cur_mut().chunk.emit(Op::SetElem);
                    self.cur_mut().chunk.emit(Op::Pop);
                    self.cur_mut().chunk.emit(Op::LoadLocal(t_old));
                    Some(())
                })();
                self.cur_mut().next_slot = saved_slot;
                res
            }
            _ => None,
        }
    }

    fn compile_binary(&mut self, op: &str, lhs: &Expr, rhs: &Expr) -> Option<()> {
        match op {
            "&&" => {
                self.compile_expr(lhs)?;
                let j = self.cur_mut().chunk.emit(Op::JumpIfFalseKeep(0));
                self.compile_expr(rhs)?;
                self.patch_jump_here(j)?;
                return Some(());
            }
            "||" => {
                self.compile_expr(lhs)?;
                let j = self.cur_mut().chunk.emit(Op::JumpIfTrueKeep(0));
                self.compile_expr(rhs)?;
                self.patch_jump_here(j)?;
                return Some(());
            }
            "??" => {
                self.compile_expr(lhs)?;
                let j = self.cur_mut().chunk.emit(Op::JumpIfNotNullishKeep(0));
                self.compile_expr(rhs)?;
                self.patch_jump_here(j)?;
                return Some(());
            }
            _ => {}
        }

        let bin_op = match op {
            "+" => Op::Add,
            "-" => Op::Sub,
            "*" => Op::Mul,
            "/" => Op::Div,
            "%" => Op::Mod,
            "**" => Op::Pow,
            "&" => Op::BitAnd,
            "|" => Op::BitOr,
            "^" => Op::BitXor,
            "<<" => Op::Shl,
            ">>" => Op::Shr,
            ">>>" => Op::Ushr,
            "==" => Op::Eq,
            "!=" => Op::Ne,
            "===" => Op::StrictEq,
            "!==" => Op::StrictNe,
            "<" => Op::Lt,
            "<=" => Op::Le,
            ">" => Op::Gt,
            ">=" => Op::Ge,
            "in" => Op::In,
            "instanceof" => Op::InstanceOf,
            _ => return None,
        };
        self.compile_expr(lhs)?;
        self.compile_expr(rhs)?;
        self.cur_mut().chunk.emit(bin_op);
        Some(())
    }
}

pub fn try_compile_function(
    heap: &mut GcHeap,
    pool: &mut ChunkPool,
    name: &str,
    params: &[Param],
    body: &[Stmt],
    is_arrow: bool,
) -> Option<u32> {
    let saved_len = pool.len();
    let mut compiler = Compiler::new(heap, pool);
    let res = compiler.compile_function_frame(name, params, body, is_arrow, false);
    if res.is_none() {
        pool.truncate(saved_len);
    }
    res
}

pub fn try_compile_script(
    heap: &mut GcHeap,
    pool: &mut ChunkPool,
    stmts: &[Stmt],
) -> Option<u32> {
    let saved_len = pool.len();
    let mut compiler = Compiler::new(heap, pool);
    let res = compiler.compile_script_frame(stmts);
    if res.is_none() {
        pool.truncate(saved_len);
    }
    res
}

fn compound_assign_to_op(op: &str) -> Option<Op> {
    match op {
        "+=" => Some(Op::Add),
        "-=" => Some(Op::Sub),
        "*=" => Some(Op::Mul),
        "/=" => Some(Op::Div),
        "%=" => Some(Op::Mod),
        "**=" => Some(Op::Pow),
        "&=" => Some(Op::BitAnd),
        "|=" => Some(Op::BitOr),
        "^=" => Some(Op::BitXor),
        "<<=" => Some(Op::Shl),
        ">>=" => Some(Op::Shr),
        ">>>=" => Some(Op::Ushr),
        _ => None,
    }
}

fn has_use_strict_directive(stmts: &[Stmt]) -> bool {
    for stmt in stmts {
        match stmt {
            Stmt::Expr(Expr::Str(s)) => {
                if s == "use strict" {
                    return true;
                }
            }
            _ => break,
        }
    }
    false
}

fn has_optional_chain(expr: &Expr) -> bool {
    match expr {
        Expr::Member(base, _, opt) => *opt || has_optional_chain(base),
        Expr::Index(base, _, opt) => *opt || has_optional_chain(base),
        Expr::Call(callee, _, opt) => *opt || has_optional_chain(callee),
        Expr::PrivateMember(base, _, opt) => *opt || has_optional_chain(base),
        _ => false,
    }
}

fn collect_pattern_names(pat: &Pattern, out: &mut Vec<String>) -> Option<()> {
    match pat {
        Pattern::Ident(name) => {
            if name == "arguments" {
                return None;
            }
            out.push(name.clone());
            Some(())
        }
        Pattern::Arr(elems) => {
            for el in elems {
                match el {
                    PatElem::Hole => {}
                    PatElem::Rest(name) => {
                        if name == "arguments" {
                            return None;
                        }
                        out.push(name.clone());
                    }
                    PatElem::Item(sub, _) => collect_pattern_names(sub, out)?,
                }
            }
            Some(())
        }
        Pattern::Obj(props, rest) => {
            for (_, sub, _) in props {
                collect_pattern_names(sub, out)?;
            }
            if let Some(name) = rest {
                if name == "arguments" {
                    return None;
                }
                out.push(name.clone());
            }
            Some(())
        }
    }
}

fn pat_binds_name(pat: &Pattern, name: &str) -> bool {
    match pat {
        Pattern::Ident(n) => n == name,
        Pattern::Arr(elems) => elems.iter().any(|el| match el {
            PatElem::Hole => false,
            PatElem::Rest(n) => n == name,
            PatElem::Item(sub, _) => pat_binds_name(sub, name),
        }),
        Pattern::Obj(props, rest) => {
            props.iter().any(|(_, sub, _)| pat_binds_name(sub, name))
                || rest.as_deref() == Some(name)
        }
    }
}

fn pat_has_fn(pat: &Pattern) -> bool {
    match pat {
        Pattern::Ident(_) => false,
        Pattern::Arr(elems) => elems.iter().any(|el| match el {
            PatElem::Item(sub, def) => pat_has_fn(sub) || def.as_ref().is_some_and(expr_has_fn),
            PatElem::Rest(_) | PatElem::Hole => false,
        }),
        Pattern::Obj(props, _) => props.iter().any(|(k, sub, def)| {
            matches!(k, ObjPatKey::Computed(ke) if expr_has_fn(ke))
                || pat_has_fn(sub)
                || def.as_ref().is_some_and(expr_has_fn)
        }),
    }
}

fn pat_has_arrow_this(pat: &Pattern, inside_arrow: bool) -> bool {
    match pat {
        Pattern::Ident(_) => false,
        Pattern::Arr(elems) => elems.iter().any(|el| match el {
            PatElem::Item(sub, def) => {
                pat_has_arrow_this(sub, inside_arrow)
                    || def
                        .as_ref()
                        .is_some_and(|e| expr_has_arrow_this(e, inside_arrow))
            }
            PatElem::Rest(_) | PatElem::Hole => false,
        }),
        Pattern::Obj(props, _) => props.iter().any(|(k, sub, def)| {
            matches!(k, ObjPatKey::Computed(ke) if expr_has_arrow_this(ke, inside_arrow))
                || pat_has_arrow_this(sub, inside_arrow)
                || def
                    .as_ref()
                    .is_some_and(|e| expr_has_arrow_this(e, inside_arrow))
        }),
    }
}

fn pat_mentions_ident(pat: &Pattern, name: &str) -> bool {
    match pat {
        Pattern::Ident(_) => false,
        Pattern::Arr(elems) => elems.iter().any(|el| match el {
            PatElem::Item(sub, def) => {
                pat_mentions_ident(sub, name)
                    || def.as_ref().is_some_and(|e| expr_mentions_ident(e, name))
            }
            PatElem::Rest(_) | PatElem::Hole => false,
        }),
        Pattern::Obj(props, _) => props.iter().any(|(k, sub, def)| {
            matches!(k, ObjPatKey::Computed(ke) if expr_mentions_ident(ke, name))
                || pat_mentions_ident(sub, name)
                || def.as_ref().is_some_and(|e| expr_mentions_ident(e, name))
        }),
    }
}

fn pat_assigns_ident(pat: &Pattern, name: &str) -> bool {
    match pat {
        Pattern::Ident(_) => false,
        Pattern::Arr(elems) => elems.iter().any(|el| match el {
            PatElem::Item(sub, def) => {
                pat_assigns_ident(sub, name)
                    || def.as_ref().is_some_and(|e| expr_assigns_ident(e, name))
            }
            PatElem::Rest(_) | PatElem::Hole => false,
        }),
        Pattern::Obj(props, _) => props.iter().any(|(k, sub, def)| {
            matches!(k, ObjPatKey::Computed(ke) if expr_assigns_ident(ke, name))
                || pat_assigns_ident(sub, name)
                || def.as_ref().is_some_and(|e| expr_assigns_ident(e, name))
        }),
    }
}

fn collect_hoisted_vars(
    stmts: &[Stmt],
    out: &mut Vec<String>,
    seen: &mut HashSet<String>,
) -> Option<()> {
    for stmt in stmts {
        collect_hoisted_vars_stmt(stmt, out, seen)?;
    }
    Some(())
}

fn collect_hoisted_vars_stmt(
    stmt: &Stmt,
    out: &mut Vec<String>,
    seen: &mut HashSet<String>,
) -> Option<()> {
    match stmt {
        Stmt::Decl {
            pat, is_var: true, ..
        } => {
            let mut names = Vec::new();
            collect_pattern_names(pat, &mut names)?;
            for name in names {
                if seen.insert(name.clone()) {
                    out.push(name);
                }
            }
            Some(())
        }
        Stmt::Decl { .. } | Stmt::Expr(_) | Stmt::Return(_) | Stmt::Throw(_) | Stmt::Empty => {
            Some(())
        }
        Stmt::Break(_) | Stmt::Continue(_) => Some(()),
        Stmt::FnDecl {
            is_async: false,
            is_gen: false,
            ..
        } => Some(()),
        Stmt::Decls(ds) | Stmt::Block(ds) => collect_hoisted_vars(ds, out, seen),
        Stmt::Labeled(_, inner) => collect_hoisted_vars_stmt(inner, out, seen),
        Stmt::If(_, t, f) => {
            collect_hoisted_vars_stmt(t, out, seen)?;
            if let Some(fb) = f {
                collect_hoisted_vars_stmt(fb, out, seen)?;
            }
            Some(())
        }
        Stmt::While(_, b) | Stmt::DoWhile(b, _) => collect_hoisted_vars_stmt(b, out, seen),
        Stmt::For { init, body, .. } => {
            if let Some(i) = init {
                collect_hoisted_vars_stmt(i, out, seen)?;
            }
            collect_hoisted_vars_stmt(body, out, seen)
        }
        Stmt::ForOf {
            pat,
            assign_lhs,
            body,
            is_var,
            is_await: false,
            ..
        } => {
            if *is_var && assign_lhs.is_none() {
                let mut names = Vec::new();
                collect_pattern_names(pat, &mut names)?;
                for name in names {
                    if seen.insert(name.clone()) {
                        out.push(name);
                    }
                }
            }
            collect_hoisted_vars_stmt(body, out, seen)
        }
        Stmt::Switch(_, cases) => {
            for (_, body) in cases {
                collect_hoisted_vars(body, out, seen)?;
            }
            Some(())
        }
        Stmt::Try {
            body,
            catch_body,
            finally_body,
            ..
        } => {
            collect_hoisted_vars(body, out, seen)?;
            if let Some(cb) = catch_body {
                collect_hoisted_vars(cb, out, seen)?;
            }
            if let Some(fb) = finally_body {
                collect_hoisted_vars(fb, out, seen)?;
            }
            Some(())
        }
        _ => None,
    }
}

fn stmt_has_fn(stmt: &Stmt) -> bool {
    match stmt {
        Stmt::FnDecl { .. } => true,
        Stmt::Decl { pat, init, .. } => pat_has_fn(pat) || init.as_ref().is_some_and(expr_has_fn),
        Stmt::Decls(ds) | Stmt::Block(ds) => ds.iter().any(stmt_has_fn),
        Stmt::Labeled(_, inner) => stmt_has_fn(inner),
        Stmt::Expr(e) | Stmt::Throw(e) => expr_has_fn(e),
        Stmt::Return(oe) => oe.as_ref().is_some_and(expr_has_fn),
        Stmt::If(c, t, f) => {
            expr_has_fn(c) || stmt_has_fn(t) || f.as_deref().is_some_and(stmt_has_fn)
        }
        Stmt::While(c, b) | Stmt::DoWhile(b, c) => expr_has_fn(c) || stmt_has_fn(b),
        Stmt::For {
            init,
            cond,
            update,
            body,
        } => {
            init.as_deref().is_some_and(stmt_has_fn)
                || cond.as_ref().is_some_and(expr_has_fn)
                || update.as_ref().is_some_and(expr_has_fn)
                || stmt_has_fn(body)
        }
        Stmt::ForOf {
            pat,
            assign_lhs,
            expr,
            body,
            ..
        } => {
            pat_has_fn(pat)
                || assign_lhs.as_ref().is_some_and(expr_has_fn)
                || expr_has_fn(expr)
                || stmt_has_fn(body)
        }
        Stmt::Switch(d, cases) => {
            expr_has_fn(d)
                || cases.iter().any(|(l, b)| {
                    l.as_ref().is_some_and(expr_has_fn) || b.iter().any(stmt_has_fn)
                })
        }
        Stmt::Try {
            body,
            catch_pat,
            catch_body,
            ..
        } => {
            body.iter().any(stmt_has_fn)
                || catch_pat.as_ref().is_some_and(pat_has_fn)
                || catch_body
                    .as_deref()
                    .is_some_and(|cb| cb.iter().any(stmt_has_fn))
        }
        _ => false,
    }
}

fn expr_has_fn(expr: &Expr) -> bool {
    match expr {
        Expr::Fn { .. } => true,
        Expr::Template(_, es) | Expr::Seq(es) => es.iter().any(expr_has_fn),
        Expr::Arr(elems) => elems.iter().any(|el| match el {
            ArrElem::Val(e) | ArrElem::Spread(e) => expr_has_fn(e),
            ArrElem::Hole => false,
        }),
        Expr::Obj(props) => props.iter().any(|p| match p {
            ObjProp::Prop(_, v) | ObjProp::Spread(v) => expr_has_fn(v),
            ObjProp::Computed(k, v) => expr_has_fn(k) || expr_has_fn(v),
            _ => true,
        }),
        Expr::Member(b, _, _) | Expr::Unary(_, b) | Expr::PostInc(b, _) => expr_has_fn(b),
        Expr::Index(b, i, _) | Expr::Assign(_, b, i) | Expr::Binary(_, b, i) => {
            expr_has_fn(b) || expr_has_fn(i)
        }
        Expr::Call(f, args, _) | Expr::New(f, args) => {
            expr_has_fn(f)
                || args.iter().any(|a| match a {
                    CallArg::Val(e) | CallArg::Spread(e) => expr_has_fn(e),
                })
        }
        Expr::Cond(c, t, f) => expr_has_fn(c) || expr_has_fn(t) || expr_has_fn(f),
        _ => false,
    }
}

fn stmts_have_nested_arrow_this(stmts: &[Stmt]) -> bool {
    stmts.iter().any(|s| stmt_has_arrow_this(s, false))
}

fn stmt_has_arrow_this(stmt: &Stmt, inside_arrow: bool) -> bool {
    match stmt {
        Stmt::Decl { pat, init, .. } => {
            pat_has_arrow_this(pat, inside_arrow)
                || init
                    .as_ref()
                    .is_some_and(|e| expr_has_arrow_this(e, inside_arrow))
        }
        Stmt::Decls(ds) | Stmt::Block(ds) => {
            ds.iter().any(|s| stmt_has_arrow_this(s, inside_arrow))
        }
        Stmt::Labeled(_, inner) => stmt_has_arrow_this(inner, inside_arrow),
        Stmt::Expr(e) | Stmt::Throw(e) => expr_has_arrow_this(e, inside_arrow),
        Stmt::Return(oe) => oe
            .as_ref()
            .is_some_and(|e| expr_has_arrow_this(e, inside_arrow)),
        Stmt::If(c, t, f) => {
            expr_has_arrow_this(c, inside_arrow)
                || stmt_has_arrow_this(t, inside_arrow)
                || f.as_deref()
                    .is_some_and(|fb| stmt_has_arrow_this(fb, inside_arrow))
        }
        Stmt::While(c, b) | Stmt::DoWhile(b, c) => {
            expr_has_arrow_this(c, inside_arrow) || stmt_has_arrow_this(b, inside_arrow)
        }
        Stmt::For {
            init,
            cond,
            update,
            body,
        } => {
            init.as_deref()
                .is_some_and(|i| stmt_has_arrow_this(i, inside_arrow))
                || cond
                    .as_ref()
                    .is_some_and(|c| expr_has_arrow_this(c, inside_arrow))
                || update
                    .as_ref()
                    .is_some_and(|u| expr_has_arrow_this(u, inside_arrow))
                || stmt_has_arrow_this(body, inside_arrow)
        }
        Stmt::ForOf {
            pat,
            assign_lhs,
            expr,
            body,
            ..
        } => {
            pat_has_arrow_this(pat, inside_arrow)
                || assign_lhs
                    .as_ref()
                    .is_some_and(|e| expr_has_arrow_this(e, inside_arrow))
                || expr_has_arrow_this(expr, inside_arrow)
                || stmt_has_arrow_this(body, inside_arrow)
        }
        Stmt::Switch(d, cases) => {
            expr_has_arrow_this(d, inside_arrow)
                || cases.iter().any(|(l, b)| {
                    l.as_ref()
                        .is_some_and(|e| expr_has_arrow_this(e, inside_arrow))
                        || b.iter().any(|s| stmt_has_arrow_this(s, inside_arrow))
                })
        }
        Stmt::Try {
            body,
            catch_pat,
            catch_body,
            finally_body,
        } => {
            body.iter().any(|s| stmt_has_arrow_this(s, inside_arrow))
                || catch_pat
                    .as_ref()
                    .is_some_and(|p| pat_has_arrow_this(p, inside_arrow))
                || catch_body
                    .as_deref()
                    .is_some_and(|cb| cb.iter().any(|s| stmt_has_arrow_this(s, inside_arrow)))
                || finally_body
                    .as_deref()
                    .is_some_and(|fb| fb.iter().any(|s| stmt_has_arrow_this(s, inside_arrow)))
        }
        Stmt::FnDecl { .. } => false,
        _ => false,
    }
}

fn expr_has_arrow_this(expr: &Expr, inside_arrow: bool) -> bool {
    match expr {
        Expr::This => inside_arrow,
        Expr::Fn {
            params,
            body,
            is_arrow: true,
            ..
        } => {
            params.iter().any(|p| {
                pat_has_arrow_this(&p.pat, true)
                    || p.default
                        .as_ref()
                        .is_some_and(|e| expr_has_arrow_this(e, true))
            }) || body.iter().any(|s| stmt_has_arrow_this(s, true))
        }
        Expr::Fn {
            is_arrow: false, ..
        } => false,
        Expr::Template(_, es) | Expr::Seq(es) => {
            es.iter().any(|e| expr_has_arrow_this(e, inside_arrow))
        }
        Expr::Arr(elems) => elems.iter().any(|el| match el {
            ArrElem::Val(e) | ArrElem::Spread(e) => expr_has_arrow_this(e, inside_arrow),
            ArrElem::Hole => false,
        }),
        Expr::Obj(props) => props.iter().any(|p| match p {
            ObjProp::Prop(_, v) | ObjProp::Spread(v) => expr_has_arrow_this(v, inside_arrow),
            ObjProp::Computed(k, v) => {
                expr_has_arrow_this(k, inside_arrow) || expr_has_arrow_this(v, inside_arrow)
            }
            _ => false,
        }),
        Expr::Member(b, _, _) | Expr::Unary(_, b) | Expr::PostInc(b, _) => {
            expr_has_arrow_this(b, inside_arrow)
        }
        Expr::Index(b, i, _) | Expr::Assign(_, b, i) | Expr::Binary(_, b, i) => {
            expr_has_arrow_this(b, inside_arrow) || expr_has_arrow_this(i, inside_arrow)
        }
        Expr::Call(f, args, _) | Expr::New(f, args) => {
            expr_has_arrow_this(f, inside_arrow)
                || args.iter().any(|a| match a {
                    CallArg::Val(e) | CallArg::Spread(e) => expr_has_arrow_this(e, inside_arrow),
                })
        }
        Expr::Cond(c, t, f) => {
            expr_has_arrow_this(c, inside_arrow)
                || expr_has_arrow_this(t, inside_arrow)
                || expr_has_arrow_this(f, inside_arrow)
        }
        _ => false,
    }
}

fn stmts_have_nested_arrow_arguments(stmts: &[Stmt]) -> bool {
    stmts.iter().any(|s| stmt_has_arrow_arguments(s, false))
}

fn pat_has_arrow_arguments(pat: &Pattern, inside_arrow: bool) -> bool {
    match pat {
        Pattern::Arr(elems) => elems.iter().any(|el| match el {
            PatElem::Item(sub, def) => {
                pat_has_arrow_arguments(sub, inside_arrow)
                    || def
                        .as_ref()
                        .is_some_and(|e| expr_has_arrow_arguments(e, inside_arrow))
            }
            PatElem::Hole | PatElem::Rest(_) => false,
        }),
        Pattern::Obj(props, _) => props.iter().any(|(k, sub, def)| {
            matches!(k, ObjPatKey::Computed(ke) if expr_has_arrow_arguments(ke, inside_arrow))
                || pat_has_arrow_arguments(sub, inside_arrow)
                || def
                    .as_ref()
                    .is_some_and(|e| expr_has_arrow_arguments(e, inside_arrow))
        }),
        _ => false,
    }
}

fn stmt_has_arrow_arguments(stmt: &Stmt, inside_arrow: bool) -> bool {
    match stmt {
        Stmt::Decl { pat, init, .. } => {
            pat_has_arrow_arguments(pat, inside_arrow)
                || init
                    .as_ref()
                    .is_some_and(|e| expr_has_arrow_arguments(e, inside_arrow))
        }
        Stmt::Decls(ds) | Stmt::Block(ds) => {
            ds.iter().any(|s| stmt_has_arrow_arguments(s, inside_arrow))
        }
        Stmt::Labeled(_, inner) => stmt_has_arrow_arguments(inner, inside_arrow),
        Stmt::Expr(e) | Stmt::Throw(e) => expr_has_arrow_arguments(e, inside_arrow),
        Stmt::Return(oe) => oe
            .as_ref()
            .is_some_and(|e| expr_has_arrow_arguments(e, inside_arrow)),
        Stmt::If(c, t, f) => {
            expr_has_arrow_arguments(c, inside_arrow)
                || stmt_has_arrow_arguments(t, inside_arrow)
                || f.as_deref()
                    .is_some_and(|fb| stmt_has_arrow_arguments(fb, inside_arrow))
        }
        Stmt::While(c, b) | Stmt::DoWhile(b, c) => {
            expr_has_arrow_arguments(c, inside_arrow) || stmt_has_arrow_arguments(b, inside_arrow)
        }
        Stmt::For {
            init,
            cond,
            update,
            body,
        } => {
            init.as_deref()
                .is_some_and(|i| stmt_has_arrow_arguments(i, inside_arrow))
                || cond
                    .as_ref()
                    .is_some_and(|c| expr_has_arrow_arguments(c, inside_arrow))
                || update
                    .as_ref()
                    .is_some_and(|u| expr_has_arrow_arguments(u, inside_arrow))
                || stmt_has_arrow_arguments(body, inside_arrow)
        }
        Stmt::ForOf {
            pat,
            assign_lhs,
            expr,
            body,
            ..
        } => {
            pat_has_arrow_arguments(pat, inside_arrow)
                || assign_lhs
                    .as_ref()
                    .is_some_and(|e| expr_has_arrow_arguments(e, inside_arrow))
                || expr_has_arrow_arguments(expr, inside_arrow)
                || stmt_has_arrow_arguments(body, inside_arrow)
        }
        Stmt::Switch(d, cases) => {
            expr_has_arrow_arguments(d, inside_arrow)
                || cases.iter().any(|(l, b)| {
                    l.as_ref()
                        .is_some_and(|e| expr_has_arrow_arguments(e, inside_arrow))
                        || b.iter().any(|s| stmt_has_arrow_arguments(s, inside_arrow))
                })
        }
        Stmt::Try {
            body,
            catch_pat,
            catch_body,
            finally_body,
        } => {
            body.iter()
                .any(|s| stmt_has_arrow_arguments(s, inside_arrow))
                || catch_pat
                    .as_ref()
                    .is_some_and(|p| pat_has_arrow_arguments(p, inside_arrow))
                || catch_body
                    .as_deref()
                    .is_some_and(|cb| cb.iter().any(|s| stmt_has_arrow_arguments(s, inside_arrow)))
                || finally_body
                    .as_deref()
                    .is_some_and(|fb| fb.iter().any(|s| stmt_has_arrow_arguments(s, inside_arrow)))
        }
        Stmt::FnDecl { .. } => false,
        _ => false,
    }
}

fn expr_has_arrow_arguments(expr: &Expr, inside_arrow: bool) -> bool {
    match expr {
        Expr::Ident(n) => inside_arrow && n == "arguments",
        Expr::Fn {
            params,
            body,
            is_arrow: true,
            ..
        } => {
            params.iter().any(|p| {
                pat_has_arrow_arguments(&p.pat, true)
                    || p.default
                        .as_ref()
                        .is_some_and(|e| expr_has_arrow_arguments(e, true))
            }) || body.iter().any(|s| stmt_has_arrow_arguments(s, true))
        }
        Expr::Fn {
            is_arrow: false, ..
        } => false,
        Expr::Template(_, es) | Expr::Seq(es) => {
            es.iter().any(|e| expr_has_arrow_arguments(e, inside_arrow))
        }
        Expr::Arr(elems) => elems.iter().any(|el| match el {
            ArrElem::Val(e) | ArrElem::Spread(e) => expr_has_arrow_arguments(e, inside_arrow),
            ArrElem::Hole => false,
        }),
        Expr::Obj(props) => props.iter().any(|p| match p {
            ObjProp::Prop(_, v) | ObjProp::Spread(v) => expr_has_arrow_arguments(v, inside_arrow),
            ObjProp::Computed(k, v) => {
                expr_has_arrow_arguments(k, inside_arrow)
                    || expr_has_arrow_arguments(v, inside_arrow)
            }
            _ => false,
        }),
        Expr::Member(b, _, _) | Expr::Unary(_, b) | Expr::PostInc(b, _) => {
            expr_has_arrow_arguments(b, inside_arrow)
        }
        Expr::Index(b, i, _) | Expr::Assign(_, b, i) | Expr::Binary(_, b, i) => {
            expr_has_arrow_arguments(b, inside_arrow) || expr_has_arrow_arguments(i, inside_arrow)
        }
        Expr::Call(f, args, _) | Expr::New(f, args) => {
            expr_has_arrow_arguments(f, inside_arrow)
                || args.iter().any(|a| match a {
                    CallArg::Val(e) | CallArg::Spread(e) => {
                        expr_has_arrow_arguments(e, inside_arrow)
                    }
                })
        }
        Expr::Cond(c, t, f) => {
            expr_has_arrow_arguments(c, inside_arrow)
                || expr_has_arrow_arguments(t, inside_arrow)
                || expr_has_arrow_arguments(f, inside_arrow)
        }
        _ => false,
    }
}

pub fn fn_name_used_free_in_body(name: &str, params: &[Param], body: &[Stmt]) -> bool {
    if params.iter().any(|p| pat_binds_name(&p.pat, name)) {
        return false;
    }
    let mut vars = Vec::new();
    let mut seen = HashSet::new();
    if collect_hoisted_vars(body, &mut vars, &mut seen).is_some() && seen.contains(name) {
        return false;
    }
    fn top_decl_binds(stmt: &Stmt, name: &str) -> bool {
        match stmt {
            Stmt::Decl { pat, .. } => pat_binds_name(pat, name),
            Stmt::Decls(ds) => ds.iter().any(|d| top_decl_binds(d, name)),
            Stmt::FnDecl { name: n, .. } => n == name,
            _ => false,
        }
    }
    if body.iter().any(|s| top_decl_binds(s, name)) {
        return false;
    }
    params.iter().any(|p| {
        pat_mentions_ident(&p.pat, name)
            || p.default
                .as_ref()
                .is_some_and(|e| expr_mentions_ident(e, name))
    }) || body.iter().any(|s| stmt_mentions_ident(s, name))
}

fn stmt_mentions_ident(stmt: &Stmt, name: &str) -> bool {
    match stmt {
        Stmt::Decl { pat, init, .. } => {
            pat_mentions_ident(pat, name)
                || init.as_ref().is_some_and(|e| expr_mentions_ident(e, name))
        }
        Stmt::Decls(ds) | Stmt::Block(ds) => ds.iter().any(|s| stmt_mentions_ident(s, name)),
        Stmt::Labeled(_, inner) => stmt_mentions_ident(inner, name),
        Stmt::Expr(e) | Stmt::Throw(e) => expr_mentions_ident(e, name),
        Stmt::Return(oe) => oe.as_ref().is_some_and(|e| expr_mentions_ident(e, name)),
        Stmt::If(c, t, f) => {
            expr_mentions_ident(c, name)
                || stmt_mentions_ident(t, name)
                || f.as_deref().is_some_and(|fb| stmt_mentions_ident(fb, name))
        }
        Stmt::While(c, b) | Stmt::DoWhile(b, c) => {
            expr_mentions_ident(c, name) || stmt_mentions_ident(b, name)
        }
        Stmt::For {
            init,
            cond,
            update,
            body,
        } => {
            init.as_deref().is_some_and(|i| stmt_mentions_ident(i, name))
                || cond.as_ref().is_some_and(|c| expr_mentions_ident(c, name))
                || update.as_ref().is_some_and(|u| expr_mentions_ident(u, name))
                || stmt_mentions_ident(body, name)
        }
        Stmt::ForOf {
            pat,
            assign_lhs,
            expr,
            body,
            ..
        } => {
            pat_mentions_ident(pat, name)
                || assign_lhs
                    .as_ref()
                    .is_some_and(|e| expr_mentions_ident(e, name))
                || expr_mentions_ident(expr, name)
                || stmt_mentions_ident(body, name)
        }
        Stmt::Switch(d, cases) => {
            expr_mentions_ident(d, name)
                || cases.iter().any(|(l, b)| {
                    l.as_ref().is_some_and(|e| expr_mentions_ident(e, name))
                        || b.iter().any(|s| stmt_mentions_ident(s, name))
                })
        }
        Stmt::Try {
            body,
            catch_pat,
            catch_body,
            ..
        } => {
            body.iter().any(|s| stmt_mentions_ident(s, name))
                || catch_pat
                    .as_ref()
                    .is_some_and(|p| pat_mentions_ident(p, name))
                || catch_body
                    .as_deref()
                    .is_some_and(|cb| cb.iter().any(|s| stmt_mentions_ident(s, name)))
        }
        Stmt::FnDecl { params, body, .. } => {
            params.iter().any(|p| {
                pat_mentions_ident(&p.pat, name)
                    || p.default
                        .as_ref()
                        .is_some_and(|e| expr_mentions_ident(e, name))
            }) || body.iter().any(|s| stmt_mentions_ident(s, name))
        }
        _ => false,
    }
}

fn expr_mentions_ident(expr: &Expr, name: &str) -> bool {
    match expr {
        Expr::Ident(n) => n == name,
        Expr::Template(_, es) | Expr::Seq(es) => es.iter().any(|e| expr_mentions_ident(e, name)),
        Expr::Arr(elems) => elems.iter().any(|el| match el {
            ArrElem::Val(e) | ArrElem::Spread(e) => expr_mentions_ident(e, name),
            ArrElem::Hole => false,
        }),
        Expr::Obj(props) => props.iter().any(|p| match p {
            ObjProp::Prop(_, v) | ObjProp::Spread(v) => expr_mentions_ident(v, name),
            ObjProp::Computed(k, v) => {
                expr_mentions_ident(k, name) || expr_mentions_ident(v, name)
            }
            _ => false,
        }),
        Expr::Fn { params, body, .. } => {
            params.iter().any(|p| {
                pat_mentions_ident(&p.pat, name)
                    || p.default
                        .as_ref()
                        .is_some_and(|e| expr_mentions_ident(e, name))
            }) || body.iter().any(|s| stmt_mentions_ident(s, name))
        }
        Expr::Member(b, _, _) | Expr::Unary(_, b) | Expr::PostInc(b, _) => {
            expr_mentions_ident(b, name)
        }
        Expr::Index(b, i, _) | Expr::Assign(_, b, i) | Expr::Binary(_, b, i) => {
            expr_mentions_ident(b, name) || expr_mentions_ident(i, name)
        }
        Expr::Call(f, args, _) | Expr::New(f, args) => {
            expr_mentions_ident(f, name)
                || args.iter().any(|a| match a {
                    CallArg::Val(e) | CallArg::Spread(e) => expr_mentions_ident(e, name),
                })
        }
        Expr::Cond(c, t, f) => {
            expr_mentions_ident(c, name)
                || expr_mentions_ident(t, name)
                || expr_mentions_ident(f, name)
        }
        _ => false,
    }
}

fn fn_name_assigned_in_stmts(name: &str, stmts: &[Stmt]) -> bool {
    stmts.iter().any(|s| stmt_assigns_ident(s, name))
}

fn stmt_assigns_ident(stmt: &Stmt, name: &str) -> bool {
    match stmt {
        Stmt::Decl { pat, init, .. } => {
            pat_assigns_ident(pat, name)
                || init.as_ref().is_some_and(|e| expr_assigns_ident(e, name))
        }
        Stmt::Decls(ds) | Stmt::Block(ds) => ds.iter().any(|s| stmt_assigns_ident(s, name)),
        Stmt::Labeled(_, inner) => stmt_assigns_ident(inner, name),
        Stmt::Expr(e) | Stmt::Throw(e) => expr_assigns_ident(e, name),
        Stmt::Return(oe) => oe.as_ref().is_some_and(|e| expr_assigns_ident(e, name)),
        Stmt::If(c, t, f) => {
            expr_assigns_ident(c, name)
                || stmt_assigns_ident(t, name)
                || f.as_deref().is_some_and(|fb| stmt_assigns_ident(fb, name))
        }
        Stmt::While(c, b) | Stmt::DoWhile(b, c) => {
            expr_assigns_ident(c, name) || stmt_assigns_ident(b, name)
        }
        Stmt::For {
            init,
            cond,
            update,
            body,
        } => {
            init.as_deref().is_some_and(|i| stmt_assigns_ident(i, name))
                || cond.as_ref().is_some_and(|c| expr_assigns_ident(c, name))
                || update.as_ref().is_some_and(|u| expr_assigns_ident(u, name))
                || stmt_assigns_ident(body, name)
        }
        Stmt::ForOf {
            pat,
            assign_lhs,
            expr,
            body,
            ..
        } => {
            pat_assigns_ident(pat, name)
                || assign_lhs.as_ref().is_some_and(|e| {
                    expr_mentions_ident(e, name) || expr_assigns_ident(e, name)
                })
                || expr_assigns_ident(expr, name)
                || stmt_assigns_ident(body, name)
        }
        Stmt::Switch(d, cases) => {
            expr_assigns_ident(d, name)
                || cases.iter().any(|(l, b)| {
                    l.as_ref().is_some_and(|e| expr_assigns_ident(e, name))
                        || b.iter().any(|s| stmt_assigns_ident(s, name))
                })
        }
        Stmt::Try {
            body,
            catch_pat,
            catch_body,
            ..
        } => {
            body.iter().any(|s| stmt_assigns_ident(s, name))
                || catch_pat
                    .as_ref()
                    .is_some_and(|p| pat_assigns_ident(p, name))
                || catch_body
                    .as_deref()
                    .is_some_and(|cb| cb.iter().any(|s| stmt_assigns_ident(s, name)))
        }
        Stmt::FnDecl { params, body, .. } => {
            params.iter().any(|p| {
                pat_assigns_ident(&p.pat, name)
                    || p.default
                        .as_ref()
                        .is_some_and(|e| expr_assigns_ident(e, name))
            }) || body.iter().any(|s| stmt_assigns_ident(s, name))
        }
        _ => false,
    }
}

fn expr_assigns_ident(expr: &Expr, name: &str) -> bool {
    match expr {
        Expr::Assign(_, lhs, rhs) => {
            lhs_assigns_ident(lhs, name)
                || expr_assigns_ident(lhs, name)
                || expr_assigns_ident(rhs, name)
        }
        Expr::Unary(op, inner) if matches!(op.as_str(), "++" | "--") => {
            matches!(inner.as_ref(), Expr::Ident(n) if n == name)
                || expr_assigns_ident(inner, name)
        }
        Expr::PostInc(inner, _) => {
            matches!(inner.as_ref(), Expr::Ident(n) if n == name)
                || expr_assigns_ident(inner, name)
        }
        Expr::Template(_, es) | Expr::Seq(es) => es.iter().any(|e| expr_assigns_ident(e, name)),
        Expr::Arr(elems) => elems.iter().any(|el| match el {
            ArrElem::Val(e) | ArrElem::Spread(e) => expr_assigns_ident(e, name),
            ArrElem::Hole => false,
        }),
        Expr::Obj(props) => props.iter().any(|p| match p {
            ObjProp::Prop(_, v) | ObjProp::Spread(v) => expr_assigns_ident(v, name),
            ObjProp::Computed(k, v) => {
                expr_assigns_ident(k, name) || expr_assigns_ident(v, name)
            }
            _ => false,
        }),
        Expr::Fn { params, body, .. } => {
            params.iter().any(|p| {
                pat_assigns_ident(&p.pat, name)
                    || p.default
                        .as_ref()
                        .is_some_and(|e| expr_assigns_ident(e, name))
            }) || body.iter().any(|s| stmt_assigns_ident(s, name))
        }
        Expr::Member(b, _, _) | Expr::Unary(_, b) => expr_assigns_ident(b, name),
        Expr::Index(b, i, _) | Expr::Binary(_, b, i) => {
            expr_assigns_ident(b, name) || expr_assigns_ident(i, name)
        }
        Expr::Call(f, args, _) | Expr::New(f, args) => {
            expr_assigns_ident(f, name)
                || args.iter().any(|a| match a {
                    CallArg::Val(e) | CallArg::Spread(e) => expr_assigns_ident(e, name),
                })
        }
        Expr::Cond(c, t, f) => {
            expr_assigns_ident(c, name)
                || expr_assigns_ident(t, name)
                || expr_assigns_ident(f, name)
        }
        _ => false,
    }
}

fn lhs_assigns_ident(lhs: &Expr, name: &str) -> bool {
    match lhs {
        Expr::Ident(n) => n == name,
        Expr::Arr(elems) => elems.iter().any(|el| match el {
            ArrElem::Hole => false,
            ArrElem::Spread(t) => lhs_assigns_ident(t, name),
            ArrElem::Val(Expr::Assign(op, t, _)) if op == "=" => lhs_assigns_ident(t, name),
            ArrElem::Val(t) => lhs_assigns_ident(t, name),
        }),
        Expr::Obj(props) => props.iter().any(|p| match p {
            ObjProp::Prop(_, Expr::Assign(op, t, _))
            | ObjProp::Computed(_, Expr::Assign(op, t, _))
                if op == "=" =>
            {
                lhs_assigns_ident(t, name)
            }
            ObjProp::Prop(_, t) | ObjProp::Computed(_, t) | ObjProp::Spread(t) => {
                lhs_assigns_ident(t, name)
            }
            _ => false,
        }),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::rc::Rc;
    use super::super::FnSource;

    fn ident_param(name: &str) -> Param {
        Param {
            pat: Pattern::Ident(name.to_string()),
            default: None,
            rest: false,
        }
    }

    #[test]
    fn phase3b_compile_loops_closures_and_ic_slots() {
        let mut heap = GcHeap::new();
        let mut pool = ChunkPool::new();

        // function sumLoop(n) {
        //   let total = 0;
        //   for (let i = 0; i < n; i++) {
        //     total += i;
        //   }
        //   const box = { val: total, list: [1, 2] };
        //   box.val += 1;
        //   return () => box.val + total;
        // }
        let params = vec![ident_param("n")];
        let body = vec![
            Stmt::Decl {
                pat: Pattern::Ident("total".to_string()),
                init: Some(Expr::Num(0.0)),
                is_const: false,
                is_var: false,
            },
            Stmt::For {
                init: Some(Box::new(Stmt::Decl {
                    pat: Pattern::Ident("i".to_string()),
                    init: Some(Expr::Num(0.0)),
                    is_const: false,
                    is_var: false,
                })),
                cond: Some(Expr::Binary(
                    "<".to_string(),
                    Box::new(Expr::Ident("i".to_string())),
                    Box::new(Expr::Ident("n".to_string())),
                )),
                update: Some(Expr::PostInc(Box::new(Expr::Ident("i".to_string())), true)),
                body: Box::new(Stmt::Block(vec![Stmt::Expr(Expr::Assign(
                    "+=".to_string(),
                    Box::new(Expr::Ident("total".to_string())),
                    Box::new(Expr::Ident("i".to_string())),
                ))])),
            },
            Stmt::Decl {
                pat: Pattern::Ident("box".to_string()),
                init: Some(Expr::Obj(vec![
                    ObjProp::Prop("val".to_string(), Expr::Ident("total".to_string())),
                    ObjProp::Prop(
                        "list".to_string(),
                        Expr::Arr(vec![
                            ArrElem::Val(Expr::Num(1.0)),
                            ArrElem::Val(Expr::Num(2.0)),
                        ]),
                    ),
                ])),
                is_const: true,
                is_var: false,
            },
            Stmt::Expr(Expr::Assign(
                "+=".to_string(),
                Box::new(Expr::Member(
                    Box::new(Expr::Ident("box".to_string())),
                    "val".to_string(),
                    false,
                )),
                Box::new(Expr::Num(1.0)),
            )),
            Stmt::Return(Some(Expr::Fn {
                name: None,
                params: Rc::from(Vec::new()),
                body: Rc::from(vec![Stmt::Return(Some(Expr::Binary(
                    "+".to_string(),
                    Box::new(Expr::Member(
                        Box::new(Expr::Ident("box".to_string())),
                        "val".to_string(),
                        false,
                    )),
                    Box::new(Expr::Ident("total".to_string())),
                )))]),
                is_async: false,
                is_arrow: true,
                is_gen: false,
                source: FnSource::Empty,
            })),
        ];

        let outer_id = try_compile_function(&mut heap, &mut pool, "sumLoop", &params, &body, false)
            .expect("sumLoop should compile");
        assert_eq!(pool.len(), 2);

        let outer = pool.get(outer_id).expect("outer chunk");
        assert_eq!(outer.arity, 1);
        assert!(outer.code.contains(&Op::LoopCheck));
        assert!(outer
            .code
            .iter()
            .any(|op| matches!(op, Op::PostIncLocal(_, 1))));
        assert!(outer.code.contains(&Op::NewObject));
        assert!(outer.code.contains(&Op::NewArray(2)));
        assert!(outer.code.contains(&Op::Dup));
        assert_eq!(outer.set_ics.len(), 3);
        assert_eq!(outer.get_ics.len(), 1);
        assert!(outer
            .code
            .iter()
            .any(|op| matches!(op, Op::CloseUpvalue(_))));

        let inner_id = outer
            .code
            .iter()
            .find_map(|op| match *op {
                Op::CreateClosure(id) => Some(id),
                _ => None,
            })
            .expect("CreateClosure op");
        let inner = pool.get(inner_id).expect("inner closure chunk");
        assert!(inner.is_arrow);
        assert_eq!(inner.upvalues.len(), 2);
        assert!(inner.upvalues.iter().all(|u| u.is_local));
        assert_eq!(inner.get_ics.len(), 1);
    }

    #[test]
    fn phase3b_compile_bailout_and_rollback() {
        let mut heap = GcHeap::new();
        let mut pool = ChunkPool::new();

        // Successful script compiles cleanly and reserves pool entry.
        let ok_stmts = vec![
            Stmt::Decl {
                pat: Pattern::Ident("x".to_string()),
                init: Some(Expr::Num(40.0)),
                is_const: false,
                is_var: false,
            },
            Stmt::Expr(Expr::Binary(
                "+".to_string(),
                Box::new(Expr::Ident("x".to_string())),
                Box::new(Expr::Num(2.0)),
            )),
        ];
        let ok_id = try_compile_script(&mut heap, &mut pool, &ok_stmts).expect("script compiles");
        assert_eq!(pool.len(), 1);
        assert!(pool.get(ok_id).is_some());

        // Bailout on direct `eval(...)` AFTER a nested helper closure was compiled: must roll back pool.len().
        let eval_rollback_stmts = vec![
            Stmt::FnDecl {
                name: "helper".to_string(),
                params: Rc::from(Vec::new()),
                body: Rc::from(vec![Stmt::Return(Some(Expr::Num(1.0)))]),
                is_async: false,
                is_gen: false,
                source: FnSource::Empty,
            },
            Stmt::Expr(Expr::Call(
                Box::new(Expr::Ident("eval".to_string())),
                vec![CallArg::Val(Expr::Str("1 + 1".to_string()))],
                false,
            )),
        ];
        assert_eq!(
            try_compile_script(&mut heap, &mut pool, &eval_rollback_stmts),
            None
        );
        assert_eq!(pool.len(), 1);

        // Bailout on `with`.
        let with_stmts = vec![Stmt::With(Expr::Obj(Vec::new()), Box::new(Stmt::Empty))];
        assert_eq!(try_compile_script(&mut heap, &mut pool, &with_stmts), None);
        assert_eq!(pool.len(), 1);

        // Bailout on direct `eval(...)` inside a function.
        let eval_body = vec![Stmt::Return(Some(Expr::Call(
            Box::new(Expr::Ident("eval".to_string())),
            vec![CallArg::Val(Expr::Str("1 + 1".to_string()))],
            false,
        )))];
        assert_eq!(
            try_compile_function(&mut heap, &mut pool, "badEval", &[], &eval_body, false),
            None
        );
        assert_eq!(pool.len(), 1);

        // Bailout on nested `async` function expression.
        let async_body = vec![Stmt::Return(Some(Expr::Fn {
            name: None,
            params: Rc::from(Vec::new()),
            body: Rc::from(vec![Stmt::Return(Some(Expr::Num(7.0)))]),
            is_async: true,
            is_arrow: true,
            is_gen: false,
            source: FnSource::Empty,
        }))];
        assert_eq!(
            try_compile_function(&mut heap, &mut pool, "badAsync", &[], &async_body, false),
            None
        );
        assert_eq!(pool.len(), 1);
    }

    #[test]
    fn phase10c_compiler_try_finally_arguments_defaults_and_undefined() {
        let mut heap = GcHeap::new();
        let mut pool = ChunkPool::new();

        // try..finally compiles without bailout.
        let try_fin_body = vec![Stmt::Try {
            body: vec![Stmt::Return(Some(Expr::Num(1.0)))],
            catch_pat: None,
            catch_body: None,
            finally_body: Some(vec![Stmt::Return(Some(Expr::Num(2.0)))]),
        }];
        let cid = try_compile_function(&mut heap, &mut pool, "tf", &[], &try_fin_body, false)
            .expect("try..finally must compile");
        assert!(pool.get(cid).is_some());

        // arguments inside regular function sets needs_arguments and emits LoadArguments.
        let args_body = vec![Stmt::Return(Some(Expr::Member(
            Box::new(Expr::Ident("arguments".to_string())),
            "length".to_string(),
            false,
        )))];
        let args_cid =
            try_compile_function(&mut heap, &mut pool, "getArgLen", &[], &args_body, false)
                .expect("arguments must compile");
        let args_chunk = pool.get(args_cid).unwrap();
        assert!(args_chunk.needs_arguments);
        assert!(args_chunk.code.contains(&Op::LoadArguments));

        // Function expression inside default parameter compiles cleanly.
        let def_params = vec![Param {
            pat: Pattern::Ident("cb".to_string()),
            default: Some(Expr::Fn {
                name: None,
                params: Rc::from(Vec::new()),
                body: Rc::from(vec![Stmt::Return(Some(Expr::Num(7.0)))]),
                is_async: false,
                is_arrow: true,
                is_gen: false,
                source: FnSource::Empty,
            }),
            rest: false,
        }];
        let def_body = vec![Stmt::Return(Some(Expr::Call(
            Box::new(Expr::Ident("cb".to_string())),
            Vec::new(),
            false,
        )))];
        assert!(
            try_compile_function(&mut heap, &mut pool, "defFn", &def_params, &def_body, false)
                .is_some()
        );

        // Unshadowed `undefined` identifier folds to Op::LoadUndef.
        let undef_body = vec![Stmt::Return(Some(Expr::Ident("undefined".to_string())))];
        let undef_cid =
            try_compile_function(&mut heap, &mut pool, "retUndef", &[], &undef_body, false)
                .expect("undefined must compile");
        let undef_chunk = pool.get(undef_cid).unwrap();
        assert!(undef_chunk.code.contains(&Op::LoadUndef));
        assert!(!undef_chunk
            .code
            .iter()
            .any(|op| matches!(op, Op::LoadGlobal(_))));
    }
}
