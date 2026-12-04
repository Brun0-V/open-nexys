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
