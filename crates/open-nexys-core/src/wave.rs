//! Waveforms for the built-in viewer: a simulation's `.ghw` (or any `.vcd`/`.fst`) read with
//! [wellen](https://github.com/ekiwi/wellen), the library behind Surfer.
//!
//! All times are in femtoseconds. Signals are read from the file only when first shown
//! ([`Wave::load`]); [`Wave::segments`] then gives what to draw between two times, merging
//! changes closer together than a pixel so a fast clock over a long run stays cheap.

use std::path::Path;

use wellen::{simple, ScopeType, SignalRef, SignalValueRef, VarType};

/// A scope in the design: an instance, a process, a record, an array or a package.
#[derive(Debug, Clone)]
pub struct Scope {
    pub name: String,
    /// Dotted path from the top, e.g. `tb.uut`.
    pub path: String,
    pub kind: ScopeKind,
    pub scopes: Vec<usize>,
    pub signals: Vec<usize>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScopeKind {
    /// An entity/architecture or a Verilog module.
    Design,
    Process,
    Package,
    /// A record or an array: one signal split into fields or elements.
    Composite,
    Other,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SignalKind {
    /// `std_logic`, `bit` or a Verilog wire of width 1.
    Bit,
    /// `std_logic_vector`, `unsigned`, ...
    Vector,
    /// An enumeration: a state type, `boolean`, `character`.
    Enum,
    Integer,
    Real,
    Text,
}

#[derive(Debug, Clone)]
pub struct Signal {
    pub name: String,
    /// Dotted path from the top, e.g. `tb.uut.count`.
    pub path: String,
    pub kind: SignalKind,
    /// Bits; 0 for reals and strings.
    pub width: u32,
    /// Declared range of a vector, e.g. `(7, 0)`.
    pub range: Option<(i64, i64)>,
    /// The VHDL type, e.g. `unsigned` or `state_t`.
    pub type_name: Option<String>,
    /// Enumeration literals by their bit encoding.
    labels: Vec<(String, String)>,
    sref: SignalRef,
}

/// How to show a multi-bit value.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Radix {
    #[default]
    Hex,
    Binary,
    Unsigned,
    Signed,
}

impl Radix {
    pub const ALL: [Radix; 4] = [Radix::Hex, Radix::Binary, Radix::Unsigned, Radix::Signed];

    pub fn label(self) -> &'static str {
        match self {
            Radix::Hex => "Hexadecimal",
            Radix::Binary => "Binary",
            Radix::Unsigned => "Unsigned decimal",
            Radix::Signed => "Signed decimal",
        }
    }
}

/// What a value looks like, for colouring it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Level {
    /// A single bit at `0`/`L`.
    Low,
    /// A single bit at `1`/`H`.
    High,
    /// High impedance (`Z`), the whole value.
    HighZ,
    /// `U`, `X`, `W` or `-` in some bit.
    Unknown,
    /// Any other value of a multi-bit signal.
    Data,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Shown {
    pub text: String,
    pub level: Level,
}

/// A stretch of time with one value, or (`value: None`) with too many changes to draw.
#[derive(Debug, Clone, PartialEq)]
pub struct Segment {
    pub start: u64,
    pub end: u64,
    pub value: Option<Shown>,
}

pub struct Wave {
    inner: simple::Waveform,
    /// Time of each time-table entry, in fs, when the file counts in another unit. (GHDL's
    /// is fs already: no second copy of a table with an entry for every clock edge.)
    scaled: Option<Vec<u64>>,
    pub scopes: Vec<Scope>,
    /// Top-level scopes.
    pub roots: Vec<usize>,
    pub signals: Vec<Signal>,
    /// Time of the last change, in fs.
    pub end: u64,
}

impl std::fmt::Debug for Wave {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Wave({} signals, end {})", self.signals.len(), format_time(self.end))
    }
}

fn scope_kind(t: ScopeType) -> ScopeKind {
    match t {
        ScopeType::Module | ScopeType::VhdlArchitecture | ScopeType::Interface | ScopeType::Program => {
            ScopeKind::Design
        }
        ScopeType::VhdlProcess => ScopeKind::Process,
        ScopeType::VhdlPackage | ScopeType::Package => ScopeKind::Package,
        ScopeType::VhdlRecord | ScopeType::VhdlArray | ScopeType::Struct | ScopeType::SvArray => {
            ScopeKind::Composite
        }
        _ => ScopeKind::Other,
    }
}

/// Whether opening `path` would take more memory than this computer has free (`Some`: why,
/// for the user). A `.ghw` or `.vcd` is read whole; swapping one in can freeze the computer.
pub fn too_big(path: &Path) -> Option<String> {
    // An .fst's signals stay in the file until they are shown.
    if path.extension().is_some_and(|e| e.eq_ignore_ascii_case("fst")) {
        return None;
    }
    does_not_fit(std::fs::metadata(path).ok()?.len(), free_memory()?)
}

/// Reading a 990 MB `.ghw` was past 1.7 GB and still growing: count on twice the file.
fn does_not_fit(file: u64, free: u64) -> Option<String> {
    let need = file.saturating_mul(2);
    let mb = |b: u64| b.div_ceil(1_000_000);
    (need > free).then(|| {
        format!(
            "the waveform is {} MB and opening it takes about {} MB of memory; {} MB is free",
            mb(file),
            mb(need),
            free / 1_000_000
        )
    })
}

/// Memory programs can still take without swapping, in bytes; `None` where unknown.
fn free_memory() -> Option<u64> {
    #[cfg(target_os = "linux")]
    {
        let info = std::fs::read_to_string("/proc/meminfo").ok()?;
        let line = info.lines().find_map(|l| l.strip_prefix("MemAvailable:"))?;
        Some(line.trim().trim_end_matches("kB").trim().parse::<u64>().ok()? * 1024)
    }
    #[cfg(windows)]
    {
        use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
        // SAFETY: a plain structure of integers; the call fills it, given its size.
        let mut m: MEMORYSTATUSEX = unsafe { std::mem::zeroed() };
        m.dwLength = std::mem::size_of::<MEMORYSTATUSEX>() as u32;
        (unsafe { GlobalMemoryStatusEx(&mut m) } != 0).then_some(m.ullAvailPhys)
    }
    #[cfg(not(any(target_os = "linux", windows)))]
    None
}

impl Wave {
    /// Read a `.ghw`, `.vcd` or `.fst` file (its signal tree and time table).
    pub fn open(path: &Path) -> Result<Wave, String> {
        let inner = simple::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
        let h = inner.hierarchy();
        let fs_per_tick = h
            .timescale()
            .and_then(|t| t.unit.to_exponent().map(|e| t.factor as f64 * 10f64.powi(e as i32 + 15)))
            .unwrap_or(1.0);
        let scaled: Option<Vec<u64>> = (fs_per_tick != 1.0)
            .then(|| inner.time_table().iter().map(|&t| (t as f64 * fs_per_tick).round() as u64).collect());

        let mut scopes = Vec::new();
        let mut signals = Vec::new();
        let mut roots = Vec::new();
        // Depth-first, so a scope's index is known before its children are added.
        fn walk(
            h: &wellen::Hierarchy,
            s: wellen::ScopeRef,
            scopes: &mut Vec<Scope>,
            signals: &mut Vec<Signal>,
        ) -> usize {
            let sc = &h[s];
            let index = scopes.len();
            scopes.push(Scope {
                name: sc.name(h).to_string(),
                path: sc.full_name(h),
                kind: scope_kind(sc.scope_type()),
                scopes: Vec::new(),
                signals: Vec::new(),
            });
            for v in sc.vars(h) {
                let var = &h[v];
                let width = var.length(h).unwrap_or(0);
                let labels: Vec<(String, String)> = var
                    .enum_type(h)
                    .map(|(_, l)| l.into_iter().map(|(b, n)| (b.to_string(), n.to_string())).collect())
                    .unwrap_or_default();
                let kind = if !labels.is_empty() {
                    SignalKind::Enum
                } else if var.is_real(h) {
                    SignalKind::Real
                } else if var.is_string(h) {
                    SignalKind::Text
                } else if matches!(
                    var.var_type(),
                    VarType::Integer | VarType::Int | VarType::ShortInt | VarType::LongInt | VarType::Byte
                ) {
                    SignalKind::Integer
                } else if width == 1 && var.index().is_none() {
                    SignalKind::Bit
                } else {
                    SignalKind::Vector
                };
                scopes[index].signals.push(signals.len());
                signals.push(Signal {
                    name: var.name(h).to_string(),
                    path: var.full_name(h),
                    kind,
                    width,
                    range: var.index().map(|i| (i.msb(), i.lsb())),
                    type_name: var.vhdl_type_name(h).map(str::to_string),
                    labels,
                    sref: var.signal_ref(),
                });
            }
            for c in sc.scopes(h) {
                let child = walk(h, c, scopes, signals);
                scopes[index].scopes.push(child);
            }
            index
        }
        for s in h.scopes() {
            roots.push(walk(h, s, &mut scopes, &mut signals));
        }
        let mut wave = Wave { inner, scaled, scopes, roots, signals, end: 0 };
        wave.end = wave.times().last().copied().unwrap_or(0);
        Ok(wave)
    }

    /// Time of each time-table entry, in fs.
    fn times(&self) -> &[u64] {
        self.scaled.as_deref().unwrap_or_else(|| self.inner.time_table())
    }

    /// The signals to show first: those of the top design scope (the testbench).
    pub fn default_signals(&self) -> Vec<usize> {
        let top = self.roots.iter().map(|&r| &self.scopes[r]).find(|s| s.kind != ScopeKind::Package);
        match top {
            Some(s) if !s.signals.is_empty() => s.signals.clone(),
            _ => (0..self.signals.len().min(20)).collect(),
        }
    }

    pub fn find(&self, path: &str) -> Option<usize> {
        self.signals.iter().position(|s| s.path == path)
    }

    /// Read these signals' changes from the file (those not read yet).
    pub fn load(&mut self, signals: &[usize]) {
        let refs: Vec<SignalRef> = signals
            .iter()
            .map(|&i| self.signals[i].sref)
            .filter(|r| self.inner.get_signal(*r).is_none())
            .collect();
        if !refs.is_empty() {
            self.inner.load_signals_multi_threaded(&refs);
        }
    }

    fn data(&self, sig: usize) -> Option<&wellen::Signal> {
        self.inner.get_signal(self.signals[sig].sref)
    }

    /// Positions in a signal's change list hold time-table indices; several in a row may share
    /// one (delta cycles), the last being the value that holds.
    fn time_at(&self, s: &wellen::Signal, pos: usize) -> u64 {
        self.times()[s.time_indices()[pos] as usize]
    }

    /// The last change at or before `t`.
    fn pos_at(&self, s: &wellen::Signal, t: u64) -> Option<usize> {
        s.time_indices().partition_point(|&i| self.times()[i as usize] <= t).checked_sub(1)
    }

    fn shown(&self, sig: usize, s: &wellen::Signal, pos: usize, radix: Radix) -> Shown {
        format_value(&self.signals[sig], s.data().get_value_at(pos), radix)
    }

    /// The value at time `t` (after its delta cycles), or None before the first.
    pub fn value_at(&self, sig: usize, t: u64, radix: Radix) -> Option<Shown> {
        let s = self.data(sig)?;
        let pos = self.pos_at(s, t)?;
        Some(self.shown(sig, s, pos, radix))
    }

    /// The first change after `t`.
    pub fn next_change(&self, sig: usize, t: u64) -> Option<u64> {
        let s = self.data(sig)?;
        let pos = s.time_indices().partition_point(|&i| self.times()[i as usize] <= t);
        (pos < s.time_indices().len()).then(|| self.time_at(s, pos))
    }

    /// The last change before `t`.
    pub fn prev_change(&self, sig: usize, t: u64) -> Option<u64> {
        let s = self.data(sig)?;
        let pos = s.time_indices().partition_point(|&i| self.times()[i as usize] < t).checked_sub(1)?;
        Some(self.time_at(s, pos))
    }

    /// What to draw from `t0` to `t1`. Values lasting less than `min_dt` (about a pixel) are
    /// merged into segments without a value. Nothing is returned before the first change.
    pub fn segments(&self, sig: usize, t0: u64, t1: u64, min_dt: u64, radix: Radix) -> Vec<Segment> {
        let mut out = Vec::new();
        let Some(s) = self.data(sig) else { return out };
        let n = s.time_indices().len();
        if n == 0 || t1 <= t0 {
            return out;
        }
        let min_dt = min_dt.max(1);
        let first = self.time_at(s, 0);
        let Some(mut p) = self.pos_at(s, t0.max(first)) else { return out };
        loop {
            let tp = self.time_at(s, p);
            let start = tp.max(t0);
            if start >= t1 {
                break;
            }
            let next = (p + 1 < n).then(|| self.time_at(s, p + 1));
            match next {
                Some(tn) if tn - tp < min_dt => {
                    // Too dense: jump ahead until a value lasts at least `min_dt`.
                    loop {
                        p = self.pos_at(s, self.time_at(s, p).saturating_add(min_dt)).unwrap_or(p);
                        if p + 1 >= n || self.time_at(s, p + 1) - self.time_at(s, p) >= min_dt {
                            break;
                        }
                    }
                    let end = self.time_at(s, p).min(t1);
                    if end > start {
                        out.push(Segment { start, end, value: None });
                    }
                }
                _ => {
                    // The last value holds until the end of the simulation.
                    let end = next.unwrap_or(self.end).min(t1);
                    if end > start {
                        out.push(Segment { start, end, value: Some(self.shown(sig, s, p, radix)) });
                    }
                    match next {
                        Some(_) => p += 1,
                        None => break,
                    }
                }
            }
        }
        out
    }
}

/// Bits as the file has them (`0`, `1`, `z`, `u`, ...), upper case.
fn format_value(sig: &Signal, v: SignalValueRef<'_>, radix: Radix) -> Shown {
    let bits = match v {
        SignalValueRef::Real(r) => return Shown { text: format!("{r}"), level: Level::Data },
        SignalValueRef::String(s) => return Shown { text: s.to_string(), level: Level::Data },
        SignalValueRef::Event => return Shown { text: "event".into(), level: Level::Data },
        SignalValueRef::BitVec(_) => v.to_bit_string().unwrap_or_default(),
    };
    if sig.kind == SignalKind::Enum {
        if let Some((_, name)) = sig.labels.iter().find(|(b, _)| *b == bits) {
            return Shown { text: name.clone(), level: Level::Data };
        }
    }
    let bits = bits.to_ascii_uppercase();
    match sig.kind {
        SignalKind::Bit => {
            let level = match bits.as_str() {
                "0" | "L" => Level::Low,
                "1" | "H" => Level::High,
                "Z" => Level::HighZ,
                _ => Level::Unknown,
            };
            Shown { text: bits, level }
        }
        SignalKind::Integer => format_bits(&bits, Radix::Signed),
        _ => format_bits(&bits, radix),
    }
}

/// A bit string (most significant first) in `radix`.
pub fn format_bits(bits: &str, radix: Radix) -> Shown {
    let b = bits.as_bytes();
    let known = |c: u8| matches!(c, b'0' | b'1' | b'L' | b'H');
    let level = if !b.is_empty() && b.iter().all(|&c| c == b'Z') {
        Level::HighZ
    } else if b.iter().all(|&c| known(c) || c == b'Z') {
        Level::Data
    } else {
        Level::Unknown
    };
    // A value that is all one non-binary state shows as that letter.
    if !b.is_empty() && !b.iter().any(|&c| known(c)) && b.iter().all(|&c| c == b[0]) {
        return Shown { text: (b[0] as char).to_string(), level };
    }
    let one = |c: u8| matches!(c, b'1' | b'H');
    let text = match radix {
        Radix::Binary => bits.to_string(),
        Radix::Hex => {
            let mut out = String::new();
            let first = b.len() % 4;
            let mut groups: Vec<&[u8]> = Vec::new();
            if first > 0 {
                groups.push(&b[..first]);
            }
            groups.extend(b[first..].chunks(4));
            for g in groups {
                if g.iter().all(|&c| known(c)) {
                    let v = g.iter().fold(0u32, |a, &c| a * 2 + one(c) as u32);
                    out.push(char::from_digit(v, 16).unwrap().to_ascii_uppercase());
                } else if g.iter().all(|&c| c == g[0]) {
                    out.push(g[0] as char);
                } else {
                    out.push('X');
                }
            }
            out
        }
        Radix::Unsigned | Radix::Signed => {
            if !b.iter().all(|&c| known(c)) {
                "X".into()
            } else if b.len() > 128 {
                return format_bits(bits, Radix::Hex);
            } else {
                let v = b.iter().fold(0u128, |a, &c| (a << 1) | one(c) as u128);
                if radix == Radix::Signed && !b.is_empty() && one(b[0]) {
                    // Two's complement: subtract 2^width.
                    let neg = if b.len() == 128 { v as i128 } else { v as i128 - (1i128 << b.len()) };
                    neg.to_string()
                } else {
                    v.to_string()
                }
            }
        }
    };
    Shown { text, level }
}

const UNITS: [(&str, u64); 6] = [
    ("s", 1_000_000_000_000_000),
    ("ms", 1_000_000_000_000),
    ("us", 1_000_000_000),
    ("ns", 1_000_000),
    ("ps", 1_000),
    ("fs", 1),
];

/// A time like GHDL writes it (`15ns`, `16500ps`, `1.5 us`), in fs.
pub fn parse_time(s: &str) -> Option<u64> {
    let s = s.trim();
    let split = s.find(|c: char| c.is_ascii_alphabetic())?;
    let (num, unit) = s.split_at(split);
    let num: f64 = num.trim().parse().ok()?;
    let unit = unit.trim().to_ascii_lowercase();
    // GHDL spells seconds `sec`.
    let unit = if unit == "sec" { "s".to_string() } else { unit };
    let scale = UNITS.iter().find(|(u, _)| *u == unit)?.1;
    (num >= 0.0).then(|| (num * scale as f64).round() as u64)
}

/// `t` (fs) in the largest unit that keeps it short, e.g. `1.5 us`.
pub fn format_time(t: u64) -> String {
    if t == 0 {
        return "0 ns".into();
    }
    let (unit, scale) = UNITS.iter().find(|(_, s)| t >= *s).copied().unwrap_or(("fs", 1));
    let v = t as f64 / scale as f64;
    let text = format!("{v:.3}");
    let text = text.trim_end_matches('0').trim_end_matches('.');
    format!("{text} {unit}")
}

/// `t` (fs) in the unit of a ruler whose ticks are `step` fs apart.
pub fn format_tick(t: u64, step: u64) -> String {
    let (unit, scale) = UNITS.iter().find(|(_, s)| step >= *s).copied().unwrap_or(("fs", 1));
    if t.is_multiple_of(scale) {
        format!("{} {unit}", t / scale)
    } else {
        let text = format!("{:.3}", t as f64 / scale as f64);
        format!("{} {unit}", text.trim_end_matches('0').trim_end_matches('.'))
    }
}

/// A round tick spacing (1, 2 or 5 times a power of ten fs) of at least `min` fs.
pub fn tick_step(min: f64) -> u64 {
    let mut step = 1u64;
    loop {
        for m in [1, 2, 5] {
            let s = step.saturating_mul(m);
            if s as f64 >= min || s == u64::MAX {
                return s;
            }
        }
        step = step.saturating_mul(10);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_bits() {
        assert_eq!(format_bits("00101010", Radix::Hex).text, "2A");
        assert_eq!(format_bits("101", Radix::Hex).text, "5");
        assert_eq!(format_bits("11111111", Radix::Signed).text, "-1");
        assert_eq!(format_bits("11111111", Radix::Unsigned).text, "255");
        assert_eq!(format_bits("10XU0001", Radix::Hex), Shown { text: "X1".into(), level: Level::Unknown });
        assert_eq!(format_bits("UUUU", Radix::Hex), Shown { text: "U".into(), level: Level::Unknown });
        assert_eq!(format_bits("ZZZZ", Radix::Hex), Shown { text: "Z".into(), level: Level::HighZ });
        assert_eq!(format_bits("ZZZZ0000", Radix::Hex).text, "Z0");
    }

    #[test]
    fn reads_a_vcd_and_merges_dense_changes() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("t.vcd");
        // clk toggles every 10 ns up to 1 us; bus changes twice.
        let mut vcd = String::from(
            "$timescale 1 ns $end\n$scope module tb $end\n$var reg 1 ! clk $end\n\
             $var reg 8 \" bus[7:0] $end\n$upscope $end\n$enddefinitions $end\n",
        );
        for i in 0..=100u64 {
            vcd.push_str(&format!("#{}\n{}!\n", i * 10, i % 2));
            if i == 0 {
                vcd.push_str("b00101010 \"\n");
            }
            if i == 50 {
                vcd.push_str("b1X110000 \"\n");
            }
        }
        std::fs::write(&path, vcd).unwrap();
        let mut w = Wave::open(&path).unwrap();
        assert_eq!(w.end, 1_000_000_000);
        let clk = w.find("tb.clk").unwrap();
        let bus = w.signals.iter().position(|s| s.name.starts_with("bus")).unwrap();
        assert_eq!(w.default_signals(), vec![clk, bus]);
        w.load(&[clk, bus]);
        assert_eq!(w.signals[clk].kind, SignalKind::Bit);
        assert_eq!(w.value_at(clk, 15_000_000, Radix::Hex).unwrap().level, Level::High);
        assert_eq!(w.value_at(bus, 499_000_000, Radix::Hex).unwrap().text, "2A");
        assert_eq!(w.value_at(bus, 500_000_000, Radix::Hex).unwrap().text, "X0");
        assert_eq!(w.next_change(bus, 0), Some(500_000_000));
        assert_eq!(w.prev_change(clk, 15_000_000), Some(10_000_000));

        // Zoomed in: every clock half-period is its own segment.
        let segs = w.segments(clk, 0, 100_000_000, 1_000_000, Radix::Hex);
        assert_eq!(segs.len(), 10);
        assert!(segs.iter().all(|s| s.value.is_some()));
        // Zoomed out (a pixel is 50 ns): one segment too dense to draw, ending at the last change.
        let segs = w.segments(clk, 0, 1_000_000_000, 50_000_000, Radix::Hex);
        assert_eq!(segs.len(), 1);
        assert_eq!(segs[0].value, None);
        assert_eq!((segs[0].start, segs[0].end), (0, 1_000_000_000));
        let segs = w.segments(bus, 0, 1_000_000_000, 50_000_000, Radix::Hex);
        assert_eq!(segs.len(), 2);
        assert_eq!((segs[1].start, segs[1].end), (500_000_000, 1_000_000_000));
    }

    #[test]
    fn a_wave_larger_than_memory_is_refused() {
        assert_eq!(does_not_fit(100_000_000, 2_000_000_000), None);
        let why = does_not_fit(990_000_000, 1_500_000_000).unwrap();
        assert!(why.contains("990 MB") && why.contains("1980 MB") && why.contains("1500 MB"), "{why}");
        if cfg!(any(target_os = "linux", windows)) {
            assert!(free_memory().unwrap() > 1_000_000);
        }
        let dir = tempfile::tempdir().unwrap();
        let small = dir.path().join("a.vcd");
        std::fs::write(&small, "x").unwrap();
        assert_eq!(too_big(&small), None);
    }

    #[test]
    fn times() {
        assert_eq!(parse_time("15ns"), Some(15_000_000));
        assert_eq!(parse_time("16500ps"), Some(16_500_000));
        assert_eq!(parse_time("1.5 us"), Some(1_500_000_000));
        assert_eq!(parse_time("ten"), None);
        assert_eq!(parse_time("1sec"), parse_time("1 s"));
        assert_eq!(format_time(16_500_000), "16.5 ns");
        assert_eq!(format_time(2_000_000_000_000), "2 ms");
        assert_eq!(tick_step(3_000_000.0), 5_000_000);
        assert_eq!(format_tick(40_000_000, 10_000_000), "40 ns");
    }
}
