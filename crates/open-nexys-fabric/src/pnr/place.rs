//! Simulated-annealing placement of slices onto CLB sites, minimising the
//! half-perimeter wirelength of all nets. IO pads are fixed by the constraints.

use std::collections::HashMap;

use super::pack::{NetId, Packed};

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

/// A net for placement: movable items on it, plus fixed (x, y) positions.
pub type PlaceNet = (Vec<usize>, Vec<(i32, i32)>);

/// A placement problem in abstract (x, y) coordinates.
pub struct Problem {
    /// Site positions.
    pub sites: Vec<(i32, i32)>,
    /// Number of movable items (slices).
    pub items: usize,
    /// Each net: movable items + fixed positions on it.
    pub nets: Vec<PlaceNet>,
}

pub fn nets_of(packed: &Packed, io_pos: &HashMap<String, (i32, i32)>) -> Vec<PlaceNet> {
    let clock_nets: Vec<NetId> = packed.clocks.iter().map(|c| c.net).collect();
    let mut nets: HashMap<NetId, PlaceNet> = HashMap::new();
    for (i, s) in packed.slices.iter().enumerate() {
        let mut add = |n: NetId| {
            if !clock_nets.contains(&n) {
                let e = nets.entry(n).or_default();
                if !e.0.contains(&i) {
                    e.0.push(i);
                }
            }
        };
        if let Some(c) = s.ctrl {
            c.ce.map(&mut add);
            c.sr.map(&mut add);
        }
        for h in s.halves.iter().flatten() {
            if let Some(l) = &h.lut {
                l.pins.iter().flatten().for_each(|&n| add(n));
                add(l.out);
            }
            if let Some(f) = &h.ff {
                f.d.map(&mut add);
                add(f.q);
            }
        }
    }
    for io in &packed.ios {
        if let Some(&pos) = io_pos.get(&io.port) {
            nets.entry(io.net).or_default().1.push(pos);
        }
    }
    let mut v: Vec<_> = nets.into_values().filter(|(m, f)| m.len() + f.len() >= 2).collect();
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

/// Returns the site index of every item.
pub fn anneal(prob: &Problem, seed: u64) -> Result<Vec<usize>, String> {
    let n = prob.items;
    if n > prob.sites.len() {
        return Err(format!("design needs {n} slices but the device has {}", prob.sites.len()));
    }
    let mut rng = Rng::new(seed);
    // Start near the centre of gravity of the fixed IOs.
    let (mut cx, mut cy, mut k) = (0i64, 0i64, 0i64);
    for net in &prob.nets {
        for p in &net.1 {
            cx += p.0 as i64;
            cy += p.1 as i64;
            k += 1;
        }
    }
    let centre = if k > 0 { ((cx / k) as i32, (cy / k) as i32) } else { (prob.sites[0].0, prob.sites[0].1) };
    let mut order: Vec<usize> = (0..prob.sites.len()).collect();
    order.sort_by_key(|&s| {
        let (x, y) = prob.sites[s];
        ((x - centre.0).abs() + (y - centre.1).abs(), s)
    });

    let mut site_of: Vec<usize> = order[..n].to_vec();
    let mut item_at: Vec<Option<usize>> = vec![None; prob.sites.len()];
    for (i, &s) in site_of.iter().enumerate() {
        item_at[s] = Some(i);
    }
    let mut pos: Vec<(i32, i32)> = site_of.iter().map(|&s| prob.sites[s]).collect();

    let mut nets_of_item: Vec<Vec<usize>> = vec![Vec::new(); n];
    for (ni, net) in prob.nets.iter().enumerate() {
        for &i in &net.0 {
            nets_of_item[i].push(ni);
        }
    }
    let mut net_cost: Vec<i64> = prob.nets.iter().map(|net| hpwl(net, &pos)).collect();
    if n <= 1 || prob.nets.is_empty() {
        return Ok(site_of);
    }

    let (xmax, ymax) = prob.sites.iter().fold((0, 0), |a, s| (a.0.max(s.0), a.1.max(s.1)));
    let mut radius = xmax.max(ymax) as f64;
    let mut temp = 10.0f64;
    let moves_per_temp = (n * 20).max(200);
    let mut by_pos: HashMap<(i32, i32), Vec<usize>> = HashMap::new();
    for (s, &p) in prob.sites.iter().enumerate() {
        by_pos.entry(p).or_default().push(s);
    }

    for _round in 0..200 {
        let mut accepted = 0usize;
        for _ in 0..moves_per_temp {
            let a = rng.below(n);
            let (ax, ay) = pos[a];
            let r = radius.max(1.0) as i32;
            let tx = (ax + rng.below((2 * r + 1) as usize) as i32 - r).clamp(0, xmax);
            let ty = (ay + rng.below((2 * r + 1) as usize) as i32 - r).clamp(0, ymax);
            let Some(cands) = by_pos.get(&(tx, ty)) else { continue };
            let target = cands[rng.below(cands.len())];
            let src = site_of[a];
            if target == src {
                continue;
            }
            let b = item_at[target];

            let mut touched: Vec<usize> = nets_of_item[a].clone();
            if let Some(b) = b {
                touched.extend(&nets_of_item[b]);
                touched.sort_unstable();
                touched.dedup();
            }
            let before: i64 = touched.iter().map(|&ni| net_cost[ni]).sum();
            pos[a] = prob.sites[target];
            if let Some(b) = b {
                pos[b] = prob.sites[src];
            }
            let after_costs: Vec<i64> = touched.iter().map(|&ni| hpwl(&prob.nets[ni], &pos)).collect();
            let after: i64 = after_costs.iter().sum();
            let delta = (after - before) as f64;
            if delta <= 0.0 || rng.unit() < (-delta / temp).exp() {
                site_of[a] = target;
                item_at[target] = Some(a);
                item_at[src] = b;
                if let Some(b) = b {
                    site_of[b] = src;
                }
                for (&ni, c) in touched.iter().zip(after_costs) {
                    net_cost[ni] = c;
                }
                accepted += 1;
            } else {
                pos[a] = prob.sites[src];
                if let Some(b) = b {
                    pos[b] = prob.sites[target];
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
