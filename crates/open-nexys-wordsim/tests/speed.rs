//! Raw speed (`cargo test --release -p open-nexys-wordsim -- --ignored --nocapture`).
use open_nexys_wordsim::{Options, Sim};

#[test]
#[ignore]
fn raw_speed() {
    for name in ["compare", "sevenseg", "stress", "arith"] {
        let json = std::fs::read_to_string(format!(
            "{}/../open-nexys-core/tests/netlists/{name}.json",
            env!("CARGO_MANIFEST_DIR")
        ))
        .unwrap();
        for interpret in [false, true] {
            let watch = vec![vec![("led".to_string(), 0, true)]];
            let mut sim =
                Sim::new(&json, name, &Options { clock: Some("clk".into()), interpret, watch }).unwrap();
            let sw = sim.input("sw").unwrap();
            sim.set_input(sw, 0x5a);
            let n = 20_000_000u64;
            let t = std::time::Instant::now();
            sim.run(n).unwrap();
            let s = t.elapsed().as_secs_f64();
            eprintln!(
                "{name} {}: {:.2}x real time, LD0 {:?}, {:?}",
                if interpret { "interp" } else { "jit" },
                n as f64 / s / 50e6,
                sim.take_counts(),
                sim.program().stats
            );
        }
    }
}
