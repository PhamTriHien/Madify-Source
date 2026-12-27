#![allow(dead_code)]

use super::ic::{CallIC, GetPropIC, SetPropIC};
use super::value::{AtomId, Value};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct UpvalueDesc {
    pub is_local: bool,
    pub index: u16,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Op {
    LoadConst(u16),
    LoadUndef,
    LoadNull,
    LoadTrue,
    LoadFalse,
    LoadI32(i32),
    LoadThis,
    LoadArguments,
    Pop,
    Dup,
    Swap,
    LoadLocal(u16),
    StoreLocal(u16),
    IncLocal(u16, i8),
    PostIncLocal(u16, i8),
    LoadUpvalue(u16),
    StoreUpvalue(u16),
    CloseUpvalue(u16),
    LoadGlobal(u32),
    StoreGlobal(u32),
    TypeOfGlobal(u32),
    Add,
    Sub,
    Mul,
    Div,
    Mod,
    Pow,
    Neg,
    Pos,
    Not,
    BitNot,
    TypeOf,
    Void,
    BitAnd,
    BitOr,
    BitXor,
    Shl,
    Shr,
    Ushr,
    Eq,
    Ne,
    StrictEq,
    StrictNe,
    Lt,
    Le,
    Gt,
    Ge,
    In,
    InstanceOf,
    Jump(i32),
    JumpIfFalse(i32),
    JumpIfTrue(i32),
    JumpIfFalseKeep(i32),
    JumpIfTrueKeep(i32),
    JumpIfNotNullishKeep(i32),
    JumpIfNullishUndef(i32),
    LoopCheck,
    NewObject,
    NewArray(u16),
    ArrayPush,
    ArrayPushSpread,
    ArraySlice(u16),
    CopyDataProps,
    ObjectRest(u16),
    IterToArray,
    ForInKeys,
    NewRegExp(u16, u16),
    GetPropIC(u32, u16),
    SetPropIC(u32, u16),
    GetPropOptIC(u32, u16),
    GetElem,
    SetElem,
    DeleteProp(u32),
    DeleteElem,
    CreateClosure(u32),
    Call(u16),
    CallMethodIC(u32, u16, u16),
    CallWithThis(u16),
    CallApply,
    CallMethodApply(u32, u16),
    CallWithThisApply,
    Construct(u16),
    ConstructApply,
    Return,
    TryPush(u32),
    TryPop,
    Throw,
}

#[derive(Clone, Debug)]
pub struct BytecodeChunk {
    pub name: AtomId,
    pub arity: u16,
    pub rest_slot: Option<u16>,
    pub local_count: u16,
    pub is_arrow: bool,
    pub is_strict: bool,
    pub needs_arguments: bool,
    pub code: Vec<Op>,
    pub consts: Vec<Value>,
    pub upvalues: Vec<UpvalueDesc>,
    pub get_ics: Vec<GetPropIC>,
    pub set_ics: Vec<SetPropIC>,
    pub call_ics: Vec<CallIC>,
    pub hot_count: u32,
}

impl BytecodeChunk {
    pub fn new(name: AtomId, arity: u16, is_arrow: bool) -> Self {
        Self {
            name,
            arity,
            rest_slot: None,
            local_count: arity,
            is_arrow,
            is_strict: false,
            needs_arguments: false,
            code: Vec::new(),
            consts: Vec::new(),
            upvalues: Vec::new(),
            get_ics: Vec::new(),
            set_ics: Vec::new(),
            call_ics: Vec::new(),
            hot_count: 0,
        }
    }

    #[inline]
    pub fn emit(&mut self, op: Op) -> usize {
        let idx = self.code.len();
        self.code.push(op);
        idx
    }

    pub fn try_add_const(&mut self, val: Value) -> Option<u16> {
        let bits = val.raw_bits();
        if let Some(pos) = self.consts.iter().position(|c| c.raw_bits() == bits) {
            return u16::try_from(pos).ok();
        }
        let idx = u16::try_from(self.consts.len()).ok()?;
        self.consts.push(val);
        Some(idx)
    }

    pub fn add_const(&mut self, val: Value) -> u16 {
        self.try_add_const(val)
            .expect("BytecodeChunk constant pool capacity exceeded")
    }

    pub fn try_alloc_get_ic(&mut self) -> Option<u16> {
        let idx = u16::try_from(self.get_ics.len()).ok()?;
        self.get_ics.push(GetPropIC::new());
        Some(idx)
    }

    pub fn alloc_get_ic(&mut self) -> u16 {
        self.try_alloc_get_ic()
            .expect("BytecodeChunk GetPropIC capacity exceeded")
    }

    pub fn try_alloc_set_ic(&mut self) -> Option<u16> {
        let idx = u16::try_from(self.set_ics.len()).ok()?;
        self.set_ics.push(SetPropIC::new());
        Some(idx)
    }

    pub fn alloc_set_ic(&mut self) -> u16 {
        self.try_alloc_set_ic()
            .expect("BytecodeChunk SetPropIC capacity exceeded")
    }

    pub fn try_alloc_call_ic(&mut self) -> Option<u16> {
        let idx = u16::try_from(self.call_ics.len()).ok()?;
        self.call_ics.push(CallIC::new());
        Some(idx)
    }

    pub fn alloc_call_ic(&mut self) -> u16 {
        self.try_alloc_call_ic()
            .expect("BytecodeChunk CallIC capacity exceeded")
    }

    pub fn try_patch_jump_to(&mut self, jump_idx: usize, target: usize) -> Option<()> {
        let delta = (target as isize).checked_sub((jump_idx as isize).checked_add(1)?)?;
        let rel = i32::try_from(delta).ok()?;
        let op = self.code.get_mut(jump_idx)?;
        match op {
            Op::Jump(off)
            | Op::JumpIfFalse(off)
            | Op::JumpIfTrue(off)
            | Op::JumpIfFalseKeep(off)
            | Op::JumpIfTrueKeep(off)
            | Op::JumpIfNotNullishKeep(off)
            | Op::JumpIfNullishUndef(off) => {
                *off = rel;
                Some(())
            }
            _ => None,
        }
    }

    pub fn patch_jump(&mut self, jump_idx: usize) {
        let target = self.code.len();
        self.try_patch_jump_to(jump_idx, target)
            .expect("patch_jump called on invalid jump instruction or out-of-range offset");
    }

    pub fn try_patch_try_push(&mut self, try_idx: usize, catch_ip: usize) -> Option<()> {
        let target = u32::try_from(catch_ip).ok()?;
        match self.code.get_mut(try_idx)? {
            Op::TryPush(ip) => {
                *ip = target;
                Some(())
            }
            _ => None,
        }
    }
}

#[derive(Default, Debug)]
pub struct ChunkPool {
    chunks: Vec<BytecodeChunk>,
}

impl ChunkPool {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn push(&mut self, chunk: BytecodeChunk) -> u32 {
        let id = u32::try_from(self.chunks.len()).expect("ChunkPool capacity exceeded");
        self.chunks.push(chunk);
        id
    }

    #[inline]
    pub fn get(&self, id: u32) -> Option<&BytecodeChunk> {
        self.chunks.get(id as usize)
    }

    #[inline]
    pub fn get_mut(&mut self, id: u32) -> Option<&mut BytecodeChunk> {
        self.chunks.get_mut(id as usize)
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.chunks.len()
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.chunks.is_empty()
    }

    pub fn clear(&mut self) {
        self.chunks.clear();
    }

    pub fn truncate(&mut self, len: usize) {
        self.chunks.truncate(len);
    }

    pub fn trace_consts(&self, out: &mut Vec<Value>) {
        for chunk in &self.chunks {
            for &val in &chunk.consts {
                if val.is_gc() {
                    out.push(val);
                }
            }
        }
    }
}
