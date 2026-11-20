//! Independent post-route check: read the generated configuration back and follow
//! every net from each of its sinks to its driver through the switches that are
//! actually turned on. This catches packing/routing/bitgen bugs before a bitstream
//! ever reaches a board.

use std::collections::HashSet;

use prjcombine_virtex2::bitstream::Bitstream;
use prjcombine_virtex2::expanded::ExpandedDevice;

use super::route::NetReq;
use crate::graph::{NodeId, RoutingGraph};

pub fn check_connectivity(
    edev: &ExpandedDevice,
    g: &RoutingGraph,
    bs: &Bitstream,
    nets: &[NetReq],
) -> Result<(), String> {
    for net in nets {
        let srcs: HashSet<NodeId> = net.sources.iter().copied().collect();
        for &sink in &net.sinks {
            let mut cur = sink;
            let mut seen = HashSet::new();
            while !srcs.contains(&cur) {
                if !seen.insert(cur) {
                    return Err(format!("net `{}`: routing loop at {}", net.name, g.name(edev, cur)));
                }
                let fanin = &g.fanin[cur as usize];
                let on: Vec<u32> = fanin.iter().copied().filter(|&e| g.edge_on(bs, e)).collect();
                let next = match on.as_slice() {
                    [e] => g.edges[*e as usize].from,
                    [] => {
                        // No explicitly-set switch: accept a single permanent connection or
                        // a single switch whose (all-zero) setting matches.
                        let quiet: Vec<u32> =
                            fanin.iter().copied().filter(|&e| g.config_matches(bs, e)).collect();
                        match quiet.as_slice() {
                            [e] => g.edges[*e as usize].from,
                            _ => {
                                return Err(format!(
                                    "net `{}`: {} is not driven (sink {}; {} candidate drivers)",
                                    net.name,
                                    g.name(edev, cur),
                                    g.name(edev, sink),
                                    quiet.len()
                                ));
                            }
                        }
                    }
                    many => {
                        return Err(format!(
                            "net `{}`: {} has {} drivers turned on",
                            net.name,
                            g.name(edev, cur),
                            many.len()
                        ));
                    }
                };
                cur = next;
            }
        }
    }
    Ok(())
}
