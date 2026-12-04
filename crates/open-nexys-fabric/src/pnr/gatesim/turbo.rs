//! Skipping ahead: memoized stretches of cycles in which only a design's fast flip-flops
//! change.
//!
//! A board design spends nearly all its cycles counting: the low bits of a clock divider
//! toggle every cycle while everything else waits for its carry. Simulating those cycles
//! one by one cannot keep up with a 50 MHz clock, but they repeat: the low bits run through
//! the same values between one carry and the next.
//!
//! [`Turbo`] watches which flip-flops toggle often (the *fast* set `L`) and splits the logic:
//!
//! - `I`, the inner logic: combinational nodes downstream of `L` that also feed `L`'s inputs
//!   (the incrementers, the terminal-count comparators);
//! - the frontier: nodes outside `I` that read `I` or `L` (the carry out of the fast bits,
//!   output pads, other flip-flops' inputs);
//! - the boundary `B`: values outside `I` and `L` that `I`, the frontier or `L` read.
//!
//! While no frontier node changes and no other flip-flop's inputs change, the rest of the
//! circuit holds still, so `L`'s values evolve as a function of `L` and `B` alone, and the
//! board's outputs hold their values. The first time a state `(L, B)` is seen, the cycles
//! are simulated as usual until the frontier moves; the number of cycles and `L`'s values
//! at that point are stored. The next time the same state comes up, the stretch is skipped
//! in one step: `L` is set to its stored values and the logic settled again, exactly as if
//! every cycle had run.
//!
//! Circuits with shift registers, LUT RAM, block RAM or multipliers keep state the key
//! does not see, so they always run cycle by cycle.

use std::collections::HashMap;

use super::{Circuit, Node, Out3, Session};

/// Cycles of profiling before the fast set is chosen.
const WINDOW: u64 = 1 << 18;
/// A flip-flop that toggles this often in the window is fast.
const FAST: u32 = 4;
/// The longest stretch recorded at once (a circuit that holds still is skipped this much
/// at a time).
const MAX_STRETCH: u64 = 1 << 20;
/// Stored stretches before the memo is cleared.
const MAX_ENTRIES: usize = 1 << 18;
/// Cycles run one by one before checking that skipping pays off.
const RECHECK: u64 = 1 << 21;

/// How well skipping works on a circuit.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TurboStats {
    /// Cycles skipped and cycles simulated one by one.
    pub skipped: u64,
    pub stepped: u64,
    /// Stretches stored, flip-flops in the fast set.
    pub entries: usize,
    pub fast: usize,
}

enum Phase {
    /// Never skips (state the memo cannot key).
    Off,
    /// Counting toggles: this many cycles to go.
    Profile(u64),
    Active,
}

/// The fast set and the node sets derived from it.
struct Split {
    /// Fast flip-flops (indexes into `Circuit::ffs`).
    l: Vec<u32>,
    /// Per flip-flop index: in `l`.
    in_l: Vec<bool>,
    /// Nodes whose values key a stretch: the fast flip-flops, then the boundary.
    key: Vec<u32>,
    /// Per node: a frontier node or an output inside `I`.
    watch: Vec<bool>,
}

struct Recording {
    key: Vec<u64>,
    cycles: u64,
}

/// Skips stretches of cycles that only change a circuit's fast flip-flops; see the module
/// documentation. One `Turbo` serves any number of sessions of the same circuit.
pub struct Turbo {
    phase: Phase,
    window: u64,
    split: Option<Split>,
    /// (fast set, boundary) values -> (cycles, fast set values after them).
    memo: HashMap<Vec<u64>, (u64, Vec<u64>)>,
    rec: Option<Recording>,
    stats: TurboStats,
    /// One-by-one and skipped cycles since the last check that skipping pays off.
    since: (u64, u64),
}

fn pack(bits: impl Iterator<Item = bool>) -> Vec<u64> {
    let mut out = Vec::new();
    for (i, b) in bits.enumerate() {
        if i % 64 == 0 {
            out.push(0);
        }
        *out.last_mut().unwrap() |= (b as u64) << (i % 64);
    }
    out
}

impl Turbo {
    pub fn new(c: &Circuit) -> Turbo {
        Self::with_window(c, WINDOW)
    }

    /// Profile `window` cycles before choosing the fast set (tests use short windows).
    pub fn with_window(c: &Circuit, window: u64) -> Turbo {
        let stateful = !(c.srls.is_empty() && c.mems.is_empty() && c.brams.is_empty() && c.mults.is_empty());
        Turbo {
            phase: if stateful { Phase::Off } else { Phase::Profile(window) },
            window,
            split: None,
            memo: HashMap::new(),
            rec: None,
            stats: TurboStats::default(),
            since: (0, 0),
        }
    }

    pub fn stats(&self) -> TurboStats {
        TurboStats {
            entries: self.memo.len(),
            fast: self.split.as_ref().map_or(0, |s| s.l.len()),
            ..self.stats
        }
    }

    /// Run `c` for `cycles` cycles from `s` (whose inputs are set), skipping what can be
    /// skipped. `acc(outs, n)` is called with the outputs before each edge and the number of
    /// cycles they held for. With `overshoot`, a stretch may run past `cycles` (never more
    /// than about a million cycles). Returns the cycles run.
    pub fn run(
        &mut self,
        c: &Circuit,
        s: &mut Session,
        cycles: u64,
        overshoot: bool,
        acc: &mut dyn FnMut(&[Out3], u64),
    ) -> u64 {
        self.install(c, s);
        let mut done = 0;
        while done < cycles {
            c.eval(s);
            if let Some(rec) = &self.rec {
                if s.watch_hit || self.other_dirty(s) || rec.cycles >= MAX_STRETCH {
                    let rec = self.rec.take().unwrap();
                    if self.memo.len() >= MAX_ENTRIES {
                        self.memo.clear();
                    }
                    let after = self.fast_values(c, s);
                    self.memo.insert(rec.key, (rec.cycles, after));
                }
            }
            s.watch_hit = false;
            if self.rec.is_none() && matches!(self.phase, Phase::Active) && !s.all_ffs && !self.other_dirty(s)
            {
                let key = self.key(s);
                match self.memo.get(&key).map(|(k, after)| (*k, after.clone())) {
                    Some((k, after)) if overshoot || done + k <= cycles => {
                        acc(&s.outs, k);
                        done += k;
                        self.stats.skipped += k;
                        self.since.1 += k;
                        let split = self.split.as_ref().unwrap();
                        for (i, &j) in split.l.iter().enumerate() {
                            s.force_ff(j, c.ffs[j as usize], after[i / 64] >> (i % 64) & 1 == 1);
                        }
                        continue;
                    }
                    Some(_) => {}
                    None => self.rec = Some(Recording { key, cycles: 0 }),
                }
            }
            acc(&s.outs, 1);
            c.edge(s);
            done += 1;
            self.stats.stepped += 1;
            self.since.0 += 1;
            if let Some(rec) = &mut self.rec {
                rec.cycles += 1;
            }
            self.tick(c, s);
        }
        // Inputs may change before the next call: a stretch in progress is not stored.
        self.rec = None;
        done
    }

    /// Hook the session up to the current phase (a session made after the split, or a new
    /// one after a reset, has no watch list yet).
    fn install(&mut self, c: &Circuit, s: &mut Session) {
        match self.phase {
            Phase::Off => {}
            Phase::Profile(_) => {
                if s.toggles.len() != c.ffs.len() {
                    s.toggles = vec![0; c.ffs.len()];
                }
            }
            Phase::Active => {
                if s.watch.len() != c.nodes.len() {
                    s.watch = self.split.as_ref().unwrap().watch.clone();
                }
            }
        }
    }

    /// After a cycle run one by one: count down the profile, or check that skipping pays.
    fn tick(&mut self, c: &Circuit, s: &mut Session) {
        match &mut self.phase {
            Phase::Off => {}
            Phase::Profile(left) => {
                *left -= 1;
                if *left == 0 {
                    let split = Split::new(c, &s.sched, &s.toggles);
                    let same = self.split.as_ref().is_some_and(|old| old.l == split.l);
                    if !same {
                        self.memo.clear();
                    }
                    s.toggles = Vec::new();
                    s.watch = split.watch.clone();
                    self.split = Some(split);
                    self.phase = Phase::Active;
                    self.since = (0, 0);
                }
            }
            Phase::Active => {
                if self.since.0 >= RECHECK {
                    // Mostly one by one: what is fast may have changed (a button started a
                    // counter); profile again.
                    if self.since.1 < 8 * self.since.0 {
                        self.phase = Phase::Profile(self.window);
                        self.rec = None;
                        s.watch = Vec::new();
                        s.toggles = vec![0; c.ffs.len()];
                    }
                    self.since = (0, 0);
                }
            }
        }
    }

    /// Whether a flip-flop outside the fast set is due to be clocked.
    fn other_dirty(&self, s: &Session) -> bool {
        match &self.split {
            Some(split) => s.ff_dirty.iter().any(|&j| !split.in_l[j as usize]),
            None => true,
        }
    }

    fn key(&self, s: &Session) -> Vec<u64> {
        pack(self.split.as_ref().unwrap().key.iter().map(|&n| s.st.v[n as usize]))
    }

    fn fast_values(&self, c: &Circuit, s: &Session) -> Vec<u64> {
        pack(self.split.as_ref().unwrap().l.iter().map(|&j| s.st.v[c.ffs[j as usize] as usize]))
    }
}

impl Split {
    fn new(c: &Circuit, sched: &super::Sched, toggles: &[u32]) -> Split {
        let n = c.nodes.len();
        // Output pads straight off a flip-flop would change inside a stretch: not fast.
        let mut is_out = vec![false; n];
        for (_, r, t) in &c.outputs {
            is_out[r.node as usize] = true;
            if let Some(t) = t {
                is_out[t.node as usize] = true;
            }
        }
        let l: Vec<u32> = (0..c.ffs.len() as u32)
            .filter(|&j| toggles[j as usize] >= FAST && !is_out[c.ffs[j as usize] as usize])
            .collect();
        let mut in_l = vec![false; c.ffs.len()];
        let mut l_node = vec![false; n];
        for &j in &l {
            in_l[j as usize] = true;
            l_node[c.ffs[j as usize] as usize] = true;
        }
        let comb = |i: usize| !matches!(c.nodes[i], Node::Ff { .. } | Node::Pending);
        let readers = |i: usize| &sched.fan[sched.fan_start[i] as usize..sched.fan_start[i + 1] as usize];
        let ff_pins = |f: u32| match c.nodes[f as usize] {
            Node::Ff { d, ce, sr, rev, .. } => vec![d.node, ce.node, sr.node, rev.node],
            _ => Vec::new(),
        };
        // Downstream of the fast flip-flops.
        let mut fwd = vec![false; n];
        let mut stack: Vec<u32> = l.iter().map(|&j| c.ffs[j as usize]).collect();
        while let Some(x) = stack.pop() {
            for &r in readers(x as usize) {
                if !fwd[r as usize] {
                    fwd[r as usize] = true;
                    stack.push(r);
                }
            }
        }
        // Upstream of their inputs.
        let mut bwd = vec![false; n];
        let mut stack: Vec<u32> = l.iter().flat_map(|&j| ff_pins(c.ffs[j as usize])).collect();
        while let Some(x) = stack.pop() {
            if bwd[x as usize] || !comb(x as usize) {
                continue;
            }
            bwd[x as usize] = true;
            stack.extend(c.deps(&c.nodes[x as usize]));
        }
        let inner: Vec<bool> = (0..n).map(|i| fwd[i] && bwd[i] && comb(i)).collect();
        // What can matter at all: upstream of a flip-flop or an output (an unused carry out
        // toggles, but nothing sees it).
        let mut live = vec![false; n];
        let mut stack: Vec<u32> = c.ffs.iter().flat_map(|&f| ff_pins(f)).collect();
        for (_, r, t) in &c.outputs {
            stack.push(r.node);
            stack.extend(t.map(|t| t.node));
        }
        stack.extend(c.probes.iter().map(|r| r.node));
        while let Some(x) = stack.pop() {
            if live[x as usize] || !comb(x as usize) {
                continue;
            }
            live[x as usize] = true;
            stack.extend(c.deps(&c.nodes[x as usize]));
        }
        let in_il = |i: usize| inner[i] || l_node[i];
        let mut watch = vec![false; n];
        let mut boundary = vec![false; n];
        let add_boundary = |deps: &[u32], boundary: &mut Vec<bool>| {
            for &d in deps {
                if !in_il(d as usize) {
                    boundary[d as usize] = true;
                }
            }
        };
        for i in 0..n {
            if !in_il(i) {
                continue;
            }
            if inner[i] {
                add_boundary(&c.deps(&c.nodes[i]), &mut boundary);
                if is_out[i] {
                    watch[i] = true;
                }
            }
            for &r in readers(i) {
                if !inner[r as usize] && !watch[r as usize] && live[r as usize] {
                    // A frontier node: it stops a stretch when it changes, so what it reads
                    // keys the stretch too.
                    watch[r as usize] = true;
                    add_boundary(&c.deps(&c.nodes[r as usize]), &mut boundary);
                }
            }
        }
        for &j in &l {
            add_boundary(&ff_pins(c.ffs[j as usize]), &mut boundary);
        }
        let key = l
            .iter()
            .map(|&j| c.ffs[j as usize])
            .chain((0..n as u32).filter(|&i| boundary[i as usize]))
            .collect();
        Split { l, in_l, key, watch }
    }
}
