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
    let mut pins: HashSet<NodeId> = nets.iter().flat_map(|r| r.sinks.iter().copied()).collect();
    pins.extend(blocked.iter().copied());
    let sources: HashSet<NodeId> = nets.iter().flat_map(|r| r.sources.iter().copied()).collect();

    let mut occ = vec![0u16; n];
    let mut hist = vec![0f32; n];
    let mut sol: Solution = vec![Vec::new(); nets.len()];
    let mut trees: Vec<Vec<NodeId>> = vec![Vec::new(); nets.len()];
    let mut pres_fac = 0.5f64;

    // Scratch buffers reused across searches.
    let mut cost = vec![f64::INFINITY; n];
    let mut prev = vec![u32::MAX; n];
    let mut touched: Vec<NodeId> = Vec::new();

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
            let mut tree: HashSet<NodeId> = net.sources.iter().copied().collect();
            let mut edges: Vec<u32> = Vec::new();

            let mut sinks = net.sinks.clone();
            let c0 = net.sources.first().map(|&s| pos[s as usize]).unwrap_or((0, 0));
            sinks.sort_by_key(|&s| {
                let p = pos[s as usize];
                (p.0 - c0.0).abs() + (p.1 - c0.1).abs()
            });
            for &sink in &sinks {
                if tree.contains(&sink) {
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
                }
                touched.clear();
                let mut heap: BinaryHeap<(Reverse<u64>, NodeId)> = BinaryHeap::new();
                for &t in &tree {
                    cost[t as usize] = 0.0;
                    touched.push(t);
                    heap.push((Reverse((h(t) * 1000.0) as u64), t));
                }
                let mut found = false;
                while let Some((_, v)) = heap.pop() {
                    if v == sink {
                        found = true;
                        break;
                    }
                    let cv = cost[v as usize];
                    for &e in &g.fanout[v as usize] {
                        let w = g.edges[e as usize].to;
                        let wu = w as usize;
                        if w != sink && (pins.contains(&w) || sources.contains(&w)) {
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
                            heap.push((Reverse(((c + h(w)) * 1000.0) as u64), w));
                        }
                    }
                }
                if !found {
                    return Err(format!("net `{}`: no path to a sink (unroutable)", net.name));
                }
                let mut v = sink;
                while !tree.contains(&v) {
                    let e = prev[v as usize];
                    edges.push(e);
                    tree.insert(v);
                    v = g.edges[e as usize].from;
                }
            }
            let tree: Vec<NodeId> = tree.into_iter().collect();
            for &v in &tree {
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
