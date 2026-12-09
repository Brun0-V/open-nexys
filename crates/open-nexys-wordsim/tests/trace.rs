//! The machine code against the interpreter on long runs: every change of every output
//! (the trace callback), the watch counts, a run stopped by the callback.
use open_nexys_wordsim::{Options, Sim, TraceCb};

fn netlist(name: &str) -> String {
    let dir = env!("CARGO_MANIFEST_DIR");
    let path = if name == "features" || name == "quiet" {
        format!("{dir}/tests/designs/{name}.json")
    } else {
        format!("{dir}/../open-nexys-core/tests/netlists/{name}.json")
    };
    std::fs::read_to_string(path).unwrap()
}

/// Every change of the outputs over runs with changing inputs: (cycle, outputs).
fn changes(
    json: &str,
    top: &str,
    interpret: bool,
    stop_every: Option<u64>,
) -> (Vec<(u64, Vec<u64>)>, Vec<u64>) {
    let probe = Sim::new(json, top, &Options { interpret: true, ..Default::default() }).unwrap();
    let outs: Vec<(String, u8)> =
        probe.program().outputs.iter().flat_map(|p| (0..p.w).map(move |b| (p.name.clone(), b))).collect();
    let watch: Vec<Vec<(String, u8, bool)>> = outs
        .iter()
        .take(20)
        .enumerate()
        .map(|(i, (n, b))| {
            let mut t = vec![(n.clone(), *b, i % 2 == 0)];
            if i % 3 == 0 && outs.len() > 1 {
                let (m, c) = &outs[(i * 5 + 1) % outs.len()];
                if (m, c) != (n, b) {
                    t.push((m.clone(), *c, false));
                }
            }
            t
        })
        .collect();
    let mut sim = Sim::new(json, top, &Options { interpret, watch, ..Default::default() }).unwrap();
    for i in 0..sim.program().outputs.len() {
        sim.set_trace(i, u64::MAX);
    }
    let names: Vec<String> = sim.program().inputs.iter().map(|p| p.name.clone()).collect();
    let mut log = vec![];
    let mut counts = vec![0u64; 0];
    let mut t0 = 0u64;
    let mut seed = 12345u64;
    for step in 0..40 {
        seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        for (k, n) in names.iter().enumerate() {
            if n != "clk" {
                sim.set_input(k, seed >> (k * 7 % 50));
            }
        }
        let mut n = 500 + (seed >> 40) % 40000;
        if step == 20 {
            sim.reset().unwrap();
        }
        while n > 0 {
            let mut seen = 0;
            let mut f = |i: u64, o: &[u64]| {
                log.push((t0 + i, o.to_vec()));
                seen += 1;
                stop_every.is_some_and(|k| seen % k == 0)
            };
            let ran = sim.run_traced(n, Some(&mut TraceCb { outputs: o_len(&probe), f: &mut f })).unwrap();
            t0 += ran;
            n -= ran;
        }
        let c = sim.take_counts();
        if counts.is_empty() {
            counts = c;
        } else {
            for (a, b) in counts.iter_mut().zip(c) {
                *a += b;
            }
        }
    }
    (log, counts)
}

fn o_len(s: &Sim) -> usize {
    s.program().outputs.len()
}

#[test]
fn machine_code_matches_the_interpreter() {
    for (name, top) in [
        ("quiet", "quiet"),
        ("features", "features"),
        ("stress", "stress"),
        ("arith", "arith"),
        ("sevenseg", "sevenseg"),
        ("compare", "compare"),
    ] {
        let json = netlist(name);
        let (a, ca) = changes(&json, top, true, None);
        let (b, cb) = changes(&json, top, false, None);
        assert!(!a.is_empty(), "{name}: no change at all");
        assert_eq!(a.len(), b.len(), "{name}: number of changes");
        for (x, y) in a.iter().zip(&b) {
            assert_eq!(x, y, "{name}");
        }
        assert_eq!(ca, cb, "{name}: counts");
        // Stopped every few changes and run on: the same.
        let (c, cc) = changes(&json, top, false, Some(3));
        assert_eq!(a, c, "{name}: stopped and resumed");
        assert_eq!(ca, cc, "{name}: counts, stopped and resumed");
        eprintln!("{name}: {} changes", a.len());
    }
}
