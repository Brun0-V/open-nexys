//! The RTL schematic layout on real Yosys `prep` netlists (`tests/rtl/*.rtl.json`, written
//! by `open-nexys rtl` from small but realistic designs: UART with state machines, a VGA
//! hierarchy with generics, a RAM FIFO, Verilog with parameters and generate, an ALU, a
//! tangle of logic, a two-level counter). Every module of every design must lay out
//! without overlapping boxes, without wires or labels running over boxes, without labels
//! printed over each other, and with every input bit accounted for.

use open_nexys_core::rtl::{Netlist, NodeKind, Schematic, LABEL_PX};

fn designs() -> Vec<(String, Netlist)> {
    let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/rtl");
    let mut out = Vec::new();
    for e in std::fs::read_dir(dir).unwrap() {
        let p = e.unwrap().path();
        if p.to_string_lossy().ends_with(".rtl.json") {
            let name = p.file_name().unwrap().to_string_lossy().into_owned();
            out.push((name, Netlist::load(&p).unwrap()));
        }
    }
    out.sort_by(|a, b| a.0.cmp(&b.0));
    assert!(out.len() >= 10, "fixtures missing");
    out
}

#[derive(Debug, Clone, Copy)]
struct R {
    x0: f32,
    y0: f32,
    x1: f32,
    y1: f32,
}

impl R {
    fn overlaps(&self, o: &R) -> bool {
        self.x0 < o.x1 && o.x0 < self.x1 && self.y0 < o.y1 && o.y0 < self.y1
    }
    fn contains(&self, x: f32, y: f32) -> bool {
        x > self.x0 + 1.0 && x < self.x1 - 1.0 && y > self.y0 + 1.0 && y < self.y1 - 1.0
    }
}

fn boxes(s: &Schematic) -> Vec<R> {
    s.nodes.iter().map(|n| R { x0: n.x, y0: n.y, x1: n.x + n.w, y1: n.y + n.h }).collect()
}

/// Where the labels are drawn (as in `Schematic::to_svg` and the GUI): names at output pins
/// to the right and above, text at input pins to the left.
fn labels(s: &Schematic) -> Vec<(String, R)> {
    let mut out = Vec::new();
    for (i, n) in s.nodes.iter().enumerate() {
        for (p, pin) in n.outputs.iter().enumerate() {
            let t = s.source_label(i, p);
            if !t.is_empty() {
                let (x, y) = (n.x + n.w, n.y + pin.dy);
                out.push((
                    t.clone(),
                    R {
                        x0: x + 4.0,
                        y0: y - 13.0,
                        x1: x + 4.0 + t.chars().count() as f32 * LABEL_PX,
                        y1: y - 3.0,
                    },
                ));
            }
        }
        for (p, pin) in n.inputs.iter().enumerate() {
            let w = s.sink_text_width(i, p);
            if w > 5.0 {
                let (x, y) = (n.x, n.y + pin.dy);
                out.push((
                    format!("{}.{} input text", n.title, pin.name),
                    R { x0: x - w, y0: y - 6.0, x1: x - 4.0, y1: y + 5.0 },
                ));
            }
        }
    }
    out
}

#[test]
fn every_module_lays_out_cleanly() {
    let mut checked = 0;
    for (file, nl) in designs() {
        for module in nl.modules.keys() {
            let s = Schematic::layout(&nl, module).unwrap();
            let what = format!("{file} / {}", nl.name_of(module));
            let bx = boxes(&s);
            for i in 0..bx.len() {
                for j in i + 1..bx.len() {
                    assert!(
                        !bx[i].overlaps(&bx[j]),
                        "{what}: {} overlaps {}",
                        s.nodes[i].title,
                        s.nodes[j].title
                    );
                }
            }
            // Wires (curves sampled, loops along their runs) stay off other boxes.
            for w in s.wires.iter().filter(|w| !w.stub) {
                let ((x0, _), (x1, _)) = s.wire_ends(w);
                let loops = w.feedback || x1 <= x0;
                let pts = if loops { s.feedback_path(w) } else { s.wire_points(w) };
                for seg in pts.windows(2) {
                    let ((ax, ay), (bx2, by)) = (seg[0], seg[1]);
                    for t in 1..24 {
                        let t = t as f32 / 24.0;
                        let (x, y) = if loops {
                            (ax + (bx2 - ax) * t, ay + (by - ay) * t)
                        } else {
                            let u = 1.0 - t;
                            let (a, b) = (u * u * u + 3.0 * u * u * t, 3.0 * u * t * t + t * t * t);
                            (ax * a + bx2 * b, ay * a + by * b)
                        };
                        for (i, r) in bx.iter().enumerate() {
                            if i != w.from.0 && i != w.to.0 {
                                assert!(!r.contains(x, y), "{what}: wire {} ({}#{} L{} -> {}#{} L{}, loop {loops}, via {:?}) runs over {} L{} at ({x},{y}) box {:?}", w.label, s.nodes[w.from.0].title, w.from.1, s.nodes[w.from.0].layer, s.nodes[w.to.0].title, w.to.1, s.nodes[w.to.0].layer, w.via, s.nodes[i].title, s.nodes[i].layer, r);
                            }
                        }
                    }
                }
            }
            // Labels: not over each other, not over boxes, not off the drawing.
            let ls = labels(&s);
            for (t, r) in &ls {
                assert!(
                    r.x0 >= 0.0 && r.x1 <= s.width + 1.0,
                    "{what}: label {t:?} is off the drawing ({r:?}, width {})",
                    s.width
                );
            }
            for (a, (ta, ra)) in ls.iter().enumerate() {
                for (tb, rb) in &ls[a + 1..] {
                    assert!(!ra.overlaps(rb), "{what}: label {ta:?} is printed over {tb:?}");
                }
                for (i, r) in bx.iter().enumerate() {
                    assert!(!ra.overlaps(r), "{what}: label {ta:?} is printed over box {}", s.nodes[i].title);
                }
            }
            // Every input bit is shown: by a wire or stub, or in the pin's constant pattern.
            for (i, n) in s.nodes.iter().enumerate() {
                if n.kind == NodeKind::Inout {
                    continue;
                }
                for (p, pin) in n.inputs.iter().enumerate() {
                    let wired: usize = s.wires.iter().filter(|w| w.to == (i, p)).map(|w| w.width).sum();
                    let shown = match &pin.constant {
                        Some(c) if c.contains('\'') || c.len() == 1 => pin.width - wired, // all constant
                        Some(c) => c.chars().filter(|&ch| ch != '_').count(),
                        None => 0,
                    };
                    assert_eq!(
                        wired + shown,
                        pin.width,
                        "{what}: {}.{} has bits that are not shown",
                        n.title,
                        pin.name
                    );
                }
            }
            checked += 1;
        }
    }
    assert!(checked >= 17, "only {checked} modules");
}

#[test]
fn case_statements_get_one_input_per_case() {
    let nl = designs().into_iter().find(|(f, _)| f == "alu.rtl.json").unwrap().1;
    let s = Schematic::layout(&nl, &nl.top).unwrap();
    let pmux = s.nodes.iter().find(|n| n.title == "MUX (parallel)").unwrap();
    let names: Vec<&str> = pmux.inputs.iter().map(|p| p.name.as_str()).collect();
    assert_eq!(names, ["case 0", "when 0", "case 1", "when 1", "case 2", "when 2", "else"]);
    assert!(pmux.inputs.iter().filter(|p| p.name.starts_with("case")).all(|p| p.width == 8));
}

#[test]
fn ports_keep_declaration_order() {
    let nl = designs().into_iter().find(|(f, _)| f == "uart.rtl.json").unwrap().1;
    let tx = nl.modules.keys().find(|k| k.starts_with("uart_tx")).unwrap();
    let names: Vec<&str> = nl.modules[tx].ports.iter().map(|p| p.name.as_str()).collect();
    assert_eq!(names, ["clk", "rst", "start", "data", "tx", "busy"]);
    let top: Vec<&str> = nl.modules[&nl.top].ports.iter().map(|p| p.name.as_str()).collect();
    assert_eq!(top, ["clk", "btn", "rx", "tx", "led"]);
    // And drawn in that order, top to bottom.
    let s = Schematic::layout(&nl, &nl.top).unwrap();
    let mut ins: Vec<&_> = s.nodes.iter().filter(|n| n.kind == NodeKind::Input).collect();
    ins.sort_by(|a, b| a.y.total_cmp(&b.y));
    assert_eq!(ins.iter().map(|n| n.title.as_str()).collect::<Vec<_>>(), ["clk", "btn", "rx"]);
}

#[test]
fn long_pipelines_wrap_into_bands() {
    let nl = designs().into_iter().find(|(f, _)| f == "r_big.rtl.json").unwrap().1;
    let s = Schematic::layout(&nl, &nl.top).unwrap();
    let bands = s.bands.iter().max().unwrap() + 1;
    assert!(bands >= 3, "a 64-stage pipeline should wrap ({bands} band)");
    let aspect = s.width / s.height;
    assert!((0.8..4.0).contains(&aspect), "{} x {}", s.width, s.height);
    // Wires between bands are stubs; none is drawn across.
    for w in &s.wires {
        if s.bands[s.nodes[w.from.0].layer] != s.bands[s.nodes[w.to.0].layer] {
            assert!(w.stub, "{w:?}");
        }
    }
}

#[test]
fn input_labels_never_misstate_bits() {
    for (file, nl) in designs() {
        for module in nl.modules.keys() {
            let s = Schematic::layout(&nl, module).unwrap();
            for (i, n) in s.nodes.iter().enumerate() {
                for (p, pin) in n.inputs.iter().enumerate() {
                    let text = s.sink_label(i, p);
                    let what =
                        format!("{file} / {} / {}.{}: {text:?}", nl.name_of(module), n.title, pin.name);
                    // `?` means driven by nothing: only where the bit pattern says so.
                    let undriven = pin.constant.as_deref().is_some_and(|c| c.contains('?'));
                    assert!(!text.split(", ").any(|t| t.ends_with('?')) || undriven, "{what}");
                    // Every wire says which bits it carries and where they land.
                    assert!(!text.contains("bits]"), "{what}");
                }
            }
        }
    }
}

#[test]
fn reordered_bits_keep_their_mapping() {
    // mix = {a[3:0], 4'b1010, b, 3'b0, a[7:4]}
    let nl = designs().into_iter().find(|(f, _)| f == "edge_concat.rtl.json").unwrap().1;
    let s = Schematic::layout(&nl, &nl.top).unwrap();
    let i = s.nodes.iter().position(|n| n.title == "mix").unwrap();
    assert_eq!(s.sink_label(i, 0), "[15:12]: a[3:0], [7]: b, [3:0]: a[7:4]");
    assert_eq!(s.nodes[i].inputs[0].constant.as_deref(), Some("____1010_000____"));
}

#[test]
fn loops_keep_clear_of_labels_and_each_other() {
    use open_nexys_core::rtl::LANE;
    for (file, nl) in designs() {
        for module in nl.modules.keys() {
            let s = Schematic::layout(&nl, module).unwrap();
            let what = format!("{file} / {}", nl.name_of(module));
            let ls = labels(&s);
            // Vertical runs of loops: (x, y0, y1, wire).
            let mut runs: Vec<(f32, f32, f32, usize)> = Vec::new();
            for (k, w) in s.wires.iter().enumerate().filter(|(_, w)| w.feedback && !w.stub) {
                for seg in s.feedback_path(w).windows(2) {
                    let ((ax, ay), (bx, by)) = (seg[0], seg[1]);
                    if (ax - bx).abs() < 0.1 && (ay - by).abs() > 0.1 {
                        runs.push((ax, ay.min(by), ay.max(by), k));
                    }
                }
            }
            for &(x, y0, y1, k) in &runs {
                for (t, r) in &ls {
                    assert!(
                        !(x > r.x0 && x < r.x1 && y0 < r.y1 && y1 > r.y0),
                        "{what}: loop {:?} runs through label {t:?}",
                        s.wires[k].label
                    );
                }
            }
            for (a, ra) in runs.iter().enumerate() {
                for rb in &runs[a + 1..] {
                    // Two runs of different nets side by side, overlapping in height.
                    let same_net = s.wires[ra.3].from == s.wires[rb.3].from;
                    if !same_net && ra.1 < rb.2 && rb.1 < ra.2 {
                        assert!(
                            (ra.0 - rb.0).abs() >= LANE - 0.5,
                            "{what}: loops {:?} and {:?} run {:.1} apart",
                            s.wires[ra.3].label,
                            s.wires[rb.3].label,
                            (ra.0 - rb.0).abs()
                        );
                    }
                }
            }
        }
    }
}

#[test]
fn repeated_bits_are_one_label() {
    // `r = 0` compares a sign-extended r: r[7] fills bits 31..8.
    let nl = designs().into_iter().find(|(f, _)| f == "alu.rtl.json").unwrap().1;
    let s = Schematic::layout(&nl, &nl.top).unwrap();
    let i = s.nodes.iter().position(|n| n.title == "= 0" && n.inputs[0].width == 32).unwrap();
    assert_eq!(s.sink_label(i, 0), "[31:8]: r[7] ×24, [7:0]: r");
    // No input text anywhere grows into a paragraph.
    for (file, nl) in designs() {
        for module in nl.modules.keys() {
            let s = Schematic::layout(&nl, module).unwrap();
            for (i, n) in s.nodes.iter().enumerate() {
                for p in 0..n.inputs.len() {
                    let t = s.sink_label(i, p);
                    assert!(t.chars().count() <= 48, "{file} / {}: {t:?}", n.title);
                }
            }
        }
    }
}
