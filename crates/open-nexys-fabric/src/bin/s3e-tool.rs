//! Developer tool: inspect Spartan-3E bitstreams with the embedded database.
use open_nexys_fabric::{Fabric, bit_payload, decode::Decoder};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = std::env::args().collect();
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
        "regs" => {
            for (r, v) in &bs.regs {
                println!("{r:?} = {v:#010x}");
            }
        }
        _ => eprintln!("unknown command {cmd}"),
    }
    Ok(())
}
