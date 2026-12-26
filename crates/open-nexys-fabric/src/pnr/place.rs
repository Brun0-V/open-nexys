//! Simulated-annealing placement, minimising the half-perimeter wirelength of all nets.
//!
//! Items are placed in [`Unit`]s: a carry chain or a 64-deep LUT RAM moves as one block
//! with fixed relative positions. IO pads are fixed by the constraints.

use std::collections::{HashMap, HashSet};

use super::pack::{ItemKind, NetId, Packed, Sig, Unit};

/// Small deterministic PRNG (xorshift64*), so builds are reproducible.
pub struct Rng(u64);

impl Rng {
    pub fn new(seed: u64) -> Self {
        Rng(seed.max(1))
    }
    pub fn next_u64(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_f491_4f6c_dd1d)
    }
    pub fn below(&mut self, n: usize) -> usize {
        (self.next_u64() % n.max(1) as u64) as usize
    }
    pub fn unit(&mut self) -> f64 {
        (self.next_u64() >> 11) as f64 / (1u64 << 53) as f64
    }
}

/// A placement site. Slots 0..=3 are the slices of a CLB, 4 a block RAM, 5 a multiplier.
#[derive(Debug, Clone, Copy)]
pub struct Site {
    pub x: i32,
    pub y: i32,
    pub slot: u8,
    /// SLICEM (LUT RAM capable).
    pub m: bool,
}

/// A net for placement: movable items on it, plus fixed (x, y) positions.
pub type PlaceNet = (Vec<usize>, Vec<(i32, i32)>);

pub struct Problem<'a> {
    pub sites: Vec<Site>,
    pub units: &'a [Unit],
    /// Per item: must sit on a SLICEM.
    pub needs_m: Vec<bool>,
    pub nets: Vec<PlaceNet>,
}

pub fn nets_of(
    packed: &Packed,
    io_pos: &HashMap<String, (i32, i32)>,
    global: &HashSet<NetId>,
) -> Vec<PlaceNet> {
    let mut nets: HashMap<NetId, PlaceNet> = HashMap::new();
    for (i, it) in packed.items.iter().enumerate() {
        if matches!(it.kind, ItemKind::Dcm | ItemKind::Bufg) {
            continue;
        }
        let ins = it.inputs.iter().filter_map(|(_, s)| s.net());
        let outs = it.outputs.iter().map(|(_, n)| *n);
        for n in ins.chain(outs) {
            if global.contains(&n) {
                continue;
            }
            let e = nets.entry(n).or_default();
            if !e.0.contains(&i) {
                e.0.push(i);
            }
        }
    }
    for io in &packed.ios {
        if let Some(&pos) = io_pos.get(&io.port) {
            for s in [io.net, io.t].into_iter().flatten() {
                if let Sig::Net(n) = s {
                    if !global.contains(&n) {
                        nets.entry(n).or_default().1.push(pos);
                    }
                }
            }
            if let Some(n) = io.input {
                nets.entry(n).or_default().1.push(pos);
            }
        }
    }
    let mut v: Vec<_> = nets.into_values().filter(|(m, f)| m.len() + f.len() >= 2 && !m.is_empty()).collect();
    v.sort();
    v
}

fn hpwl(net: &PlaceNet, pos: &[(i32, i32)]) -> i64 {
    let mut xs = (i32::MAX, i32::MIN);
    let mut ys = (i32::MAX, i32::MIN);
    for p in net.0.iter().map(|&i| pos[i]).chain(net.1.iter().copied()) {
        xs = (xs.0.min(p.0), xs.1.max(p.0));
        ys = (ys.0.min(p.1), ys.1.max(p.1));
    }
    ((xs.1 - xs.0) + (ys.1 - ys.0)) as i64
}

/// Site by position and slot, as a table over the device's grid.
struct SiteGrid {
    w: i32,
    h: i32,
    /// `usize::MAX`: no such site.
    at: Vec<usize>,
}

/// Slots per grid position ([`Site::slot`]).
const SLOTS: usize = 6;

impl SiteGrid {
    fn new(sites: &[Site]) -> Self {
        let (w, h) = sites.iter().fold((0, 0), |a, s| (a.0.max(s.x + 1), a.1.max(s.y + 1)));
        let mut at = vec![usize::MAX; w as usize * h as usize * SLOTS];
        for (i, s) in sites.iter().enumerate() {
            at[(s.x as usize * h as usize + s.y as usize) * SLOTS + s.slot as usize] = i;
        }
        SiteGrid { w, h, at }
    }

    fn get(&self, x: i32, y: i32, slot: u8) -> Option<usize> {
        if x < 0 || x >= self.w || y < 0 || y >= self.h || slot as usize >= SLOTS {
            return None;
        }
        let i = self.at[(x as usize * self.h as usize + y as usize) * SLOTS + slot as usize];
        (i != usize::MAX).then_some(i)
    }
}

struct State<'a> {
    prob: &'a Problem<'a>,
    grid: SiteGrid,
    /// Unit occupying each site (members and reserved sites).
    occ: Vec<Option<usize>>,
    /// Per unit: anchor (x, y, base) and the sites it holds (members first, then reserve).
    anchor: Vec<Option<(i32, i32, u8)>>,
    held: Vec<Vec<usize>>,
}

impl State<'_> {
    /// Put the sites for unit `u` anchored at (x, y, base) in `out`; false if some do not
    /// exist or do not suit the members.
    fn sites_for(&self, u: usize, x: i32, y: i32, base: u8, out: &mut Vec<usize>) -> bool {
        let unit = &self.prob.units[u];
        out.clear();
        for &(item, dy, off) in &unit.members {
            match self.grid.get(x, y + dy, base + off) {
                Some(s) if !self.prob.needs_m[item] || self.prob.sites[s].m => out.push(s),
                _ => return false,
            }
        }
        for &(dy, off) in &unit.reserve {
            match self.grid.get(x, y + dy, base + off) {
                Some(s) => out.push(s),
                None => return false,
            }
        }
        true
    }

    fn is_single(&self, u: usize) -> bool {
        let unit = &self.prob.units[u];
        unit.members.len() == 1 && unit.reserve.is_empty()
    }
}

/// Returns the site index of every item (`usize::MAX` for items not in any unit).
pub fn anneal(prob: &Problem, n_items: usize, seed: u64) -> Result<Vec<usize>, String> {
    let mut rng = Rng::new(seed);
    let mut st = State {
        prob,
        grid: SiteGrid::new(&prob.sites),
        occ: vec![None; prob.sites.len()],
        anchor: vec![None; prob.units.len()],
        held: vec![Vec::new(); prob.units.len()],
    };

    // Capacity checks with readable messages.
    let need_slices: usize =
        prob.units.iter().filter(|u| u.bases.iter().all(|&b| b < 4)).map(|u| u.members.len()).sum();
    let have_slices = prob.sites.iter().filter(|s| s.slot < 4).count();
    if need_slices > have_slices {
        return Err(format!("design needs {need_slices} slices but the device has {have_slices}"));
    }
    for (slot, what) in [(4u8, "block RAMs"), (5u8, "multipliers")] {
        let need = prob.units.iter().filter(|u| u.bases == [slot]).count();
        let have = prob.sites.iter().filter(|s| s.slot == slot).count();
        if need > have {
            return Err(format!("design needs {need} {what} but the device has {have}"));
        }
    }

    // Start near the centre of gravity of the fixed IOs.
    let (mut cx, mut cy, mut k) = (0i64, 0i64, 0i64);
    for net in &prob.nets {
        for p in &net.1 {
            cx += p.0 as i64;
            cy += p.1 as i64;
            k += 1;
        }
    }
    let (xmax, ymax) = prob.sites.iter().fold((0, 0), |a, s| (a.0.max(s.x), a.1.max(s.y)));
    let centre = if k > 0 { ((cx / k) as i32, (cy / k) as i32) } else { (xmax / 2, ymax / 2) };
    let mut cells: Vec<(i32, i32)> = prob.sites.iter().map(|s| (s.x, s.y)).collect();
    cells.sort_by_key(|&(x, y)| ((x - centre.0).abs() + (y - centre.1).abs(), x, y));
    cells.dedup();

    // Initial legal placement: big units first.
    let mut order: Vec<usize> = (0..prob.units.len()).collect();
    order.sort_by_key(|&u| std::cmp::Reverse(prob.units[u].members.len() + prob.units[u].reserve.len()));
    let mut ss: Vec<usize> = Vec::new();
    for &u in &order {
        let mut done = false;
        'search: for &(x, y) in &cells {
            for &base in &prob.units[u].bases {
                if st.sites_for(u, x, y, base, &mut ss) && ss.iter().all(|&s| st.occ[s].is_none()) {
                    for &s in &ss {
                        st.occ[s] = Some(u);
                    }
                    st.anchor[u] = Some((x, y, base));
                    st.held[u] = ss.clone();
                    done = true;
                    break 'search;
                }
            }
        }
        if !done {
            let what =
                if prob.units[u].members.len() > 1 { "a carry chain or wide LUT RAM" } else { "an item" };
            return Err(format!(
                "no room to place {what} ({} slices); the design is too large or too fragmented",
                prob.units[u].members.len()
            ));
        }
    }

    let mut pos: Vec<(i32, i32)> = vec![(0, 0); n_items];
    let mut site_of: Vec<usize> = vec![usize::MAX; n_items];
    let set_pos = |st: &State, u: usize, pos: &mut Vec<(i32, i32)>, site_of: &mut Vec<usize>| {
        for (k, &(item, _, _)) in prob.units[u].members.iter().enumerate() {
            let s = st.held[u][k];
            pos[item] = (prob.sites[s].x, prob.sites[s].y);
            site_of[item] = s;
        }
    };
    for u in 0..prob.units.len() {
        set_pos(&st, u, &mut pos, &mut site_of);
    }

    let mut nets_of_item: Vec<Vec<usize>> = vec![Vec::new(); n_items];
    for (ni, net) in prob.nets.iter().enumerate() {
        for &i in &net.0 {
            nets_of_item[i].push(ni);
        }
    }
    let mut net_cost: Vec<i64> = prob.nets.iter().map(|net| hpwl(net, &pos)).collect();
    let n_units = prob.units.len();
    if n_units <= 1 || prob.nets.is_empty() {
        return Ok(site_of);
    }

    let mut radius = xmax.max(ymax) as f64;
    let mut temp = 10.0f64;
    let moves_per_temp = (n_units * 20).max(200);

    // Reused by every move: millions of moves, most of them rejected.
    let mut target: Vec<usize> = Vec::new();
    let mut old: Vec<usize> = Vec::new();
    let mut swaps: Vec<(usize, usize)> = Vec::new(); // (unit, new site)
    let mut saved: Vec<(usize, (i32, i32))> = Vec::new(); // (item, old position)
    let mut touched: Vec<usize> = Vec::new();
    let mut after_costs: Vec<i64> = Vec::new();

    for _round in 0..250 {
        let mut accepted = 0usize;
        for _ in 0..moves_per_temp {
            let u = rng.below(n_units);
            let (ax, ay, _) = st.anchor[u].unwrap();
            let r = radius.max(1.0) as i32;
            let tx = (ax + rng.below((2 * r + 1) as usize) as i32 - r).clamp(0, xmax);
            let ty = (ay + rng.below((2 * r + 1) as usize) as i32 - r).clamp(0, ymax);
            let bases = &prob.units[u].bases;
            let tb = bases[rng.below(bases.len())];
            if (tx, ty, tb) == st.anchor[u].unwrap() {
                continue;
            }
            if !st.sites_for(u, tx, ty, tb, &mut target) {
                continue;
            }
            old.clone_from(&st.held[u]);
            // Occupants of the target sites move into the corresponding old sites.
            swaps.clear();
            let mut ok = true;
            for (k, &t) in target.iter().enumerate() {
                match st.occ[t] {
                    None => {}
                    Some(v) if v == u => {}
                    Some(v) => {
                        let o = old[k];
                        if !st.is_single(v) || target.contains(&o) {
                            ok = false;
                            break;
                        }
                        let item = prob.units[v].members[0].0;
                        let site = prob.sites[o];
                        if !prob.units[v].bases.contains(&site.slot) || (prob.needs_m[item] && !site.m) {
                            ok = false;
                            break;
                        }
                        swaps.push((v, o));
                    }
                }
            }
            if !ok {
                continue;
            }
            let moved = prob.units[u].members.iter().map(|m| m.0);
            let moved = moved.chain(swaps.iter().map(|&(v, _)| prob.units[v].members[0].0));
            saved.clear();
            saved.extend(moved.map(|i| (i, pos[i])));
            touched.clear();
            for &(i, _) in &saved {
                touched.extend_from_slice(&nets_of_item[i]);
            }
            touched.sort_unstable();
            touched.dedup();
            let before: i64 = touched.iter().map(|&ni| net_cost[ni]).sum();
            for (k, &(item, _, _)) in prob.units[u].members.iter().enumerate() {
                pos[item] = (prob.sites[target[k]].x, prob.sites[target[k]].y);
            }
            for &(v, o) in &swaps {
                pos[prob.units[v].members[0].0] = (prob.sites[o].x, prob.sites[o].y);
            }
            after_costs.clear();
            after_costs.extend(touched.iter().map(|&ni| hpwl(&prob.nets[ni], &pos)));
            let after: i64 = after_costs.iter().sum();
            let delta = (after - before) as f64;
            if delta <= 0.0 || rng.unit() < (-delta / temp).exp() {
                for &s in &old {
                    if st.occ[s] == Some(u) {
                        st.occ[s] = None;
                    }
                }
                for &(v, o) in &swaps {
                    st.occ[o] = Some(v);
                    let (_, _, _) = st.anchor[v].unwrap();
                    st.anchor[v] = Some((prob.sites[o].x, prob.sites[o].y, prob.sites[o].slot));
                    st.held[v][0] = o;
                    site_of[prob.units[v].members[0].0] = o;
                }
                for &t in &target {
                    st.occ[t] = Some(u);
                }
                st.anchor[u] = Some((tx, ty, tb));
                st.held[u].clone_from(&target);
                for (k, &(item, _, _)) in prob.units[u].members.iter().enumerate() {
                    site_of[item] = st.held[u][k];
                }
                for (&ni, c) in touched.iter().zip(&after_costs) {
                    net_cost[ni] = *c;
                }
                accepted += 1;
            } else {
                for &(i, p) in &saved {
                    pos[i] = p;
                }
            }
        }
        let rate = accepted as f64 / moves_per_temp as f64;
        // Classic VPR schedule.
        temp *= if rate > 0.96 {
            0.5
        } else if rate > 0.8 {
            0.9
        } else if rate > 0.15 {
            0.95
        } else {
            0.8
        };
        radius = (radius * (1.0 - 0.44 + rate)).clamp(1.0, xmax.max(ymax) as f64);
        if temp < 0.005 {
            break;
        }
    }
    Ok(site_of)
}
