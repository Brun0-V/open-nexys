//! The compiled simulator against Yosys's own (`sim`) on a design with every kind of cell
//! and clocking it handles (`designs/features.v`; the netlist and the expected outputs are
//! committed: CI has no Yosys). Interpreted and as machine code.

use open_nexys_wordsim::{Options, Sim};

#[test]
fn matches_yosys_sim() {
    let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/designs/");
    let json = std::fs::read_to_string(format!("{dir}features.json")).unwrap();
    let expected = std::fs::read_to_string(format!("{dir}features.expected")).unwrap();
    for interpret in [true, false] {
        for line in expected.lines() {
            let mut f = line.split_whitespace();
            let sw = u64::from_str_radix(f.next().unwrap(), 16).unwrap();
            let btn = u64::from_str_radix(f.next().unwrap(), 16).unwrap();
            let rows: Vec<&str> = f.collect();
            let mut sim = Sim::new(&json, "features", &Options { interpret, ..Default::default() }).unwrap();
            assert_eq!(sim.compiled(), !interpret);
            let (i_sw, i_btn) = (sim.input("sw").unwrap(), sim.input("btn").unwrap());
            sim.set_input(i_sw, sw);
            sim.set_input(i_btn, btn);
            let outs: Vec<usize> =
                ["led", "seg", "dp", "an"].iter().map(|n| sim.output(n).unwrap()).collect();
            sim.run(0).unwrap();
            for (cycle, row) in rows.iter().enumerate() {
                if cycle > 0 {
                    sim.run(1).unwrap();
                }
                let got: Vec<String> = outs
                    .iter()
                    .map(|&o| {
                        let w = sim.program().outputs[o].w as usize;
                        format!("{:0w$b}", sim.outputs()[o])
                    })
                    .collect();
                assert_eq!(
                    got.join("/"),
                    *row,
                    "sw {sw:02x} btn {btn:x}, cycle {cycle}, interpret {interpret}"
                );
            }
        }
    }
}

/// `$bmux` (what Yosys makes of an array read with a variable index): S picks one of A's
/// words.
#[test]
fn reads_a_word_with_bmux() {
    let words: [u64; 4] = [0x3, 0xa, 0x5, 0xc];
    let a: Vec<String> = (0..16).map(|i| format!("\"{}\"", words[i / 4] >> (i % 4) & 1)).collect();
    let json = format!(
        r#"{{"modules": {{"m": {{
            "ports": {{"s": {{"direction": "input", "bits": [2, 3]}},
                       "y": {{"direction": "output", "bits": [4, 5, 6, 7]}}}},
            "cells": {{"b": {{"type": "$bmux",
                "parameters": {{"WIDTH": "00000000000000000000000000000100",
                                "S_WIDTH": "00000000000000000000000000000010"}},
                "connections": {{"A": [{}], "S": [2, 3], "Y": [4, 5, 6, 7]}}}}}},
            "netnames": {{"s": {{"bits": [2, 3]}}, "y": {{"bits": [4, 5, 6, 7]}}}}}}}}}}"#,
        a.join(", ")
    );
    for interpret in [true, false] {
        let mut sim = Sim::new(&json, "m", &Options { interpret, ..Default::default() }).unwrap();
        let (s, y) = (sim.input("s").unwrap(), sim.output("y").unwrap());
        for (i, want) in words.iter().enumerate() {
            sim.set_input(s, i as u64);
            sim.run(0).unwrap();
            assert_eq!(sim.outputs()[y], *want, "S = {i}, interpret {interpret}");
        }
    }
}

/// A register loaded with a constant (`q <= '1'` in a clocked process) takes it at the
/// first edge, though nothing it reads ever changes.
#[test]
fn loads_a_constant_at_the_first_edge() {
    // Enough other registers that the edges skip the quiet ones.
    let mut cells = vec![r#""k": {"type": "$dff", "parameters": {"WIDTH": "1", "CLK_POLARITY": "1"},
        "connections": {"CLK": [2], "D": ["1"], "Q": [3]}}"#
        .to_string()];
    for i in 0..6 {
        cells.push(format!(
            r#""r{i}": {{"type": "$dff", "parameters": {{"WIDTH": "1", "CLK_POLARITY": "1"}},
            "connections": {{"CLK": [2], "D": [{}], "Q": [{}]}}}}"#,
            if i == 0 { 4 } else { 10 + i - 1 },
            10 + i
        ));
    }
    let json = format!(
        r#"{{"modules": {{"m": {{
            "ports": {{"clk": {{"direction": "input", "bits": [2]}},
                       "d": {{"direction": "input", "bits": [4]}},
                       "q": {{"direction": "output", "bits": [3]}},
                       "o": {{"direction": "output", "bits": [15]}}}},
            "cells": {{{}}},
            "netnames": {{}}}}}}}}"#,
        cells.join(", ")
    );
    for interpret in [true, false] {
        let opts = Options { interpret, clock: Some("clk".into()), ..Default::default() };
        let mut sim = Sim::new(&json, "m", &opts).unwrap();
        let q = sim.output("q").unwrap();
        assert_eq!(sim.outputs()[q], 0, "before the first edge");
        sim.run(3).unwrap();
        assert_eq!(sim.outputs()[q], 1, "interpret {interpret}");
    }
}
