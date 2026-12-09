//! Running a [`Program`]: the state, the clock edges, the settling of the logic. The
//! combinational logic is interpreted here, or run as machine code (`jit`).

use crate::program::*;

/// The values of a running design.
#[derive(Debug, Clone)]
pub struct State {
    pub v: Vec<u64>,
    pub mem: Vec<u64>,
    /// Keys changed since the logic was last evaluated.
    pub changed: u64,
    /// Keys changed since the outputs were last compared.
    pub seen: u64,
    /// The outputs as last compared.
    pub saved: Vec<u64>,
    scratch: Vec<u64>,
    /// Per key, how many times it changed (when profiling).
    pub profile: Option<Vec<u64>>,
    /// Per watch term ([`Program::watch`]), the cycles it held (interpreted).
    pub watched: Vec<u64>,
    /// Per value of each watch group ([`Program::groups`]), the cycles it held (machine code).
    pub hist: Vec<u64>,
    /// Keys changed since the main clock's last rising and falling edges (machine code).
    pub acc: [u64; 2],
    /// Per output, the bits whose changes are reported ([`TraceCb`]).
    pub tmask: Vec<u64>,
}

/// Called back when a traced output bit changes: `f(cycle, outputs)`, the outputs' values
/// from that cycle of the run on (0: at its start, before the first edge); `true` stops the
/// run after that cycle (not at 0).
pub struct TraceCb<'a> {
    pub outputs: usize,
    pub f: &'a mut dyn FnMut(u64, &[u64]) -> bool,
}

/// How the combinational logic is evaluated.
pub trait Eval {
    /// Run the operations guarded by `round`.
    fn eval(&self, p: &Program, st: &mut State, round: u64);
}

/// The interpreter.
pub struct Interp;

impl Eval for Interp {
    fn eval(&self, p: &Program, st: &mut State, round: u64) {
        eval_ops(p, st, round, false)
    }
}

pub fn bin(op: Bin, a: Arg, va: u64, b: Arg, vb: u64, w: u8, xw: u8) -> u64 {
    let x = ext(va, a.w as u32, a.signed);
    let y = ext(vb, b.w as u32, b.signed);
    let shr = |s: u64| if s >= 64 { 0 } else { (x & mask(xw as u32)) >> s };
    let r = match op {
        Bin::Add => x.wrapping_add(y),
        Bin::Sub => x.wrapping_sub(y),
        Bin::Mul => x.wrapping_mul(y),
        Bin::And => x & y,
        Bin::Or => x | y,
        Bin::Xor => x ^ y,
        Bin::Xnor => !(x ^ y),
        Bin::Shl => {
            if vb >= 64 {
                0
            } else {
                x << vb
            }
        }
        Bin::Shr => shr(vb),
        Bin::Sshr => {
            if a.signed {
                ((x as i64) >> vb.min(63)) as u64
            } else {
                shr(vb)
            }
        }
        Bin::Shift => {
            if b.signed && (y as i64) < 0 {
                let s = (y as i64).unsigned_abs();
                if s >= 64 {
                    0
                } else {
                    x << s
                }
            } else {
                shr(y)
            }
        }
        Bin::Lt => (if a.signed { (x as i64) < (y as i64) } else { x < y }) as u64,
        Bin::Le => (if a.signed { (x as i64) <= (y as i64) } else { x <= y }) as u64,
        Bin::Gt => (if a.signed { (x as i64) > (y as i64) } else { x > y }) as u64,
        Bin::Ge => (if a.signed { (x as i64) >= (y as i64) } else { x >= y }) as u64,
        Bin::Eq => (x == y) as u64,
        Bin::Ne => (x != y) as u64,
        Bin::LogicAnd => (va != 0 && vb != 0) as u64,
        Bin::LogicOr => (va != 0 || vb != 0) as u64,
        Bin::Div | Bin::DivFloor if y == 0 => u64::MAX,
        Bin::Mod | Bin::ModFloor if y == 0 => x,
        Bin::Div => {
            if a.signed {
                (x as i64).wrapping_div(y as i64) as u64
            } else {
                x / y
            }
        }
        Bin::Mod => {
            if a.signed {
                (x as i64).wrapping_rem(y as i64) as u64
            } else {
                x % y
            }
        }
        Bin::DivFloor => {
            if a.signed {
                let (x, y) = (x as i64, y as i64);
                let q = x.wrapping_div(y);
                (if (x % y != 0) && ((x < 0) != (y < 0)) { q - 1 } else { q }) as u64
            } else {
                x / y
            }
        }
        Bin::ModFloor => {
            if a.signed {
                let (x, y) = (x as i64, y as i64);
                let r = x.wrapping_rem(y);
                (if r != 0 && ((r < 0) != (y < 0)) { r + y } else { r }) as u64
            } else {
                x % y
            }
        }
    };
    r & mask(w as u32)
}

pub fn un(op: Un, a: Arg, va: u64, w: u8) -> u64 {
    let x = ext(va, a.w as u32, a.signed);
    let r = match op {
        Un::Not => !x,
        Un::Neg => x.wrapping_neg(),
        Un::Pos => x,
        Un::RedAnd => (va == mask(a.w as u32)) as u64,
        Un::RedOr => (va != 0) as u64,
        Un::RedXor => (va.count_ones() & 1) as u64,
        Un::RedXnor => (va.count_ones() & 1 == 0) as u64,
        Un::LogicNot => (va == 0) as u64,
    };
    r & mask(w as u32)
}

pub fn mem_index(m: &Mem, addr: u64) -> Option<usize> {
    let i = (addr as i64).wrapping_sub(m.offset);
    (0..m.size as i64).contains(&i).then(|| m.base + i as usize)
}

/// Evaluate the operations (every one when `all`).
pub fn eval_ops(p: &Program, st: &mut State, round: u64, all: bool) {
    let v = &mut st.v;
    let ops = &p.ops;
    let mut pc = 0;
    while pc < ops.len() {
        match &ops[pc] {
            Op::Guard { mask, end } => {
                if !all && round & mask == 0 {
                    pc = *end as usize;
                    continue;
                }
            }
            Op::Concat { d, parts, konst } => {
                let mut r = *konst;
                for q in parts {
                    r |= (v[q.src as usize] >> q.off & mask(q.len as u32)) << q.pos;
                }
                v[*d as usize] = r;
            }
            Op::Un { d, op, a, w } => v[*d as usize] = un(*op, *a, v[a.slot as usize], *w),
            Op::Bin { d, op, a, b, w, xw } => {
                v[*d as usize] = bin(*op, *a, v[a.slot as usize], *b, v[b.slot as usize], *w, *xw)
            }
            Op::Mux { d, a, b, s } => {
                v[*d as usize] = if v[*s as usize] & 1 == 1 { v[*b as usize] } else { v[*a as usize] }
            }
            Op::BwMux { d, a, b, s } => {
                let s = v[*s as usize];
                v[*d as usize] = (v[*a as usize] & !s) | (v[*b as usize] & s)
            }
            Op::MemRd { d, mem, addr } => {
                let m = &p.mems[*mem as usize];
                v[*d as usize] = mem_index(m, v[*addr as usize]).map_or(0, |i| st.mem[i]);
            }
        }
        pc += 1;
    }
}

impl State {
    pub fn new(p: &Program) -> State {
        State {
            v: p.init.clone(),
            mem: p.mem_init.clone(),
            changed: 0,
            seen: 0,
            saved: vec![0; p.outputs.len()],
            scratch: vec![],
            profile: None,
            watched: vec![0; p.watch.len()],
            hist: vec![0; p.group_counts()],
            acc: [u64::MAX; 2],
            tmask: vec![0; p.outputs.len()],
        }
    }

    /// Write a state slot, marking the keys whose bits changed.
    #[inline]
    pub fn write(&mut self, p: &Program, s: Slot, new: u64) {
        let old = self.v[s as usize];
        if old != new {
            self.v[s as usize] = new;
            let d = old ^ new;
            for m in &p.marks[s as usize] {
                if d & m.mask != 0 {
                    self.changed |= m.bit;
                    if let Some(c) = &mut self.profile {
                        c[m.key as usize] += 1;
                    }
                }
            }
        }
    }

    fn active(&self, c: Ctl) -> bool {
        (self.v[c.slot as usize] & 1 == 1) == c.pol
    }

    fn vec_ctl(&self, (s, pol): (Slot, bool), w: u8) -> u64 {
        let v = self.v[s as usize];
        if pol {
            v
        } else {
            !v & mask(w as u32)
        }
    }

    fn next_ff(&self, ff: &Ff) -> u64 {
        let q = self.v[ff.q as usize];
        let d = self.v[ff.d as usize];
        let en = ff.en.is_none_or(|c| self.active(c));
        let srst = ff.srst.filter(|(c, _)| self.active(*c));
        let mut n = if ff.ce_over_srst {
            if en {
                srst.map_or(d, |(_, v)| v)
            } else {
                q
            }
        } else if let Some((_, v)) = srst {
            v
        } else if en {
            d
        } else {
            q
        };
        if let Some((c, ad)) = ff.aload {
            if self.active(c) {
                n = self.v[ad as usize];
            }
        }
        if let Some((c, v)) = ff.arst {
            if self.active(c) {
                n = v;
            }
        }
        if ff.set.is_some() || ff.clr.is_some() {
            let s = ff.set.map_or(0, |x| self.vec_ctl(x, ff.w));
            let c = ff.clr.map_or(0, |x| self.vec_ctl(x, ff.w));
            n = (n | s) & !c;
        }
        n & mask(ff.w as u32)
    }

    /// One edge of a domain: every register samples, then they all change. `pre`: a slot
    /// written between the two (the main clock's input).
    pub fn fire(&mut self, p: &Program, dom: &Domain, pre: Option<(Slot, u64)>) {
        let mut next = std::mem::take(&mut self.scratch);
        next.clear();
        for ff in &dom.ffs {
            next.push(self.next_ff(ff));
        }
        for rd in &dom.rds {
            let q = self.v[rd.q as usize];
            let en = rd.en.is_none_or(|c| self.active(c));
            let srst = rd.srst.filter(|(c, _)| self.active(*c) && (en || !rd.ce_over_srst));
            let n = if let Some((_, v)) = srst {
                v
            } else if en {
                let m = &p.mems[rd.mem as usize];
                let a = self.v[rd.addr as usize];
                let mut data = mem_index(m, a).map_or(0, |i| self.mem[i]);
                for &j in &rd.transparent {
                    let wr = &dom.wrs[j];
                    if self.v[wr.addr as usize] == a {
                        let e = self.v[wr.en as usize];
                        data = (data & !e) | (self.v[wr.data as usize] & e);
                    }
                }
                data
            } else {
                q
            };
            next.push(n);
        }
        for wr in &dom.wrs {
            next.push(self.v[wr.addr as usize]);
            next.push(self.v[wr.data as usize]);
            next.push(self.v[wr.en as usize]);
        }
        if let Some((s, val)) = pre {
            self.write(p, s, val);
        }
        let mut k = 0;
        for ff in &dom.ffs {
            self.write(p, ff.q, next[k]);
            k += 1;
        }
        for rd in &dom.rds {
            self.write(p, rd.q, next[k]);
            k += 1;
        }
        for wr in &dom.wrs {
            let (a, d, e) = (next[k], next[k + 1], next[k + 2]);
            k += 3;
            if e == 0 {
                continue;
            }
            let m = &p.mems[wr.mem as usize];
            if let Some(i) = mem_index(m, a) {
                let new = (self.mem[i] & !e) | (d & e);
                if new != self.mem[i] {
                    self.mem[i] = new;
                    self.changed |= m.bit;
                    if let Some(c) = &mut self.profile {
                        c[m.key as usize] += 1;
                    }
                }
            }
        }
        self.scratch = next;
    }

    fn apply(&mut self, p: &Program, a: &Async) {
        let q = self.v[a.q as usize];
        let n = match &a.kind {
            AsyncKind::Arst { ctl, val } if self.active(*ctl) => *val,
            AsyncKind::Aload { ctl, ad } if self.active(*ctl) => self.v[*ad as usize],
            AsyncKind::Latch { en, d } if self.active(*en) => self.v[*d as usize],
            AsyncKind::Sr { set, clr } => (q | self.vec_ctl(*set, a.w)) & !self.vec_ctl(*clr, a.w),
            _ => return,
        };
        self.write(p, a.q, n & mask(a.w as u32));
    }

    /// Evaluate the logic until nothing changes: the level-sensitive elements and the
    /// edges of the derived clocks.
    pub fn settle(&mut self, p: &Program, e: &dyn Eval) -> Result<(), String> {
        for _ in 0..10_000 {
            let round = std::mem::take(&mut self.changed);
            if round == 0 {
                return Ok(());
            }
            self.seen |= round;
            e.eval(p, self, round);
            for a in &p.asyncs {
                if a.mask & round != 0 {
                    self.apply(p, a);
                }
            }
            for c in &p.clocks {
                if c.mask & round != 0 {
                    let lvl = self.v[c.slot as usize] & 1;
                    if lvl != self.v[c.prev as usize] {
                        self.v[c.prev as usize] = lvl;
                        self.fire(p, if lvl == 1 { &c.pos } else { &c.neg }, None);
                    }
                }
            }
        }
        Err("the design's logic does not settle (a loop through a latch or a clock)".into())
    }

    /// Back to the start: the initial values, everything evaluated once.
    pub fn reset(&mut self, p: &Program) -> Result<(), String> {
        let profile = self.profile.take();
        let tmask = std::mem::take(&mut self.tmask);
        *self = State::new(p);
        self.profile = profile;
        self.tmask = tmask;
        eval_ops(p, self, 0, true);
        for c in &p.clocks {
            self.v[c.prev as usize] = self.v[c.slot as usize] & 1;
        }
        for a in &p.asyncs {
            self.apply(p, a);
        }
        self.settle(p, &Interp)?;
        for (i, o) in p.outputs.iter().enumerate() {
            self.saved[i] = self.v[o.slot as usize];
        }
        self.seen = 0;
        Ok(())
    }

    /// The main clock's edge (both of them when the design uses its level or falling edge).
    pub fn edge(&mut self, p: &Program, e: &dyn Eval) -> Result<(), String> {
        let Some(clk) = p.clock else { return Ok(()) };
        if p.toggle {
            self.fire(p, &p.pos, Some((clk, 1)));
            self.settle(p, e)?;
            self.fire(p, &p.neg, Some((clk, 0)));
        } else {
            self.fire(p, &p.pos, None);
        }
        Ok(())
    }

    /// Compare the outputs with those saved: whether one changed (they are saved then).
    #[inline]
    pub fn outputs_changed(&mut self, p: &Program) -> bool {
        if self.seen & p.out_mask == 0 {
            return false;
        }
        self.seen = 0;
        p.outputs.iter().enumerate().any(|(i, o)| self.v[o.slot as usize] != self.saved[i])
    }

    /// Count `cycles` cycles of the saved outputs in the watch terms.
    pub fn count(&mut self, p: &Program, cycles: u64) {
        for (t, term) in p.watch.iter().enumerate() {
            if term.iter().all(|&(o, bit, level)| (self.saved[o] >> bit & 1 == 1) == level) {
                self.watched[t] += cycles;
            }
        }
    }

    fn save(&mut self, p: &Program) {
        for (i, o) in p.outputs.iter().enumerate() {
            self.saved[i] = self.v[o.slot as usize];
        }
    }

    /// Whether a traced bit differs from the saved outputs.
    fn traced_change(&self, p: &Program) -> bool {
        p.outputs
            .iter()
            .enumerate()
            .any(|(k, o)| (self.v[o.slot as usize] ^ self.saved[k]) & self.tmask[k] != 0)
    }

    /// Run `n` cycles, counting the watch terms; the cycles run.
    pub fn run(
        &mut self,
        p: &Program,
        e: &dyn Eval,
        n: u64,
        mut trace: Option<&mut TraceCb<'_>>,
    ) -> Result<u64, String> {
        self.settle(p, e)?;
        if self.outputs_changed(p) {
            let t = trace.is_some() && self.traced_change(p);
            self.save(p);
            if let (true, Some(cb)) = (t, trace.as_mut()) {
                (cb.f)(0, &self.saved);
            }
        }
        let mut last = 0;
        for i in 1..=n {
            self.edge(p, e)?;
            self.settle(p, e)?;
            if self.outputs_changed(p) {
                self.count(p, i - last);
                let t = trace.is_some() && self.traced_change(p);
                self.save(p);
                last = i;
                if let (true, Some(cb)) = (t, trace.as_mut()) {
                    if (cb.f)(i, &self.saved) {
                        return Ok(i);
                    }
                }
            }
        }
        self.count(p, n - last);
        Ok(n)
    }
}
