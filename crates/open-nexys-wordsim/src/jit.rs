//! The program as machine code (Cranelift), as Silinx has the browser compile its
//! generated JavaScript: the evaluation, the clock edges and the settling of the logic,
//! with the same state layout as the interpreter's ([`crate::interp::State`]).
//!
//! Two functions:
//! * `settle(v, mem, ctx) -> i64`: [`State::settle`] (0, or 1 when it does not settle);
//! * `run(v, mem, saved, ctx, n) -> i64`: [`State::run`], the cycles
//!   run (fewer than `n` when the trace callback stopped it), -1 when it does not settle.

use cranelift_codegen::ir::condcodes::IntCC;
use cranelift_codegen::ir::{
    types, AbiParam, Block, FuncRef, InstBuilder, MemFlagsData, UserFuncName, Value,
};
use cranelift_codegen::settings::{self, Configurable};
use cranelift_frontend::{FunctionBuilder, FunctionBuilderContext, Variable};
use cranelift_jit::{JITBuilder, JITModule};
use cranelift_module::{default_libcall_names, Linkage, Module};

use crate::interp::{State, TraceCb};
use crate::program::*;

const I64: types::Type = types::I64;
/// Settling rounds before giving up.
const LIMIT: i64 = 10_000;

#[repr(C)]
struct Ctx {
    changed: u64,
    seen: u64,
    /// Keys changed since the main clock's last rising / falling edge.
    acc_pos: u64,
    acc_neg: u64,
    /// Read only when the outputs change: the group counts, the trace masks, the callback.
    counts: *mut u64,
    tmask: *const u64,
    cb: Option<TraceFn>,
    user: *mut u8,
}

/// Called when a traced output bit changed: (user, cycle, the outputs) -> stop.
pub type TraceFn = unsafe extern "C" fn(*mut u8, u64, *const u64) -> u64;

type RunFn = unsafe extern "C" fn(*mut u64, *mut u64, *mut u64, *mut Ctx, u64) -> i64;

pub struct Jit {
    // (Owns the code.)
    _module: JITModule,
    run: RunFn,
}

// The module is the code's memory, the functions plain code: they can move to another thread.
unsafe impl Send for Jit {}

/// Division and remainder (rare): `x` and `y` extended already.
extern "C" fn divmod(op: u64, x: u64, y: u64, signed: u64) -> u64 {
    let op = [Bin::Div, Bin::Mod, Bin::DivFloor, Bin::ModFloor][op as usize];
    let a = Arg { slot: 0, w: 64, signed: signed != 0 };
    crate::interp::bin(op, a, x, a, y, 64, 64)
}

/// Quiet registers ([`Ff::deps`]) at least, for skipping them to pay for keeping track of
/// the keys changed since the last edge.
const QUIET_MIN: usize = 4;

/// Whether the main clock's edges skip the quiet registers.
fn quiet(p: &Program) -> bool {
    p.pos.ffs.iter().chain(&p.neg.ffs).filter(|f| f.deps != u64::MAX).count() >= QUIET_MIN
}

fn mem_flags() -> MemFlagsData {
    MemFlagsData::trusted()
}

/// The pointers a function works on.
#[derive(Clone, Copy)]
struct Ptrs {
    v: Value,
    mem: Value,
}

struct Gen<'a, 'b> {
    b: FunctionBuilder<'b>,
    p: &'a Program,
    ptrs: Ptrs,
    changed: Variable,
    /// Keys changed since the main clock's last rising and falling edges.
    acc: (Variable, Variable),
    divmod: FuncRef,
}

impl Gen<'_, '_> {
    fn load(&mut self, s: Slot) -> Value {
        self.b.ins().load(I64, mem_flags(), self.ptrs.v, (s as i32) * 8)
    }

    fn store(&mut self, s: Slot, x: Value) {
        self.b.ins().store(mem_flags(), x, self.ptrs.v, (s as i32) * 8);
    }

    fn konst(&mut self, k: u64) -> Value {
        self.b.ins().iconst(I64, k as i64)
    }

    fn mask_to(&mut self, x: Value, w: u32) -> Value {
        if w >= 64 {
            x
        } else {
            self.b.ins().band_imm_s(x, mask(w) as i64)
        }
    }

    fn ext(&mut self, x: Value, w: u32, signed: bool) -> Value {
        if signed && (1..64).contains(&w) {
            let sh = (64 - w) as i64;
            let t = self.b.ins().ishl_imm_s(x, sh);
            self.b.ins().sshr_imm_s(t, sh)
        } else {
            x
        }
    }

    fn bool64(&mut self, cc: IntCC, x: Value, y: Value) -> Value {
        let c = self.b.ins().icmp(cc, x, y);
        self.b.ins().uextend(I64, c)
    }

    fn active(&mut self, c: Ctl) -> Value {
        let x = self.load(c.slot);
        let bit = self.b.ins().band_imm_s(x, 1);
        self.b.ins().icmp_imm_s(IntCC::Equal, bit, c.pol as i64)
    }

    /// A memory word's address: (pointer, in range).
    fn mem_addr(&mut self, m: &Mem, addr: Value) -> (Value, Value) {
        let i = self.b.ins().iadd_imm_s(addr, -m.offset);
        let in_range = self.b.ins().icmp_imm_s(IntCC::UnsignedLessThan, i, m.size as i64);
        let zero = self.konst(0);
        let i = self.b.ins().select(in_range, i, zero);
        let off = self.b.ins().ishl_imm_s(i, 3);
        let at = self.b.ins().iadd(self.ptrs.mem, off);
        let at = self.b.ins().iadd_imm_s(at, (m.base * 8) as i64);
        (at, in_range)
    }

    /// Write a state slot, marking the keys whose bits changed.
    fn write(&mut self, s: Slot, new: Value) {
        self.write_marking(s, new, false)
    }

    /// `skip_hot`: not the hot keys' (the main clock's edge sets them all after).
    fn write_marking(&mut self, s: Slot, new: Value, skip_hot: bool) {
        let p = self.p;
        let marks: Vec<Mark> =
            p.marks[s as usize].iter().filter(|m| !skip_hot || m.bit & !p.hot != 0).copied().collect();
        if marks.is_empty() {
            self.store(s, new);
            return;
        }
        let old = self.load(s);
        self.store(s, new);
        let d = self.b.ins().bxor(old, new);
        let mut acc = self.b.use_var(self.changed);
        for m in &marks {
            let t = self.b.ins().band_imm_s(d, m.mask as i64);
            let c = self.b.ins().icmp_imm_s(IntCC::NotEqual, t, 0);
            let bit = self.konst(m.bit);
            let zero = self.konst(0);
            let sel = self.b.ins().select(c, bit, zero);
            acc = self.b.ins().bor(acc, sel);
        }
        self.b.def_var(self.changed, acc);
    }

    fn op(&mut self, op: &Op) {
        match op {
            Op::Guard { .. } => unreachable!(),
            Op::Concat { d, parts, konst } => {
                let mut r = self.konst(*konst);
                for q in parts {
                    let mut x = self.load(q.src);
                    if q.off > 0 {
                        x = self.b.ins().ushr_imm_s(x, q.off as i64);
                    }
                    if (q.off as u32 + q.len as u32) < self.p.widths[q.src as usize] as u32 {
                        x = self.mask_to(x, q.len as u32);
                    }
                    if q.pos > 0 {
                        x = self.b.ins().ishl_imm_s(x, q.pos as i64);
                    }
                    r = self.b.ins().bor(r, x);
                }
                self.store(*d, r);
            }
            Op::Un { d, op, a, w } => {
                let va = self.load(a.slot);
                let x = self.ext(va, a.w as u32, a.signed);
                let r = match op {
                    Un::Not => self.b.ins().bnot(x),
                    Un::Neg => self.b.ins().ineg(x),
                    Un::Pos => x,
                    Un::RedAnd => {
                        let m = self.konst(mask(a.w as u32));
                        self.bool64(IntCC::Equal, va, m)
                    }
                    Un::RedOr => {
                        let z = self.konst(0);
                        self.bool64(IntCC::NotEqual, va, z)
                    }
                    Un::RedXor | Un::RedXnor => {
                        let c = self.b.ins().popcnt(va);
                        let c = self.b.ins().band_imm_s(c, 1);
                        if *op == Un::RedXnor {
                            self.b.ins().bxor_imm_s(c, 1)
                        } else {
                            c
                        }
                    }
                    Un::LogicNot => {
                        let z = self.konst(0);
                        self.bool64(IntCC::Equal, va, z)
                    }
                };
                let r = self.mask_to(r, *w as u32);
                self.store(*d, r);
            }
            Op::Bin { d, op, a, b, w, xw } => {
                let va = self.load(a.slot);
                let vb = self.load(b.slot);
                let x = self.ext(va, a.w as u32, a.signed);
                let y = self.ext(vb, b.w as u32, b.signed);
                let s = a.signed;

                let r = match op {
                    Bin::Add => self.b.ins().iadd(x, y),
                    Bin::Sub => self.b.ins().isub(x, y),
                    Bin::Mul => self.b.ins().imul(x, y),
                    Bin::And => self.b.ins().band(x, y),
                    Bin::Or => self.b.ins().bor(x, y),
                    Bin::Xor => self.b.ins().bxor(x, y),
                    Bin::Xnor => {
                        let t = self.b.ins().bxor(x, y);
                        self.b.ins().bnot(t)
                    }
                    Bin::Shl => self.shl(x, vb),
                    Bin::Shr => self.shr(x, vb, *xw),
                    Bin::Sshr => {
                        if s {
                            let m = self.konst(63);
                            let amt = self.b.ins().umin(vb, m);
                            self.b.ins().sshr(x, amt)
                        } else {
                            self.shr(x, vb, *xw)
                        }
                    }
                    Bin::Shift => {
                        if b.signed {
                            let neg = self.b.ins().icmp_imm_s(IntCC::SignedLessThan, y, 0);
                            let ny = self.b.ins().ineg(y);
                            let l = self.shl(x, ny);
                            let r = self.shr(x, y, *xw);
                            self.b.ins().select(neg, l, r)
                        } else {
                            self.shr(x, y, *xw)
                        }
                    }
                    Bin::Lt => {
                        self.bool64(if s { IntCC::SignedLessThan } else { IntCC::UnsignedLessThan }, x, y)
                    }
                    Bin::Le => self.bool64(
                        if s { IntCC::SignedLessThanOrEqual } else { IntCC::UnsignedLessThanOrEqual },
                        x,
                        y,
                    ),
                    Bin::Gt => self.bool64(
                        if s { IntCC::SignedGreaterThan } else { IntCC::UnsignedGreaterThan },
                        x,
                        y,
                    ),
                    Bin::Ge => self.bool64(
                        if s { IntCC::SignedGreaterThanOrEqual } else { IntCC::UnsignedGreaterThanOrEqual },
                        x,
                        y,
                    ),
                    Bin::Eq => self.bool64(IntCC::Equal, x, y),
                    Bin::Ne => self.bool64(IntCC::NotEqual, x, y),
                    Bin::LogicAnd | Bin::LogicOr => {
                        let ca = self.b.ins().icmp_imm_s(IntCC::NotEqual, va, 0);
                        let cb = self.b.ins().icmp_imm_s(IntCC::NotEqual, vb, 0);
                        let c = if *op == Bin::LogicAnd {
                            self.b.ins().band(ca, cb)
                        } else {
                            self.b.ins().bor(ca, cb)
                        };
                        self.b.ins().uextend(I64, c)
                    }
                    Bin::Div | Bin::Mod | Bin::DivFloor | Bin::ModFloor => {
                        let k = [Bin::Div, Bin::Mod, Bin::DivFloor, Bin::ModFloor]
                            .iter()
                            .position(|o| o == op)
                            .unwrap();
                        let k = self.konst(k as u64);
                        let sg = self.konst(s as u64);
                        let call = self.b.ins().call(self.divmod, &[k, x, y, sg]);
                        self.b.inst_results(call)[0]
                    }
                };
                let r = self.mask_to(r, *w as u32);
                self.store(*d, r);
            }
            Op::Mux { d, a, b, s } => {
                let (va, vb, vs) = (self.load(*a), self.load(*b), self.load(*s));
                let c = self.b.ins().band_imm_s(vs, 1);
                let r = self.b.ins().select(c, vb, va);
                self.store(*d, r);
            }
            Op::BwMux { d, a, b, s } => {
                let (va, vb, vs) = (self.load(*a), self.load(*b), self.load(*s));
                let r = self.b.ins().bitselect(vs, vb, va);
                self.store(*d, r);
            }
            Op::MemRd { d, mem, addr } => {
                let m = self.p.mems[*mem as usize].clone();
                let a = self.load(*addr);
                let (at, ok) = self.mem_addr(&m, a);
                let x = self.b.ins().load(I64, mem_flags(), at, 0);
                let z = self.konst(0);
                let r = self.b.ins().select(ok, x, z);
                self.store(*d, r);
            }
        }
    }

    fn shl(&mut self, x: Value, by: Value) -> Value {
        let big = self.b.ins().icmp_imm_s(IntCC::UnsignedGreaterThanOrEqual, by, 64);
        let t = self.b.ins().ishl(x, by);
        let z = self.konst(0);
        self.b.ins().select(big, z, t)
    }

    fn shr(&mut self, x: Value, by: Value, xw: u8) -> Value {
        let x = self.mask_to(x, xw as u32);
        let big = self.b.ins().icmp_imm_s(IntCC::UnsignedGreaterThanOrEqual, by, 64);
        let t = self.b.ins().ushr(x, by);
        let z = self.konst(0);
        self.b.ins().select(big, z, t)
    }

    /// The operations, each segment guarded by `round`.
    fn eval(&mut self, round: Value) {
        let p = self.p;
        let ops = &p.ops;
        let mut i = 0;
        while i < ops.len() {
            let Op::Guard { mask: m, end } = ops[i] else { unreachable!("a segment starts with its guard") };
            let end = end as usize;
            if m == u64::MAX {
                for op in &ops[i + 1..end] {
                    self.op(op);
                }
            } else if m != 0 {
                let body = self.b.create_block();
                let next = self.b.create_block();
                let t = self.b.ins().band_imm_s(round, m as i64);
                self.b.ins().brif(t, body, &[], next, &[]);
                self.b.switch_to_block(body);
                for op in &ops[i + 1..end] {
                    self.op(op);
                }
                self.b.ins().jump(next, &[]);
                self.b.switch_to_block(next);
            }
            i = end;
        }
    }

    /// The next value of a register.
    fn next_ff(&mut self, ff: &Ff) -> Value {
        let q = self.load(ff.q);
        let d = self.load(ff.d);
        let en = ff.en.map(|c| self.active(c));
        let srst = ff.srst.map(|(c, v)| (self.active(c), v));
        let mut n = match (srst, en) {
            (None, None) => d,
            (None, Some(e)) => self.b.ins().select(e, d, q),
            (Some((r, v)), en) => {
                let v = self.konst(v);
                let after = self.b.ins().select(r, v, d);
                match en {
                    None => after,
                    Some(e) if ff.ce_over_srst => self.b.ins().select(e, after, q),
                    Some(e) => {
                        let held = self.b.ins().select(e, d, q);
                        self.b.ins().select(r, v, held)
                    }
                }
            }
        };
        if let Some((c, ad)) = ff.aload {
            let on = self.active(c);
            let ad = self.load(ad);
            n = self.b.ins().select(on, ad, n);
        }
        if let Some((c, v)) = ff.arst {
            let on = self.active(c);
            let v = self.konst(v);
            n = self.b.ins().select(on, v, n);
        }
        if ff.set.is_some() || ff.clr.is_some() {
            if let Some(x) = ff.set {
                let s = self.vec_ctl(x, ff.w);
                n = self.b.ins().bor(n, s);
            }
            if let Some(x) = ff.clr {
                let c = self.vec_ctl(x, ff.w);
                n = self.b.ins().band_not(n, c);
            }
        }
        self.mask_to(n, ff.w as u32)
    }

    fn vec_ctl(&mut self, (s, pol): (Slot, bool), w: u8) -> Value {
        let x = self.load(s);
        if pol {
            x
        } else {
            let n = self.b.ins().bnot(x);
            self.mask_to(n, w as u32)
        }
    }

    /// One edge of a domain (as [`State::fire`]). `main`: the main clock's, with the keys
    /// changed since its last edge in this variable: the quiet registers are skipped, the
    /// hot keys not marked (all set after).
    fn fire(&mut self, dom: &Domain, pre: Option<(Slot, u64)>, main: Option<Variable>) {
        // The quiet registers, by the keys they depend on: computed and written only when
        // one of those changed.
        let mut conds: Vec<(u64, Value)> = vec![];
        let mut cond_of = vec![None; dom.ffs.len()];
        if let Some(acc) = main.filter(|_| quiet(self.p)) {
            let a = self.b.use_var(acc);
            for (k, ff) in dom.ffs.iter().enumerate() {
                if ff.deps == u64::MAX {
                    continue;
                }
                let c = match conds.iter().position(|(d, _)| *d == ff.deps) {
                    Some(c) => c,
                    None => {
                        let t = self.b.ins().band_imm_s(a, ff.deps as i64);
                        conds.push((ff.deps, t));
                        conds.len() - 1
                    }
                };
                cond_of[k] = Some(c);
            }
            let z = self.konst(0);
            self.b.def_var(acc, z);
        }
        // Their next values in variables, defined in their condition's block (0 else, unused).
        let mut quiet_next: Vec<Option<Variable>> = vec![None; dom.ffs.len()];
        for (c, &(_, t)) in conds.iter().enumerate() {
            let body = self.b.create_block();
            let skip = self.b.create_block();
            let join = self.b.create_block();
            let vars: Vec<(usize, Variable)> = (0..dom.ffs.len())
                .filter(|&k| cond_of[k] == Some(c))
                .map(|k| (k, self.b.declare_var(I64)))
                .collect();
            self.b.ins().brif(t, body, &[], skip, &[]);
            self.b.switch_to_block(skip);
            let z = self.konst(0);
            for &(_, v) in &vars {
                self.b.def_var(v, z);
            }
            self.b.ins().jump(join, &[]);
            self.b.switch_to_block(body);
            for &(k, v) in &vars {
                let n = self.next_ff(&dom.ffs[k]);
                self.b.def_var(v, n);
            }
            self.b.ins().jump(join, &[]);
            self.b.switch_to_block(join);
            for (k, v) in vars {
                quiet_next[k] = Some(v);
            }
        }
        let mut next = vec![];
        for (k, ff) in dom.ffs.iter().enumerate() {
            let n = match quiet_next[k] {
                Some(_) => self.konst(0),
                None => self.next_ff(ff),
            };
            next.push(n);
        }
        for rd in &dom.rds {
            let q = self.load(rd.q);
            let en = rd.en.map(|c| self.active(c));
            let m = self.p.mems[rd.mem as usize].clone();
            let a = self.load(rd.addr);
            let (at, ok) = self.mem_addr(&m, a);
            let x = self.b.ins().load(I64, mem_flags(), at, 0);
            let z = self.konst(0);
            let mut data = self.b.ins().select(ok, x, z);
            for &j in &rd.transparent {
                let wr = &dom.wrs[j];
                let wa = self.load(wr.addr);
                let same = self.b.ins().icmp(IntCC::Equal, wa, a);
                let e = self.load(wr.en);
                let wd = self.load(wr.data);
                let kept = self.b.ins().band_not(data, e);
                let new = self.b.ins().band(wd, e);
                let merged = self.b.ins().bor(kept, new);
                data = self.b.ins().select(same, merged, data);
            }
            let mut n = match en {
                Some(e) => self.b.ins().select(e, data, q),
                None => data,
            };
            if let Some((c, v)) = rd.srst {
                let r = self.active(c);
                let r = match (en, rd.ce_over_srst) {
                    (Some(e), true) => self.b.ins().band(r, e),
                    _ => r,
                };
                let v = self.konst(v);
                n = self.b.ins().select(r, v, n);
            }
            next.push(n);
        }
        let mut writes = vec![];
        for wr in &dom.wrs {
            let a = self.load(wr.addr);
            let d = self.load(wr.data);
            let e = self.load(wr.en);
            writes.push((wr.mem, a, d, e));
        }
        let skip_hot = main.is_some();
        if let Some((s, val)) = pre {
            let v = self.konst(val);
            self.write_marking(s, v, skip_hot);
        }
        let mut k = 0;
        for (j, ff) in dom.ffs.iter().enumerate() {
            if quiet_next[j].is_none() {
                self.write_marking(ff.q, next[k], skip_hot);
            }
            k += 1;
        }
        for (c, &(_, t)) in conds.iter().enumerate() {
            let body = self.b.create_block();
            let join = self.b.create_block();
            self.b.ins().brif(t, body, &[], join, &[]);
            self.b.switch_to_block(body);
            for (j, ff) in dom.ffs.iter().enumerate() {
                if cond_of[j] == Some(c) {
                    let n = self.b.use_var(quiet_next[j].unwrap());
                    self.write_marking(ff.q, n, skip_hot);
                }
            }
            self.b.ins().jump(join, &[]);
            self.b.switch_to_block(join);
        }
        for rd in &dom.rds {
            self.write_marking(rd.q, next[k], skip_hot);
            k += 1;
        }
        for (mem, a, d, e) in writes {
            let m = self.p.mems[mem as usize].clone();
            let (at, ok) = self.mem_addr(&m, a);
            let old = self.b.ins().load(I64, mem_flags(), at, 0);
            let kept = self.b.ins().band_not(old, e);
            let de = self.b.ins().band(d, e);
            let new = self.b.ins().bor(kept, de);
            let new = self.b.ins().select(ok, new, old);
            self.b.ins().store(mem_flags(), new, at, 0);
            if skip_hot && m.bit & !self.p.hot == 0 {
                continue;
            }
            let c = self.b.ins().icmp(IntCC::NotEqual, new, old);
            let bit = self.konst(m.bit);
            let z = self.konst(0);
            let sel = self.b.ins().select(c, bit, z);
            let ch = self.b.use_var(self.changed);
            let ch = self.b.ins().bor(ch, sel);
            self.b.def_var(self.changed, ch);
        }
        if skip_hot && self.p.hot != 0 {
            let ch = self.b.use_var(self.changed);
            let ch = self.b.ins().bor_imm_s(ch, self.p.hot as i64);
            self.b.def_var(self.changed, ch);
        }
    }

    fn apply(&mut self, a: &Async) {
        let q = self.load(a.q);
        let n = match &a.kind {
            AsyncKind::Arst { ctl, val } => {
                let on = self.active(*ctl);
                let v = self.konst(*val);
                self.b.ins().select(on, v, q)
            }
            AsyncKind::Aload { ctl, ad: x } | AsyncKind::Latch { en: ctl, d: x } => {
                let on = self.active(*ctl);
                let v = self.load(*x);
                self.b.ins().select(on, v, q)
            }
            AsyncKind::Sr { set, clr } => {
                let s = self.vec_ctl(*set, a.w);
                let c = self.vec_ctl(*clr, a.w);
                let t = self.b.ins().bor(q, s);
                self.b.ins().band_not(t, c)
            }
        };
        let n = self.mask_to(n, a.w as u32);
        self.write(a.q, n);
    }

    /// Settle (as [`State::settle`]): evaluate and apply until nothing changes, then jump
    /// to `exit` (to `fail` when it does not settle). `changed` and `seen` are variables.
    fn settle(&mut self, seen: Variable, iter: Variable, exit: Block, fail: Block) {
        let p = self.p;
        let zero = self.konst(0);
        self.b.def_var(iter, zero);
        let head = self.b.create_block();
        let body = self.b.create_block();
        self.b.ins().jump(head, &[]);
        self.b.switch_to_block(head);
        let round = self.b.use_var(self.changed);
        let zero = self.konst(0);
        self.b.def_var(self.changed, zero);
        self.b.ins().brif(round, body, &[], exit, &[]);
        self.b.switch_to_block(body);
        let s = self.b.use_var(seen);
        let s = self.b.ins().bor(s, round);
        self.b.def_var(seen, s);
        let accs = match (quiet(p), p.toggle) {
            (false, _) => vec![],
            (true, false) => vec![self.acc.0],
            (true, true) => vec![self.acc.0, self.acc.1],
        };
        for acc in accs {
            let a = self.b.use_var(acc);
            let a = self.b.ins().bor(a, round);
            self.b.def_var(acc, a);
        }
        self.eval(round);
        for a in &p.asyncs {
            self.guarded(round, a.mask, |g| g.apply(a));
        }
        for c in &p.clocks {
            self.guarded(round, c.mask, |g| {
                let x = g.load(c.slot);
                let lvl = g.b.ins().band_imm_s(x, 1);
                let prev = g.load(c.prev);
                let edge = g.b.create_block();
                let pos = g.b.create_block();
                let neg = g.b.create_block();
                let cont = g.b.create_block();
                let differ = g.b.ins().icmp(IntCC::NotEqual, lvl, prev);
                g.b.ins().brif(differ, edge, &[], cont, &[]);
                g.b.switch_to_block(edge);
                g.store(c.prev, lvl);
                g.b.ins().brif(lvl, pos, &[], neg, &[]);
                g.b.switch_to_block(pos);
                g.fire(&c.pos, None, None);
                g.b.ins().jump(cont, &[]);
                g.b.switch_to_block(neg);
                g.fire(&c.neg, None, None);
                g.b.ins().jump(cont, &[]);
                g.b.switch_to_block(cont);
            });
        }
        let n = self.b.use_var(iter);
        let n = self.b.ins().iadd_imm_s(n, 1);
        self.b.def_var(iter, n);
        let over = self.b.ins().icmp_imm_s(IntCC::SignedGreaterThan, n, LIMIT);
        self.b.ins().brif(over, fail, &[], head, &[]);
    }

    /// Add `cycles` to the count of each group's value in the saved outputs.
    fn count(&mut self, saved: Value, counts: Value, cycles: Value) {
        let p = self.p;
        let mut outs: std::collections::HashMap<usize, Value> = Default::default();
        for g in &p.groups {
            let mut idx: Option<Value> = None;
            for &(o, off, len, pos) in &g.runs {
                let x = match outs.get(&o) {
                    Some(&x) => x,
                    None => {
                        let x = self.b.ins().load(I64, mem_flags(), saved, (o * 8) as i32);
                        outs.insert(o, x);
                        x
                    }
                };
                let x = if off > 0 { self.b.ins().ushr_imm_s(x, off as i64) } else { x };
                let x = self.b.ins().band_imm_s(x, mask(len as u32) as i64);
                let x = if pos > 0 { self.b.ins().ishl_imm_s(x, pos as i64) } else { x };
                idx = Some(match idx {
                    Some(i) => self.b.ins().bor(i, x),
                    None => x,
                });
            }
            let idx = idx.unwrap_or_else(|| self.konst(0));
            let off = self.b.ins().ishl_imm_s(idx, 3);
            let at = self.b.ins().iadd(counts, off);
            let old = self.b.ins().load(I64, mem_flags(), at, (g.base * 8) as i32);
            let new = self.b.ins().iadd(old, cycles);
            self.b.ins().store(mem_flags(), new, at, (g.base * 8) as i32);
        }
    }

    /// `if round & m != 0 { f }`.
    fn guarded(&mut self, round: Value, m: u64, f: impl FnOnce(&mut Self)) {
        let body = self.b.create_block();
        let next = self.b.create_block();
        let t = self.b.ins().band_imm_s(round, m as i64);
        self.b.ins().brif(t, body, &[], next, &[]);
        self.b.switch_to_block(body);
        f(self);
        self.b.ins().jump(next, &[]);
        self.b.switch_to_block(next);
    }
}

fn new_fn(b: &mut FunctionBuilder, params: usize) -> (Block, Vec<Value>) {
    let entry = b.create_block();
    for _ in 0..params {
        b.append_block_param(entry, I64);
    }
    b.switch_to_block(entry);
    let ps = b.block_params(entry).to_vec();
    (entry, ps)
}

impl Jit {
    pub fn new(p: &Program) -> Result<Jit, String> {
        let e = |e: &dyn std::fmt::Display| format!("compiling the design to machine code: {e}");
        let mut flags = settings::builder();
        flags.set("use_colocated_libcalls", "false").map_err(|x| e(&x))?;
        flags.set("is_pic", "false").map_err(|x| e(&x))?;
        flags.set("opt_level", "speed").map_err(|x| e(&x))?;
        let isa = cranelift_native::builder()
            .map_err(|x| e(&x))?
            .finish(settings::Flags::new(flags))
            .map_err(|x| e(&x))?;
        let mut jb = JITBuilder::with_isa(isa, default_libcall_names());
        jb.symbol("open_nexys_divmod", divmod as *const u8);
        let mut module = JITModule::new(jb);
        let ptr = module.target_config().pointer_type();
        assert_eq!(ptr, I64, "64-bit hosts only");

        let mut sig_div = module.make_signature();
        for _ in 0..4 {
            sig_div.params.push(AbiParam::new(I64));
        }
        sig_div.returns.push(AbiParam::new(I64));
        let div_id =
            module.declare_function("open_nexys_divmod", Linkage::Import, &sig_div).map_err(|x| e(&x))?;

        let mut sig_settle = module.make_signature();
        for _ in 0..3 {
            sig_settle.params.push(AbiParam::new(I64));
        }
        sig_settle.returns.push(AbiParam::new(I64));
        let settle_id = module.declare_function("settle", Linkage::Local, &sig_settle).map_err(|x| e(&x))?;
        let mut sig_run = module.make_signature();
        for _ in 0..5 {
            sig_run.params.push(AbiParam::new(I64));
        }
        sig_run.returns.push(AbiParam::new(I64));
        let run_id = module.declare_function("run", Linkage::Local, &sig_run).map_err(|x| e(&x))?;
        let mut sig_trace = module.make_signature();
        for _ in 0..3 {
            sig_trace.params.push(AbiParam::new(I64));
        }
        sig_trace.returns.push(AbiParam::new(I64));

        let mut ctx = module.make_context();
        let mut fctx = FunctionBuilderContext::new();

        // The context's words: changed, seen, the accumulators.
        let load_ctx = |b: &mut FunctionBuilder, cx: Value, vars: [Variable; 4]| {
            for (k, var) in vars.into_iter().enumerate() {
                let x = b.ins().load(I64, mem_flags(), cx, (k * 8) as i32);
                b.def_var(var, x);
            }
        };
        let store_ctx = |b: &mut FunctionBuilder, cx: Value, vars: [Variable; 4]| {
            for (k, var) in vars.into_iter().enumerate() {
                let x = b.use_var(var);
                b.ins().store(mem_flags(), x, cx, (k * 8) as i32);
            }
        };

        // ---- settle(v, mem, ctx)
        ctx.func.signature = sig_settle.clone();
        ctx.func.name = UserFuncName::user(0, settle_id.as_u32());
        {
            let mut b = FunctionBuilder::new(&mut ctx.func, &mut fctx);
            let divmod = module.declare_func_in_func(div_id, b.func);
            let (_, ps) = new_fn(&mut b, 3);
            let (v, mem, cx) = (ps[0], ps[1], ps[2]);
            let changed = b.declare_var(I64);
            let seen = b.declare_var(I64);
            let acc = (b.declare_var(I64), b.declare_var(I64));
            let iter = b.declare_var(I64);
            let vars = [changed, seen, acc.0, acc.1];
            load_ctx(&mut b, cx, vars);
            let exit = b.create_block();
            let fail = b.create_block();
            let mut g = Gen { b, p, ptrs: Ptrs { v, mem }, changed, acc, divmod };
            g.settle(seen, iter, exit, fail);
            let mut b = g.b;
            for (blk, code) in [(exit, 0i64), (fail, 1)] {
                b.switch_to_block(blk);
                store_ctx(&mut b, cx, vars);
                let r = b.ins().iconst(I64, code);
                b.ins().return_(&[r]);
            }
            b.seal_all_blocks();
            b.finalize(module.target_config());
        }
        module.define_function(settle_id, &mut ctx).map_err(|x| e(&x))?;
        module.clear_context(&mut ctx);

        // ---- run(v, mem, saved, ctx, n)
        ctx.func.signature = sig_run;
        ctx.func.name = UserFuncName::user(0, run_id.as_u32());
        {
            let mut b = FunctionBuilder::new(&mut ctx.func, &mut fctx);
            let divmod = module.declare_func_in_func(div_id, b.func);
            let settle = module.declare_func_in_func(settle_id, b.func);
            let trace_sig = b.import_signature(sig_trace);
            let (_, ps) = new_fn(&mut b, 5);
            let (v, mem, saved, cx, n) = (ps[0], ps[1], ps[2], ps[3], ps[4]);
            let ctx_word = |b: &mut FunctionBuilder, k: i32| b.ins().load(I64, mem_flags(), cx, k * 8);
            let changed = b.declare_var(I64);
            let seen = b.declare_var(I64);
            let acc = (b.declare_var(I64), b.declare_var(I64));
            let iter = b.declare_var(I64);
            let i = b.declare_var(I64);
            let last = b.declare_var(I64);
            let vars = [changed, seen, acc.0, acc.1];
            let zero = b.ins().iconst(I64, 0);
            b.def_var(i, zero);
            b.def_var(last, zero);
            load_ctx(&mut b, cx, vars);
            let fail = b.create_block();
            let done = b.create_block();
            let mut g = Gen { b, p, ptrs: Ptrs { v, mem }, changed, acc, divmod };
            // The settle function, the variables through the context.
            let call_settle = |g: &mut Gen| {
                store_ctx(&mut g.b, cx, vars);
                let call = g.b.ins().call(settle, &[v, mem, cx]);
                let r = g.b.inst_results(call)[0];
                load_ctx(&mut g.b, cx, vars);
                let ok = g.b.create_block();
                g.b.ins().brif(r, fail, &[], ok, &[]);
                g.b.switch_to_block(ok);
            };
            // When an output changed: count the cycles since the last change (`count`),
            // save the outputs; a traced bit changed: call back (which may stop the run,
            // `count`).
            let check_outputs = |g: &mut Gen, count: bool| {
                let sn = g.b.use_var(seen);
                let t = g.b.ins().band_imm_s(sn, p.out_mask as i64);
                let cmp = g.b.create_block();
                let cont = g.b.create_block();
                let differ = g.b.create_block();
                g.b.ins().brif(t, cmp, &[], cont, &[]);
                g.b.switch_to_block(cmp);
                let z = g.konst(0);
                g.b.def_var(seen, z);
                let mut any = g.b.ins().iconst(types::I8, 0);
                let mut now = vec![];
                let mut old = vec![];
                for (k, o) in p.outputs.iter().enumerate() {
                    let x = g.load(o.slot);
                    let was = g.b.ins().load(I64, mem_flags(), saved, (k * 8) as i32);
                    let ne = g.b.ins().icmp(IntCC::NotEqual, x, was);
                    any = g.b.ins().bor(any, ne);
                    now.push(x);
                    old.push(was);
                }
                g.b.ins().brif(any, differ, &[], cont, &[]);
                g.b.switch_to_block(differ);
                if count {
                    let k = g.b.use_var(i);
                    let l = g.b.use_var(last);
                    let d = g.b.ins().isub(k, l);
                    let counts = ctx_word(&mut g.b, 4);
                    g.count(saved, counts, d);
                    g.b.def_var(last, k);
                }
                for (k, &x) in now.iter().enumerate() {
                    g.b.ins().store(mem_flags(), x, saved, (k * 8) as i32);
                }
                let traced = g.b.create_block();
                let call = g.b.create_block();
                let cb = ctx_word(&mut g.b, 6);
                g.b.ins().brif(cb, traced, &[], cont, &[]);
                g.b.switch_to_block(traced);
                let tmask = ctx_word(&mut g.b, 5);
                let mut tchg = g.konst(0);
                for (k, (&x, &was)) in now.iter().zip(&old).enumerate() {
                    let m = g.b.ins().load(I64, mem_flags(), tmask, (k * 8) as i32);
                    let d = g.b.ins().bxor(x, was);
                    let d = g.b.ins().band(d, m);
                    tchg = g.b.ins().bor(tchg, d);
                }
                g.b.ins().brif(tchg, call, &[], cont, &[]);
                g.b.switch_to_block(call);
                let k = g.b.use_var(i);
                store_ctx(&mut g.b, cx, vars);
                let user = ctx_word(&mut g.b, 7);
                let cb = ctx_word(&mut g.b, 6);
                let c = g.b.ins().call_indirect(trace_sig, cb, &[user, k, saved]);
                let stop = g.b.inst_results(c)[0];
                if count {
                    g.b.ins().brif(stop, done, &[], cont, &[]);
                } else {
                    g.b.ins().jump(cont, &[]);
                }
                g.b.switch_to_block(cont);
            };
            call_settle(&mut g);
            check_outputs(&mut g, false);
            let head = g.b.create_block();
            let step = g.b.create_block();
            g.b.ins().jump(head, &[]);
            g.b.switch_to_block(head);
            let k = g.b.use_var(i);
            let end = g.b.ins().icmp(IntCC::Equal, k, n);
            g.b.ins().brif(end, done, &[], step, &[]);
            g.b.switch_to_block(step);
            let k = g.b.ins().iadd_imm_s(k, 1);
            g.b.def_var(i, k);
            if let Some(clk) = p.clock {
                if p.toggle {
                    g.fire(&p.pos, Some((clk, 1)), Some(acc.0));
                    call_settle(&mut g);
                    g.fire(&p.neg, Some((clk, 0)), Some(acc.1));
                } else {
                    g.fire(&p.pos, None, Some(acc.0));
                }
            }
            // The settling inlined: most cycles it is all there is.
            let settled = g.b.create_block();
            g.settle(seen, iter, settled, fail);
            g.b.switch_to_block(settled);
            check_outputs(&mut g, true);
            g.b.ins().jump(head, &[]);
            g.b.switch_to_block(done);
            let k = g.b.use_var(i);
            let l = g.b.use_var(last);
            let d = g.b.ins().isub(k, l);
            let counts = ctx_word(&mut g.b, 4);
            g.count(saved, counts, d);
            let mut b = g.b;
            store_ctx(&mut b, cx, vars);
            let r = b.use_var(i);
            b.ins().return_(&[r]);
            b.switch_to_block(fail);
            let r = b.ins().iconst(I64, -1);
            b.ins().return_(&[r]);
            b.seal_all_blocks();
            b.finalize(module.target_config());
        }
        module.define_function(run_id, &mut ctx).map_err(|x| e(&x))?;
        module.clear_context(&mut ctx);
        module.finalize_definitions().map_err(|x| e(&x))?;
        // SAFETY: the functions were just compiled with these signatures.
        let run: RunFn = unsafe { std::mem::transmute(module.get_finalized_function(run_id)) };
        Ok(Jit { _module: module, run })
    }

    /// [`State::run`]: the cycles run (fewer than `n` when `trace` stopped it).
    pub fn run(&self, st: &mut State, n: u64, trace: Option<&mut TraceCb<'_>>) -> Result<u64, String> {
        let mut cx = Ctx {
            changed: st.changed,
            seen: st.seen,
            acc_pos: st.acc[0],
            acc_neg: st.acc[1],
            counts: st.hist.as_mut_ptr(),
            tmask: st.tmask.as_ptr(),
            cb: None,
            user: std::ptr::null_mut(),
        };
        extern "C" fn tramp(user: *mut u8, i: u64, saved: *const u64) -> u64 {
            // SAFETY: `user` is the `TraceCb` given below, `saved` the outputs' words.
            let t = unsafe { &mut *(user as *mut TraceCb<'_>) };
            let outs = unsafe { std::slice::from_raw_parts(saved, t.outputs) };
            (t.f)(i, outs) as u64
        }
        if let Some(t) = trace {
            cx.cb = Some(tramp);
            cx.user = t as *mut TraceCb<'_> as *mut u8;
        }
        // SAFETY: the state has the program's layout (slots, memory words); `saved` and
        // `tmask` have a word per output, `hist` the group counts.
        let r =
            unsafe { (self.run)(st.v.as_mut_ptr(), st.mem.as_mut_ptr(), st.saved.as_mut_ptr(), &mut cx, n) };
        st.changed = cx.changed;
        st.seen = cx.seen;
        st.acc = [cx.acc_pos, cx.acc_neg];
        if r < 0 {
            return Err(NO_SETTLE.into());
        }
        Ok(r as u64)
    }
}

pub const NO_SETTLE: &str = "the design's logic does not settle (a loop through a latch or a clock)";
