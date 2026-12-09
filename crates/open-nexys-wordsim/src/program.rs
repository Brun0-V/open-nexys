//! The compiled design: word-sized values in slots, the combinational logic as a list of
//! operations in evaluation order, the clocked and level-sensitive elements.
//!
//! Every value is a `u64` slot holding an unsigned value of at most 64 bits (the bits above
//! its width are 0). A slot is one of:
//! * state: an input port, a register's output, a synchronous memory read port's output,
//!   a latch, a derived clock's previous level; written only by the host or at clock edges;
//! * combinational: written by one [`Op`];
//! * constant.
//!
//! Activity: each state slot's bits that the logic reads, a *key* (a slot and a mask), owns
//! a bit of a 64-bit `changed` word, set when one of those bits changes. Each operation
//! is guarded by the keys it depends on (through the logic it reads), and runs only when
//! one of them changed since the last evaluation.

pub type Slot = u32;

/// `(1 << w) - 1`, all ones for 64.
pub fn mask(w: u32) -> u64 {
    if w >= 64 {
        u64::MAX
    } else {
        (1u64 << w) - 1
    }
}

/// `v` (a `w`-bit value) extended to 64 bits, with its sign when `signed`.
pub fn ext(v: u64, w: u32, signed: bool) -> u64 {
    if signed && (1..64).contains(&w) && v >> (w - 1) & 1 == 1 {
        v | !mask(w)
    } else {
        v
    }
}

/// An operand: a slot read as a `w`-bit value, signed or not.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Arg {
    pub slot: Slot,
    pub w: u8,
    pub signed: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Un {
    Not,
    Neg,
    Pos,
    RedAnd,
    RedOr,
    RedXor,
    RedXnor,
    LogicNot,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Bin {
    Add,
    Sub,
    Mul,
    And,
    Or,
    Xor,
    Xnor,
    Shl,
    /// Logical shift right of `a` extended to `xw` bits.
    Shr,
    /// Arithmetic when `a` is signed.
    Sshr,
    /// `$shift`/`$shiftx`: right by `b`, or left by `-b` when `b` is signed and negative.
    Shift,
    Lt,
    Le,
    Gt,
    Ge,
    Eq,
    Ne,
    LogicAnd,
    LogicOr,
    Div,
    Mod,
    DivFloor,
    ModFloor,
}

/// Bits `off..off+len` of `src`, placed at `pos`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Part {
    pub src: Slot,
    pub off: u8,
    pub len: u8,
    pub pos: u8,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Op {
    /// Skip to `end` unless a key in `mask` changed (`u64::MAX`: never skipped, what it
    /// reads changes most cycles).
    Guard {
        mask: u64,
        end: u32,
    },
    Concat {
        d: Slot,
        parts: Vec<Part>,
        konst: u64,
    },
    Un {
        d: Slot,
        op: Un,
        a: Arg,
        w: u8,
    },
    /// `xw`: the width `a` is extended to before a logical right shift.
    Bin {
        d: Slot,
        op: Bin,
        a: Arg,
        b: Arg,
        w: u8,
        xw: u8,
    },
    /// `s` (1 bit) ? `b` : `a`.
    Mux {
        d: Slot,
        a: Slot,
        b: Slot,
        s: Slot,
    },
    /// Bit by bit: `s` ? `b` : `a`.
    BwMux {
        d: Slot,
        a: Slot,
        b: Slot,
        s: Slot,
    },
    /// An asynchronous memory read.
    MemRd {
        d: Slot,
        mem: u32,
        addr: Slot,
    },
}

impl Op {
    /// The slot written.
    pub fn dest(&self) -> Option<Slot> {
        match *self {
            Op::Guard { .. } => None,
            Op::Concat { d, .. }
            | Op::Un { d, .. }
            | Op::Bin { d, .. }
            | Op::Mux { d, .. }
            | Op::BwMux { d, .. }
            | Op::MemRd { d, .. } => Some(d),
        }
    }

    /// The slots read.
    pub fn reads(&self) -> Vec<Slot> {
        match self {
            Op::Guard { .. } => vec![],
            Op::Concat { parts, .. } => parts.iter().map(|p| p.src).collect(),
            Op::Un { a, .. } => vec![a.slot],
            Op::Bin { a, b, .. } => vec![a.slot, b.slot],
            Op::Mux { a, b, s, .. } | Op::BwMux { a, b, s, .. } => vec![*a, *b, *s],
            Op::MemRd { addr, .. } => vec![*addr],
        }
    }
}

/// A control input: active when bit 0 of `slot` is `pol`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Ctl {
    pub slot: Slot,
    pub pol: bool,
}

/// A register (`$dff` and its flavours), clocked by its domain's edge.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ff {
    pub q: Slot,
    pub w: u8,
    pub d: Slot,
    pub en: Option<Ctl>,
    pub srst: Option<(Ctl, u64)>,
    /// The enable gates the synchronous reset too (`$sdffce`).
    pub ce_over_srst: bool,
    pub arst: Option<(Ctl, u64)>,
    /// Asynchronous load of `ad`.
    pub aload: Option<(Ctl, Slot)>,
    /// Per-bit asynchronous set and clear (`$dffsr`): the slots and their polarity.
    pub set: Option<(Slot, bool)>,
    pub clr: Option<(Slot, bool)>,
    /// The keys its next value depends on (`u64::MAX`: fire it every edge). With none of
    /// them changed since its domain's last edge, the edge gives the value it has already
    /// (Silinx's quiet flip-flops): the main clock's edges skip it.
    pub deps: u64,
}

/// A synchronous memory read port.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RdPort {
    pub mem: u32,
    pub addr: Slot,
    pub q: Slot,
    pub en: Option<Ctl>,
    pub srst: Option<(Ctl, u64)>,
    pub ce_over_srst: bool,
    /// Write ports (indexes in the same domain) whose new data this port reads.
    pub transparent: Vec<usize>,
}

/// A memory write port; `en` is a per-bit mask.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WrPort {
    pub mem: u32,
    pub addr: Slot,
    pub data: Slot,
    pub en: Slot,
}

/// What one clock edge fires.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Domain {
    pub ffs: Vec<Ff>,
    pub rds: Vec<RdPort>,
    pub wrs: Vec<WrPort>,
}

impl Domain {
    pub fn is_empty(&self) -> bool {
        self.ffs.is_empty() && self.rds.is_empty() && self.wrs.is_empty()
    }
}

/// A clock that is not the board's oscillator: a logic signal, a button. Its edges are
/// found when the logic settles.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Clock {
    pub slot: Slot,
    /// Its level at the last check.
    pub prev: Slot,
    pub pos: Domain,
    pub neg: Domain,
    pub mask: u64,
}

/// A level-sensitive element, applied while the logic settles.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AsyncKind {
    Arst { ctl: Ctl, val: u64 },
    Aload { ctl: Ctl, ad: Slot },
    Sr { set: (Slot, bool), clr: (Slot, bool) },
    Latch { en: Ctl, d: Slot },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Async {
    pub q: Slot,
    pub w: u8,
    pub kind: AsyncKind,
    pub mask: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Mem {
    /// First word in the memory buffer.
    pub base: usize,
    pub size: usize,
    /// Address of the first word.
    pub offset: i64,
    pub w: u8,
    /// Its key's bit (set when it is written).
    pub bit: u64,
    pub key: u32,
}

/// A port of the design.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Port {
    pub name: String,
    pub slot: Slot,
    pub w: u8,
    /// The index of its first bit (`led(7 downto 0)`: 0).
    pub offset: i64,
    /// Declared ascending (`0 to 7`): the first bit is the leftmost.
    pub upto: bool,
}

impl Port {
    /// The bit of the slot holding element `index` (`None`: out of range).
    pub fn bit(&self, index: Option<i64>) -> Option<u8> {
        let i = index.unwrap_or(self.offset) - self.offset;
        if !(0..self.w as i64).contains(&i) {
            return None;
        }
        Some(if self.upto { self.w as i64 - 1 - i } else { i } as u8)
    }
}

/// Bits of the outputs read as one number: runs of (output, first bit, length, position).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Group {
    pub runs: Vec<(usize, u8, u8, u8)>,
    pub bits: u8,
    /// Its first count in the counts buffer (`1 << bits` of them).
    pub base: usize,
}

/// Bits per watch group at most.
pub const GROUP_BITS: usize = 12;

/// A key's bits in a state slot: (mask, its bit in `changed`, the key's index).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Mark {
    pub mask: u64,
    pub bit: u64,
    pub key: u32,
}

#[derive(Debug, Clone, Default)]
pub struct Program {
    pub slots: usize,
    pub widths: Vec<u8>,
    pub init: Vec<u64>,
    /// The combinational logic, in evaluation order, guarded.
    pub ops: Vec<Op>,
    pub mems: Vec<Mem>,
    pub mem_words: usize,
    pub mem_init: Vec<u64>,
    /// The main clock's input, its rising and falling edges.
    pub clock: Option<Slot>,
    pub pos: Domain,
    pub neg: Domain,
    /// Drive the main clock's input low and high each cycle (the logic reads it, or a
    /// register uses its falling edge); else it stays 0 and only the rising edge is run.
    pub toggle: bool,
    pub clocks: Vec<Clock>,
    pub asyncs: Vec<Async>,
    pub inputs: Vec<Port>,
    pub outputs: Vec<Port>,
    /// The keys the outputs depend on.
    pub out_mask: u64,
    /// Terms counted by [`crate::Sim::run`]: the cycles in which every (output, bit, level)
    /// of the term held.
    pub watch: Vec<Vec<(usize, u8, bool)>>,
    /// The watch terms' bits in groups of a few: the machine code counts the cycles of each
    /// value of a group's bits (one addition per change of the outputs, whatever the number
    /// of terms), the terms' counts are read from those.
    pub groups: Vec<Group>,
    /// Per watch term: its group, and the value its bits must have there (mask, value).
    pub term_group: Vec<(usize, u64, u64)>,
    /// The bits of the keys that change most cycles: what reads them is never guarded, and
    /// the main clock's edges do not mark them (they set all of them instead).
    pub hot: u64,
    /// Per slot, the keys in it.
    pub marks: Vec<Vec<Mark>>,
    pub keys: usize,
    pub stats: Stats,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Stats {
    pub cells: usize,
    pub ops: usize,
    pub registers: usize,
    pub memories: usize,
    pub guards: usize,
}
