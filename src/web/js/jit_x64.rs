use std::ffi::c_void;
use std::fmt;
use std::ptr;

use windows::Win32::System::Memory::{
    VirtualAlloc, VirtualFree, VirtualProtect, MEM_COMMIT, MEM_RELEASE, MEM_RESERVE,
    PAGE_EXECUTE_READ, PAGE_PROTECTION_FLAGS, PAGE_READWRITE,
};

use super::bytecode::{BytecodeChunk, Op};
use super::value::{AtomId, GcRef, Value};

pub const JIT_TIER_UP_THRESHOLD: u32 = 16;
pub const JIT_DEOPT_SENTINEL: u64 = 0xfff8_dead_beef_cafe;
pub const JIT_STEP_BUDGET: u64 = 1_000_000;

const MAX_JIT_STACK: usize = 256;
const MAX_JIT_LOCALS: usize = 1024;
const MAX_JIT_OPS: usize = 16_384;
const PAGE_SIZE: usize = 4096;

const CANON_NAN_BITS: u64 = 0x7ff8_0000_0000_0000;
const TAG_MASK: u64 = 0xffff_0000_0000_0000;
const PAYLOAD_MASK: u64 = 0x0000_ffff_ffff_ffff;
const TAG_SPECIAL: u64 = 0xfff9_0000_0000_0000;
const TAG_INT32: u64 = 0xfffa_0000_0000_0000;
const TAG_SYMBOL: u64 = 0xfffb_0000_0000_0000;
const TAG_NODE: u64 = 0xfffc_0000_0000_0000;
const TAG_GCREF: u64 = 0xfffd_0000_0000_0000;
const TAG_ATOM: u64 = 0xfffe_0000_0000_0000;

const TAG_SPECIAL_U32: i32 = 0xfff9;
const TAG_INT32_U32: i32 = 0xfffa;
const TAG_SYMBOL_U32: i32 = 0xfffb;
const TAG_NODE_U32: i32 = 0xfffc;
const TAG_GCREF_U32: i32 = 0xfffd;
const TAG_ATOM_U32: i32 = 0xfffe;

const VAL_UNDEFINED: u64 = Value::UNDEFINED.raw_bits();
const VAL_NULL: u64 = Value::NULL.raw_bits();
const VAL_FALSE: u64 = Value::FALSE.raw_bits();
const VAL_TRUE: u64 = Value::TRUE.raw_bits();
const VAL_NEG_ZERO: u64 = (-0.0_f64).to_bits();
const VAL_SIGN_MASK: u64 = 0x8000_0000_0000_0000;
const VAL_I32_MIN_NEG_F64: u64 = (-(i32::MIN as f64)).to_bits();

pub type JitEntryFn = unsafe extern "win64" fn(
    locals: *mut u64,
    consts: *const u64,
    step_budget: *mut u64,
) -> u64;

#[inline]
pub fn value_from_bits(bits: u64) -> Value {
    match bits & TAG_MASK {
        TAG_SPECIAL => match bits & PAYLOAD_MASK {
            0 => Value::UNDEFINED,
            1 => Value::NULL,
            2 => Value::FALSE,
            3 => Value::TRUE,
            4 => Value::HOLE,
            _ => Value::UNDEFINED,
        },
        TAG_INT32 => Value::from_i32((bits & PAYLOAD_MASK) as u32 as i32),
        TAG_SYMBOL => Value::from_symbol((bits & PAYLOAD_MASK) as u32),
        TAG_NODE => Value::from_node((bits & PAYLOAD_MASK) as u32),
        TAG_GCREF => Value::from_gc(GcRef((bits & PAYLOAD_MASK) as u32)),
        TAG_ATOM => Value::from_atom(AtomId((bits & PAYLOAD_MASK) as u32)),
        _ => Value::from_f64(f64::from_bits(bits)),
    }
}

struct ExecMem {
    ptr: *mut c_void,
    alloc_size: usize,
    code_len: usize,
}

impl ExecMem {
    fn from_bytes(bytes: &[u8]) -> Option<Self> {
        if bytes.is_empty() {
            return None;
        }
        let alloc_size = bytes.len().checked_add(PAGE_SIZE - 1)? & !(PAGE_SIZE - 1);
        let ptr = unsafe {
            VirtualAlloc(None, alloc_size, MEM_COMMIT | MEM_RESERVE, PAGE_READWRITE)
        };
        if ptr.is_null() {
            return None;
        }
        unsafe {
            ptr::copy_nonoverlapping(bytes.as_ptr(), ptr.cast::<u8>(), bytes.len());
        }
        let mut old_protect = PAGE_PROTECTION_FLAGS(0);
        let protected = unsafe {
            VirtualProtect(ptr, alloc_size, PAGE_EXECUTE_READ, &mut old_protect).is_ok()
        };
        if !protected {
            unsafe {
                let _ = VirtualFree(ptr, 0, MEM_RELEASE);
            }
            return None;
        }
        Some(Self {
            ptr,
            alloc_size,
            code_len: bytes.len(),
        })
    }
}

impl Drop for ExecMem {
    fn drop(&mut self) {
        if !self.ptr.is_null() {
            unsafe {
                let _ = VirtualFree(self.ptr, 0, MEM_RELEASE);
            }
            self.ptr = ptr::null_mut();
        }
    }
}

impl fmt::Debug for ExecMem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ExecMem")
            .field("ptr", &self.ptr)
            .field("alloc_size", &self.alloc_size)
            .field("code_len", &self.code_len)
            .finish()
    }
}

#[derive(Debug)]
pub struct JitCode {
    mem: ExecMem,
    local_count: usize,
}

impl JitCode {
    #[inline]
    pub fn entry(&self) -> JitEntryFn {
        unsafe { std::mem::transmute::<*mut c_void, JitEntryFn>(self.mem.ptr) }
    }

    #[allow(dead_code)]
    #[inline]
    pub fn code_len(&self) -> usize {
        self.mem.code_len
    }

    #[inline]
    pub fn local_count(&self) -> usize {
        self.local_count
    }

    #[cfg(test)]
    #[inline]
    pub fn raw_ptr(&self) -> *const u8 {
        self.mem.ptr.cast::<u8>()
    }
}

struct ChunkAnalysis {
    local_count: usize,
    max_stack: usize,
    depths: Vec<Option<usize>>,
}

#[inline]
fn resolve_target(ip: usize, off: i32, code_len: usize) -> Option<usize> {
    let next = (ip as isize).checked_add(1)?;
    let target = next.checked_add(off as isize)?;
    let idx = usize::try_from(target).ok()?;
    (idx <= code_len).then_some(idx)
}

fn analyze_chunk(chunk: &BytecodeChunk) -> Option<ChunkAnalysis> {
    if chunk.rest_slot.is_some() {
        return None;
    }
    let code_len = chunk.code.len();
    if code_len == 0 || code_len > MAX_JIT_OPS {
        return None;
    }
    let local_count = (chunk.local_count as usize).max(chunk.arity as usize);
    if local_count > MAX_JIT_LOCALS {
        return None;
    }

    for (ip, &op) in chunk.code.iter().enumerate() {
        match op {
            Op::LoadConst(idx) => {
                if (idx as usize) >= chunk.consts.len() {
                    return None;
                }
            }
            Op::LoadLocal(slot)
            | Op::StoreLocal(slot)
            | Op::IncLocal(slot, _)
            | Op::PostIncLocal(slot, _) => {
                if (slot as usize) >= local_count {
                    return None;
                }
            }
            Op::Jump(off)
            | Op::JumpIfFalse(off)
            | Op::JumpIfTrue(off)
            | Op::JumpIfFalseKeep(off)
            | Op::JumpIfTrueKeep(off)
            | Op::JumpIfNotNullishKeep(off) => {
                resolve_target(ip, off, code_len)?;
            }
            Op::LoadUndef
            | Op::LoadNull
            | Op::LoadTrue
            | Op::LoadFalse
            | Op::LoadI32(_)
            | Op::Pop
            | Op::Dup
            | Op::Swap
            | Op::Add
            | Op::Sub
            | Op::Mul
            | Op::Div
            | Op::Mod
            | Op::Neg
            | Op::Pos
            | Op::Not
            | Op::BitNot
            | Op::Void
            | Op::BitAnd
            | Op::BitOr
            | Op::BitXor
            | Op::Shl
            | Op::Shr
            | Op::Ushr
            | Op::Eq
            | Op::Ne
            | Op::StrictEq
            | Op::StrictNe
            | Op::Lt
            | Op::Le
            | Op::Gt
            | Op::Ge
            | Op::LoopCheck
            | Op::Return => {}
            _ => return None,
        }
    }

    let mut depths: Vec<Option<usize>> = vec![None; code_len + 1];
    let mut worklist: Vec<usize> = Vec::with_capacity(code_len.min(256));
    let mut max_stack = 0usize;

    depths[0] = Some(0);
    worklist.push(0);

    let push_edge = |succ: usize,
                     d: usize,
                     depths: &mut [Option<usize>],
                     worklist: &mut Vec<usize>,
                     max_stack: &mut usize|
     -> Option<()> {
        if d > MAX_JIT_STACK {
            return None;
        }
        if d > *max_stack {
            *max_stack = d;
        }
        match depths[succ] {
            None => {
                depths[succ] = Some(d);
                worklist.push(succ);
                Some(())
            }
            Some(prev) if prev == d => Some(()),
            Some(_) => None,
        }
    };

    while let Some(ip) = worklist.pop() {
        let d = depths[ip]?;
        if ip == code_len {
            continue;
        }
        match chunk.code[ip] {
            Op::LoadConst(_)
            | Op::LoadUndef
            | Op::LoadNull
            | Op::LoadTrue
            | Op::LoadFalse
            | Op::LoadI32(_)
            | Op::LoadLocal(_)
            | Op::IncLocal(_, _)
            | Op::PostIncLocal(_, _) => {
                push_edge(ip + 1, d + 1, &mut depths, &mut worklist, &mut max_stack)?;
            }
            Op::Pop => {
                if d < 1 {
                    return None;
                }
                push_edge(ip + 1, d - 1, &mut depths, &mut worklist, &mut max_stack)?;
            }
            Op::Dup => {
                if d < 1 {
                    return None;
                }
                push_edge(ip + 1, d + 1, &mut depths, &mut worklist, &mut max_stack)?;
            }
            Op::Swap => {
                if d < 2 {
                    return None;
                }
                push_edge(ip + 1, d, &mut depths, &mut worklist, &mut max_stack)?;
            }
            Op::StoreLocal(_)
            | Op::Neg
            | Op::Pos
            | Op::Not
            | Op::BitNot
            | Op::Void => {
                if d < 1 {
                    return None;
                }
                push_edge(ip + 1, d, &mut depths, &mut worklist, &mut max_stack)?;
            }
            Op::Add
            | Op::Sub
            | Op::Mul
            | Op::Div
            | Op::Mod
            | Op::BitAnd
            | Op::BitOr
            | Op::BitXor
            | Op::Shl
            | Op::Shr
            | Op::Ushr
            | Op::Eq
            | Op::Ne
            | Op::StrictEq
            | Op::StrictNe
            | Op::Lt
            | Op::Le
            | Op::Gt
            | Op::Ge => {
                if d < 2 {
                    return None;
                }
                push_edge(ip + 1, d - 1, &mut depths, &mut worklist, &mut max_stack)?;
            }
            Op::LoopCheck => {
                push_edge(ip + 1, d, &mut depths, &mut worklist, &mut max_stack)?;
            }
            Op::Return => {}
            Op::Jump(off) => {
                let target = resolve_target(ip, off, code_len)?;
                push_edge(target, d, &mut depths, &mut worklist, &mut max_stack)?;
            }
            Op::JumpIfFalse(off) | Op::JumpIfTrue(off) => {
                if d < 1 {
                    return None;
                }
                let target = resolve_target(ip, off, code_len)?;
                push_edge(target, d - 1, &mut depths, &mut worklist, &mut max_stack)?;
                push_edge(ip + 1, d - 1, &mut depths, &mut worklist, &mut max_stack)?;
            }
            Op::JumpIfFalseKeep(off)
            | Op::JumpIfTrueKeep(off)
            | Op::JumpIfNotNullishKeep(off) => {
                if d < 1 {
                    return None;
                }
                let target = resolve_target(ip, off, code_len)?;
                push_edge(target, d, &mut depths, &mut worklist, &mut max_stack)?;
                push_edge(ip + 1, d - 1, &mut depths, &mut worklist, &mut max_stack)?;
            }
            _ => return None,
        }
    }

    Some(ChunkAnalysis {
        local_count,
        max_stack,
        depths,
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
enum Reg {
    Rax = 0,
    Rcx = 1,
    Rdx = 2,
    Rbx = 3,
    Rsp = 4,
    Rbp = 5,
    R8 = 8,
    R9 = 9,
    R12 = 12,
    R13 = 13,
    R14 = 14,
    R15 = 15,
}

impl Reg {
    #[inline]
    const fn lo(self) -> u8 {
        (self as u8) & 7
    }

    #[inline]
    const fn hi(self) -> u8 {
        ((self as u8) >> 3) & 1
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
enum Xmm {
    Xmm0 = 0,
    Xmm1 = 1,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
enum Cond {
    O = 0x0,
    B = 0x2,
    Ae = 0x3,
    E = 0x4,
    Ne = 0x5,
    Be = 0x6,
    A = 0x7,
    S = 0x8,
    P = 0xA,
    Np = 0xB,
    L = 0xC,
    Ge = 0xD,
    Le = 0xE,
    G = 0xF,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Label(usize);

struct Assembler {
    code: Vec<u8>,
    labels: Vec<Option<usize>>,
    fixups: Vec<(usize, Label)>,
}

impl Assembler {
    fn new(capacity: usize) -> Self {
        Self {
            code: Vec::with_capacity(capacity),
            labels: Vec::new(),
            fixups: Vec::new(),
        }
    }

    fn new_label(&mut self) -> Label {
        let id = self.labels.len();
        self.labels.push(None);
        Label(id)
    }

    fn bind(&mut self, label: Label) {
        self.labels[label.0] = Some(self.code.len());
    }

    #[inline]
    fn emit_rex(&mut self, w: bool, r: u8, b: u8) {
        let rex = 0x40 | ((w as u8) << 3) | ((r & 1) << 2) | (b & 1);
        if rex != 0x40 {
            self.code.push(rex);
        }
    }

    #[inline]
    fn modrm_reg(reg: u8, rm: u8) -> u8 {
        0xC0 | ((reg & 7) << 3) | (rm & 7)
    }

    fn emit_modrm_mem(&mut self, reg_field: u8, base: Reg, disp: i32) {
        let reg_lo = reg_field & 7;
        let base_lo = base.lo();
        if disp == 0 && base_lo != 5 {
            self.code.push((reg_lo << 3) | base_lo);
            if base_lo == 4 {
                self.code.push(0x24);
            }
        } else if (-128..=127).contains(&disp) {
            self.code.push(0x40 | (reg_lo << 3) | base_lo);
            if base_lo == 4 {
                self.code.push(0x24);
            }
            self.code.push(disp as i8 as u8);
        } else {
            self.code.push(0x80 | (reg_lo << 3) | base_lo);
            if base_lo == 4 {
                self.code.push(0x24);
            }
            self.code.extend_from_slice(&disp.to_le_bytes());
        }
    }

    fn push(&mut self, reg: Reg) {
        self.emit_rex(false, 0, reg.hi());
        self.code.push(0x50 + reg.lo());
    }

    fn pop(&mut self, reg: Reg) {
        self.emit_rex(false, 0, reg.hi());
        self.code.push(0x58 + reg.lo());
    }

    fn ret(&mut self) {
        self.code.push(0xC3);
    }

    fn mov_rr64(&mut self, dst: Reg, src: Reg) {
        self.emit_rex(true, src.hi(), dst.hi());
        self.code.push(0x89);
        self.code.push(Self::modrm_reg(src.lo(), dst.lo()));
    }

    fn mov_rr32(&mut self, dst: Reg, src: Reg) {
        self.emit_rex(false, src.hi(), dst.hi());
        self.code.push(0x89);
        self.code.push(Self::modrm_reg(src.lo(), dst.lo()));
    }

    fn mov_ri64(&mut self, dst: Reg, imm: u64) {
        self.emit_rex(true, 0, dst.hi());
        self.code.push(0xB8 + dst.lo());
        self.code.extend_from_slice(&imm.to_le_bytes());
    }

    fn mov_rm64(&mut self, dst: Reg, base: Reg, disp: i32) {
        self.emit_rex(true, dst.hi(), base.hi());
        self.code.push(0x8B);
        self.emit_modrm_mem(dst.lo(), base, disp);
    }

    fn mov_mr64(&mut self, base: Reg, disp: i32, src: Reg) {
        self.emit_rex(true, src.hi(), base.hi());
        self.code.push(0x89);
        self.emit_modrm_mem(src.lo(), base, disp);
    }

    fn alu_ri(&mut self, w: bool, ext: u8, dst: Reg, imm: i32) {
        self.emit_rex(w, 0, dst.hi());
        if (-128..=127).contains(&imm) {
            self.code.push(0x83);
            self.code.push(Self::modrm_reg(ext, dst.lo()));
            self.code.push(imm as i8 as u8);
        } else {
            self.code.push(0x81);
            self.code.push(Self::modrm_reg(ext, dst.lo()));
            self.code.extend_from_slice(&imm.to_le_bytes());
        }
    }

    fn add_ri64(&mut self, dst: Reg, imm: i32) {
        self.alu_ri(true, 0, dst, imm);
    }

    fn sub_ri64(&mut self, dst: Reg, imm: i32) {
        self.alu_ri(true, 5, dst, imm);
    }

    fn cmp_ri64(&mut self, dst: Reg, imm: i32) {
        self.alu_ri(true, 7, dst, imm);
    }

    fn add_ri32(&mut self, dst: Reg, imm: i32) {
        self.alu_ri(false, 0, dst, imm);
    }

    fn sub_ri32(&mut self, dst: Reg, imm: i32) {
        self.alu_ri(false, 5, dst, imm);
    }

    fn cmp_ri32(&mut self, dst: Reg, imm: i32) {
        self.alu_ri(false, 7, dst, imm);
    }

    fn alu_rr(&mut self, w: bool, opcode: u8, dst: Reg, src: Reg) {
        self.emit_rex(w, src.hi(), dst.hi());
        self.code.push(opcode);
        self.code.push(Self::modrm_reg(src.lo(), dst.lo()));
    }

    fn add_rr64(&mut self, dst: Reg, src: Reg) {
        self.alu_rr(true, 0x01, dst, src);
    }

    fn sub_rr64(&mut self, dst: Reg, src: Reg) {
        self.alu_rr(true, 0x29, dst, src);
    }

    fn or_rr64(&mut self, dst: Reg, src: Reg) {
        self.alu_rr(true, 0x09, dst, src);
    }

    fn xor_rr64(&mut self, dst: Reg, src: Reg) {
        self.alu_rr(true, 0x31, dst, src);
    }

    fn cmp_rr64(&mut self, dst: Reg, src: Reg) {
        self.alu_rr(true, 0x39, dst, src);
    }

    fn add_rr32(&mut self, dst: Reg, src: Reg) {
        self.alu_rr(false, 0x01, dst, src);
    }

    fn sub_rr32(&mut self, dst: Reg, src: Reg) {
        self.alu_rr(false, 0x29, dst, src);
    }

    fn and_rr32(&mut self, dst: Reg, src: Reg) {
        self.alu_rr(false, 0x21, dst, src);
    }

    fn or_rr32(&mut self, dst: Reg, src: Reg) {
        self.alu_rr(false, 0x09, dst, src);
    }

    fn xor_rr32(&mut self, dst: Reg, src: Reg) {
        self.alu_rr(false, 0x31, dst, src);
    }

    fn cmp_rr32(&mut self, dst: Reg, src: Reg) {
        self.alu_rr(false, 0x39, dst, src);
    }

    fn imul_rr32(&mut self, dst: Reg, src: Reg) {
        self.emit_rex(false, dst.hi(), src.hi());
        self.code.push(0x0F);
        self.code.push(0xAF);
        self.code.push(Self::modrm_reg(dst.lo(), src.lo()));
    }

    fn cdq(&mut self) {
        self.code.push(0x99);
    }

    fn idiv_r32(&mut self, src: Reg) {
        self.emit_rex(false, 0, src.hi());
        self.code.push(0xF7);
        self.code.push(Self::modrm_reg(7, src.lo()));
    }

    fn neg_r32(&mut self, dst: Reg) {
        self.emit_rex(false, 0, dst.hi());
        self.code.push(0xF7);
        self.code.push(Self::modrm_reg(3, dst.lo()));
    }

    fn not_r32(&mut self, dst: Reg) {
        self.emit_rex(false, 0, dst.hi());
        self.code.push(0xF7);
        self.code.push(Self::modrm_reg(2, dst.lo()));
    }

    fn test_rr64(&mut self, a: Reg, b: Reg) {
        self.emit_rex(true, b.hi(), a.hi());
        self.code.push(0x85);
        self.code.push(Self::modrm_reg(b.lo(), a.lo()));
    }

    fn test_rr32(&mut self, a: Reg, b: Reg) {
        self.emit_rex(false, b.hi(), a.hi());
        self.code.push(0x85);
        self.code.push(Self::modrm_reg(b.lo(), a.lo()));
    }

    fn shr_ri64(&mut self, dst: Reg, shift: u8) {
        self.emit_rex(true, 0, dst.hi());
        self.code.push(0xC1);
        self.code.push(Self::modrm_reg(5, dst.lo()));
        self.code.push(shift);
    }

    fn shl_r32_cl(&mut self, dst: Reg) {
        self.emit_rex(false, 0, dst.hi());
        self.code.push(0xD3);
        self.code.push(Self::modrm_reg(4, dst.lo()));
    }

    fn shr_r32_cl(&mut self, dst: Reg) {
        self.emit_rex(false, 0, dst.hi());
        self.code.push(0xD3);
        self.code.push(Self::modrm_reg(5, dst.lo()));
    }

    fn sar_r32_cl(&mut self, dst: Reg) {
        self.emit_rex(false, 0, dst.hi());
        self.code.push(0xD3);
        self.code.push(Self::modrm_reg(7, dst.lo()));
    }

    fn setcc_al(&mut self, cond: Cond) {
        self.code.push(0x0F);
        self.code.push(0x90 + (cond as u8));
        self.code.push(0xC0);
    }

    fn setcc_dl(&mut self, cond: Cond) {
        self.code.push(0x0F);
        self.code.push(0x90 + (cond as u8));
        self.code.push(0xC2);
    }

    fn mov_al_imm8(&mut self, imm: u8) {
        self.code.push(0xB0);
        self.code.push(imm);
    }

    fn cmp_al_imm8(&mut self, imm: u8) {
        self.code.push(0x3C);
        self.code.push(imm);
    }

    fn test_al_al(&mut self) {
        self.code.push(0x84);
        self.code.push(0xC0);
    }

    fn and_al_dl(&mut self) {
        self.code.push(0x20);
        self.code.push(0xD0);
    }

    fn or_al_dl(&mut self) {
        self.code.push(0x08);
        self.code.push(0xD0);
    }

    fn xor_al_imm8(&mut self, imm: u8) {
        self.code.push(0x34);
        self.code.push(imm);
    }

    fn movzx_eax_al(&mut self) {
        self.code.extend_from_slice(&[0x0F, 0xB6, 0xC0]);
    }

    fn movq_xr(&mut self, dst: Xmm, src: Reg) {
        self.code.push(0x66);
        self.emit_rex(true, 0, src.hi());
        self.code.extend_from_slice(&[0x0F, 0x6E, Self::modrm_reg(dst as u8, src.lo())]);
    }

    fn movq_rx(&mut self, dst: Reg, src: Xmm) {
        self.code.push(0x66);
        self.emit_rex(true, 0, dst.hi());
        self.code.extend_from_slice(&[0x0F, 0x7E, Self::modrm_reg(src as u8, dst.lo())]);
    }

    fn cvtsi2sd_r32(&mut self, dst: Xmm, src: Reg) {
        self.code.push(0xF2);
        self.emit_rex(false, 0, src.hi());
        self.code.extend_from_slice(&[0x0F, 0x2A, Self::modrm_reg(dst as u8, src.lo())]);
    }

    fn cvtsi2sd_r64(&mut self, dst: Xmm, src: Reg) {
        self.code.push(0xF2);
        self.emit_rex(true, 0, src.hi());
        self.code.extend_from_slice(&[0x0F, 0x2A, Self::modrm_reg(dst as u8, src.lo())]);
    }

    fn cvttsd2si_r32(&mut self, dst: Reg, src: Xmm) {
        self.code.push(0xF2);
        self.emit_rex(false, dst.hi(), 0);
        self.code.extend_from_slice(&[0x0F, 0x2C, Self::modrm_reg(dst.lo(), src as u8)]);
    }

    fn addsd(&mut self, dst: Xmm, src: Xmm) {
        self.code.extend_from_slice(&[0xF2, 0x0F, 0x58, Self::modrm_reg(dst as u8, src as u8)]);
    }

    fn subsd(&mut self, dst: Xmm, src: Xmm) {
        self.code.extend_from_slice(&[0xF2, 0x0F, 0x5C, Self::modrm_reg(dst as u8, src as u8)]);
    }

    fn mulsd(&mut self, dst: Xmm, src: Xmm) {
        self.code.extend_from_slice(&[0xF2, 0x0F, 0x59, Self::modrm_reg(dst as u8, src as u8)]);
    }

    fn divsd(&mut self, dst: Xmm, src: Xmm) {
        self.code.extend_from_slice(&[0xF2, 0x0F, 0x5E, Self::modrm_reg(dst as u8, src as u8)]);
    }

    fn xorpd(&mut self, dst: Xmm, src: Xmm) {
        self.code.extend_from_slice(&[0x66, 0x0F, 0x57, Self::modrm_reg(dst as u8, src as u8)]);
    }

    fn ucomisd(&mut self, a: Xmm, b: Xmm) {
        self.code.extend_from_slice(&[0x66, 0x0F, 0x2E, Self::modrm_reg(a as u8, b as u8)]);
    }

    fn jmp(&mut self, target: Label) {
        self.code.push(0xE9);
        let pos = self.code.len();
        self.code.extend_from_slice(&[0; 4]);
        self.fixups.push((pos, target));
    }

    fn jcc(&mut self, cond: Cond, target: Label) {
        self.code.push(0x0F);
        self.code.push(0x80 + (cond as u8));
        let pos = self.code.len();
        self.code.extend_from_slice(&[0; 4]);
        self.fixups.push((pos, target));
    }

    fn call(&mut self, target: Label) {
        self.code.push(0xE8);
        let pos = self.code.len();
        self.code.extend_from_slice(&[0; 4]);
        self.fixups.push((pos, target));
    }

    fn finalize(mut self) -> Option<Vec<u8>> {
        for (pos, label) in self.fixups {
            let target = self.labels[label.0]?;
            let rel = (target as isize).checked_sub((pos + 4) as isize)?;
            let rel32 = i32::try_from(rel).ok()?;
            self.code[pos..pos + 4].copy_from_slice(&rel32.to_le_bytes());
        }
        Some(self.code)
    }
}

#[derive(Clone, Copy)]
enum ArithOp {
    Add,
    Sub,
    Mul,
}

#[derive(Clone, Copy)]
enum BitOp {
    And,
    Or,
    Xor,
    Shl,
    Shr,
}

#[derive(Clone, Copy)]
enum RelOp {
    Lt,
    Le,
    Gt,
    Ge,
}

struct Compiler {
    asm: Assembler,
    deopt: Label,
    epilogue: Label,
    helper_box_f64: Label,
    helper_load_f64_pair: Label,
    helper_is_truthy: Label,
}

impl Compiler {
    fn new(op_count: usize) -> Self {
        let mut asm = Assembler::new(op_count.saturating_mul(24).max(256));
        let deopt = asm.new_label();
        let epilogue = asm.new_label();
        let helper_box_f64 = asm.new_label();
        let helper_load_f64_pair = asm.new_label();
        let helper_is_truthy = asm.new_label();
        Self {
            asm,
            deopt,
            epilogue,
            helper_box_f64,
            helper_load_f64_pair,
            helper_is_truthy,
        }
    }

    fn emit_push_rax(&mut self) {
        self.asm.mov_mr64(Reg::R14, 0, Reg::Rax);
        self.asm.add_ri64(Reg::R14, 8);
    }

    fn emit_pop_binary(&mut self) {
        self.asm.mov_rm64(Reg::Rax, Reg::R14, -16);
        self.asm.mov_rm64(Reg::Rcx, Reg::R14, -8);
        self.asm.sub_ri64(Reg::R14, 8);
    }

    fn emit_box_bool_al_to_top(&mut self) {
        self.asm.movzx_eax_al();
        self.asm.mov_ri64(Reg::Rcx, VAL_FALSE);
        self.asm.add_rr64(Reg::Rax, Reg::Rcx);
        self.asm.mov_mr64(Reg::R14, -8, Reg::Rax);
    }

    fn emit_inc_local(&mut self, slot: u16, delta: i8, post: bool) {
        let disp = (slot as i32) * 8;
        let slow = self.asm.new_label();
        let ovf = self.asm.new_label();
        let store = self.asm.new_label();

        self.asm.mov_rm64(Reg::Rax, Reg::Rbx, disp);
        self.asm.mov_rr64(Reg::Rdx, Reg::Rax);
        self.asm.shr_ri64(Reg::Rdx, 48);
        self.asm.cmp_ri32(Reg::Rdx, TAG_INT32_U32);
        self.asm.jcc(Cond::Ne, slow);

        if post {
            self.asm.mov_rr64(Reg::R8, Reg::Rax);
        }
        self.asm.mov_rr32(Reg::R9, Reg::Rax);
        self.asm.add_ri32(Reg::Rax, delta as i32);
        self.asm.jcc(Cond::O, ovf);
        self.asm.or_rr64(Reg::Rax, Reg::R15);
        self.asm.jmp(store);

        self.asm.bind(ovf);
        self.asm.cvtsi2sd_r32(Xmm::Xmm0, Reg::R9);
        self.asm.mov_ri64(Reg::Rcx, (delta as f64).to_bits());
        self.asm.movq_xr(Xmm::Xmm1, Reg::Rcx);
        self.asm.addsd(Xmm::Xmm0, Xmm::Xmm1);
        self.asm.call(self.helper_box_f64);
        self.asm.jmp(store);

        self.asm.bind(slow);
        self.asm.sub_ri32(Reg::Rdx, TAG_SPECIAL_U32);
        self.asm.cmp_ri32(Reg::Rdx, 5);
        self.asm.jcc(Cond::Be, self.deopt);

        self.asm.movq_xr(Xmm::Xmm0, Reg::Rax);
        if post {
            self.asm.call(self.helper_box_f64);
            self.asm.mov_rr64(Reg::R8, Reg::Rax);
        }
        self.asm.mov_ri64(Reg::Rcx, (delta as f64).to_bits());
        self.asm.movq_xr(Xmm::Xmm1, Reg::Rcx);
        self.asm.addsd(Xmm::Xmm0, Xmm::Xmm1);
        self.asm.call(self.helper_box_f64);

        self.asm.bind(store);
        self.asm.mov_mr64(Reg::Rbx, disp, Reg::Rax);
        if post {
            self.asm.mov_mr64(Reg::R14, 0, Reg::R8);
        } else {
            self.asm.mov_mr64(Reg::R14, 0, Reg::Rax);
        }
        self.asm.add_ri64(Reg::R14, 8);
    }

    fn emit_arith(&mut self, op: ArithOp) {
        let slow = self.asm.new_label();
        let ovf = self.asm.new_label();
        let store = self.asm.new_label();

        self.emit_pop_binary();

        self.asm.mov_rr64(Reg::Rdx, Reg::Rax);
        self.asm.shr_ri64(Reg::Rdx, 48);
        self.asm.mov_rr64(Reg::R8, Reg::Rcx);
        self.asm.shr_ri64(Reg::R8, 48);
        self.asm.cmp_ri32(Reg::Rdx, TAG_INT32_U32);
        self.asm.jcc(Cond::Ne, slow);
        self.asm.cmp_ri32(Reg::R8, TAG_INT32_U32);
        self.asm.jcc(Cond::Ne, slow);

        self.asm.mov_rr32(Reg::R9, Reg::Rax);
        match op {
            ArithOp::Add => {
                self.asm.add_rr32(Reg::Rax, Reg::Rcx);
                self.asm.jcc(Cond::O, ovf);
                self.asm.or_rr64(Reg::Rax, Reg::R15);
            }
            ArithOp::Sub => {
                self.asm.sub_rr32(Reg::Rax, Reg::Rcx);
                self.asm.jcc(Cond::O, ovf);
                self.asm.or_rr64(Reg::Rax, Reg::R15);
            }
            ArithOp::Mul => {
                let box_i32 = self.asm.new_label();
                let neg_zero = self.asm.new_label();
                self.asm.imul_rr32(Reg::Rax, Reg::Rcx);
                self.asm.jcc(Cond::O, ovf);
                self.asm.test_rr32(Reg::Rax, Reg::Rax);
                self.asm.jcc(Cond::Ne, box_i32);
                self.asm.mov_rr32(Reg::Rdx, Reg::R9);
                self.asm.or_rr32(Reg::Rdx, Reg::Rcx);
                self.asm.jcc(Cond::S, neg_zero);
                self.asm.bind(box_i32);
                self.asm.or_rr64(Reg::Rax, Reg::R15);
                self.asm.jmp(store);
                self.asm.bind(neg_zero);
                self.asm.mov_ri64(Reg::Rax, VAL_NEG_ZERO);
            }
        }
        self.asm.jmp(store);

        self.asm.bind(ovf);
        self.asm.cvtsi2sd_r32(Xmm::Xmm0, Reg::R9);
        self.asm.cvtsi2sd_r32(Xmm::Xmm1, Reg::Rcx);
        match op {
            ArithOp::Add => self.asm.addsd(Xmm::Xmm0, Xmm::Xmm1),
            ArithOp::Sub => self.asm.subsd(Xmm::Xmm0, Xmm::Xmm1),
            ArithOp::Mul => self.asm.mulsd(Xmm::Xmm0, Xmm::Xmm1),
        }
        self.asm.call(self.helper_box_f64);
        self.asm.jmp(store);

        self.asm.bind(slow);
        self.asm.call(self.helper_load_f64_pair);
        match op {
            ArithOp::Add => self.asm.addsd(Xmm::Xmm0, Xmm::Xmm1),
            ArithOp::Sub => self.asm.subsd(Xmm::Xmm0, Xmm::Xmm1),
            ArithOp::Mul => self.asm.mulsd(Xmm::Xmm0, Xmm::Xmm1),
        }
        self.asm.call(self.helper_box_f64);

        self.asm.bind(store);
        self.asm.mov_mr64(Reg::R14, -8, Reg::Rax);
    }

    fn emit_div(&mut self) {
        self.emit_pop_binary();
        self.asm.call(self.helper_load_f64_pair);
        self.asm.divsd(Xmm::Xmm0, Xmm::Xmm1);
        self.asm.call(self.helper_box_f64);
        self.asm.mov_mr64(Reg::R14, -8, Reg::Rax);
    }

    fn emit_mod(&mut self) {
        self.emit_pop_binary();
        self.asm.mov_rr64(Reg::Rdx, Reg::Rax);
        self.asm.shr_ri64(Reg::Rdx, 48);
        self.asm.mov_rr64(Reg::R8, Reg::Rcx);
        self.asm.shr_ri64(Reg::R8, 48);
        self.asm.cmp_ri32(Reg::Rdx, TAG_INT32_U32);
        self.asm.jcc(Cond::Ne, self.deopt);
        self.asm.cmp_ri32(Reg::R8, TAG_INT32_U32);
        self.asm.jcc(Cond::Ne, self.deopt);
        self.asm.test_rr32(Reg::Rax, Reg::Rax);
        self.asm.jcc(Cond::S, self.deopt);
        self.asm.test_rr32(Reg::Rcx, Reg::Rcx);
        self.asm.jcc(Cond::E, self.deopt);
        self.asm.cdq();
        self.asm.idiv_r32(Reg::Rcx);
        self.asm.mov_rr32(Reg::Rax, Reg::Rdx);
        self.asm.or_rr64(Reg::Rax, Reg::R15);
        self.asm.mov_mr64(Reg::R14, -8, Reg::Rax);
    }

    fn emit_neg(&mut self) {
        let slow = self.asm.new_label();
        let neg_zero = self.asm.new_label();
        let min_i32 = self.asm.new_label();
        let store = self.asm.new_label();

        self.asm.mov_rm64(Reg::Rax, Reg::R14, -8);
        self.asm.mov_rr64(Reg::Rdx, Reg::Rax);
        self.asm.shr_ri64(Reg::Rdx, 48);
        self.asm.cmp_ri32(Reg::Rdx, TAG_INT32_U32);
        self.asm.jcc(Cond::Ne, slow);

        self.asm.test_rr32(Reg::Rax, Reg::Rax);
        self.asm.jcc(Cond::E, neg_zero);
        self.asm.neg_r32(Reg::Rax);
        self.asm.jcc(Cond::O, min_i32);
        self.asm.or_rr64(Reg::Rax, Reg::R15);
        self.asm.jmp(store);

        self.asm.bind(neg_zero);
        self.asm.mov_ri64(Reg::Rax, VAL_NEG_ZERO);
        self.asm.jmp(store);

        self.asm.bind(min_i32);
        self.asm.mov_ri64(Reg::Rax, VAL_I32_MIN_NEG_F64);
        self.asm.jmp(store);

        self.asm.bind(slow);
        self.asm.sub_ri32(Reg::Rdx, TAG_SPECIAL_U32);
        self.asm.cmp_ri32(Reg::Rdx, 5);
        self.asm.jcc(Cond::Be, self.deopt);
        self.asm.mov_ri64(Reg::Rcx, VAL_SIGN_MASK);
        self.asm.xor_rr64(Reg::Rax, Reg::Rcx);
        self.asm.movq_xr(Xmm::Xmm0, Reg::Rax);
        self.asm.call(self.helper_box_f64);

        self.asm.bind(store);
        self.asm.mov_mr64(Reg::R14, -8, Reg::Rax);
    }

    fn emit_pos(&mut self) {
        let done = self.asm.new_label();
        self.asm.mov_rm64(Reg::Rax, Reg::R14, -8);
        self.asm.mov_rr64(Reg::Rdx, Reg::Rax);
        self.asm.shr_ri64(Reg::Rdx, 48);
        self.asm.cmp_ri32(Reg::Rdx, TAG_INT32_U32);
        self.asm.jcc(Cond::E, done);
        self.asm.sub_ri32(Reg::Rdx, TAG_SPECIAL_U32);
        self.asm.cmp_ri32(Reg::Rdx, 5);
        self.asm.jcc(Cond::Be, self.deopt);
        self.asm.bind(done);
    }

    fn emit_bit_not(&mut self) {
        self.asm.mov_rm64(Reg::Rax, Reg::R14, -8);
        self.asm.mov_rr64(Reg::Rdx, Reg::Rax);
        self.asm.shr_ri64(Reg::Rdx, 48);
        self.asm.cmp_ri32(Reg::Rdx, TAG_INT32_U32);
        self.asm.jcc(Cond::Ne, self.deopt);
        self.asm.not_r32(Reg::Rax);
        self.asm.or_rr64(Reg::Rax, Reg::R15);
        self.asm.mov_mr64(Reg::R14, -8, Reg::Rax);
    }

    fn emit_bit_binary(&mut self, op: BitOp) {
        self.emit_pop_binary();
        self.asm.mov_rr64(Reg::Rdx, Reg::Rax);
        self.asm.shr_ri64(Reg::Rdx, 48);
        self.asm.mov_rr64(Reg::R8, Reg::Rcx);
        self.asm.shr_ri64(Reg::R8, 48);
        self.asm.cmp_ri32(Reg::Rdx, TAG_INT32_U32);
        self.asm.jcc(Cond::Ne, self.deopt);
        self.asm.cmp_ri32(Reg::R8, TAG_INT32_U32);
        self.asm.jcc(Cond::Ne, self.deopt);

        match op {
            BitOp::And => self.asm.and_rr32(Reg::Rax, Reg::Rcx),
            BitOp::Or => self.asm.or_rr32(Reg::Rax, Reg::Rcx),
            BitOp::Xor => self.asm.xor_rr32(Reg::Rax, Reg::Rcx),
            BitOp::Shl => self.asm.shl_r32_cl(Reg::Rax),
            BitOp::Shr => self.asm.sar_r32_cl(Reg::Rax),
        }
        self.asm.or_rr64(Reg::Rax, Reg::R15);
        self.asm.mov_mr64(Reg::R14, -8, Reg::Rax);
    }

    fn emit_ushr(&mut self) {
        let to_f64 = self.asm.new_label();
        let store = self.asm.new_label();

        self.emit_pop_binary();
        self.asm.mov_rr64(Reg::Rdx, Reg::Rax);
        self.asm.shr_ri64(Reg::Rdx, 48);
        self.asm.mov_rr64(Reg::R8, Reg::Rcx);
        self.asm.shr_ri64(Reg::R8, 48);
        self.asm.cmp_ri32(Reg::Rdx, TAG_INT32_U32);
        self.asm.jcc(Cond::Ne, self.deopt);
        self.asm.cmp_ri32(Reg::R8, TAG_INT32_U32);
        self.asm.jcc(Cond::Ne, self.deopt);

        self.asm.shr_r32_cl(Reg::Rax);
        self.asm.test_rr32(Reg::Rax, Reg::Rax);
        self.asm.jcc(Cond::S, to_f64);
        self.asm.or_rr64(Reg::Rax, Reg::R15);
        self.asm.jmp(store);

        self.asm.bind(to_f64);
        self.asm.cvtsi2sd_r64(Xmm::Xmm0, Reg::Rax);
        self.asm.movq_rx(Reg::Rax, Xmm::Xmm0);

        self.asm.bind(store);
        self.asm.mov_mr64(Reg::R14, -8, Reg::Rax);
    }

    fn emit_not(&mut self) {
        self.asm.mov_rm64(Reg::Rax, Reg::R14, -8);
        self.asm.call(self.helper_is_truthy);
        self.asm.xor_al_imm8(1);
        self.emit_box_bool_al_to_top();
    }

    fn emit_strict_eq(&mut self, negate: bool) {
        let slow = self.asm.new_label();
        let not_both_num = self.asm.new_label();
        let box_bool = self.asm.new_label();

        self.emit_pop_binary();

        self.asm.mov_rr64(Reg::Rdx, Reg::Rax);
        self.asm.shr_ri64(Reg::Rdx, 48);
        self.asm.mov_rr64(Reg::R8, Reg::Rcx);
        self.asm.shr_ri64(Reg::R8, 48);
        self.asm.cmp_ri32(Reg::Rdx, TAG_INT32_U32);
        self.asm.jcc(Cond::Ne, slow);
        self.asm.cmp_ri32(Reg::R8, TAG_INT32_U32);
        self.asm.jcc(Cond::Ne, slow);

        self.asm.cmp_rr32(Reg::Rax, Reg::Rcx);
        self.asm.setcc_al(if negate { Cond::Ne } else { Cond::E });
        self.asm.jmp(box_bool);

        self.asm.bind(slow);
        // Fast path: two interned short strings (`TAG_ATOM`) are strictly equal iff
        // their raw 64-bit NaN-boxed representations match (`StringInterner::intern`).
        let not_both_atom = self.asm.new_label();
        self.asm.cmp_ri32(Reg::Rdx, TAG_ATOM_U32);
        self.asm.jcc(Cond::Ne, not_both_atom);
        self.asm.cmp_ri32(Reg::R8, TAG_ATOM_U32);
        self.asm.jcc(Cond::E, not_both_num);
        self.asm.bind(not_both_atom);

        self.asm.mov_rr32(Reg::R9, Reg::Rdx);
        self.asm.sub_ri32(Reg::R9, TAG_GCREF_U32);
        self.asm.cmp_ri32(Reg::R9, 1);
        self.asm.jcc(Cond::Be, self.deopt);

        self.asm.mov_rr32(Reg::R9, Reg::R8);
        self.asm.sub_ri32(Reg::R9, TAG_GCREF_U32);
        self.asm.cmp_ri32(Reg::R9, 1);
        self.asm.jcc(Cond::Be, self.deopt);

        // Check if `a` is non-number (tagged and != TAG_INT32).
        let a_is_num = self.asm.new_label();
        self.asm.cmp_ri32(Reg::Rdx, TAG_INT32_U32);
        self.asm.jcc(Cond::E, a_is_num);
        self.asm.sub_ri32(Reg::Rdx, TAG_SPECIAL_U32);
        self.asm.cmp_ri32(Reg::Rdx, 5);
        self.asm.jcc(Cond::Be, not_both_num);
        self.asm.bind(a_is_num);

        // Check if `b` is non-number (tagged and != TAG_INT32).
        let b_is_num = self.asm.new_label();
        self.asm.cmp_ri32(Reg::R8, TAG_INT32_U32);
        self.asm.jcc(Cond::E, b_is_num);
        self.asm.sub_ri32(Reg::R8, TAG_SPECIAL_U32);
        self.asm.cmp_ri32(Reg::R8, 5);
        self.asm.jcc(Cond::Be, not_both_num);
        self.asm.bind(b_is_num);

        self.asm.call(self.helper_load_f64_pair);
        self.asm.ucomisd(Xmm::Xmm0, Xmm::Xmm1);
        if negate {
            self.asm.setcc_al(Cond::Ne);
            self.asm.setcc_dl(Cond::P);
            self.asm.or_al_dl();
        } else {
            self.asm.setcc_al(Cond::E);
            self.asm.setcc_dl(Cond::Np);
            self.asm.and_al_dl();
        }
        self.asm.jmp(box_bool);

        self.asm.bind(not_both_num);
        self.asm.cmp_rr64(Reg::Rax, Reg::Rcx);
        self.asm.setcc_al(if negate { Cond::Ne } else { Cond::E });

        self.asm.bind(box_bool);
        self.emit_box_bool_al_to_top();
    }

    fn emit_loose_eq(&mut self, negate: bool) {
        let slow = self.asm.new_label();
        let a_not_nullish = self.asm.new_label();
        let check_nums = self.asm.new_label();
        let box_bool = self.asm.new_label();

        self.emit_pop_binary();

        self.asm.mov_rr64(Reg::Rdx, Reg::Rax);
        self.asm.shr_ri64(Reg::Rdx, 48);
        self.asm.mov_rr64(Reg::R8, Reg::Rcx);
        self.asm.shr_ri64(Reg::R8, 48);
        self.asm.cmp_ri32(Reg::Rdx, TAG_INT32_U32);
        self.asm.jcc(Cond::Ne, slow);
        self.asm.cmp_ri32(Reg::R8, TAG_INT32_U32);
        self.asm.jcc(Cond::Ne, slow);

        self.asm.cmp_rr32(Reg::Rax, Reg::Rcx);
        self.asm.setcc_al(if negate { Cond::Ne } else { Cond::E });
        self.asm.jmp(box_bool);

        self.asm.bind(slow);
        // Fast path: two interned short strings (`TAG_ATOM`) compare equal iff
        // their raw 64-bit NaN-boxed representations match (ECMA-262 §7.2.14 step 1).
        let not_both_atom = self.asm.new_label();
        self.asm.cmp_ri32(Reg::Rdx, TAG_ATOM_U32);
        self.asm.jcc(Cond::Ne, not_both_atom);
        self.asm.cmp_ri32(Reg::R8, TAG_ATOM_U32);
        self.asm.jcc(Cond::Ne, not_both_atom);
        self.asm.cmp_rr64(Reg::Rax, Reg::Rcx);
        self.asm.setcc_al(if negate { Cond::Ne } else { Cond::E });
        self.asm.jmp(box_bool);
        self.asm.bind(not_both_atom);

        // Check if `a` is nullish (VAL_UNDEFINED or VAL_NULL).
        self.asm.mov_ri64(Reg::R9, VAL_UNDEFINED);
        self.asm.mov_rr64(Reg::Rdx, Reg::Rax);
        self.asm.sub_rr64(Reg::Rdx, Reg::R9);
        self.asm.cmp_ri64(Reg::Rdx, 1);
        self.asm.jcc(Cond::A, a_not_nullish);

        // `a` is nullish => equal iff `b` is also nullish.
        self.asm.mov_rr64(Reg::Rdx, Reg::Rcx);
        self.asm.sub_rr64(Reg::Rdx, Reg::R9);
        self.asm.cmp_ri64(Reg::Rdx, 1);
        self.asm.setcc_al(if negate { Cond::A } else { Cond::Be });
        self.asm.jmp(box_bool);

        self.asm.bind(a_not_nullish);
        // If `b` is nullish while `a` is not => not equal.
        self.asm.mov_rr64(Reg::Rdx, Reg::Rcx);
        self.asm.sub_rr64(Reg::Rdx, Reg::R9);
        self.asm.cmp_ri64(Reg::Rdx, 1);
        self.asm.jcc(Cond::A, check_nums);
        self.asm.mov_al_imm8(if negate { 1 } else { 0 });
        self.asm.jmp(box_bool);

        self.asm.bind(check_nums);
        self.asm.call(self.helper_load_f64_pair);
        self.asm.ucomisd(Xmm::Xmm0, Xmm::Xmm1);
        if negate {
            self.asm.setcc_al(Cond::Ne);
            self.asm.setcc_dl(Cond::P);
            self.asm.or_al_dl();
        } else {
            self.asm.setcc_al(Cond::E);
            self.asm.setcc_dl(Cond::Np);
            self.asm.and_al_dl();
        }

        self.asm.bind(box_bool);
        self.emit_box_bool_al_to_top();
    }

    fn emit_rel(&mut self, op: RelOp) {
        let slow = self.asm.new_label();
        let box_bool = self.asm.new_label();

        self.emit_pop_binary();

        self.asm.mov_rr64(Reg::Rdx, Reg::Rax);
        self.asm.shr_ri64(Reg::Rdx, 48);
        self.asm.mov_rr64(Reg::R8, Reg::Rcx);
        self.asm.shr_ri64(Reg::R8, 48);
        self.asm.cmp_ri32(Reg::Rdx, TAG_INT32_U32);
        self.asm.jcc(Cond::Ne, slow);
        self.asm.cmp_ri32(Reg::R8, TAG_INT32_U32);
        self.asm.jcc(Cond::Ne, slow);

        self.asm.cmp_rr32(Reg::Rax, Reg::Rcx);
        let int_cc = match op {
            RelOp::Lt => Cond::L,
            RelOp::Le => Cond::Le,
            RelOp::Gt => Cond::G,
            RelOp::Ge => Cond::Ge,
        };
        self.asm.setcc_al(int_cc);
        self.asm.jmp(box_bool);

        self.asm.bind(slow);
        self.asm.call(self.helper_load_f64_pair);
        // Swap operands for Lt/Le so `seta`/`setae` check CF==0 (always false on NaN).
        match op {
            RelOp::Lt => {
                self.asm.ucomisd(Xmm::Xmm1, Xmm::Xmm0);
                self.asm.setcc_al(Cond::A);
            }
            RelOp::Le => {
                self.asm.ucomisd(Xmm::Xmm1, Xmm::Xmm0);
                self.asm.setcc_al(Cond::Ae);
            }
            RelOp::Gt => {
                self.asm.ucomisd(Xmm::Xmm0, Xmm::Xmm1);
                self.asm.setcc_al(Cond::A);
            }
            RelOp::Ge => {
                self.asm.ucomisd(Xmm::Xmm0, Xmm::Xmm1);
                self.asm.setcc_al(Cond::Ae);
            }
        }

        self.asm.bind(box_bool);
        self.emit_box_bool_al_to_top();
    }

    fn emit_jump_cond(&mut self, jump_if_true: bool, target: Label) {
        let call_truthy = self.asm.new_label();
        let fallthrough = self.asm.new_label();

        self.asm.sub_ri64(Reg::R14, 8);
        self.asm.mov_rm64(Reg::Rax, Reg::R14, 0);
        self.asm.mov_rr64(Reg::Rdx, Reg::Rax);
        self.asm.shr_ri64(Reg::Rdx, 48);
        self.asm.cmp_ri32(Reg::Rdx, TAG_SPECIAL_U32);
        self.asm.jcc(Cond::Ne, call_truthy);
        self.asm.cmp_al_imm8(3);
        self.asm.jcc(if jump_if_true { Cond::E } else { Cond::Ne }, target);
        self.asm.jmp(fallthrough);

        self.asm.bind(call_truthy);
        self.asm.call(self.helper_is_truthy);
        self.asm.jcc(if jump_if_true { Cond::Ne } else { Cond::E }, target);

        self.asm.bind(fallthrough);
    }

    fn emit_jump_keep(&mut self, jump_if_true: bool, target: Label) {
        self.asm.mov_rm64(Reg::Rax, Reg::R14, -8);
        self.asm.call(self.helper_is_truthy);
        self.asm.jcc(if jump_if_true { Cond::Ne } else { Cond::E }, target);
        self.asm.sub_ri64(Reg::R14, 8);
    }

    fn emit_jump_not_nullish_keep(&mut self, target: Label) {
        self.asm.mov_rm64(Reg::Rax, Reg::R14, -8);
        self.asm.mov_ri64(Reg::Rcx, VAL_UNDEFINED);
        self.asm.sub_rr64(Reg::Rax, Reg::Rcx);
        self.asm.cmp_ri64(Reg::Rax, 1);
        self.asm.jcc(Cond::A, target);
        self.asm.sub_ri64(Reg::R14, 8);
    }

    fn emit_loop_check(&mut self) {
        self.asm.mov_rm64(Reg::Rax, Reg::R13, 0);
        self.asm.sub_ri64(Reg::Rax, 1);
        self.asm.jcc(Cond::B, self.deopt);
        self.asm.mov_mr64(Reg::R13, 0, Reg::Rax);
    }

    fn emit_helpers(&mut self, frame_bytes: i32) {
        // Deopt landing pad -> returns JIT_DEOPT_SENTINEL via shared epilogue.
        self.asm.bind(self.deopt);
        self.asm.mov_ri64(Reg::Rax, JIT_DEOPT_SENTINEL);

        // Win64 epilogue (restores rsp from rbp so deopts from helper calls unwind cleanly).
        self.asm.bind(self.epilogue);
        self.asm.mov_rr64(Reg::Rsp, Reg::Rbp);
        self.asm.add_ri64(Reg::Rsp, frame_bytes);
        self.asm.pop(Reg::R15);
        self.asm.pop(Reg::R14);
        self.asm.pop(Reg::R13);
        self.asm.pop(Reg::R12);
        self.asm.pop(Reg::Rbp);
        self.asm.pop(Reg::Rbx);
        self.asm.ret();

        // helper_box_f64: converts xmm0 -> Value::from_number(xmm0) in rax.
        // Preserves xmm0, rdx, r8, r9; clobbers rax, rcx, xmm1.
        let ret_nan = self.asm.new_label();
        let ret_f64 = self.asm.new_label();
        let ret_i32 = self.asm.new_label();
        self.asm.bind(self.helper_box_f64);
        self.asm.ucomisd(Xmm::Xmm0, Xmm::Xmm0);
        self.asm.jcc(Cond::P, ret_nan);
        self.asm.cvttsd2si_r32(Reg::Rax, Xmm::Xmm0);
        self.asm.cvtsi2sd_r32(Xmm::Xmm1, Reg::Rax);
        self.asm.ucomisd(Xmm::Xmm0, Xmm::Xmm1);
        self.asm.jcc(Cond::Ne, ret_f64);
        self.asm.test_rr32(Reg::Rax, Reg::Rax);
        self.asm.jcc(Cond::Ne, ret_i32);
        self.asm.movq_rx(Reg::Rcx, Xmm::Xmm0);
        self.asm.test_rr64(Reg::Rcx, Reg::Rcx);
        self.asm.jcc(Cond::S, ret_f64);
        self.asm.bind(ret_i32);
        self.asm.or_rr64(Reg::Rax, Reg::R15);
        self.asm.ret();
        self.asm.bind(ret_f64);
        self.asm.movq_rx(Reg::Rax, Xmm::Xmm0);
        self.asm.ret();
        self.asm.bind(ret_nan);
        self.asm.mov_ri64(Reg::Rax, CANON_NAN_BITS);
        self.asm.ret();

        // helper_load_f64_pair: converts rax -> xmm0 and rcx -> xmm1, or jumps to deopt.
        let a_i32 = self.asm.new_label();
        let check_b = self.asm.new_label();
        let b_i32 = self.asm.new_label();
        self.asm.bind(self.helper_load_f64_pair);
        self.asm.mov_rr64(Reg::Rdx, Reg::Rax);
        self.asm.shr_ri64(Reg::Rdx, 48);
        self.asm.cmp_ri32(Reg::Rdx, TAG_INT32_U32);
        self.asm.jcc(Cond::E, a_i32);
        self.asm.sub_ri32(Reg::Rdx, TAG_SPECIAL_U32);
        self.asm.cmp_ri32(Reg::Rdx, 5);
        self.asm.jcc(Cond::Be, self.deopt);
        self.asm.movq_xr(Xmm::Xmm0, Reg::Rax);
        self.asm.jmp(check_b);
        self.asm.bind(a_i32);
        self.asm.cvtsi2sd_r32(Xmm::Xmm0, Reg::Rax);

        self.asm.bind(check_b);
        self.asm.mov_rr64(Reg::Rdx, Reg::Rcx);
        self.asm.shr_ri64(Reg::Rdx, 48);
        self.asm.cmp_ri32(Reg::Rdx, TAG_INT32_U32);
        self.asm.jcc(Cond::E, b_i32);
        self.asm.sub_ri32(Reg::Rdx, TAG_SPECIAL_U32);
        self.asm.cmp_ri32(Reg::Rdx, 5);
        self.asm.jcc(Cond::Be, self.deopt);
        self.asm.movq_xr(Xmm::Xmm1, Reg::Rcx);
        self.asm.ret();
        self.asm.bind(b_i32);
        self.asm.cvtsi2sd_r32(Xmm::Xmm1, Reg::Rcx);
        self.asm.ret();

        // helper_is_truthy: evaluates JS truthiness of rax -> al in {0,1} + sets ZF via `test al, al`.
        // Deopts on GcRef/Atom because strings require heap/interner length lookup.
        let t_i32 = self.asm.new_label();
        let t_special = self.asm.new_label();
        let t_true = self.asm.new_label();
        self.asm.bind(self.helper_is_truthy);
        self.asm.mov_rr64(Reg::Rdx, Reg::Rax);
        self.asm.shr_ri64(Reg::Rdx, 48);
        self.asm.cmp_ri32(Reg::Rdx, TAG_INT32_U32);
        self.asm.jcc(Cond::E, t_i32);
        self.asm.cmp_ri32(Reg::Rdx, TAG_SPECIAL_U32);
        self.asm.jcc(Cond::E, t_special);
        self.asm.cmp_ri32(Reg::Rdx, TAG_SYMBOL_U32);
        self.asm.jcc(Cond::E, t_true);
        self.asm.cmp_ri32(Reg::Rdx, TAG_NODE_U32);
        self.asm.jcc(Cond::E, t_true);
        self.asm.cmp_ri32(Reg::Rdx, TAG_GCREF_U32);
        self.asm.jcc(Cond::E, self.deopt);
        self.asm.cmp_ri32(Reg::Rdx, TAG_ATOM_U32);
        self.asm.jcc(Cond::E, self.deopt);
        self.asm.movq_xr(Xmm::Xmm0, Reg::Rax);
        self.asm.xorpd(Xmm::Xmm1, Xmm::Xmm1);
        self.asm.ucomisd(Xmm::Xmm0, Xmm::Xmm1);
        self.asm.setcc_al(Cond::Ne);
        self.asm.test_al_al();
        self.asm.ret();

        self.asm.bind(t_i32);
        self.asm.test_rr32(Reg::Rax, Reg::Rax);
        self.asm.setcc_al(Cond::Ne);
        self.asm.test_al_al();
        self.asm.ret();

        self.asm.bind(t_special);
        self.asm.cmp_al_imm8(3);
        self.asm.setcc_al(Cond::E);
        self.asm.test_al_al();
        self.asm.ret();

        self.asm.bind(t_true);
        self.asm.mov_al_imm8(1);
        self.asm.test_al_al();
        self.asm.ret();
    }
}

pub fn compile_chunk(chunk: &BytecodeChunk) -> Option<JitCode> {
    if !cfg!(all(target_arch = "x86_64", target_os = "windows")) {
        return None;
    }

    let analysis = analyze_chunk(chunk)?;
    let code_len = chunk.code.len();

    // 6 callee-saved pushes = 48 bytes; entry rsp is 16k+8, so frame_bytes % 16 == 8 keeps 16-byte alignment.
    // Max operand stack is 256 * 8 = 2048 bytes -> max frame_bytes = 2056 (< 4096 Windows guard page).
    let stack_bytes = ((analysis.max_stack.max(1) * 8) + 15) & !15;
    let frame_bytes = i32::try_from(stack_bytes + 8).ok()?;

    let mut compiler = Compiler::new(code_len);
    let ip_labels: Vec<Label> = (0..=code_len).map(|_| compiler.asm.new_label()).collect();

    // Win64 prologue: save callee-saved GP regs, bind args (rcx=locals, rdx=consts, r8=step_budget).
    compiler.asm.push(Reg::Rbx);
    compiler.asm.push(Reg::Rbp);
    compiler.asm.push(Reg::R12);
    compiler.asm.push(Reg::R13);
    compiler.asm.push(Reg::R14);
    compiler.asm.push(Reg::R15);
    compiler.asm.sub_ri64(Reg::Rsp, frame_bytes);
    compiler.asm.mov_rr64(Reg::Rbp, Reg::Rsp);
    compiler.asm.mov_rr64(Reg::Rbx, Reg::Rcx);
    compiler.asm.mov_rr64(Reg::R12, Reg::Rdx);
    compiler.asm.mov_rr64(Reg::R13, Reg::R8);
    compiler.asm.mov_rr64(Reg::R14, Reg::Rsp);
    compiler.asm.mov_ri64(Reg::R15, TAG_INT32);

    for (ip, &op) in chunk.code.iter().enumerate() {
        compiler.asm.bind(ip_labels[ip]);
        let Some(depth) = analysis.depths[ip] else {
            compiler.asm.jmp(compiler.deopt);
            continue;
        };

        match op {
            Op::LoadConst(idx) => {
                compiler.asm.mov_rm64(Reg::Rax, Reg::R12, (idx as i32) * 8);
                compiler.emit_push_rax();
            }
            Op::LoadUndef => {
                compiler.asm.mov_ri64(Reg::Rax, VAL_UNDEFINED);
                compiler.emit_push_rax();
            }
            Op::LoadNull => {
                compiler.asm.mov_ri64(Reg::Rax, VAL_NULL);
                compiler.emit_push_rax();
            }
            Op::LoadTrue => {
                compiler.asm.mov_ri64(Reg::Rax, VAL_TRUE);
                compiler.emit_push_rax();
            }
            Op::LoadFalse => {
                compiler.asm.mov_ri64(Reg::Rax, VAL_FALSE);
                compiler.emit_push_rax();
            }
            Op::LoadI32(v) => {
                compiler.asm.mov_ri64(Reg::Rax, Value::from_i32(v).raw_bits());
                compiler.emit_push_rax();
            }
            Op::Pop => {
                compiler.asm.sub_ri64(Reg::R14, 8);
            }
            Op::Dup => {
                compiler.asm.mov_rm64(Reg::Rax, Reg::R14, -8);
                compiler.emit_push_rax();
            }
            Op::Swap => {
                compiler.asm.mov_rm64(Reg::Rax, Reg::R14, -8);
                compiler.asm.mov_rm64(Reg::Rcx, Reg::R14, -16);
                compiler.asm.mov_mr64(Reg::R14, -8, Reg::Rcx);
                compiler.asm.mov_mr64(Reg::R14, -16, Reg::Rax);
            }
            Op::LoadLocal(slot) => {
                compiler.asm.mov_rm64(Reg::Rax, Reg::Rbx, (slot as i32) * 8);
                compiler.emit_push_rax();
            }
            Op::StoreLocal(slot) => {
                compiler.asm.mov_rm64(Reg::Rax, Reg::R14, -8);
                compiler.asm.mov_mr64(Reg::Rbx, (slot as i32) * 8, Reg::Rax);
            }
            Op::IncLocal(slot, delta) => compiler.emit_inc_local(slot, delta, false),
            Op::PostIncLocal(slot, delta) => compiler.emit_inc_local(slot, delta, true),
            Op::Add => compiler.emit_arith(ArithOp::Add),
            Op::Sub => compiler.emit_arith(ArithOp::Sub),
            Op::Mul => compiler.emit_arith(ArithOp::Mul),
            Op::Div => compiler.emit_div(),
            Op::Mod => compiler.emit_mod(),
            Op::Neg => compiler.emit_neg(),
            Op::Pos => compiler.emit_pos(),
            Op::Not => compiler.emit_not(),
            Op::BitNot => compiler.emit_bit_not(),
            Op::Void => {
                compiler.asm.mov_ri64(Reg::Rax, VAL_UNDEFINED);
                compiler.asm.mov_mr64(Reg::R14, -8, Reg::Rax);
            }
            Op::BitAnd => compiler.emit_bit_binary(BitOp::And),
            Op::BitOr => compiler.emit_bit_binary(BitOp::Or),
            Op::BitXor => compiler.emit_bit_binary(BitOp::Xor),
            Op::Shl => compiler.emit_bit_binary(BitOp::Shl),
            Op::Shr => compiler.emit_bit_binary(BitOp::Shr),
            Op::Ushr => compiler.emit_ushr(),
            Op::StrictEq => compiler.emit_strict_eq(false),
            Op::StrictNe => compiler.emit_strict_eq(true),
            Op::Eq => compiler.emit_loose_eq(false),
            Op::Ne => compiler.emit_loose_eq(true),
            Op::Lt => compiler.emit_rel(RelOp::Lt),
            Op::Le => compiler.emit_rel(RelOp::Le),
            Op::Gt => compiler.emit_rel(RelOp::Gt),
            Op::Ge => compiler.emit_rel(RelOp::Ge),
            Op::Jump(off) => {
                let target = resolve_target(ip, off, code_len)?;
                compiler.asm.jmp(ip_labels[target]);
            }
            Op::JumpIfFalse(off) => {
                let target = resolve_target(ip, off, code_len)?;
                compiler.emit_jump_cond(false, ip_labels[target]);
            }
            Op::JumpIfTrue(off) => {
                let target = resolve_target(ip, off, code_len)?;
                compiler.emit_jump_cond(true, ip_labels[target]);
            }
            Op::JumpIfFalseKeep(off) => {
                let target = resolve_target(ip, off, code_len)?;
                compiler.emit_jump_keep(false, ip_labels[target]);
            }
            Op::JumpIfTrueKeep(off) => {
                let target = resolve_target(ip, off, code_len)?;
                compiler.emit_jump_keep(true, ip_labels[target]);
            }
            Op::JumpIfNotNullishKeep(off) => {
                let target = resolve_target(ip, off, code_len)?;
                compiler.emit_jump_not_nullish_keep(ip_labels[target]);
            }
            Op::LoopCheck => compiler.emit_loop_check(),
            Op::Return => {
                if depth > 0 {
                    compiler.asm.mov_rm64(Reg::Rax, Reg::R14, -8);
                } else {
                    compiler.asm.mov_ri64(Reg::Rax, VAL_UNDEFINED);
                }
                compiler.asm.jmp(compiler.epilogue);
            }
            _ => return None,
        }
    }

    // Implicit fallthrough at end of chunk returns undefined.
    compiler.asm.bind(ip_labels[code_len]);
    compiler.asm.mov_ri64(Reg::Rax, VAL_UNDEFINED);
    compiler.asm.jmp(compiler.epilogue);

    compiler.emit_helpers(frame_bytes);

    let bytes = compiler.asm.finalize()?;
    let mem = ExecMem::from_bytes(&bytes)?;
    Some(JitCode {
        mem,
        local_count: analysis.local_count,
    })
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::time::Instant;

    use windows::Win32::System::Memory::{VirtualQuery, MEMORY_BASIC_INFORMATION};

    use super::super::bytecode::ChunkPool;
    use super::super::compiler;
    use super::super::gc::GcHeap;
    use super::super::vm::{Vm, VmCore, VmError, VmHost};
    use super::super::{lex_spanned_with_deadline, JsEngine, Parser};
    use super::*;

    struct BenchHost {
        globals: HashMap<AtomId, Value>,
        steps: usize,
        max_steps: usize,
    }

    impl BenchHost {
        fn new(max_steps: usize) -> Self {
            Self {
                globals: HashMap::new(),
                steps: 0,
                max_steps,
            }
        }
    }

    impl VmHost for BenchHost {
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
            _core: &mut Option<Box<VmCore>>,
            _env_id: u32,
            name: AtomId,
            val: Value,
        ) -> Result<(), VmError> {
            self.globals.insert(name, val);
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
            _obj: Value,
            _key: AtomId,
        ) -> Result<Value, VmError> {
            Ok(Value::UNDEFINED)
        }

        fn set_host_prop(
            &mut self,
            _core: &mut Option<Box<VmCore>>,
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
    }

    fn compile_fn(heap: &mut GcHeap, pool: &mut ChunkPool, fn_src: &str) -> u32 {
        let tokens = lex_spanned_with_deadline(fn_src, 0, None).expect("lex failed");
        let stmts = Parser::with_source(tokens, fn_src)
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
            }) => compiler::try_compile_function(heap, pool, name, params, body, false)
                .expect("function bytecode compile failed"),
            other => panic!("expected synchronous FnDecl, got {other:?}"),
        }
    }

    fn run_jit_direct(chunk: &BytecodeChunk, args: &[Value]) -> (Value, u64) {
        let jit = compile_chunk(chunk).expect("chunk should compile with x64 JIT");
        let local_n = jit.local_count();
        let mut locals = vec![Value::UNDEFINED.raw_bits(); local_n];
        for (slot, arg) in locals.iter_mut().zip(args.iter()) {
            *slot = arg.raw_bits();
        }
        let mut budget = JIT_STEP_BUDGET;
        let ret = unsafe {
            (jit.entry())(
                locals.as_mut_ptr(),
                chunk.consts.as_ptr().cast::<u64>(),
                &mut budget,
            )
        };
        assert_ne!(ret, JIT_DEOPT_SENTINEL, "unexpected JIT deopt on pure numeric input");
        (value_from_bits(ret), JIT_STEP_BUDGET - budget)
    }

    fn assert_jit_matches_vm(fn_src: &str, cases: &[Vec<Value>]) {
        let mut heap = GcHeap::new();
        let mut pool = ChunkPool::new();
        let chunk_id = compile_fn(&mut heap, &mut pool, fn_src);

        let jit = compile_chunk(pool.get(chunk_id).unwrap()).expect("JIT compile failed");
        assert!(jit.code_len() > 0);

        for args in cases {
            let (jit_val, _) = run_jit_direct(pool.get(chunk_id).unwrap(), args);

            // Force interpreter-only run by resetting hot_count to 0 on a fresh VM.
            pool.get_mut(chunk_id).unwrap().hot_count = 0;
            let mut vm = Vm::new();
            let mut host = BenchHost::new(5_000_000);
            let vm_val = vm
                .execute_chunk(&mut heap, &mut pool, &mut host, chunk_id, Value::UNDEFINED, args)
                .expect("VM execution failed");

            assert_eq!(
                jit_val.raw_bits(),
                vm_val.raw_bits(),
                "JIT ({jit_val:?}) != VM ({vm_val:?}) for args {args:?} in:\n{fn_src}"
            );
        }
    }

    #[test]
    fn phase5a_jit_x64_wx_memory_and_arithmetic_parity() {
        // 1. Verify W^X memory protection via VirtualQuery (strictly PAGE_EXECUTE_READ, never RWX).
        let mut heap = GcHeap::new();
        let mut pool = ChunkPool::new();
        let cid = compile_fn(
            &mut heap,
            &mut pool,
            "function addOne(x) { return x + 1; }",
        );
        let jit = compile_chunk(pool.get(cid).unwrap()).expect("compile addOne");
        let mut mbi = MEMORY_BASIC_INFORMATION::default();
        let queried = unsafe {
            VirtualQuery(
                Some(jit.raw_ptr().cast::<c_void>()),
                &mut mbi,
                std::mem::size_of::<MEMORY_BASIC_INFORMATION>(),
            )
        };
        assert!(queried > 0, "VirtualQuery failed");
        assert_eq!(
            mbi.Protect, PAGE_EXECUTE_READ,
            "JIT memory must enforce strict W^X (PAGE_EXECUTE_READ), got {:?}",
            mbi.Protect
        );

        // 2. Integer arithmetic, 32-bit signed overflow -> f64, negative zero, Neg, Pos, Div, NaN.
        assert_jit_matches_vm(
            "function arith(a, b) { return a + b; }",
            &[
                vec![Value::from_i32(10), Value::from_i32(32)],
                vec![Value::from_i32(i32::MAX), Value::from_i32(1)],
                vec![Value::from_i32(i32::MIN), Value::from_i32(-1)],
                vec![Value::from_f64(1.5), Value::from_f64(2.5)],
                vec![Value::from_f64(1.25), Value::from_i32(3)],
                vec![Value::from_f64(-0.0), Value::from_f64(-0.0)],
                vec![Value::NAN, Value::from_i32(5)],
            ],
        );

        assert_jit_matches_vm(
            "function subf(a, b) { return a - b; }",
            &[
                vec![Value::from_i32(5), Value::from_i32(12)],
                vec![Value::from_i32(i32::MIN), Value::from_i32(1)],
                vec![Value::from_i32(i32::MAX), Value::from_i32(-1)],
                vec![Value::from_f64(-0.0), Value::from_i32(0)],
                vec![Value::from_f64(2147483648.0), Value::from_i32(1)],
            ],
        );

        assert_jit_matches_vm(
            "function mulf(a, b) { return a * b; }",
            &[
                vec![Value::from_i32(6), Value::from_i32(7)],
                vec![Value::from_i32(0), Value::from_i32(-5)],
                vec![Value::from_i32(-5), Value::from_i32(0)],
                vec![Value::from_i32(0), Value::from_i32(5)],
                vec![Value::from_i32(100_000), Value::from_i32(100_000)],
                vec![Value::from_i32(i32::MIN), Value::from_i32(-1)],
                vec![Value::from_f64(2.5), Value::from_f64(4.0)],
            ],
        );

        assert_jit_matches_vm(
            "function divf(a, b) { return a / b; }",
            &[
                vec![Value::from_i32(6), Value::from_i32(2)],
                vec![Value::from_i32(1), Value::from_i32(2)],
                vec![Value::from_i32(1), Value::from_i32(0)],
                vec![Value::from_i32(-1), Value::from_i32(0)],
                vec![Value::from_i32(0), Value::from_i32(0)],
                vec![Value::from_i32(0), Value::from_i32(-2)],
                vec![Value::from_i32(i32::MIN), Value::from_i32(-1)],
            ],
        );

        assert_jit_matches_vm(
            "function modf(a, b) { return a % b; }",
            &[
                vec![Value::from_i32(17), Value::from_i32(5)],
                vec![Value::from_i32(0), Value::from_i32(7)],
                vec![Value::from_i32(0), Value::from_i32(-3)],
                vec![Value::from_i32(10), Value::from_i32(-3)],
            ],
        );

        assert_jit_matches_vm(
            "function negf(x) { return -x; }",
            &[
                vec![Value::from_i32(0)],
                vec![Value::from_i32(42)],
                vec![Value::from_i32(-42)],
                vec![Value::from_i32(i32::MIN)],
                vec![Value::from_f64(-0.0)],
                vec![Value::from_f64(2147483648.0)],
                vec![Value::NAN],
            ],
        );

        assert_jit_matches_vm(
            "function posf(x) { return +x; }",
            &[
                vec![Value::from_i32(-9)],
                vec![Value::from_f64(-0.0)],
                vec![Value::from_f64(3.25)],
            ],
        );

        // 3. Bitwise ops (<< >> >>> & | ^ ~).
        assert_jit_matches_vm(
            "function bits(a, b) { return ((a & b) | (a ^ b)) ^ (~a); }",
            &[
                vec![Value::from_i32(0x1234_5678), Value::from_i32(0x0f0f_f0f0)],
                vec![Value::from_i32(-1), Value::from_i32(0)],
            ],
        );
        assert_jit_matches_vm(
            "function shifts(a, b) { return (a << b) + (a >> b); }",
            &[
                vec![Value::from_i32(17), Value::from_i32(3)],
                vec![Value::from_i32(-16), Value::from_i32(2)],
                vec![Value::from_i32(1), Value::from_i32(33)],
            ],
        );
        assert_jit_matches_vm(
            "function ushrf(a, b) { return a >>> b; }",
            &[
                vec![Value::from_i32(-1), Value::from_i32(0)],
                vec![Value::from_i32(-1), Value::from_i32(1)],
                vec![Value::from_i32(-8), Value::from_i32(2)],
                vec![Value::from_i32(64), Value::from_i32(3)],
            ],
        );

        // 4. Comparisons including NaN, -0.0, null/undefined.
        assert_jit_matches_vm(
            r#"
            function cmps(a, b) {
                let mask = 0;
                if (a < b) mask |= 1;
                if (a <= b) mask |= 2;
                if (a > b) mask |= 4;
                if (a >= b) mask |= 8;
                if (a === b) mask |= 16;
                if (a !== b) mask |= 32;
                if (a == b) mask |= 64;
                if (a != b) mask |= 128;
                return mask;
            }
            "#,
            &[
                vec![Value::from_i32(3), Value::from_i32(5)],
                vec![Value::from_i32(5), Value::from_i32(5)],
                vec![Value::from_i32(7), Value::from_i32(2)],
                vec![Value::from_i32(0), Value::from_f64(-0.0)],
                vec![Value::from_f64(1.5), Value::from_f64(1.5)],
                vec![Value::NAN, Value::from_i32(1)],
                vec![Value::from_i32(1), Value::NAN],
                vec![Value::NAN, Value::NAN],
                vec![Value::from_f64(f64::INFINITY), Value::from_f64(f64::NEG_INFINITY)],
            ],
        );

        assert_jit_matches_vm(
            "function eqNull(a, b) { return (a == b ? 1 : 0) + (a != b ? 2 : 0) + (a === b ? 4 : 0) + (a !== b ? 8 : 0); }",
            &[
                vec![Value::NULL, Value::UNDEFINED],
                vec![Value::NULL, Value::NULL],
                vec![Value::UNDEFINED, Value::UNDEFINED],
                vec![Value::NULL, Value::from_i32(0)],
                vec![Value::UNDEFINED, Value::FALSE],
            ],
        );

        // 5. IncLocal, PostIncLocal, &&, ||, ??, !.
        assert_jit_matches_vm(
            r#"
            function incAndLogic(a, b) {
                let x = a;
                let pre = ++x;
                let post = x++;
                let dec = --x;
                let pdec = x--;
                let logic = ((a && b) || 99) + (a ?? 77);
                let inv = (!a ? 10 : 20) + (!b ? 1 : 2);
                return pre + post + dec + pdec + x + logic + inv;
            }
            "#,
            &[
                vec![Value::from_i32(0), Value::from_i32(5)],
                vec![Value::from_i32(4), Value::from_i32(9)],
                vec![Value::from_i32(i32::MAX), Value::from_i32(1)],
                vec![Value::from_f64(1.5), Value::from_f64(-0.0)],
            ],
        );

        assert_jit_matches_vm(
            "function nullishTest(a, b) { return (a ?? b) + 1; }",
            &[
                vec![Value::UNDEFINED, Value::from_i32(41)],
                vec![Value::NULL, Value::from_i32(41)],
                vec![Value::from_i32(0), Value::from_i32(99)],
            ],
        );

        // 6. Iterative Fibonacci parity.
        assert_jit_matches_vm(
            r#"
            function fibIter(n) {
                let a = 0;
                let b = 1;
                for (let i = 0; i < n; i++) {
                    let t = a + b;
                    a = b;
                    b = t;
                }
                return a;
            }
            "#,
            &[
                vec![Value::from_i32(0)],
                vec![Value::from_i32(1)],
                vec![Value::from_i32(10)],
                vec![Value::from_i32(30)],
                vec![Value::from_i32(46)],
                vec![Value::from_i32(55)],
            ],
        );
    }

    #[test]
    fn phase5a_jit_x64_deopt_and_budget_safety() {
        let mut heap = GcHeap::new();
        let mut pool = ChunkPool::new();
        let mut vm = Vm::new();
        let mut host = BenchHost::new(10_000_000);

        // 1. String addition deopts seamlessly to VM with identical JS concatenation result.
        let add_id = compile_fn(&mut heap, &mut pool, "function addAny(a, b) { return a + b; }");
        for i in 0..(JIT_TIER_UP_THRESHOLD + 4) {
            let r = vm
                .execute_chunk(
                    &mut heap,
                    &mut pool,
                    &mut host,
                    add_id,
                    Value::UNDEFINED,
                    &[Value::from_i32(i as i32), Value::from_i32(10)],
                )
                .unwrap();
            assert_eq!(r, Value::from_i32(i as i32 + 10));
        }
        let (compiled, execs_before, deopts_before) = vm.jit_stats();
        assert_eq!(compiled, 1);
        assert!(execs_before >= 4, "expected JIT executions, got {execs_before}");
        assert_eq!(deopts_before, 0);

        let s_left = Value::from_atom(heap.interner.intern("hello-"));
        let s_right = Value::from_i32(42);
        let concat = vm
            .execute_chunk(
                &mut heap,
                &mut pool,
                &mut host,
                add_id,
                Value::UNDEFINED,
                &[s_left, s_right],
            )
            .expect("deopt fallback should succeed");
        assert_eq!(heap.get_str(concat), Some("hello-42"));
        let (_, _, deopts_after_str) = vm.jit_stats();
        assert_eq!(deopts_after_str, 1, "expected exactly 1 deopt on string add");

        // 2. Infinite loop hits LoopCheck budget -> deopt -> VmError::BudgetExceeded without hanging.
        let inf_id = compile_fn(
            &mut heap,
            &mut pool,
            r#"
            function maybeSpin(spin) {
                let x = 0;
                if (spin) {
                    while (true) {
                        x = x + 1;
                    }
                }
                return x + 7;
            }
            "#,
        );
        for _ in 0..(JIT_TIER_UP_THRESHOLD + 2) {
            let r = vm
                .execute_chunk(
                    &mut heap,
                    &mut pool,
                    &mut host,
                    inf_id,
                    Value::UNDEFINED,
                    &[Value::FALSE],
                )
                .unwrap();
            assert_eq!(r, Value::from_i32(7));
        }
        let (_, _, deopts_before_spin) = vm.jit_stats();
        let mut tight_host = BenchHost::new(50_000);
        let spin_res = vm.execute_chunk(
            &mut heap,
            &mut pool,
            &mut tight_host,
            inf_id,
            Value::UNDEFINED,
            &[Value::TRUE],
        );
        assert!(
            matches!(spin_res, Err(VmError::BudgetExceeded(_))),
            "expected BudgetExceeded on infinite loop in JIT, got {spin_res:?}"
        );
        let (_, _, deopts_after_spin) = vm.jit_stats();
        assert!(
            deopts_after_spin > deopts_before_spin,
            "expected JIT budget deopt counter to increment"
        );

        // 3. Mod negative-dividend / zero-divisor & string-truthiness deopt parity.
        let mod_id = compile_fn(&mut heap, &mut pool, "function modAny(a, b) { return a % b; }");
        pool.get_mut(mod_id).unwrap().hot_count = JIT_TIER_UP_THRESHOLD;
        let mod_neg_zero = vm
            .execute_chunk(
                &mut heap,
                &mut pool,
                &mut host,
                mod_id,
                Value::UNDEFINED,
                &[Value::from_i32(-4), Value::from_i32(2)],
            )
            .unwrap();
        assert_eq!(mod_neg_zero.raw_bits(), (-0.0_f64).to_bits());

        let mod_nan = vm
            .execute_chunk(
                &mut heap,
                &mut pool,
                &mut host,
                mod_id,
                Value::UNDEFINED,
                &[Value::from_i32(5), Value::from_i32(0)],
            )
            .unwrap();
        assert_eq!(mod_nan, Value::NAN);

        let str_cond_id = compile_fn(
            &mut heap,
            &mut pool,
            "function strPick(s) { return s ? 11 : 22; }",
        );
        pool.get_mut(str_cond_id).unwrap().hot_count = JIT_TIER_UP_THRESHOLD;
        let empty_s = Value::from_atom(heap.interner.intern(""));
        let non_empty_s = Value::from_atom(heap.interner.intern("ok"));
        assert_eq!(
            vm.execute_chunk(
                &mut heap,
                &mut pool,
                &mut host,
                str_cond_id,
                Value::UNDEFINED,
                &[empty_s],
            )
            .unwrap(),
            Value::from_i32(22)
        );
        assert_eq!(
            vm.execute_chunk(
                &mut heap,
                &mut pool,
                &mut host,
                str_cond_id,
                Value::UNDEFINED,
                &[non_empty_s],
            )
            .unwrap(),
            Value::from_i32(11)
        );

        // 4. Stale cache invalidation via clear_jit_cache and pool.truncate.
        let compiled_before_clear = vm.jit_stats().0;
        vm.clear_jit_cache();
        let re_run = vm
            .execute_chunk(
                &mut heap,
                &mut pool,
                &mut host,
                add_id,
                Value::UNDEFINED,
                &[Value::from_i32(3), Value::from_i32(4)],
            )
            .unwrap();
        assert_eq!(re_run, Value::from_i32(7));
        assert!(vm.jit_stats().0 > compiled_before_clear);

        let keep_len = add_id as usize + 1;
        pool.truncate(keep_len);
        let after_trunc = vm
            .execute_chunk(
                &mut heap,
                &mut pool,
                &mut host,
                add_id,
                Value::UNDEFINED,
                &[Value::from_i32(8), Value::from_i32(9)],
            )
            .unwrap();
        assert_eq!(after_trunc, Value::from_i32(17));
    }

    #[test]
    fn phase5a_jit_x64_tier_up_and_benchmark() {
        // 1. End-to-end JsEngine::eval tier-up verification.
        let mut eng = JsEngine::new(None, "https://example.com/", None, None);
        eng.set_exec_budget_ms(30_000);
        eng.eval(
            r#"
            function hotSum(n) {
                let s = 0;
                for (let i = 0; i < n; i++) {
                    s = s + (i ^ (i >> 1));
                }
                return s;
            }
            "#,
        )
        .unwrap();

        let mut last = 0.0;
        for _ in 0..24 {
            last = eng.eval("hotSum(2000)").unwrap().to_num();
        }
        let expected: i64 = (0..2000i64).map(|i| i ^ (i >> 1)).sum();
        assert_eq!(last, expected as f64);

        let (compiled, execs, deopts) = eng
            .ctx
            .vm_core
            .as_ref()
            .expect("vm_core initialized")
            .vm
            .jit_stats();
        assert!(compiled >= 1, "expected >= 1 JIT compiled chunk, got {compiled}");
        assert!(execs >= 8, "expected >= 8 JIT executions after tier-up, got {execs}");
        assert_eq!(deopts, 0, "expected 0 deopts on pure integer loop");

        // 2. Direct head-to-head benchmark: Native x86_64 JIT vs Bytecode VM interpreter.
        let mut heap = GcHeap::new();
        let mut pool = ChunkPool::new();
        let bench_src = r#"
            function kernel(n) {
                let acc = 0;
                for (let i = 1; i <= n; i++) {
                    acc = acc + ((i * 3) ^ (i >> 1));
                }
                return acc;
            }
        "#;
        let cid = compile_fn(&mut heap, &mut pool, bench_src);
        const N: i32 = 200_000;
        const RUNS: usize = 5;

        // Measure Bytecode VM interpreter (reset hot_count before each run so it stays interpreted).
        let mut vm_interp = Vm::new();
        let mut interp_host = BenchHost::new(100_000_000);
        let t_vm = Instant::now();
        let mut vm_out = Value::UNDEFINED;
        for _ in 0..RUNS {
            pool.get_mut(cid).unwrap().hot_count = 0;
            vm_out = vm_interp
                .execute_chunk(
                    &mut heap,
                    &mut pool,
                    &mut interp_host,
                    cid,
                    Value::UNDEFINED,
                    &[Value::from_i32(N)],
                )
                .unwrap();
        }
        let dt_vm = t_vm.elapsed();

        // Warm up & compile JIT on a separate VM, then measure native x86_64 execution.
        let mut vm_jit = Vm::new();
        let mut jit_host = BenchHost::new(100_000_000);
        pool.get_mut(cid).unwrap().hot_count = JIT_TIER_UP_THRESHOLD;
        let warmup = vm_jit
            .execute_chunk(
                &mut heap,
                &mut pool,
                &mut jit_host,
                cid,
                Value::UNDEFINED,
                &[Value::from_i32(10)],
            )
            .unwrap();
        assert!(warmup.is_number());

        let t_jit = Instant::now();
        let mut jit_out = Value::UNDEFINED;
        for _ in 0..RUNS {
            jit_out = vm_jit
                .execute_chunk(
                    &mut heap,
                    &mut pool,
                    &mut jit_host,
                    cid,
                    Value::UNDEFINED,
                    &[Value::from_i32(N)],
                )
                .unwrap();
        }
        let dt_jit = t_jit.elapsed();

        let (jit_c, jit_e, jit_d) = vm_jit.jit_stats();
        assert_eq!(jit_out.raw_bits(), vm_out.raw_bits());
        assert_eq!(jit_c, 1);
        assert_eq!(jit_e, (RUNS + 1) as u64);
        assert_eq!(jit_d, 0);

        let speedup = dt_vm.as_secs_f64() / dt_jit.as_secs_f64().max(1e-9);
        println!(
            "[Phase 5A x64 JIT Benchmark] N={N} x {RUNS} runs: VM={dt_vm:?}, JIT={dt_jit:?}, speedup={speedup:.2}x, jit_stats=({jit_c}, {jit_e}, {jit_d}), result={jit_out:?}"
        );
        assert!(
            dt_jit < dt_vm,
            "expected native x64 JIT ({dt_jit:?}) to outperform Bytecode VM ({dt_vm:?})"
        );
    }

    #[test]
    fn phase8_jit_x64_tag_atom_eq_fast_path_zero_deopts() {
        let mut heap = GcHeap::new();
        let mut pool = ChunkPool::new();
        let mut vm = Vm::new();
        let mut host = BenchHost::new(1_000_000);

        let strict_eq_id = compile_fn(&mut heap, &mut pool, "function f(a, b) { return a === b; }");
        let strict_ne_id = compile_fn(&mut heap, &mut pool, "function g(a, b) { return a !== b; }");
        let loose_eq_id = compile_fn(&mut heap, &mut pool, "function h(a, b) { return a == b; }");
        let loose_ne_id = compile_fn(&mut heap, &mut pool, "function k(a, b) { return a != b; }");
        let lit_id = compile_fn(
            &mut heap,
            &mut pool,
            "function pick(s) { return s === 'script' ? 1 : (s !== 'style' ? 2 : 3); }",
        );

        for cid in [strict_eq_id, strict_ne_id, loose_eq_id, loose_ne_id, lit_id] {
            pool.get_mut(cid).unwrap().hot_count = JIT_TIER_UP_THRESHOLD;
        }

        let a_script = Value::from_atom(heap.interner.intern("script"));
        let a_script_dup = Value::from_atom(heap.interner.intern("script"));
        let a_style = Value::from_atom(heap.interner.intern("style"));
        let a_other = Value::from_atom(heap.interner.intern("image"));
        let a_42 = Value::from_atom(heap.interner.intern("42"));

        assert_eq!(
            vm.execute_chunk(&mut heap, &mut pool, &mut host, strict_eq_id, Value::UNDEFINED, &[a_script, a_script_dup]).unwrap(),
            Value::TRUE
        );
        assert_eq!(
            vm.execute_chunk(&mut heap, &mut pool, &mut host, strict_eq_id, Value::UNDEFINED, &[a_script, a_style]).unwrap(),
            Value::FALSE
        );
        assert_eq!(
            vm.execute_chunk(&mut heap, &mut pool, &mut host, strict_ne_id, Value::UNDEFINED, &[a_script, a_script_dup]).unwrap(),
            Value::FALSE
        );
        assert_eq!(
            vm.execute_chunk(&mut heap, &mut pool, &mut host, strict_ne_id, Value::UNDEFINED, &[a_script, a_style]).unwrap(),
            Value::TRUE
        );
        assert_eq!(
            vm.execute_chunk(&mut heap, &mut pool, &mut host, loose_eq_id, Value::UNDEFINED, &[a_script, a_script_dup]).unwrap(),
            Value::TRUE
        );
        assert_eq!(
            vm.execute_chunk(&mut heap, &mut pool, &mut host, loose_eq_id, Value::UNDEFINED, &[a_script, a_style]).unwrap(),
            Value::FALSE
        );
        assert_eq!(
            vm.execute_chunk(&mut heap, &mut pool, &mut host, loose_ne_id, Value::UNDEFINED, &[a_script, a_style]).unwrap(),
            Value::TRUE
        );
        assert_eq!(
            vm.execute_chunk(&mut heap, &mut pool, &mut host, lit_id, Value::UNDEFINED, &[a_script]).unwrap(),
            Value::from_i32(1)
        );
        assert_eq!(
            vm.execute_chunk(&mut heap, &mut pool, &mut host, lit_id, Value::UNDEFINED, &[a_other]).unwrap(),
            Value::from_i32(2)
        );
        assert_eq!(
            vm.execute_chunk(&mut heap, &mut pool, &mut host, lit_id, Value::UNDEFINED, &[a_style]).unwrap(),
            Value::from_i32(3)
        );

        let (compiled, execs, deopts) = vm.jit_stats();
        assert_eq!(compiled, 5);
        assert_eq!(execs, 10);
        assert_eq!(deopts, 0, "expected 0 deopts for TAG_ATOM equality fast path");

        // Mixed TAG_ATOM vs heap TAG_GCREF string must safely deopt and compare string contents.
        let heap_script = Value::from_gc(heap.alloc_string("script"));
        assert_eq!(
            vm.execute_chunk(&mut heap, &mut pool, &mut host, strict_eq_id, Value::UNDEFINED, &[a_script, heap_script]).unwrap(),
            Value::TRUE
        );
        // Mixed TAG_ATOM vs number in loose equality must safely deopt (`"42" == 42`).
        assert_eq!(
            vm.execute_chunk(&mut heap, &mut pool, &mut host, loose_eq_id, Value::UNDEFINED, &[a_42, Value::from_i32(42)]).unwrap(),
            Value::TRUE
        );
        assert!(vm.jit_stats().2 >= 2);
    }
}
