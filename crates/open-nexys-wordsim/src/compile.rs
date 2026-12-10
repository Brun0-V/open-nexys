//! Yosys's word-level netlist (`prep -flatten; memory -nomap`, as JSON) to a [`Program`].

use std::collections::HashMap;

use serde_json::Value;

use crate::program::*;

/// One bit of a connection.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum B {
    Net(u64),
    C(bool),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    State,
    Comb,
    Const,
}

/// Options for [`compile`].
#[derive(Debug, Clone, Default)]
pub struct Options {
    /// The main clock's input port (`None`: the input that clocks the most registers).
    pub clock: Option<String>,
    /// Interpret the program instead of compiling it to machine code.
    pub interpret: bool,
    /// What [`crate::Sim::run`] counts: terms of (output port, bit, level).
    pub watch: Vec<Vec<(String, u8, bool)>>,
}

pub(crate) struct Compiled {
    pub program: Program,
    /// The combinational operations in dependency order (unguarded).
    pub comb: Vec<Op>,
    /// Per key: (slot, mask).
    pub keys: Vec<(Slot, u64)>,
}

struct Cx {
    widths: Vec<u8>,
    init: Vec<u64>,
    kinds: Vec<Kind>,
    src: HashMap<u64, (Slot, u8)>,
    sigs: HashMap<Vec<B>, Slot>,
    consts: HashMap<(u64, u8), Slot>,
    ops: Vec<Op>,
    init_bits: HashMap<u64, bool>,
}

fn err<T>(s: impl Into<String>) -> Result<T, String> {
    Err(s.into())
}

/// A parameter: Yosys writes them as binary strings (or numbers).
fn param(c: &Value, name: &str) -> Option<u64> {
    match c.get("parameters")?.get(name)? {
        Value::Number(n) => n.as_u64(),
        Value::String(s) => Some(bin(s)),
        _ => None,
    }
}

/// A binary string, MSB first, as a value (x and z as 0; bits past 64 dropped).
fn bin(s: &str) -> u64 {
    s.bytes().rev().take(64).enumerate().fold(0, |a, (i, c)| a | ((c == b'1') as u64) << i)
}

fn param_str<'a>(c: &'a Value, name: &str) -> Option<&'a str> {
    c.get("parameters")?.get(name)?.as_str()
}

fn bits_of(v: &Value) -> Result<Vec<B>, String> {
    let arr = v.as_array().ok_or("a connection is not a list of bits")?;
    arr.iter()
        .map(|b| match b {
            Value::Number(n) => n.as_u64().map(B::Net).ok_or_else(|| "bad bit".to_string()),
            Value::String(s) => Ok(B::C(s == "1")),
            _ => err("bad bit"),
        })
        .collect()
}

fn conn(c: &Value, port: &str) -> Result<Vec<B>, String> {
    match c.get("connections").and_then(|cs| cs.get(port)) {
        Some(v) => bits_of(v),
        None => Ok(vec![]),
    }
}

fn width(n: usize, what: &str) -> Result<u8, String> {
    if n > 64 {
        err(format!("{what} is {n} bits wide (the compiled simulator handles up to 64)"))
    } else {
        Ok(n as u8)
    }
}

impl Cx {
    fn new_slot(&mut self, w: u8, kind: Kind, init: u64) -> Slot {
        self.widths.push(w);
        self.init.push(init & mask(w as u32));
        self.kinds.push(kind);
        (self.widths.len() - 1) as Slot
    }

    /// A slot for a cell's output bits (or an input port's).
    fn drive(&mut self, bits: &[B], kind: Kind, what: &str) -> Result<Slot, String> {
        let w = width(bits.len(), what)?;
        let mut init = 0;
        for (i, b) in bits.iter().enumerate() {
            if let B::Net(n) = b {
                if self.init_bits.get(n) == Some(&true) {
                    init |= 1 << i;
                }
            }
        }
        let s = self.new_slot(w, kind, init);
        for (i, b) in bits.iter().enumerate() {
            if let B::Net(n) = b {
                self.src.insert(*n, (s, i as u8));
            }
        }
        self.sigs.insert(bits.to_vec(), s);
        Ok(s)
    }

    fn konst(&mut self, v: u64, w: u8) -> Slot {
        if let Some(&s) = self.consts.get(&(v, w)) {
            return s;
        }
        let s = self.new_slot(w, Kind::Const, v);
        self.consts.insert((v, w), s);
        s
    }

    /// The slot holding these bits (a new concatenation when they are not one slot).
    fn sig(&mut self, bits: &[B]) -> Result<Slot, String> {
        if let Some(&s) = self.sigs.get(bits) {
            return Ok(s);
        }
        let w = width(bits.len(), "a signal")?;
        let mut parts: Vec<Part> = vec![];
        let mut konst = 0u64;
        for (i, b) in bits.iter().enumerate() {
            let (s, off) = match b {
                B::C(v) => {
                    konst |= (*v as u64) << i;
                    continue;
                }
                B::Net(n) => match self.src.get(n) {
                    Some(&x) => x,
                    // Undriven: 0.
                    None => continue,
                },
            };
            if let Some(p) = parts.last_mut() {
                if p.src == s && p.off + p.len == off && p.pos + p.len == i as u8 {
                    p.len += 1;
                    continue;
                }
            }
            parts.push(Part { src: s, off, len: 1, pos: i as u8 });
        }
        let slot = if parts.is_empty() {
            self.konst(konst, w)
        } else if parts.len() == 1
            && konst == 0
            && parts[0].off == 0
            && parts[0].pos == 0
            && parts[0].len == self.widths[parts[0].src as usize]
            && parts[0].len == w
        {
            parts[0].src
        } else {
            let d = self.new_slot(w, Kind::Comb, 0);
            self.ops.push(Op::Concat { d, parts, konst });
            d
        };
        self.sigs.insert(bits.to_vec(), slot);
        Ok(slot)
    }

    fn arg(&mut self, c: &Value, port: &str, signed: bool) -> Result<Arg, String> {
        let bits = conn(c, port)?;
        let slot = self.sig(&bits)?;
        Ok(Arg { slot, w: bits.len() as u8, signed })
    }

    fn ctl(&mut self, c: &Value, port: &str, pol: &str) -> Result<Option<Ctl>, String> {
        let bits = conn(c, port)?;
        if bits.is_empty() {
            return Ok(None);
        }
        let pol = param(c, pol).unwrap_or(1) & 1 == 1;
        // Tied inactive: none.
        if bits[0] == B::C(!pol) {
            return Ok(None);
        }
        Ok(Some(Ctl { slot: self.sig(&bits[..1])?, pol }))
    }
}

/// Where a register's clock comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum Clk {
    Main(bool),
    Other(B, bool),
}

#[derive(Default)]
struct Domains {
    main_pos: Domain,
    main_neg: Domain,
    other: Vec<(B, Domain, Domain)>,
}

impl Domains {
    fn get(&mut self, clk: Clk) -> &mut Domain {
        match clk {
            Clk::Main(true) => &mut self.main_pos,
            Clk::Main(false) => &mut self.main_neg,
            Clk::Other(b, pol) => {
                let i = match self.other.iter().position(|(x, _, _)| *x == b) {
                    Some(i) => i,
                    None => {
                        self.other.push((b, Domain::default(), Domain::default()));
                        self.other.len() - 1
                    }
                };
                let (_, p, n) = &mut self.other[i];
                if pol {
                    p
                } else {
                    n
                }
            }
        }
    }
}

const COMB: &[&str] = &[
    "$not",
    "$neg",
    "$pos",
    "$reduce_and",
    "$reduce_or",
    "$reduce_xor",
    "$reduce_xnor",
    "$reduce_bool",
    "$logic_not",
    "$add",
    "$sub",
    "$mul",
    "$and",
    "$or",
    "$xor",
    "$xnor",
    "$shl",
    "$sshl",
    "$shr",
    "$sshr",
    "$shift",
    "$shiftx",
    "$lt",
    "$le",
    "$gt",
    "$ge",
    "$eq",
    "$ne",
    "$eqx",
    "$nex",
    "$logic_and",
    "$logic_or",
    "$div",
    "$mod",
    "$divfloor",
    "$modfloor",
    "$mux",
    "$pmux",
    "$bmux",
    "$bwmux",
    "$concat",
    "$slice",
];
const FFS: &[&str] = &[
    "$dff", "$dffe", "$adff", "$adffe", "$aldff", "$aldffe", "$sdff", "$sdffe", "$sdffce", "$dffsr",
    "$dffsre",
];
const LATCHES: &[&str] = &["$dlatch", "$adlatch", "$dlatchsr", "$sr"];
const IGNORED: &[&str] =
    &["$scopeinfo", "$assert", "$assume", "$cover", "$check", "$print", "$live", "$fair"];
/// Xilinx buffers: the output is the input.
const BUFFERS: &[&str] = &["BUFG", "BUFGP", "IBUFG", "IBUF", "OBUF", "BUF", "BUFH"];

/// A port's index range: its first index, ascending or not.
fn range(nets: &serde_json::Map<String, Value>, name: &str) -> (i64, bool) {
    let n = nets.get(name);
    let offset = n.and_then(|n| n.get("offset")).and_then(Value::as_i64).unwrap_or(0);
    let upto = n.and_then(|n| n.get("upto")).and_then(Value::as_i64).unwrap_or(0) != 0;
    (offset, upto)
}

pub(crate) fn compile(json: &Value, top: &str, opts: &Options) -> Result<Compiled, String> {
    let modules = json.get("modules").and_then(Value::as_object).ok_or("the netlist has no modules")?;
    let m = modules
        .get(top)
        .or_else(|| modules.values().find(|m| m.pointer("/attributes/top").is_some()))
        .ok_or_else(|| format!("the netlist has no module {top}"))?;
    let empty = serde_json::Map::new();
    let ports = m.get("ports").and_then(Value::as_object).unwrap_or(&empty);
    let cells = m.get("cells").and_then(Value::as_object).unwrap_or(&empty);
    let nets = m.get("netnames").and_then(Value::as_object).unwrap_or(&empty);

    let mut cx = Cx {
        widths: vec![],
        init: vec![],
        kinds: vec![],
        src: HashMap::new(),
        sigs: HashMap::new(),
        consts: HashMap::new(),
        ops: vec![],
        init_bits: HashMap::new(),
    };
    for n in nets.values() {
        if let (Some(bits), Some(init)) =
            (n.get("bits"), n.pointer("/attributes/init").and_then(Value::as_str))
        {
            let bits = bits_of(bits)?;
            for (b, c) in bits.iter().zip(init.bytes().rev()) {
                if let B::Net(id) = b {
                    cx.init_bits.insert(*id, c == b'1');
                }
            }
        }
    }

    // Inputs (an inout port reads as an input).
    let mut inputs = vec![];
    let mut port_list: Vec<(&String, &Value)> = ports.iter().collect();
    port_list.sort_by_key(|(n, _)| n.as_str());
    for (name, p) in &port_list {
        let dir = p.get("direction").and_then(Value::as_str).unwrap_or("");
        if dir == "input" || dir == "inout" {
            let bits = bits_of(p.get("bits").ok_or("port without bits")?)?;
            let slot = cx.drive(&bits, Kind::State, &format!("input {name}"))?;
            let (offset, upto) = range(nets, name);
            inputs.push(Port { name: name.to_string(), slot, w: bits.len() as u8, offset, upto });
        }
    }

    // Every cell's outputs get their slots first, so that any cell can read any other.
    let mut names: Vec<&String> = cells.keys().collect();
    names.sort();
    let mut async_rd: Vec<(String, usize)> = vec![];
    for name in &names {
        let c = &cells[name.as_str()];
        let ty = c.get("type").and_then(Value::as_str).unwrap_or("");
        let what = format!("{ty} {name}");
        if COMB.contains(&ty) {
            cx.drive(&conn(c, "Y")?, Kind::Comb, &what)?;
        } else if FFS.contains(&ty) || LATCHES.contains(&ty) {
            cx.drive(&conn(c, "Q")?, Kind::State, &what)?;
        } else if BUFFERS.contains(&ty) {
            cx.drive(&conn(c, "O")?, Kind::Comb, &what)?;
        } else if ty == "$mem_v2" {
            let n = param(c, "RD_PORTS").unwrap_or(0) as usize;
            let w = param(c, "WIDTH").unwrap_or(0) as usize;
            let en = param(c, "RD_CLK_ENABLE").unwrap_or(0);
            let data = conn(c, "RD_DATA")?;
            for i in 0..n {
                let bits = &data[i * w..(i + 1) * w];
                if en >> i & 1 == 1 {
                    let init = param_str(c, "RD_INIT_VALUE")
                        .map(|s| bin(&s[s.len() - (i + 1) * w..s.len() - i * w]));
                    let s = cx.drive(bits, Kind::State, &what)?;
                    cx.init[s as usize] = init.unwrap_or(0) & mask(w as u32);
                } else {
                    cx.drive(bits, Kind::Comb, &what)?;
                    async_rd.push((name.to_string(), i));
                }
            }
        } else if IGNORED.contains(&ty) {
        } else if ty == "$tribuf" {
            return err(format!("the design has a tristate buffer ({name}) inside it"));
        } else if ty.starts_with('$') {
            return err(format!("the compiled simulator has no model of {ty}"));
        } else {
            return err(format!("the compiled simulator has no model of the primitive {ty}"));
        }
    }

    // The main clock.
    let clk_bits: Vec<B> = names
        .iter()
        .map(|n| &cells[n.as_str()])
        .filter(|c| FFS.contains(&c.get("type").and_then(Value::as_str).unwrap_or("")))
        .filter_map(|c| conn(c, "CLK").ok()?.first().copied())
        .collect();
    let main_bit = match &opts.clock {
        Some(name) => ports
            .get(name)
            .and_then(|p| p.get("bits"))
            .and_then(|b| bits_of(b).ok())
            .and_then(|b| b.first().copied()),
        None => {
            let mut count: HashMap<B, usize> = HashMap::new();
            for b in &clk_bits {
                let is_input =
                    |n: &u64| cx.src.get(n).is_some_and(|(s, _)| inputs.iter().any(|p| p.slot == *s));
                if matches!(b, B::Net(n) if is_input(n)) {
                    *count.entry(*b).or_default() += 1;
                }
            }
            count.into_iter().max_by_key(|(_, n)| *n).map(|(b, _)| b)
        }
    };
    let clk_of = |b: B, pol: bool| if Some(b) == main_bit { Clk::Main(pol) } else { Clk::Other(b, pol) };

    let mut doms = Domains::default();
    let mut asyncs: Vec<(Slot, u8, AsyncKind)> = vec![];
    let mut mems: Vec<Mem> = vec![];
    let mut mem_init: Vec<u64> = vec![];
    let mut registers = 0;
    for name in &names {
        let c = &cells[name.as_str()];
        let ty = c.get("type").and_then(Value::as_str).unwrap_or("");
        let wp = |p: &str| param(c, p).unwrap_or(0);
        let signed = |p: &str| param(c, p).unwrap_or(0) & 1 == 1;
        if COMB.contains(&ty) {
            let ybits = conn(c, "Y")?;
            let d = cx.sig(&ybits)?;
            let w = ybits.len() as u8;
            let un = |op| -> Option<Un> { Some(op) };
            let unop = match ty {
                "$not" => un(Un::Not),
                "$neg" => un(Un::Neg),
                "$pos" => un(Un::Pos),
                "$reduce_and" => un(Un::RedAnd),
                "$reduce_or" | "$reduce_bool" => un(Un::RedOr),
                "$reduce_xor" => un(Un::RedXor),
                "$reduce_xnor" => un(Un::RedXnor),
                "$logic_not" => un(Un::LogicNot),
                _ => None,
            };
            if let Some(op) = unop {
                let a = cx.arg(c, "A", signed("A_SIGNED"))?;
                cx.ops.push(Op::Un { d, op, a, w });
                continue;
            }
            let binop = match ty {
                "$add" => Some(Bin::Add),
                "$sub" => Some(Bin::Sub),
                "$mul" => Some(Bin::Mul),
                "$and" => Some(Bin::And),
                "$or" => Some(Bin::Or),
                "$xor" => Some(Bin::Xor),
                "$xnor" => Some(Bin::Xnor),
                "$shl" | "$sshl" => Some(Bin::Shl),
                "$shr" => Some(Bin::Shr),
                "$sshr" => Some(Bin::Sshr),
                "$shift" | "$shiftx" => Some(Bin::Shift),
                "$lt" => Some(Bin::Lt),
                "$le" => Some(Bin::Le),
                "$gt" => Some(Bin::Gt),
                "$ge" => Some(Bin::Ge),
                "$eq" | "$eqx" => Some(Bin::Eq),
                "$ne" | "$nex" => Some(Bin::Ne),
                "$logic_and" => Some(Bin::LogicAnd),
                "$logic_or" => Some(Bin::LogicOr),
                "$div" => Some(Bin::Div),
                "$mod" => Some(Bin::Mod),
                "$divfloor" => Some(Bin::DivFloor),
                "$modfloor" => Some(Bin::ModFloor),
                _ => None,
            };
            if let Some(op) = binop {
                // Signed only when both are (shifts: A alone; $shift: B alone).
                let both = signed("A_SIGNED") && signed("B_SIGNED");
                let (sa, sb) = match op {
                    Bin::Shl | Bin::Shr | Bin::Sshr => (signed("A_SIGNED"), false),
                    Bin::Shift => (signed("A_SIGNED"), signed("B_SIGNED")),
                    _ => (both, both),
                };
                let a = cx.arg(c, "A", sa)?;
                let b = cx.arg(c, "B", sb)?;
                let xw = a.w.max(w);
                cx.ops.push(Op::Bin { d, op, a, b, w, xw });
                continue;
            }
            match ty {
                "$mux" | "$bwmux" => {
                    let a = cx.sig(&conn(c, "A")?)?;
                    let b = cx.sig(&conn(c, "B")?)?;
                    let s = cx.sig(&conn(c, "S")?)?;
                    cx.ops.push(if ty == "$mux" { Op::Mux { d, a, b, s } } else { Op::BwMux { d, a, b, s } });
                }
                "$pmux" => {
                    let (abits, bbits, sbits) = (conn(c, "A")?, conn(c, "B")?, conn(c, "S")?);
                    let n = abits.len();
                    let mut cur = cx.sig(&abits)?;
                    for (i, sb) in sbits.iter().enumerate() {
                        let b = cx.sig(&bbits[i * n..(i + 1) * n])?;
                        let s = cx.sig(&[*sb])?;
                        let t = if i + 1 == sbits.len() { d } else { cx.new_slot(w, Kind::Comb, 0) };
                        cx.ops.push(Op::Mux { d: t, a: cur, b, s });
                        cur = t;
                    }
                    if sbits.is_empty() {
                        cx.ops.push(Op::Un { d, op: Un::Pos, a: Arg { slot: cur, w, signed: false }, w });
                    }
                }
                "$bmux" => {
                    // A holds 2^|S| words of |Y| bits: a tree of muxes, S's low bit first.
                    let (abits, sbits) = (conn(c, "A")?, conn(c, "S")?);
                    let n = w as usize;
                    let mut level = vec![];
                    for word in abits.chunks(n) {
                        level.push(cx.sig(word)?);
                    }
                    for (k, sb) in sbits.iter().enumerate() {
                        let s = cx.sig(&[*sb])?;
                        let mut next = vec![];
                        for pair in level.chunks(2) {
                            let t = if k + 1 == sbits.len() { d } else { cx.new_slot(w, Kind::Comb, 0) };
                            cx.ops.push(Op::Mux { d: t, a: pair[0], b: pair[1], s });
                            next.push(t);
                        }
                        level = next;
                    }
                    if sbits.is_empty() {
                        let a = Arg { slot: level[0], w, signed: false };
                        cx.ops.push(Op::Un { d, op: Un::Pos, a, w });
                    }
                }
                "$concat" => {
                    let mut bits = conn(c, "A")?;
                    bits.extend(conn(c, "B")?);
                    let a = cx.sig(&bits)?;
                    cx.ops.push(Op::Un { d, op: Un::Pos, a: Arg { slot: a, w, signed: false }, w });
                }
                "$slice" => {
                    let off = wp("OFFSET") as usize;
                    let bits = conn(c, "A")?;
                    let a = cx.sig(&bits[off..off + w as usize])?;
                    cx.ops.push(Op::Un { d, op: Un::Pos, a: Arg { slot: a, w, signed: false }, w });
                }
                _ => unreachable!(),
            }
        } else if BUFFERS.contains(&ty) {
            let o = conn(c, "O")?;
            let d = cx.sig(&o)?;
            let a = cx.sig(&conn(c, "I")?)?;
            let w = o.len() as u8;
            cx.ops.push(Op::Un { d, op: Un::Pos, a: Arg { slot: a, w, signed: false }, w });
        } else if FFS.contains(&ty) || LATCHES.contains(&ty) {
            registers += 1;
            let qbits = conn(c, "Q")?;
            let q = cx.sig(&qbits)?;
            let w = qbits.len() as u8;
            let d = cx.sig(&conn(c, "D")?)?;
            let en = cx.ctl(c, "EN", "EN_POLARITY")?;
            let arst = cx.ctl(c, "ARST", "ARST_POLARITY")?.map(|a| (a, wp("ARST_VALUE")));
            let srst = cx.ctl(c, "SRST", "SRST_POLARITY")?.map(|a| (a, wp("SRST_VALUE")));
            let aload = match cx.ctl(c, "ALOAD", "ALOAD_POLARITY")? {
                Some(a) => Some((a, cx.sig(&conn(c, "AD")?)?)),
                None => None,
            };
            let vec_ctl = |cx: &mut Cx, port: &str, pol: &str| -> Result<Option<(Slot, bool)>, String> {
                let bits = conn(c, port)?;
                if bits.is_empty() {
                    return Ok(None);
                }
                let pol = param(c, pol).unwrap_or(1) & 1 == 1;
                if bits.iter().all(|b| *b == B::C(!pol)) {
                    return Ok(None);
                }
                Ok(Some((cx.sig(&bits)?, pol)))
            };
            let set = vec_ctl(&mut cx, "SET", "SET_POLARITY")?;
            let clr = vec_ctl(&mut cx, "CLR", "CLR_POLARITY")?;
            if LATCHES.contains(&ty) {
                if let Some(en) = en {
                    asyncs.push((q, w, AsyncKind::Latch { en, d }));
                }
            } else {
                let clk = *conn(c, "CLK")?.first().ok_or("a register without a clock")?;
                let pol = param(c, "CLK_POLARITY").unwrap_or(1) & 1 == 1;
                let ff = Ff {
                    q,
                    w,
                    d,
                    en,
                    srst,
                    ce_over_srst: ty == "$sdffce",
                    arst,
                    aload,
                    set,
                    clr,
                    deps: u64::MAX,
                };
                // A register clocked by a constant never changes.
                if !matches!(clk, B::C(_)) {
                    doms.get(clk_of(clk, pol)).ffs.push(ff);
                }
            }
            if let Some((ctl, val)) = arst {
                asyncs.push((q, w, AsyncKind::Arst { ctl, val }));
            }
            if let Some((ctl, ad)) = aload {
                asyncs.push((q, w, AsyncKind::Aload { ctl, ad }));
            }
            if set.is_some() || clr.is_some() {
                let off = cx.konst(0, w);
                asyncs.push((
                    q,
                    w,
                    AsyncKind::Sr { set: set.unwrap_or((off, true)), clr: clr.unwrap_or((off, true)) },
                ));
            }
        } else if ty == "$mem_v2" {
            let size = wp("SIZE") as usize;
            let w = width(wp("WIDTH") as usize, &format!("memory {name}"))?;
            let abits = wp("ABITS") as usize;
            if wp("RD_WIDE_CONTINUATION") != 0 || wp("WR_WIDE_CONTINUATION") != 0 {
                return err(format!("memory {name} has wide ports"));
            }
            if size > 1 << 22 {
                return err(format!("memory {name} is too large"));
            }
            let idx = mems.len() as u32;
            let base = mem_init.len();
            let init = param_str(c, "INIT").unwrap_or("");
            let ib = init.as_bytes();
            for k in 0..size {
                let mut word = 0u64;
                for b in 0..w as usize {
                    let bit = k * w as usize + b;
                    if bit < ib.len() && ib[ib.len() - 1 - bit] == b'1' {
                        word |= 1 << b;
                    }
                }
                mem_init.push(word);
            }
            let offset = param(c, "OFFSET").unwrap_or(0) as i64;
            mems.push(Mem { base, size, offset, w, bit: 0, key: 0 });
            let nwr = wp("WR_PORTS") as usize;
            let (wclk, wen, waddr, wdata) =
                (conn(c, "WR_CLK")?, conn(c, "WR_EN")?, conn(c, "WR_ADDR")?, conn(c, "WR_DATA")?);
            let wpol = wp("WR_CLK_POLARITY");
            // (domain, index in it) of each write port
            let mut wr_at: Vec<Option<(Clk, usize)>> = vec![];
            for j in 0..nwr {
                if wp("WR_CLK_ENABLE") >> j & 1 == 0 {
                    return err(format!("memory {name} has an asynchronous write port"));
                }
                let clk = wclk[j];
                if matches!(clk, B::C(_)) {
                    wr_at.push(None);
                    continue;
                }
                let port = WrPort {
                    mem: idx,
                    addr: cx.sig(&waddr[j * abits..(j + 1) * abits])?,
                    data: cx.sig(&wdata[j * w as usize..(j + 1) * w as usize])?,
                    en: cx.sig(&wen[j * w as usize..(j + 1) * w as usize])?,
                };
                let k = clk_of(clk, wpol >> j & 1 == 1);
                let dom = doms.get(k);
                dom.wrs.push(port);
                wr_at.push(Some((k, dom.wrs.len() - 1)));
            }
            let nrd = wp("RD_PORTS") as usize;
            let (rclk, ren, raddr, rdata, rsrst, rarst) = (
                conn(c, "RD_CLK")?,
                conn(c, "RD_EN")?,
                conn(c, "RD_ADDR")?,
                conn(c, "RD_DATA")?,
                conn(c, "RD_SRST")?,
                conn(c, "RD_ARST")?,
            );
            let srst_vals = param_str(c, "RD_SRST_VALUE").unwrap_or("").to_string();
            for i in 0..nrd {
                let addr = cx.sig(&raddr[i * abits..(i + 1) * abits])?;
                let q = cx.sig(&rdata[i * w as usize..(i + 1) * w as usize])?;
                if wp("RD_CLK_ENABLE") >> i & 1 == 0 {
                    cx.ops.push(Op::MemRd { d: q, mem: idx, addr });
                    continue;
                }
                if rarst.get(i).is_some_and(|b| *b != B::C(false)) {
                    return err(format!("memory {name} has a read port with an asynchronous reset"));
                }
                let en = match ren[i] {
                    B::C(true) => None,
                    b => Some(Ctl { slot: cx.sig(&[b])?, pol: true }),
                };
                let srst = match rsrst[i] {
                    B::C(false) => None,
                    b => {
                        let n = srst_vals.len();
                        let v = if n >= (i + 1) * w as usize {
                            bin(&srst_vals[n - (i + 1) * w as usize..n - i * w as usize])
                        } else {
                            0
                        };
                        Some((Ctl { slot: cx.sig(&[b])?, pol: true }, v))
                    }
                };
                let k = clk_of(rclk[i], wp("RD_CLK_POLARITY") >> i & 1 == 1);
                let transparent = (0..nwr)
                    .filter(|&j| wp("RD_TRANSPARENCY_MASK") >> (i * nwr + j) & 1 == 1)
                    .filter_map(|j| wr_at[j].filter(|(kk, _)| *kk == k).map(|(_, at)| at))
                    .collect();
                let port = RdPort {
                    mem: idx,
                    addr,
                    q,
                    en,
                    srst,
                    ce_over_srst: wp("RD_CE_OVER_SRST") & 1 == 1,
                    transparent,
                };
                if !matches!(rclk[i], B::C(_)) {
                    doms.get(k).rds.push(port);
                }
            }
        }
    }
    let _ = async_rd;

    let mut outputs = vec![];
    for (name, p) in &port_list {
        if p.get("direction").and_then(Value::as_str) == Some("output") {
            let bits = bits_of(p.get("bits").ok_or("port without bits")?)?;
            let slot = cx.sig(&bits)?;
            let (offset, upto) = range(nets, name);
            outputs.push(Port {
                name: name.to_string(),
                slot,
                w: width(bits.len(), &format!("output {name}"))?,
                offset,
                upto,
            });
        }
    }
    let clock = match main_bit {
        Some(b) => Some(cx.sig(&[b])?),
        None => None,
    };
    let mut clocks = vec![];
    for (b, pos, neg) in doms.other {
        let slot = cx.sig(&[b])?;
        let prev = cx.new_slot(1, Kind::State, 0);
        clocks.push(Clock { slot, prev, pos, neg, mask: 0 });
    }

    // ---- order: every operation after those it reads
    let n = cx.widths.len();
    let mut writer: Vec<Option<usize>> = vec![None; n];
    for (i, op) in cx.ops.iter().enumerate() {
        if let Some(d) = op.dest() {
            writer[d as usize] = Some(i);
        }
    }
    let mut order = Vec::with_capacity(cx.ops.len());
    let mut mark = vec![0u8; cx.ops.len()];
    for root in 0..cx.ops.len() {
        if mark[root] != 0 {
            continue;
        }
        let mut stack = vec![(root, false)];
        while let Some((i, done)) = stack.pop() {
            if done {
                mark[i] = 2;
                order.push(i);
                continue;
            }
            match mark[i] {
                2 => continue,
                1 => return err("the design has a combinational loop"),
                _ => {}
            }
            mark[i] = 1;
            stack.push((i, true));
            for r in cx.ops[i].reads() {
                if let Some(j) = writer[r as usize] {
                    match mark[j] {
                        0 => stack.push((j, false)),
                        1 => return err("the design has a combinational loop"),
                        _ => {}
                    }
                }
            }
        }
    }
    let comb: Vec<Op> = order.into_iter().map(|i| cx.ops[i].clone()).collect();

    // ---- keys: the bits of the state slots the logic reads
    let mut keys: Vec<(Slot, u64)> = vec![];
    let mut key_at: HashMap<(Slot, u64), u32> = HashMap::new();
    let mut key = |s: Slot, m: u64, kinds: &[Kind]| {
        if kinds[s as usize] == Kind::State {
            key_at.entry((s, m)).or_insert_with(|| {
                keys.push((s, m));
                (keys.len() - 1) as u32
            });
        }
    };
    for op in &comb {
        match op {
            Op::Concat { parts, .. } => {
                for p in parts {
                    key(p.src, mask(p.len as u32) << p.off, &cx.kinds);
                }
            }
            op => {
                for r in op.reads() {
                    key(r, mask(cx.widths[r as usize] as u32), &cx.kinds);
                }
            }
        }
    }
    let mut extra: Vec<Slot> = outputs.iter().map(|p| p.slot).collect();
    for c in &clocks {
        extra.push(c.slot);
    }
    for (_, _, k) in &asyncs {
        match k {
            AsyncKind::Arst { ctl, .. } => extra.push(ctl.slot),
            AsyncKind::Aload { ctl, ad } => extra.extend([ctl.slot, *ad]),
            AsyncKind::Sr { set, clr } => extra.extend([set.0, clr.0]),
            AsyncKind::Latch { en, d } => extra.extend([en.slot, *d]),
        }
    }
    // What the main clock's registers read directly (an input, another register): its
    // changes say when they are no longer quiet ([`Ff::deps`]).
    for ff in doms.main_pos.ffs.iter().chain(&doms.main_neg.ffs) {
        extra.push(ff.d);
        extra.extend(ff.en.map(|c| c.slot));
        extra.extend(ff.srst.map(|(c, _)| c.slot));
        extra.extend(ff.arst.map(|(c, _)| c.slot));
        if let Some((c, ad)) = ff.aload {
            extra.extend([c.slot, ad]);
        }
        extra.extend(ff.set.map(|x| x.0));
        extra.extend(ff.clr.map(|x| x.0));
    }
    for s in extra {
        key(s, mask(cx.widths[s as usize] as u32), &cx.kinds);
    }
    for m in mems.iter_mut() {
        keys.push((u32::MAX, 0));
        m.key = (keys.len() - 1) as u32;
    }

    let program = Program {
        slots: n,
        widths: cx.widths,
        init: cx.init,
        ops: vec![],
        mems,
        mem_words: mem_init.len(),
        mem_init,
        clock,
        toggle: false,
        pos: doms.main_pos,
        neg: doms.main_neg,
        clocks,
        asyncs: asyncs.into_iter().map(|(q, w, kind)| Async { q, w, kind, mask: 0 }).collect(),
        inputs,
        outputs,
        out_mask: 0,
        marks: vec![vec![]; n],
        watch: vec![],
        groups: vec![],
        term_group: vec![],
        hot: 0,
        keys: keys.len(),
        stats: Stats { cells: cells.len(), ops: comb.len(), registers, memories: 0, guards: 0 },
    };
    let mut c = Compiled { program, comb, keys };
    for term in &opts.watch {
        let mut t = vec![];
        for (name, bit, level) in term {
            let o = c
                .program
                .outputs
                .iter()
                .position(|p| p.name == *name)
                .ok_or_else(|| format!("no output {name}"))?;
            if *bit >= c.program.outputs[o].w {
                return err(format!("output {name} has no bit {bit}"));
            }
            t.push((o, *bit, *level));
        }
        c.program.watch.push(t);
    }
    group_watch(&mut c.program);
    c.program.stats.memories = c.program.mems.len();
    c.program.toggle = c.program.clock.is_some_and(|clk| {
        !c.program.neg.is_empty()
            || c.comb.iter().any(|op| op.reads().contains(&clk))
            || c.program.outputs.iter().any(|p| p.slot == clk)
            || c.program.clocks.iter().any(|k| k.slot == clk)
    });
    Ok(c)
}

/// Put the watch terms' bits in groups of at most [`GROUP_BITS`], each term's in one.
fn group_watch(p: &mut Program) {
    let mut sets: Vec<Vec<(usize, u8)>> = vec![];
    let mut of_term = vec![];
    for term in &p.watch {
        let mut bits: Vec<(usize, u8)> = term.iter().map(|&(o, b, _)| (o, b)).collect();
        bits.sort_unstable();
        bits.dedup();
        let fits = |s: &Vec<(usize, u8)>| {
            let extra = bits.iter().filter(|b| !s.contains(b)).count();
            s.len() + extra <= GROUP_BITS
        };
        let g = match sets.iter().position(fits) {
            Some(g) => g,
            None => {
                sets.push(vec![]);
                sets.len() - 1
            }
        };
        for b in bits {
            if !sets[g].contains(&b) {
                sets[g].push(b);
            }
        }
        of_term.push(g);
    }
    let mut base = 0;
    p.groups = sets
        .iter_mut()
        .map(|s| {
            s.sort_unstable();
            // Consecutive bits of an output in one run.
            let mut runs: Vec<(usize, u8, u8, u8)> = vec![];
            for (pos, &(o, b)) in s.iter().enumerate() {
                match runs.last_mut() {
                    Some(r) if r.0 == o && r.1 + r.2 == b => r.2 += 1,
                    _ => runs.push((o, b, 1, pos as u8)),
                }
            }
            let g = Group { runs, bits: s.len() as u8, base };
            base += 1 << s.len();
            g
        })
        .collect();
    p.term_group = p
        .watch
        .iter()
        .zip(&of_term)
        .map(|(term, &g)| {
            let (mut m, mut v) = (0, 0);
            for &(o, b, level) in term {
                let pos = sets[g].iter().position(|&x| x == (o, b)).unwrap();
                m |= 1 << pos;
                v |= (level as u64) << pos;
            }
            (g, m, v)
        })
        .collect();
}

impl Program {
    /// The size of the group counts buffer.
    pub fn group_counts(&self) -> usize {
        self.groups.iter().map(|g| 1usize << g.bits).sum()
    }
}

impl Compiled {
    /// Give each key its bit (`bits[k]`, a single bit) and build the guarded program.
    /// `hot`: the bits of keys that change most cycles: what reads them is never guarded.
    pub fn assign(&mut self, bits: &[u64], hot: u64) {
        let p = &mut self.program;
        let n = p.slots;
        let mut key_at: HashMap<(Slot, u64), u32> = HashMap::new();
        for (i, k) in self.keys.iter().enumerate() {
            key_at.insert(*k, i as u32);
        }
        for m in p.marks.iter_mut() {
            m.clear();
        }
        for (i, &(s, m)) in self.keys.iter().enumerate() {
            if s != u32::MAX {
                p.marks[s as usize].push(Mark { mask: m, bit: bits[i], key: i as u32 });
            }
        }
        for m in p.mems.iter_mut() {
            m.bit = bits[m.key as usize];
        }
        // Each slot's mask: the keys it depends on.
        let mut smask = vec![0u64; n];
        for (s, marks) in p.marks.iter().enumerate() {
            smask[s] = marks.iter().fold(0, |a, m| a | m.bit);
        }
        let full = |s: Slot, smask: &[u64]| -> u64 {
            let w = mask(p.widths[s as usize] as u32);
            match key_at.get(&(s, w)) {
                Some(&k) => bits[k as usize],
                None => smask[s as usize],
            }
        };
        let is_state = |s: Slot| !p.marks[s as usize].is_empty();
        let mut opmask = vec![0u64; self.comb.len()];
        for (i, op) in self.comb.iter().enumerate() {
            let mut m = 0;
            match op {
                Op::Concat { parts, .. } => {
                    for q in parts {
                        let pm = mask(q.len as u32) << q.off;
                        m |= match key_at.get(&(q.src, pm)) {
                            Some(&k) if is_state(q.src) => bits[k as usize],
                            _ => smask[q.src as usize],
                        };
                    }
                }
                op => {
                    for r in op.reads() {
                        m |= if is_state(r) { full(r, &smask) } else { smask[r as usize] };
                    }
                    if let Op::MemRd { mem, .. } = op {
                        m |= p.mems[*mem as usize].bit;
                    }
                }
            }
            if m & hot != 0 {
                m = u64::MAX;
            }
            opmask[i] = m;
            if let Some(d) = op.dest() {
                smask[d as usize] = m;
            }
        }
        let sm = |s: Slot| if is_state(s) { full(s, &smask) } else { smask[s as usize] };
        p.out_mask = p.outputs.iter().fold(0, |a, o| a | sm(o.slot));
        for c in p.clocks.iter_mut() {
            c.mask = sm(c.slot);
        }
        p.hot = hot;
        // Each main-clock register's keys: what its next value is made of.
        let ctl = |c: &Option<Ctl>| c.map_or(0, |c| sm(c.slot));
        let deps = |ff: &Ff| {
            let m = sm(ff.d)
                | ctl(&ff.en)
                | ctl(&ff.srst.map(|x| x.0))
                | ctl(&ff.arst.map(|x| x.0))
                | ff.aload.map_or(0, |(c, ad)| sm(c.slot) | sm(ad))
                | ff.set.map_or(0, |x| sm(x.0))
                | ff.clr.map_or(0, |x| sm(x.0));
            // Reading nothing that changes (a constant): its first edge still loads it.
            if m & hot != 0 || m == 0 {
                u64::MAX
            } else {
                m
            }
        };
        for dom in [&mut p.pos, &mut p.neg] {
            for i in 0..dom.ffs.len() {
                dom.ffs[i].deps = deps(&dom.ffs[i]);
            }
        }
        for a in p.asyncs.iter_mut() {
            a.mask = match &a.kind {
                AsyncKind::Arst { ctl, .. } => sm(ctl.slot),
                AsyncKind::Aload { ctl, ad } => sm(ctl.slot) | sm(*ad),
                AsyncKind::Sr { set, clr } => sm(set.0) | sm(clr.0),
                AsyncKind::Latch { en, d } => sm(en.slot) | sm(*d),
            };
        }

        // Order: dependencies first, then the same mask as the last one where possible, so
        // that the guarded segments are long.
        let mut writer: HashMap<Slot, usize> = HashMap::new();
        for (i, op) in self.comb.iter().enumerate() {
            if let Some(d) = op.dest() {
                writer.insert(d, i);
            }
        }
        let m = self.comb.len();
        let mut left = vec![0usize; m];
        let mut users: Vec<Vec<usize>> = vec![vec![]; m];
        for (i, op) in self.comb.iter().enumerate() {
            let mut deps: Vec<usize> = op.reads().iter().filter_map(|r| writer.get(r).copied()).collect();
            deps.sort_unstable();
            deps.dedup();
            left[i] = deps.len();
            for d in deps {
                users[d].push(i);
            }
        }
        // Ready operations per mask, in their first order.
        let mut ready: std::collections::BTreeMap<u64, std::collections::BTreeSet<usize>> =
            Default::default();
        for i in 0..m {
            if left[i] == 0 {
                ready.entry(opmask[i]).or_default().insert(i);
            }
        }
        let mut ops = Vec::with_capacity(m * 2);
        let mut seg_start: Option<usize> = None;
        let mut last: Option<u64> = None;
        let mut done = 0;
        while done < m {
            let pick_mask = match last {
                Some(l) if ready.get(&l).is_some_and(|s| !s.is_empty()) => l,
                _ => {
                    // The mask whose first ready operation is earliest.
                    *ready
                        .iter()
                        .filter(|(_, s)| !s.is_empty())
                        .min_by_key(|(_, s)| *s.iter().next().unwrap())
                        .unwrap()
                        .0
                }
            };
            let set = ready.get_mut(&pick_mask).unwrap();
            let i = *set.iter().next().unwrap();
            set.remove(&i);
            if last != Some(pick_mask) {
                if let Some(s) = seg_start {
                    let end = ops.len() as u32;
                    if let Op::Guard { end: e, .. } = &mut ops[s] {
                        *e = end;
                    }
                }
                seg_start = Some(ops.len());
                ops.push(Op::Guard { mask: pick_mask, end: 0 });
                last = Some(pick_mask);
            }
            ops.push(self.comb[i].clone());
            done += 1;
            for &u in &users[i] {
                left[u] -= 1;
                if left[u] == 0 {
                    ready.entry(opmask[u]).or_default().insert(u);
                }
            }
        }
        if let Some(s) = seg_start {
            let end = ops.len() as u32;
            if let Op::Guard { end: e, .. } = &mut ops[s] {
                *e = end;
            }
        }
        p.stats.guards = ops.iter().filter(|o| matches!(o, Op::Guard { .. })).count();
        p.ops = ops;
    }
}
