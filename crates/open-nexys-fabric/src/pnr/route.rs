//! Negotiated-congestion router (PathFinder) over [`RoutingGraph`].

use std::cmp::Reverse;
use std::collections::{BinaryHeap, HashMap, HashSet};

use prjcombine_entity::EntityId;

use crate::graph::{NodeId, RoutingGraph};

#[derive(Debug, Clone)]
pub struct NetReq {
    pub name: String,
    /// Any of these nodes may start the route (a bel output can reach several wires).
    pub sources: Vec<NodeId>,
    pub sinks: Vec<NodeId>,
}

/// For each net, the graph edges it uses.
pub type Solution = Vec<Vec<u32>>;

const BASE: f64 = 1.0;

/// Per-node flags of the search. A search looks at millions of switches: a byte per node is
/// much cheaper there than hash sets.
/// Another net's pin or source: a route may end here, not pass through.
const RESERVED: u8 = 1;
/// In the current net's tree.
const TREE: u8 = 2;
/// Reached at a lower cost than when last expanded (or not expanded yet).
const OPEN: u8 = 4;

pub fn route(g: &RoutingGraph, nets: &[NetReq], log: &mut dyn FnMut(String)) -> Result<Solution, String> {
    route_avoiding(g, nets, &HashSet::new(), log)
}

/// Route, never using the `blocked` wires (e.g. inputs that are tied to a constant).
pub fn route_avoiding(
    g: &RoutingGraph,
    nets: &[NetReq],
    blocked: &HashSet<NodeId>,
    log: &mut dyn FnMut(String),
) -> Result<Solution, String> {
    let n = g.wires.len();
    let pos: Vec<(i32, i32)> =
        g.wires.iter().map(|w| (w.cell.col.to_idx() as i32, w.cell.row.to_idx() as i32)).collect();
    // Bel input pins are leaves: no net may pass *through* another net's pin.
    let mut flags = vec![0u8; n];
    for &v in nets.iter().flat_map(|r| r.sinks.iter().chain(&r.sources)).chain(blocked) {
        flags[v as usize] = RESERVED;
    }

    let mut occ = vec![0u16; n];
    let mut hist = vec![0f32; n];
    let mut sol: Solution = vec![Vec::new(); nets.len()];
    let mut trees: Vec<Vec<NodeId>> = vec![Vec::new(); nets.len()];
    let mut pres_fac = 0.5f64;

    // Scratch buffers reused across searches.
    let mut cost = vec![f64::INFINITY; n];
    let mut prev = vec![u32::MAX; n];
    let mut touched: Vec<NodeId> = Vec::new();
    let mut heap: BinaryHeap<(Reverse<u64>, NodeId)> = BinaryHeap::new();

    let mut order: Vec<usize> = (0..nets.len()).collect();
    order.sort_by_key(|&i| Reverse(nets[i].sinks.len()));

    for iter in 0..80 {
        let mut rerouted = 0;
        for &ni in &order {
            let net = &nets[ni];
            if iter > 0 && trees[ni].iter().all(|&v| occ[v as usize] <= 1) {
                continue;
            }
            rerouted += 1;
            for &v in &trees[ni] {
                occ[v as usize] -= 1;
            }
            let mut tree = std::mem::take(&mut trees[ni]);
            tree.clear();
            for &s in &net.sources {
                if flags[s as usize] & TREE == 0 {
                    flags[s as usize] |= TREE;
                    tree.push(s);
                }
            }
            let mut edges: Vec<u32> = Vec::new();

            let mut sinks = net.sinks.clone();
            let c0 = net.sources.first().map(|&s| pos[s as usize]).unwrap_or((0, 0));
            sinks.sort_by_key(|&s| {
                let p = pos[s as usize];
                (p.0 - c0.0).abs() + (p.1 - c0.1).abs()
            });
            for &sink in &sinks {
                if flags[sink as usize] & TREE != 0 {
                    continue;
                }
                let target = pos[sink as usize];
                let h = |v: NodeId| {
                    let p = pos[v as usize];
                    ((p.0 - target.0).abs() + (p.1 - target.1).abs()) as f64 * 0.12
                };
                for &v in &touched {
                    cost[v as usize] = f64::INFINITY;
                    prev[v as usize] = u32::MAX;
                    flags[v as usize] &= !OPEN;
                }
                touched.clear();
                heap.clear();
                for &t in &tree {
                    cost[t as usize] = 0.0;
                    flags[t as usize] |= OPEN;
                    touched.push(t);
                    heap.push((Reverse((h(t) * 1000.0) as u64), t));
                }
                let mut found = false;
                while let Some((_, v)) = heap.pop() {
                    if v == sink {
                        found = true;
                        break;
                    }
                    // A node is pushed again each time a cheaper way to it is found; once
                    // expanded at its lowest cost, the older entries have nothing to add.
                    if flags[v as usize] & OPEN == 0 {
                        continue;
                    }
                    flags[v as usize] &= !OPEN;
                    let cv = cost[v as usize];
                    for &e in &g.fanout[v as usize] {
                        let w = g.edges[e as usize].to;
                        let wu = w as usize;
                        if w != sink && flags[wu] & RESERVED != 0 {
                            continue;
                        }
                        let over = (occ[wu] as f64 + 1.0 - 1.0).max(0.0);
                        let c = cv + (BASE + hist[wu] as f64) * (1.0 + pres_fac * over);
                        if c < cost[wu] {
                            if cost[wu].is_infinite() {
                                touched.push(w);
                            }
                            cost[wu] = c;
                            prev[wu] = e;
                            flags[wu] |= OPEN;
                            heap.push((Reverse(((c + h(w)) * 1000.0) as u64), w));
                        }
                    }
                }
                if !found {
                    return Err(format!("net `{}`: no path to a sink (unroutable)", net.name));
                }
                let mut v = sink;
                while flags[v as usize] & TREE == 0 {
                    let e = prev[v as usize];
                    edges.push(e);
                    flags[v as usize] |= TREE;
                    tree.push(v);
                    v = g.edges[e as usize].from;
                }
            }
            for &v in &tree {
                flags[v as usize] &= !TREE;
                occ[v as usize] += 1;
            }
            trees[ni] = tree;
            sol[ni] = edges;
        }

        let overused: Vec<usize> = (0..n).filter(|&v| occ[v] > 1).collect();
        log(format!(
            "routing iteration {}: {rerouted} nets routed, {} overused wires",
            iter + 1,
            overused.len()
        ));
        if overused.is_empty() {
            return Ok(sol);
        }
        for v in overused {
            hist[v] += (occ[v] - 1) as f32;
        }
        pres_fac *= 1.8;
    }
    Err("routing did not converge (design too congested)".into())
}

/// Turn the per-net edge lists into a map of node -> driving edge, checking that no node
/// has two drivers.
pub fn drivers(g: &RoutingGraph, sol: &Solution) -> Result<HashMap<NodeId, u32>, String> {
    let mut d = HashMap::new();
    for edges in sol {
        for &e in edges {
            let to = g.edges[e as usize].to;
            if let Some(&old) = d.get(&to) {
                if old != e {
                    return Err(format!("wire {to} driven twice"));
                }
            }
            d.insert(to, e);
        }
    }
    Ok(d)
}
