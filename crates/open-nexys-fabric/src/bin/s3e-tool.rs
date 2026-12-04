//! Developer tool: inspect Spartan-3E bitstreams with the embedded database.
use open_nexys_fabric::{Fabric, bit_payload, decode::Decoder};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = std::env::args().collect();
    if args.get(1).map(String::as_str) == Some("compare") {
        return compare(&args[2..]);
    }
    if args.get(1).map(String::as_str) == Some("nlsim") {
        // s3e-tool nlsim NETLIST.json CYCLES STIM_OUT TRACE_OUT: simulate the netlist with
        // random inputs (all inputs except `clk`); writes the stimulus and the outputs, one
        // line per cycle, for comparison with other simulators.
        use open_nexys_fabric::pnr::netlist::{PortDir, parse_yosys_json};
        let json = std::fs::read_to_string(&args[2])?;
        let cycles: usize = args[3].parse()?;
        let nl = parse_yosys_json(&json, None)?;
        let inputs: Vec<String> = nl
            .ports
            .iter()
            .filter(|p| p.dir != PortDir::Output && p.name != "clk")
            .map(|p| p.name.clone())
            .collect();
        let outputs: Vec<String> =
            nl.ports.iter().filter(|p| p.dir != PortDir::Input).map(|p| p.name.clone()).collect();
        let mut seed = 0x1234_5678_9abc_def1u64;
        let stim: Vec<Vec<bool>> = (0..cycles)
            .map(|_| {
                inputs
                    .iter()
                    .map(|_| {
                        seed ^= seed << 13;
                        seed ^= seed >> 7;
                        seed ^= seed << 17;
                        seed.is_multiple_of(4)
                    })
                    .collect()
            })
            .collect();
        let mut sim = open_nexys_fabric::pnr::sim::NetlistSim::new(&nl)?;
        let trace = sim.run(&inputs, &outputs, &[], cycles, &stim);
        let mut st = format!("// inputs: {}\n", inputs.join(" "));
        for row in &stim {
            st.extend(row.iter().map(|&b| if b { '1' } else { '0' }));
            st.push('\n');
        }
        std::fs::write(&args[4], st)?;
        let mut tr = format!("// outputs: {}\n", outputs.join(" "));
        for (outs, _) in &trace {
            tr.extend(outs.iter().map(|o| o.to_string()));
            tr.push('\n');
        }
        std::fs::write(&args[5], tr)?;
        return Ok(());
    }
    if args.get(1).map(String::as_str) == Some("pnr") {
        // s3e-tool pnr NETLIST.json FILE.ucf OUT.bit
        let json = std::fs::read_to_string(&args[2])?;
        let ucf = std::fs::read_to_string(&args[3])?;
        let mut pins = std::collections::HashMap::new();
        for stmt in ucf.lines().map(|l| l.split('#').next().unwrap()).collect::<Vec<_>>().join(" ").split(';')
        {
            let t: Vec<&str> = stmt.split_whitespace().collect();
            if t.len() >= 5 && t[0].eq_ignore_ascii_case("NET") && t[2].eq_ignore_ascii_case("LOC") {
                pins.insert(t[1].trim_matches('"').to_string(), t[4].trim_matches('"').to_string());
            }
        }
        let fabric = Fabric::load()?;
        let t = std::time::Instant::now();
        let out = open_nexys_fabric::pnr::run(
            &fabric,
            &json,
            None,
            &pins,
            &open_nexys_fabric::pnr::Options {
                startup_jtag: std::env::var("CCLK").is_err(),
                device: std::env::var("DEVICE").unwrap_or_else(|_| "xc3s500e".into()),
                sim_cycles: std::env::var("SIM").ok().and_then(|v| v.parse().ok()).unwrap_or(3000),
                ..Default::default()
            },
            &mut |m| println!("{m}"),
        )
        .map_err(|e| format!("pnr failed: {e}"))?;
        std::fs::write(&args[4], &out.bit)?;
        println!("{:?}", out.summary);
        println!("wrote {} ({} bytes) in {:.1}s", args[4], out.bit.len(), t.elapsed().as_secs_f64());
        return Ok(());
    }
    let (cmd, file) = match args.as_slice() {
        [_, cmd, file] => (cmd.as_str(), file.as_str()),
        _ => {
            eprintln!("usage: s3e-tool decode|stats|roundtrip FILE.bit");
            std::process::exit(2);
        }
    };
    let data = std::fs::read(file)?;
    let (part, payload) = bit_payload(&data)?;
    let fabric = Fabric::load()?;
    let devname = format!("xc{}", part.trim_start_matches("xc").split("fg").next().unwrap_or(""));
    let devname = if part.is_empty() { "xc3s500e".to_string() } else { devname };
    let (_dev, chip) = fabric.device(&devname)?;
    let edev = chip.expand_grid(&fabric.db.int);
    let bs = edev.parse_bitstream(payload, None);
    let dec = Decoder { edev: &edev, bs: &bs };
    let tiles = dec.decode();
    match cmd {
        "decode" => {
            for (tile, feats) in &tiles {
                println!("{tile}");
                for f in feats {
                    println!("    {f}");
                }
            }
        }
        "stats" => {
            let mut by_class = std::collections::BTreeMap::<String, (usize, usize)>::new();
            for (tile, feats) in &tiles {
                let class = tile.split('@').next().unwrap().to_string();
                let e = by_class.entry(class).or_default();
                e.0 += 1;
                e.1 += feats.len();
            }
            println!("device {devname}: {} frames x {} bits", edev.frame_info.len(), edev.frame_len);
            for (class, (n, f)) in by_class {
                println!("{class:<24} {n:>5} tiles used {f:>7} features");
            }
        }
        "roundtrip" => {
            let again = open_nexys_fabric::write::encode(&bs);
            if again == payload {
                println!("roundtrip: byte-identical ({} bytes)", again.len());
            } else {
                let first = again.iter().zip(payload).position(|(a, b)| a != b);
                println!(
                    "roundtrip: DIFFERENT (ours {} bytes, original {}), first difference at byte {first:?}",
                    again.len(),
                    payload.len()
                );
                std::process::exit(1);
            }
        }
        "trace" => {
            // Follow ISE's routing backwards from every IO output pin (O1 of each IOI).
            let t = std::time::Instant::now();
            let g = open_nexys_fabric::graph::RoutingGraph::build(&edev);
            println!(
                "graph: {} nodes, {} edges, built in {:.1}s",
                g.wires.len(),
                g.edges.len(),
                t.elapsed().as_secs_f64()
            );
            let db = &fabric.db.int;
            let target =
                std::env::var("TRACE").unwrap_or_else(|_| "X35Y26.IMUX_DATA[24],X35Y26.IMUX_DATA[25]".into());
            for (n, w) in g.wires.iter().enumerate() {
                let name = w.to_string(db);
                if !target.split(',').any(|t| name.ends_with(t)) {
                    continue;
                }
                let mut cur = n as u32;
                let mut path = vec![name.clone()];
                if std::env::var("DEBUG").is_ok() {
                    println!("{name}: {} drivers", g.fanin[n].len());
                }
                let mut guard = 0;
                loop {
                    let active: Vec<u32> =
                        g.fanin[cur as usize].iter().copied().filter(|&e| g.edge_on(&bs, e)).collect();
                    match active.as_slice() {
                        [e] => {
                            cur = g.edges[*e as usize].from;
                            path.push(g.name(&edev, cur));
                        }
                        [] => break,
                        many => {
                            path.push(format!("<{} active drivers>", many.len()));
                            break;
                        }
                    }
                    guard += 1;
                    if guard > 64 {
                        path.push("...".into());
                        break;
                    }
                }
                if path.len() > 1 {
                    println!("{}", path.join("  <-  "));
                }
            }
        }
        "fwd" => {
            // Follow routing forward from FROM (wire name suffix) through switches that are on.
            let g = open_nexys_fabric::graph::RoutingGraph::build(&edev);
            let from = std::env::var("FROM").unwrap_or_default();
            let start: Vec<u32> =
                (0..g.wires.len() as u32).filter(|&n| g.name(&edev, n).ends_with(&from)).collect();
            let mut stack: Vec<(u32, usize)> = start.into_iter().map(|n| (n, 0)).collect();
            let mut seen = std::collections::HashSet::new();
            while let Some((n, d)) = stack.pop() {
                if !seen.insert(n) || d > 40 {
                    continue;
                }
                let on_in: Vec<u32> =
                    g.fanin[n as usize].iter().copied().filter(|&e| g.edge_on(&bs, e)).collect();
                let perm_in = g.fanin[n as usize].iter().filter(|&&e| g.is_permanent(e)).count();
                println!(
                    "{}{} (fanin: {} on, {} permanent, {} total)",
                    "  ".repeat(d),
                    g.name(&edev, n),
                    on_in.len(),
                    perm_in,
                    g.fanin[n as usize].len()
                );
                for &e in &g.fanout[n as usize] {
                    if g.edge_on(&bs, e) || (g.is_permanent(e) && d < 3) {
                        stack.push((g.edges[e as usize].to, d + 1));
                    }
                }
            }
        }
        "regs" => {
            for (r, v) in &bs.regs {
                println!("{r:?} = {v:#010x}");
            }
        }
        _ => eprintln!("unknown command {cmd}"),
    }
    Ok(())
}

/// s3e-tool compare A.bit B.bit PINS.ucf STIM.txt CYCLES
///
/// STIM: `inputs a b c` on the first line, then `CYCLE PORT VALUE` lines (sorted).
/// Every UCF net that is not an input (and not on the clock pin B8) is compared.
fn compare(args: &[String]) -> Result<(), Box<dyn std::error::Error>> {
    use open_nexys_fabric::pnr::gatesim::{Circuit, pad_bel};
    let [a, b, ucf, stim, cycles] = args else {
        return Err("usage: s3e-tool compare A.bit B.bit PINS.ucf STIM.txt CYCLES".into());
    };
    let cycles: usize = cycles.parse()?;
    let ucf = std::fs::read_to_string(ucf)?;
    let mut pins: Vec<(String, String)> = Vec::new();
    for stmt in ucf.lines().map(|l| l.split('#').next().unwrap()).collect::<Vec<_>>().join(" ").split(';') {
        let t: Vec<&str> = stmt.split_whitespace().collect();
        if t.len() >= 5 && t[0].eq_ignore_ascii_case("NET") && t[2].eq_ignore_ascii_case("LOC") {
            pins.push((t[1].trim_matches('"').to_string(), t[4].trim_matches('"').to_string()));
        }
    }
    let stim_text = std::fs::read_to_string(stim)?;
    let mut lines = stim_text.lines();
    let input_names: Vec<String> =
        lines.next().unwrap_or("").split_whitespace().skip(1).map(str::to_string).collect();
    let mut events: Vec<(usize, usize, bool)> = Vec::new();
    for l in lines {
        let t: Vec<&str> = l.split_whitespace().collect();
        if t.len() == 3 {
            let idx = input_names.iter().position(|n| n == t[1]).ok_or("unknown input in stimulus")?;
            events.push((t[0].parse()?, idx, t[2] == "1"));
        }
    }
    let fabric = Fabric::load()?;
    let (_, chip) = fabric.device("xc3s500e")?;
    let edev = chip.expand_grid(&fabric.db.int);
    let g = open_nexys_fabric::graph::RoutingGraph::build(&edev);
    let mut ins = Vec::new();
    let mut outs = Vec::new();
    for (net, pin) in &pins {
        if pin.eq_ignore_ascii_case("B8") {
            continue;
        }
        let bel = pad_bel(&fabric, &edev, "xc3s500e", "fg320", pin)?;
        if input_names.contains(net) {
            ins.push((net.clone(), bel));
        } else {
            outs.push((net.clone(), bel));
        }
    }
    // Inputs in stimulus order.
    ins.sort_by_key(|(n, _)| input_names.iter().position(|x| x == n));
    let mut traces = Vec::new();
    for file in [a, b] {
        let data = std::fs::read(file)?;
        let (_, payload) = bit_payload(&data)?;
        let bs = edev.parse_bitstream(payload, None);
        let c = Circuit::extract(&edev, &g, &bs, &ins, &outs).map_err(|e| format!("{file}: {e}"))?;
        let (n, f) = c.stats();
        let t = std::time::Instant::now();
        let mut ev = 0;
        let mut changes: Vec<(usize, usize, bool)> = Vec::new();
        let mut last: Vec<Option<bool>> = vec![None; outs.len()];
        c.run(
            cycles,
            &mut |cyc, v| {
                while ev < events.len() && events[ev].0 <= cyc {
                    v[events[ev].1] = events[ev].2;
                    ev += 1;
                }
            },
            &mut |cyc, o| {
                for (i, &x) in o.iter().enumerate() {
                    if last[i] != Some(x) {
                        changes.push((cyc, i, x));
                        last[i] = Some(x);
                    }
                }
            },
        );
        println!(
            "{file}: {n} nodes, {f} flip-flops in the output cone; {cycles} cycles in {:.1}s; {} output changes",
            t.elapsed().as_secs_f64(),
            changes.len()
        );
        if let Ok(dir) = std::env::var("DUMP") {
            let name = std::path::Path::new(file).file_stem().unwrap().to_string_lossy().into_owned();
            let text: String =
                changes.iter().map(|c| format!("{} {} {}\n", c.0, outs[c.1].0, c.2 as u8)).collect();
            std::fs::write(format!("{dir}/{name}.changes"), text)?;
        }
        traces.push(changes);
    }
    let (ta, tb) = (&traces[0], &traces[1]);
    match ta.iter().zip(tb.iter()).position(|(x, y)| x != y) {
        None if ta.len() == tb.len() => {
            println!("IDENTICAL: all {} output changes match cycle for cycle", ta.len());
            let mut per: Vec<usize> = vec![0; outs.len()];
            for &(_, i, _) in ta {
                per[i] += 1;
            }
            for (i, (n, _)) in outs.iter().enumerate() {
                print!("{n}:{} ", per[i]);
            }
            println!();
            let mut fin = vec![false; outs.len()];
            for &(_, i, v) in ta {
                fin[i] = v;
            }
            let led: String = (0..8)
                .rev()
                .map(|k| {
                    outs.iter()
                        .position(|(n, _)| *n == format!("led<{k}>"))
                        .map(|i| if fin[i] { '1' } else { '0' })
                        .unwrap_or('?')
                })
                .collect();
            println!("final LEDs: {led}");
        }
        pos => {
            let i = pos.unwrap_or(ta.len().min(tb.len()));
            println!(
                "DIFFERENT at change #{i}: A={:?} B={:?}",
                ta.get(i).map(|x| (x.0, &outs[x.1].0, x.2)),
                tb.get(i).map(|x| (x.0, &outs[x.1].0, x.2))
            );
            for (label, t) in [("A", ta), ("B", tb)] {
                let shown: Vec<String> = t
                    .iter()
                    .skip(i.saturating_sub(2))
                    .take(24)
                    .map(|x| format!("{}:{}={}", x.0, outs[x.1].0, x.2 as u8))
                    .collect();
                println!("{label}: {}", shown.join("  "));
            }
            std::process::exit(1);
        }
    }
    Ok(())
}
