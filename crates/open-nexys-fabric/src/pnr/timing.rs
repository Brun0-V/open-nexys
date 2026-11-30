//! Estimated static timing analysis.
//!
//! Runs on the gate-level circuit rebuilt from the bitstream ([`super::gatesim`]), so
//! it sees exactly what was placed and routed. Delays come from [`super::delays`]:
//! primitive delays from Xilinx's public data sheet (DS312), routing delays from a
//! per-wire-type estimate, because the per-wire numbers are only in ISE's speed files.
//! The result is an *estimate* of the longest register-to-register path and the
//! clock frequency it allows, not a sign-off number.

use prjcombine_virtex2::bitstream::Bitstream;
use prjcombine_virtex2::expanded::ExpandedDevice;

use super::delays::{DelayModel, SPEED_4};
use super::gatesim::{Circuit, Endpoint, Kind, Node, Ref};
use crate::graph::RoutingGraph;

#[derive(Debug, Clone)]
pub struct Report {
    /// Longest register-to-register path, including clock-to-out and setup (ns).
    pub worst_ns: f64,
    /// 1000 / worst_ns.
    pub fmax_mhz: f64,
    /// Logic levels (LUTs, carry stages, muxes) on that path.
    pub levels: usize,
    /// Of `worst_ns`, the part spent in routing.
    pub routing_ns: f64,
    /// Short description of where the path starts and ends.
    pub path: String,
    /// Clock period the design has to meet (ns).
    pub required_ns: f64,
}

impl Report {
    /// Does the estimate fit the required clock period?
    pub fn met(&self) -> bool {
        self.worst_ns <= self.required_ns
    }

    pub fn summary_line(&self) -> String {
        format!(
            "timing (estimated): longest register-to-register path {:.1} ns ({} logic level{}, {:.1} ns routing) -> about {:.0} MHz; clock {:.0} MHz: {}",
            self.worst_ns,
            self.levels,
            if self.levels == 1 { "" } else { "s" },
            self.routing_ns,
            self.fmax_mhz,
            1000.0 / self.required_ns,
            if self.met() { "met" } else { "NOT met" }
        )
    }
}

/// Delay of one routing switch, by the kind of wire it drives.
fn hop_delay(m: &DelayModel, name: &str) -> f64 {
    let w = name.rsplit('.').next().unwrap_or(name);
    if w.starts_with("IMUX") {
        m.route_imux
    } else if w.starts_with("HEX") {
        m.route_hex
    } else if w.starts_with("DBL") {
        m.route_double
    } else if w.starts_with("LH") || w.starts_with("LV") || w.starts_with("LONG") {
        m.route_long
    } else if w.starts_with("GCLK") || w.contains("BUFG") || w.starts_with("HCLK") {
        0.0
    } else {
        m.route_local
    }
}

pub fn analyze(edev: &ExpandedDevice, g: &RoutingGraph, _bs: &Bitstream, c: &Circuit) -> Option<Report> {
    let m = SPEED_4;
    let n = c.nodes.len();
    // (arrival, routing part, levels, start description)
    let mut arr = vec![f64::NEG_INFINITY; n];
    let mut route = vec![0f64; n];
    let mut lv = vec![0usize; n];
    let mut start = vec![""; n];
    let mut name_cache: std::collections::HashMap<u32, f64> = std::collections::HashMap::new();

    // Sources.
    for (i, node) in c.nodes.iter().enumerate() {
        let (t, what) = match node {
            Node::Ff { .. } => (m.tcko, "flip-flop"),
            Node::BramOut { .. } => (m.tbcko, "block RAM"),
            Node::MultOut { mult, .. } if c.mult_regs(*mult).1 => (m.tmsckp_p, "multiplier register"),
            Node::Const(_) => (f64::NEG_INFINITY, ""),
            Node::Input(_) => (f64::NEG_INFINITY, ""),
            _ => continue,
        };
        arr[i] = t;
        start[i] = what;
    }
    let get = |arr: &[f64], r: Ref| arr[r.node as usize];
    for &i in &c.order {
        let i = i as usize;
        let node = &c.nodes[i];
        let ins: Vec<(Ref, f64)> = match node {
            Node::Lut { ins, .. } => ins.iter().map(|r| (*r, m.tilo)).collect(),
            Node::Ram { addr, .. } | Node::Srl { addr, .. } => addr.iter().map(|r| (*r, m.tilo)).collect(),
            Node::Mux { sel, a, b, kind } => match kind {
                Kind::Carry => vec![
                    (*a, m.tbyp),
                    (*sel, (m.topcyf - m.tilo).max(0.2)),
                    (*b, (m.topcyf - m.tilo).max(0.2)),
                ],
                _ => vec![
                    (*a, (m.tif5x - m.tilo).max(0.2)),
                    (*b, (m.tif5x - m.tilo).max(0.2)),
                    (*sel, (m.tif5x - m.tilo).max(0.2)),
                ],
            },
            Node::Xor(a, b) => vec![(*a, (m.tcinx - m.tbyp).max(0.2)), (*b, (m.tcinx - m.tbyp).max(0.2))],
            Node::And(a, b) => vec![(*a, 0.2), (*b, 0.2)],
            Node::Wire { src, pips } => {
                let mut d = 0.0;
                for &e in pips {
                    let to = g.edges[e as usize].to;
                    d += *name_cache.entry(to).or_insert_with(|| hop_delay(&m, &g.name(edev, to)));
                }
                let r = *src;
                if get(&arr, r).is_finite() {
                    arr[i] = get(&arr, r) + d;
                    route[i] = route[r.node as usize] + d;
                    lv[i] = lv[r.node as usize];
                    start[i] = start[r.node as usize];
                }
                continue;
            }
            Node::MultOut { mult, .. } => {
                if c.mult_regs(*mult).1 {
                    continue;
                }
                c.mult_inputs(*mult).into_iter().map(|r| (r, m.tmult)).collect()
            }
            Node::Pad { o, t, .. } => vec![(*o, m.tiopi), (*t, m.tiopi)],
            _ => continue,
        };
        let mut best = f64::NEG_INFINITY;
        let mut from = None;
        for (r, d) in ins {
            let a = get(&arr, r);
            if a.is_finite() && a + d > best {
                best = a + d;
                from = Some(r.node as usize);
            }
        }
        if let Some(f) = from {
            arr[i] = best;
            route[i] = route[f];
            lv[i] = lv[f] + usize::from(!matches!(node, Node::Pad { .. }));
            start[i] = start[f];
        }
    }
    let mut worst: Option<(f64, f64, usize, String)> = None;
    for (r, ep) in c.endpoints() {
        let a = get(&arr, r);
        if !a.is_finite() {
            continue;
        }
        let internal = !matches!(c.nodes[r.node as usize], Node::Wire { .. });
        let setup = match ep {
            Endpoint::FfD => {
                if internal {
                    m.tas_ff
                } else {
                    m.tdick
                }
            }
            Endpoint::FfCe => m.tceck,
            Endpoint::FfSr => m.tsrck,
            Endpoint::RamData => m.tds,
            Endpoint::RamAddr => m.tas,
            Endpoint::RamWe => m.tws,
            Endpoint::BramAddr => m.tback,
            Endpoint::BramData => m.tbdck,
            Endpoint::BramCtrl => m.tbwck.max(m.tbeck),
            Endpoint::MultIn => m.tmsdck_p,
        };
        let total = a + setup;
        if worst.as_ref().is_none_or(|w| total > w.0) {
            let what = match ep {
                Endpoint::FfD | Endpoint::FfCe | Endpoint::FfSr => "flip-flop",
                Endpoint::RamData | Endpoint::RamAddr | Endpoint::RamWe => "LUT RAM",
                Endpoint::BramAddr | Endpoint::BramData | Endpoint::BramCtrl => "block RAM",
                Endpoint::MultIn => "multiplier register",
            };
            worst = Some((
                total,
                route[r.node as usize],
                lv[r.node as usize],
                format!("{} -> {what}", start[r.node as usize]),
            ));
        }
    }
    let (worst_ns, routing_ns, levels, path) = worst?;
    Some(Report { worst_ns, fmax_mhz: 1000.0 / worst_ns, levels, routing_ns, path, required_ns: 20.0 })
}
