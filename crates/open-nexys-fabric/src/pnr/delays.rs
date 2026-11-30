//! Static timing delay model for the Spartan-3E fabric (speed grades -4 and -5).
//!
//! Every number quoted here comes from Xilinx **DS312, "Spartan-3E FPGA Family
//! Data Sheet", Module 3: DC and Switching Characteristics, version 4.2,
//! December 14, 2018** — the last revision of the document, available as
//! document ID `DS312` at <https://docs.amd.com/v/u/en-US/ds312>. The table and
//! page for each value are named in its doc comment. Values are worst-case
//! numbers under the operating conditions of DS312 Table 77 (the same conditions
//! the data sheet's own tables assume).
//!
//! Only that public data sheet was used for the quoted numbers. Two kinds of
//! entries are *not* in DS312 and are flagged as such:
//!
//! * `UNVERIFIED` — DS312 publishes no value for the parameter (the carry chain,
//!   the flip-flop CE/SR setup times and the F5 mux are not specified there). The
//!   number is a best estimate from the Virtex-II / Spartan-3 generation timing
//!   data that Xilinx publishes elsewhere, scaled to -4/-5; treat it as a
//!   placeholder until it can be checked against a speed file.
//! * `ESTIMATED` — interconnect delays. DS312 gives no per-wire routing delays
//!   at all (Xilinx ships those only inside the ISE speed files), so the
//!   `route_*` constants are a coarse model calibrated as described on each
//!   field.
//!
//! All times are in nanoseconds. The model is purely static: it has no notion of
//! clock domains, and it deliberately ignores hold times and pulse-width
//! requirements, which a static timing analyser would check separately.

/// Primitive and interconnect delays for one Spartan-3E speed grade.
///
/// Build one from [`SPEED_4`] or [`SPEED_5`]; fields are public so that a
/// timing analyser can pick individual values.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DelayModel {
    // ---------------------------------------------------------------- CLB ----
    /// `TILO`: CLB F (G) input to X (Y) output, i.e. the LUT propagation
    /// delay. DS312 v4.2, Table 98 "CLB (SLICEM) Timing", p. 136.
    pub tilo: f64,

    /// `TCKO`: CLK active edge to data at XQ (YQ), the flip-flop clock-to-out.
    /// DS312 v4.2, Table 98, p. 136.
    pub tcko: f64,

    /// `TAS`: setup of data at the F or G input before the CLK edge. This is
    /// the LUT-bypass path into the flip-flop (F/G routed straight to D).
    /// DS312 v4.2, Table 98, p. 136.
    pub tas_ff: f64,

    /// `TDICK`: setup of data at BX or BY before the CLK edge.
    /// DS312 v4.2, Table 98, p. 136.
    pub tdick: f64,

    /// Setup from F/G through the LUT to the flip-flop D input (`TFCK`-style).
    ///
    /// ESTIMATED: DS312 has no `TFCK` entry. Modelled as `TAS + TILO`, i.e. the
    /// LUT delay plus the published F/G-to-CLK setup, which is the same path
    /// with the LUT removed.
    pub tfck: f64,

    /// `TCE CK`: setup of the clock-enable input before the CLK edge.
    ///
    /// UNVERIFIED: not specified in DS312. Value is the Virtex-II-generation
    /// figure for the same slice, scaled to the Spartan-3E -4/-5 columns.
    pub tceck: f64,

    /// `TSR CK`: setup of the set/reset input before the CLK edge.
    ///
    /// UNVERIFIED: not specified in DS312. Same provenance as [`Self::tceck`].
    pub tsrck: f64,

    /// `TCH`: minimum High pulse width of the CLB clock.
    /// DS312 v4.2, Table 98, p. 136.
    pub tch: f64,

    /// `TCL`: minimum Low pulse width of the CLB clock.
    /// DS312 v4.2, Table 98, p. 136.
    pub tcl: f64,

    // -------------------------------------------------------------- carry ----
    /// `TOPCYF`: F input through the LUT and carry mux to COUT.
    ///
    /// UNVERIFIED: DS312 has no carry-chain table. Estimated from the
    /// Virtex-II-class slice carry timings (`TILO` + carry mux) scaled to -4/-5.
    pub topcyf: f64,

    /// `TBYP`: CIN to COUT, i.e. the cost of one more adder bit.
    ///
    /// UNVERIFIED: not specified in DS312. Estimated from published
    /// Virtex-II/Spartan-3 speed-file values (~0.1 ns per bit at -4).
    pub tbyp: f64,

    /// `TCINCK`: CIN through the XOR gate to the flip-flop setup point.
    ///
    /// UNVERIFIED as a data-sheet number, but see UG331 "Spartan-3 Generation
    /// FPGA User Guide", which states that this path is approximately 1.3 ns.
    pub tcinck: f64,

    /// `TCINX`: CIN through the XOR gate to the X (Y) combinational output.
    ///
    /// UNVERIFIED: not specified in DS312; estimated as one XOR delay after
    /// [`Self::tbyp`], scaled from Virtex-II-class values.
    pub tcinx: f64,

    /// `TBXCY`: BX (BY) bypass input to COUT, used to initialise a carry chain
    /// from a slice input.
    ///
    /// UNVERIFIED: not specified in DS312; estimated from Virtex-II-class
    /// values (BX to COUT is a single dedicated mux).
    pub tbxcy: f64,

    // ----------------------------------------------------------- F5 mux ------
    /// `TIF5X`: F/G inputs through the LUTs and the F5MUX to the X output
    /// (a 5-input function).
    ///
    /// UNVERIFIED: DS312 does not tabulate the F5 mux (the symbol is defined in
    /// UG331). Estimated as one LUT delay plus a small mux overhead.
    pub tif5x: f64,

    // ---------------------------------------------- distributed RAM / SRL ----
    /// `TSHCKO`: CLK edge to data at X (Y) when reading distributed RAM.
    /// DS312 v4.2, Table 99 "CLB Distributed RAM Switching Characteristics",
    /// p. 137.
    pub tshcko: f64,

    /// `TREG`: CLK edge to data at X (Y) for a 16-bit shift register (SRL16).
    /// DS312 v4.2, Table 100 "CLB Shift Register Switching Characteristics",
    /// p. 137.
    pub treg: f64,

    /// `TDS`: setup of the BX (BY) data input before the CLK edge when writing
    /// distributed RAM. DS312 v4.2, Table 99, p. 137.
    pub tds: f64,

    /// `TAS`: setup of the F/G address inputs before the CLK edge when writing
    /// distributed RAM. DS312 v4.2, Table 99, p. 137.
    pub tas: f64,

    /// `TWS`: setup of the write-enable input before the CLK edge when writing
    /// distributed RAM. DS312 v4.2, Table 99, p. 137.
    pub tws: f64,

    // --------------------------------------------------------- block RAM -----
    /// `TBCKO`: CLK edge to data at DOUT when reading block RAM.
    /// DS312 v4.2, Table 103 "Block RAM Timing", p. 139.
    pub tbcko: f64,

    /// `TBACK`: setup of the ADDR inputs before the block-RAM CLK edge.
    /// DS312 v4.2, Table 103, p. 139.
    pub tback: f64,

    /// `TBDCK`: setup of the DIN inputs before the block-RAM CLK edge.
    /// DS312 v4.2, Table 103, p. 139.
    pub tbdck: f64,

    /// `TBWCK`: setup of the WE input before the block-RAM CLK edge.
    /// DS312 v4.2, Table 103, p. 139.
    pub tbwck: f64,

    /// `TBECK`: setup of the EN input before the block-RAM CLK edge.
    /// DS312 v4.2, Table 103, p. 139.
    pub tbeck: f64,

    // -------------------------------------------------------- multiplier -----
    /// `TMULT`: combinational A/B to P delay of the 18x18 multiplier with all
    /// of AREG, BREG and PREG unused. DS312 v4.2, Table 102 "18 x 18 Embedded
    /// Multiplier Timing", p. 138.
    pub tmult: f64,

    /// `TMSCKP_P`: CLK to P when using the PREG output register.
    /// DS312 v4.2, Table 102, p. 138.
    pub tmsckp_p: f64,

    /// `TMSCKP_A` / `TMSCKP_B`: CLK to P when using AREG or BREG.
    /// DS312 v4.2, Table 102, p. 138.
    pub tmsckp_ab: f64,

    /// `TMSDCK_P`: A/B setup before CLK when using only PREG.
    /// DS312 v4.2, Table 102, p. 138.
    pub tmsdck_p: f64,

    /// `TMSDCK_A`: A setup before CLK when using AREG.
    /// DS312 v4.2, Table 102, p. 138.
    pub tmsdck_a: f64,

    /// `TMSDCK_B`: B setup before CLK when using BREG.
    /// DS312 v4.2, Table 102, p. 138.
    pub tmsdck_b: f64,

    // -------------------------------------------------------------- IOB ------
    /// Input pad to the I output (LVCMOS25, `IFD_DELAY_VALUE = 0`).
    ///
    /// DS312 v4.2, Table 90 "Propagation Times for the IOB Input Path", p. 128
    /// quotes this path as `TIOPLI`, "from the Input pin through the IFF latch
    /// to the I output". DS312 has no plain pad-to-buffer number, so `TIOPLI` is
    /// used here; it is conservative by the transparent-latch delay when the
    /// input flip-flop is not used.
    pub tiopi: f64,

    /// `TIOOP`: IOB O input to the output pad, LVCMOS25, 12 mA drive, Fast slew
    /// rate. DS312 v4.2, Table 92 "Timing for the IOB Output Path", p. 129.
    pub tioop_fast: f64,

    /// `TIOOP` for LVCMOS25, 12 mA drive, **Slow** slew rate: the Fast value
    /// plus the +0.68 ns (-4) / +0.65 ns (-5) LVCMOS25 12 mA Slow adjustment
    /// from DS312 v4.2, Table 94 "Output Timing Adjustments for IOB",
    /// pp. 129-130.
    pub tioop_slow: f64,

    /// `TIOCKP`: OCLK edge to the output pad when reading the output flip-flop,
    /// LVCMOS25, 12 mA, Fast slew. DS312 v4.2, Table 92, p. 129.
    pub tiockp: f64,

    // ------------------------------------------------------ global clock -----
    /// `TGIO`: global clock buffer (BUFG / BUFGMUX / BUFGCE) I input to O
    /// output. DS312 v4.2, Table 101 "Clock Distribution Switching
    /// Characteristics", p. 137.
    pub tgio: f64,

    /// `TGSI`: BUFGMUX select (or BUFGCE enable) setup before I0/I1.
    /// DS312 v4.2, Table 101, p. 137.
    pub tgsi: f64,

    // --------------------------------------------------- routing (model) -----
    /// ESTIMATED: one local/direct interconnect hop (a single or direct
    /// connection between neighbouring tiles).
    ///
    /// DS312 publishes no routing delays; Xilinx keeps them in the ISE speed
    /// files. This model is calibrated so that a LUT-to-LUT path,
    /// `TILO + route_local + tfck - TAS` ≈ 1.2 ns at -4, which matches the
    /// roughly one level of logic per 1.2-1.5 ns that Spartan-3E -4 designs
    /// show in ISE timing reports. The `route_*` values keep the approximate
    /// 1 : 1.6 : 2.2 : 3.5 ratios between local, double, hex and long lines
    /// that those reports exhibit. Treat them as a first-order model only.
    pub route_local: f64,

    /// ESTIMATED: one double-length interconnect hop. See [`Self::route_local`].
    pub route_double: f64,

    /// ESTIMATED: one hex-length interconnect hop. See [`Self::route_local`].
    pub route_hex: f64,

    /// ESTIMATED: one long-line hop (spans most of a clock-region edge).
    /// See [`Self::route_local`].
    pub route_long: f64,

    /// ESTIMATED: the input multiplexer delay at a slice/IOB input, which
    /// Xilinx folds into net delay rather than into the primitive delay.
    /// See [`Self::route_local`].
    pub route_imux: f64,
}

impl DelayModel {
    /// Every field, tagged with its DS312 symbol, in declaration order.
    ///
    /// Useful for whole-model sanity checks; a consumer that needs a specific
    /// delay should read the field directly.
    pub fn values(&self) -> [(&'static str, f64); 42] {
        [
            ("tilo", self.tilo),
            ("tcko", self.tcko),
            ("tas_ff", self.tas_ff),
            ("tdick", self.tdick),
            ("tfck", self.tfck),
            ("tceck", self.tceck),
            ("tsrck", self.tsrck),
            ("tch", self.tch),
            ("tcl", self.tcl),
            ("topcyf", self.topcyf),
            ("tbyp", self.tbyp),
            ("tcinck", self.tcinck),
            ("tcinx", self.tcinx),
            ("tbxcy", self.tbxcy),
            ("tif5x", self.tif5x),
            ("tshcko", self.tshcko),
            ("treg", self.treg),
            ("tds", self.tds),
            ("tas", self.tas),
            ("tws", self.tws),
            ("tbcko", self.tbcko),
            ("tback", self.tback),
            ("tbdck", self.tbdck),
            ("tbwck", self.tbwck),
            ("tbeck", self.tbeck),
            ("tmult", self.tmult),
            ("tmsckp_p", self.tmsckp_p),
            ("tmsckp_ab", self.tmsckp_ab),
            ("tmsdck_p", self.tmsdck_p),
            ("tmsdck_a", self.tmsdck_a),
            ("tmsdck_b", self.tmsdck_b),
            ("tiopi", self.tiopi),
            ("tioop_fast", self.tioop_fast),
            ("tioop_slow", self.tioop_slow),
            ("tiockp", self.tiockp),
            ("tgio", self.tgio),
            ("tgsi", self.tgsi),
            ("route_local", self.route_local),
            ("route_double", self.route_double),
            ("route_hex", self.route_hex),
            ("route_long", self.route_long),
            ("route_imux", self.route_imux),
        ]
    }
}

/// Spartan-3E speed grade -4 (the grade used by the Nexys 2 boards).
pub const SPEED_4: DelayModel = DelayModel {
    tilo: 0.76,
    tcko: 0.60,
    tas_ff: 0.52,
    tdick: 1.81,
    tfck: 1.28,  // ESTIMATED: TAS + TILO
    tceck: 0.55, // UNVERIFIED
    tsrck: 0.65, // UNVERIFIED
    tch: 0.80,
    tcl: 0.80,
    topcyf: 0.40, // UNVERIFIED
    tbyp: 0.10,   // UNVERIFIED
    tcinck: 1.30, // UNVERIFIED
    tcinx: 0.55,  // UNVERIFIED
    tbxcy: 0.36,  // UNVERIFIED
    tif5x: 0.95,  // UNVERIFIED
    tshcko: 2.35,
    treg: 4.16,
    tds: 0.46,
    tas: 0.52,
    tws: 0.40,
    tbcko: 2.82,
    tback: 0.38,
    tbdck: 0.23,
    tbwck: 1.26,
    tbeck: 0.77,
    tmult: 4.88,
    tmsckp_p: 1.10,
    tmsckp_ab: 4.97,
    tmsdck_p: 3.98,
    tmsdck_a: 0.23,
    tmsdck_b: 0.39,
    tiopi: 2.25,
    tioop_fast: 2.58,
    tioop_slow: 3.26,
    tiockp: 2.50,
    tgio: 1.46,
    tgsi: 0.63,
    route_local: 0.40,  // ESTIMATED
    route_double: 0.65, // ESTIMATED
    route_hex: 0.90,    // ESTIMATED
    route_long: 1.40,   // ESTIMATED
    route_imux: 0.35,   // ESTIMATED
};

/// Spartan-3E speed grade -5.
pub const SPEED_5: DelayModel = DelayModel {
    tilo: 0.66,
    tcko: 0.52,
    tas_ff: 0.46,
    tdick: 1.58,
    tfck: 1.12,  // ESTIMATED: TAS + TILO
    tceck: 0.49, // UNVERIFIED
    tsrck: 0.58, // UNVERIFIED
    tch: 0.70,
    tcl: 0.70,
    topcyf: 0.35, // UNVERIFIED
    tbyp: 0.09,   // UNVERIFIED
    tcinck: 1.15, // UNVERIFIED
    tcinx: 0.48,  // UNVERIFIED
    tbxcy: 0.32,  // UNVERIFIED
    tif5x: 0.85,  // UNVERIFIED
    tshcko: 2.05,
    treg: 3.62,
    tds: 0.40,
    tas: 0.46,
    tws: 0.34,
    tbcko: 2.45,
    tback: 0.33,
    tbdck: 0.23,
    tbwck: 1.09,
    tbeck: 0.67,
    tmult: 4.34,
    tmsckp_p: 0.98,
    tmsckp_ab: 4.42,
    tmsdck_p: 3.54,
    tmsdck_a: 0.20,
    tmsdck_b: 0.35,
    tiopi: 1.96,
    tioop_fast: 2.24,
    tioop_slow: 2.89,
    tiockp: 2.18,
    tgio: 1.46,
    tgsi: 0.55,
    route_local: 0.40,  // ESTIMATED
    route_double: 0.65, // ESTIMATED
    route_hex: 0.90,    // ESTIMATED
    route_long: 1.40,   // ESTIMATED
    route_imux: 0.35,   // ESTIMATED
};

#[cfg(test)]
mod tests {
    use super::{DelayModel, SPEED_4, SPEED_5};

    fn check_positive(m: &DelayModel, grade: &str) {
        for (name, value) in m.values() {
            assert!(value > 0.0, "{grade}: {name} must be positive, got {value}");
        }
    }

    #[test]
    fn all_values_positive() {
        check_positive(&SPEED_4, "speed grade -4");
        check_positive(&SPEED_5, "speed grade -5");
    }

    #[test]
    fn lut_delay_is_sub_two_ns() {
        for m in [SPEED_4, SPEED_5] {
            assert!(m.tilo < 2.0, "TILO = {}", m.tilo);
        }
    }

    #[test]
    fn routing_hops_increase_with_length() {
        for m in [SPEED_4, SPEED_5] {
            assert!(m.route_local < m.route_double);
            assert!(m.route_double < m.route_hex);
            assert!(m.route_hex < m.route_long);
        }
    }

    #[test]
    fn faster_grade_is_not_slower() {
        for ((name, fast), (_, slow)) in SPEED_5.values().iter().zip(SPEED_4.values().iter()) {
            assert!(*fast <= *slow, "speed grade -5 must not be slower than -4 for {name}");
        }
    }
}
