//! A cycle simulator for the board emulator, after Silinx's compiled simulator
//! (core/compiled-sim.js): the design read by Yosys at word level (`prep -flatten;
//! memory -nomap`) and run as word operations, an adder one addition rather than a carry
//! chain of LUTs.
//!
//! * Every signal is a `u64` (designs with wider signals are refused).
//! * The combinational logic is a list of operations in dependency order, in segments,
//!   each evaluated only when a value it reads changed (Silinx's activity): a register's
//!   bits read by the logic are keys, each with a bit of a 64-bit word set when they change.
//! * The main clock's rising edge is one step; other clocks (a counter bit, a button),
//!   asynchronous resets and latches are settled after each evaluation.
//! * Two-state values: no X or Z; registers start at their initial value, else 0.

mod compile;
mod interp;
mod jit;
pub mod program;

use std::sync::Arc;

pub use compile::Options;
pub use interp::TraceCb;
use interp::{Eval, Interp, State};
use program::Program;

/// The netlist Yosys must write: run after reading the design.
pub fn yosys_commands(top: &str) -> String {
    format!("prep -flatten -top {top}; memory -nomap; opt_clean -purge")
}

/// A compiled design, running.
pub struct Sim {
    p: Arc<Program>,
    st: State,
    /// The program as machine code (`None`: interpreted).
    jit: Option<jit::Jit>,
}

impl std::fmt::Debug for Sim {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Sim").field("stats", &self.p.stats).finish()
    }
}

/// Yosys's JSON netlist (after [`yosys_commands`]), parsed: a look at the ports, then a
/// [`Sim`], without reading megabytes of JSON twice.
pub struct Netlist {
    json: serde_json::Value,
    top: String,
}

impl Netlist {
    pub fn parse(json: &str, top: &str) -> Result<Netlist, String> {
        let json = serde_json::from_str(json).map_err(|e| format!("reading the netlist: {e}"))?;
        Ok(Netlist { json, top: top.to_string() })
    }

    /// The program before profiling, for its ports and clock. To run it, make a [`Sim`].
    pub fn program(&self) -> Result<Program, String> {
        Ok(compile::compile(&self.json, &self.top, &Options::default())?.program)
    }
}

/// Cycles run to see how often each key changes.
const PROFILE: u64 = 20_000;
/// Keys that get a bit of their own (when there are more than 64); the others share the rest.
const OWN: usize = 48;
/// A key that changes in more than this part of the cycles is hot: what reads it is not
/// guarded (the guard would cost more than it saves).
const HOT: f64 = 0.4;

impl Sim {
    /// Compile Yosys's JSON netlist (after [`yosys_commands`]).
    pub fn new(json: &str, top: &str, opts: &Options) -> Result<Sim, String> {
        Sim::from_netlist(&Netlist::parse(json, top)?, opts)
    }

    /// [`Sim::new`] of a netlist already parsed.
    pub fn from_netlist(netlist: &Netlist, opts: &Options) -> Result<Sim, String> {
        let mut c = compile::compile(&netlist.json, &netlist.top, opts)?;
        let n = c.keys.len();
        let mut bits: Vec<u64> = (0..n).map(|i| 1u64 << (i % 64)).collect();
        c.assign(&bits, 0);
        // Profile (interpreted, from the initial state, the inputs at 0): how often each
        // key changes. The busiest get their own bits; the hot ones are not guarded.
        let p = Arc::new(c.program.clone());
        let mut st = State::new(&p);
        st.profile = Some(vec![0; n]);
        if st.reset(&p).is_ok() && st.run(&p, &Interp, PROFILE, None).is_ok() {
            let counts = st.profile.take().unwrap();
            if n > 64 {
                let mut by: Vec<usize> = (0..n).collect();
                by.sort_by_key(|&k| std::cmp::Reverse(counts[k]));
                for (rank, &k) in by.iter().enumerate() {
                    bits[k] = if rank < OWN { 1 << rank } else { 1 << (OWN + k % (64 - OWN)) };
                }
            }
            let hot = (0..n).filter(|&k| counts[k] as f64 > HOT * PROFILE as f64).fold(0, |a, k| a | bits[k]);
            c.assign(&bits, hot);
        }
        let p = Arc::new(c.program);
        let mut st = State::new(&p);
        st.reset(&p)?;
        let jit = if opts.interpret { None } else { Some(jit::Jit::new(&p)?) };
        Ok(Sim { p, st, jit })
    }

    /// Whether it runs as machine code.
    pub fn compiled(&self) -> bool {
        self.jit.is_some()
    }

    pub fn program(&self) -> &Program {
        &self.p
    }

    /// Back to the initial values (the inputs kept).
    pub fn reset(&mut self) -> Result<(), String> {
        let inputs: Vec<u64> = self.p.inputs.iter().map(|i| self.st.v[i.slot as usize]).collect();
        self.st.reset(&self.p)?;
        for (i, v) in inputs.into_iter().enumerate() {
            self.set_input(i, v);
        }
        Ok(())
    }

    /// Set input port `i` (of [`Program::inputs`]); it takes effect at the next run.
    pub fn set_input(&mut self, i: usize, value: u64) {
        let port = &self.p.inputs[i];
        if Some(port.slot) == self.p.clock {
            return;
        }
        self.st.write(&self.p, port.slot, value & program::mask(port.w as u32));
    }

    /// The input ports' index by name.
    pub fn input(&self, name: &str) -> Option<usize> {
        self.p.inputs.iter().position(|p| p.name == name)
    }

    pub fn output(&self, name: &str) -> Option<usize> {
        self.p.outputs.iter().position(|p| p.name == name)
    }

    /// The output ports' values (of [`Program::outputs`]) for the cycles [`Sim::run`] runs
    /// next.
    pub fn outputs(&self) -> &[u64] {
        &self.st.saved
    }

    /// Run `n` cycles, adding to the watch terms' counts ([`Options::watch`]).
    pub fn run(&mut self, n: u64) -> Result<(), String> {
        self.run_traced(n, None).map(|_| ())
    }

    /// Run `n` cycles, calling `trace` back when a traced output bit changes
    /// ([`Sim::set_trace`]); it may stop the run early: the cycles run.
    pub fn run_traced(&mut self, n: u64, trace: Option<&mut TraceCb<'_>>) -> Result<u64, String> {
        match &self.jit {
            Some(j) => j.run(&mut self.st, n, trace),
            None => {
                let e: &dyn Eval = &Interp;
                self.st.run(&self.p, e, n, trace)
            }
        }
    }

    /// Report the changes of these bits of output `i` to [`Sim::run_traced`]'s callback.
    pub fn set_trace(&mut self, i: usize, mask: u64) {
        self.st.tmask[i] = mask;
    }

    /// The cycles each watch term held since the last call.
    pub fn take_counts(&mut self) -> Vec<u64> {
        let n = self.st.watched.len();
        let mut counts = std::mem::replace(&mut self.st.watched, vec![0; n]);
        for g in &self.p.groups {
            for idx in 0..1usize << g.bits {
                let c = std::mem::take(&mut self.st.hist[g.base + idx]);
                if c == 0 {
                    continue;
                }
                for (t, &(tg, m, v)) in self.p.term_group.iter().enumerate() {
                    if std::ptr::eq(&self.p.groups[tg], g) && idx as u64 & m == v {
                        counts[t] += c;
                    }
                }
            }
        }
        counts
    }

    /// The value of a slot (tests).
    pub fn slot(&self, s: program::Slot) -> u64 {
        self.st.v[s as usize]
    }
}
