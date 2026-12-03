//! Fast design checks that run before any (slow) toolchain step.
//!
//! The goal is to catch the classic beginner mistakes with a clear message
//! instead of an `ngdbuild` error code: a UCF net that is not a top-level
//! port, a pin that does not exist on the package, two nets on one pin, or a
//! top-level port that was never assigned a pin.

use std::collections::HashMap;
use std::path::Path;

use crate::device::Device;
use crate::diagnostics::{Diagnostic, Severity};
use crate::ucf::UcfFile;
use crate::vhdl::{Entity, PortDir};

#[derive(Debug, Clone, Copy, Default)]
pub struct CheckOptions {
    /// Downgrade "net not found in design" to a warning (ISE's `ngdbuild -aul`).
    pub allow_unmatched: bool,
}

pub fn check_constraints(
    ucf: &UcfFile,
    ucf_path: &Path,
    top: Option<&Entity>,
    device: &Device,
    opts: CheckOptions,
) -> Vec<Diagnostic> {
    let mut diags = Vec::new();
    let mut pin_owner: HashMap<String, (String, usize)> = HashMap::new();
    let mut net_pin: HashMap<String, (String, usize)> = HashMap::new();
    let at = |d: Diagnostic, line: usize| d.at(ucf_path, line);
    let input_only = top.and_then(|_| device.input_only_pins());

    for net in ucf.nets() {
        if let Some(loc) = net.loc() {
            let pins: Vec<&str> = loc.split(',').map(str::trim).filter(|s| !s.is_empty()).collect();
            for pin in &pins {
                if device.is_valid_pin(pin) == Some(false) {
                    diags.push(at(
                        Diagnostic::error(format!(
                            "net `{}`: `{pin}` is not a pin of the {} package",
                            net.name,
                            device.package.to_ascii_uppercase()
                        )),
                        net.line,
                    ));
                }
                let key = pin.to_ascii_uppercase();
                match pin_owner.get(&key) {
                    Some((other, other_line)) if !other.eq_ignore_ascii_case(&net.name) => {
                        diags.push(at(
                            Diagnostic::error(format!(
                                "pin {key} is assigned to both `{other}` (line {other_line}) and `{}`",
                                net.name
                            )),
                            net.line,
                        ));
                    }
                    _ => {
                        pin_owner.insert(key, (net.name.clone(), net.line));
                    }
                }
            }
            let net_key = net.name.to_ascii_lowercase();
            if let Some((prev, prev_line)) = net_pin.get(&net_key) {
                if !prev.eq_ignore_ascii_case(loc) {
                    diags.push(at(
                        Diagnostic::error(format!(
                            "net `{}` is placed on {loc} here but on {prev} at line {prev_line}",
                            net.name
                        )),
                        net.line,
                    ));
                }
            } else {
                net_pin.insert(net_key, (loc.to_string(), net.line));
            }
        }

        let Some(top) = top else { continue };
        let (base, index) = net.base_and_index();
        // An output on an input-only ball fails late and cryptically in both flows
        // (ISE Pack:1107, open flow "OUTPUT_ENABLE not present"), so catch it here.
        if let (Some(loc), Some(port), Some(inputs)) = (net.loc(), top.port(base), input_only.as_deref()) {
            if port.dir != PortDir::In {
                for pin in loc.split(',').map(|p| p.trim().to_ascii_uppercase()) {
                    if inputs.contains(&pin) {
                        diags.push(at(
                            Diagnostic::error(format!(
                                "`{}` is an {} but {pin} is an input-only pin on the {}{}",
                                net.name,
                                if port.dir == PortDir::Out { "output" } else { "inout port" },
                                device.part.to_ascii_uppercase(),
                                other_board_note(device, &pin),
                            )),
                            net.line,
                        ));
                    }
                }
            }
        }
        let unmatched = if opts.allow_unmatched { Severity::Warning } else { Severity::Error };
        match top.port(base) {
            // XST flattens a record port `r` into one net per field: `r_a`, `r_b<3>`, ...
            None if record_port(top, base).is_some() => {}
            None => {
                // TNM_NET / timing constraints on internal nets are legitimate.
                if net.loc().is_some() {
                    diags.push(at(
                        Diagnostic::new(
                            unmatched,
                            format!(
                                "net `{}` is not a port of top entity `{}` (comment it out, or allow unmatched constraints)",
                                net.name, top.name
                            ),
                        ),
                        net.line,
                    ));
                }
            }
            // A type we cannot see (e.g. a subtype from a package): nothing to check.
            Some(port) if !port.known_type => {}
            Some(port) => match (port.is_vector, index) {
                (false, Some(_)) => diags.push(at(
                    Diagnostic::error(format!(
                        "net `{}` uses a bus index but port `{}` is a single bit",
                        net.name, port.name
                    )),
                    net.line,
                )),
                (true, Some(i)) => {
                    if let Some(range) = port.indices() {
                        if !range.contains(&i) {
                            diags.push(at(
                                Diagnostic::new(
                                    unmatched,
                                    format!(
                                        "net `{}`: index {i} is outside port `{}` ({} to {})",
                                        net.name,
                                        port.name,
                                        range.start(),
                                        range.end()
                                    ),
                                ),
                                net.line,
                            ));
                        }
                    }
                }
                (true, None) if net.loc().is_some() => diags.push(at(
                    Diagnostic::error(format!(
                        "LOC on whole bus `{}`; give each bit its own line, e.g. NET \"{}<0>\" LOC = ...",
                        net.name, port.name
                    )),
                    net.line,
                )),
                _ => {}
            },
        }
    }

    // Ports without a pin: ISE would place them on arbitrary pins, which on a finished
    // board means driving something you did not intend to.
    if let Some(top) = top {
        for port in &top.ports {
            let placed = |name: &str| net_pin.contains_key(&name.to_ascii_lowercase());
            let missing: Vec<String> = match (port.is_vector, port.indices()) {
                // Unknown width: fine if the port or any bit of it has a pin.
                _ if !port.known_type => {
                    let base = port.name.to_ascii_lowercase();
                    let field = format!("{base}_");
                    if net_pin.keys().any(|n| {
                        let n = crate::ucf::split_bus_name(n).0;
                        n == base || n.starts_with(&field) && top.port(n).is_none()
                    }) {
                        Vec::new()
                    } else {
                        vec![port.name.clone()]
                    }
                }
                (true, Some(range)) => range
                    .filter(|i| {
                        !["<", "(", "["]
                            .iter()
                            .zip([">", ")", "]"])
                            .any(|(o, c)| placed(&format!("{}{o}{i}{c}", port.name)))
                    })
                    .map(|i| format!("{}<{i}>", port.name))
                    .collect(),
                (true, None) => Vec::new(),
                (false, _) if placed(&port.name) => Vec::new(),
                (false, _) => vec![port.name.clone()],
            };
            if !missing.is_empty() {
                let list = if missing.len() > 4 {
                    format!("{} ... {} ({} bits)", missing[0], missing[missing.len() - 1], missing.len())
                } else {
                    missing.join(", ")
                };
                diags.push(
                    Diagnostic::warning(format!(
                        "top-level port without a LOC constraint: {list}; the open-source flow stops with an error, and ISE would place it on a random pin"
                    ))
                    .at(&top.file, top.line),
                );
            }
        }
    }
    diags
}

/// How well a UCF fits `top`: (pin-assigned nets that are ports of `top`, all pin-assigned
/// nets). Used to choose among several UCF files.
pub fn ucf_match(ucf: &UcfFile, top: &Entity) -> (usize, usize) {
    let mut matched = 0;
    let mut total = 0;
    for net in ucf.nets().filter(|n| n.loc().is_some()) {
        total += 1;
        let base = net.base_and_index().0;
        if top.port(base).is_some() || record_port(top, base).is_some() {
            matched += 1;
        }
    }
    (matched, total)
}

/// The port whose type the scanner does not know (possibly a record) that `net` could be a
/// field of, as XST names them: `<port>_<field>`.
fn record_port<'a>(top: &'a Entity, net: &str) -> Option<&'a crate::vhdl::Port> {
    let net = net.to_ascii_lowercase();
    top.ports.iter().filter(|p| !p.known_type).find(|p| {
        net.strip_prefix(&p.name.to_ascii_lowercase())
            .and_then(|rest| rest.strip_prefix('_'))
            .is_some_and(|field| !field.is_empty())
    })
}

/// When `pin` can drive on the other Nexys 2 die, the UCF was probably written for the other
/// board (the 500K and 1200K boards wire LD4-LD7 to different balls).
fn other_board_note(device: &Device, pin: &str) -> String {
    let (this, other, other_name) = if device.part.eq_ignore_ascii_case("xc3s1200e") {
        ("1200K", Device::nexys2_500k(), "500K")
    } else if device.part.eq_ignore_ascii_case("xc3s500e") {
        ("500K", Device::nexys2_1200k(), "1200K")
    } else {
        return String::new();
    };
    if !device.package.eq_ignore_ascii_case(&other.package) {
        return String::new();
    }
    match other.input_only_pins() {
        Some(p) if !p.contains(pin) => format!(
            " (it can drive on the Nexys 2 {other_name}: is this UCF for the {other_name} board? \
             The {this} board wires some LEDs to different pins)"
        ),
        _ => String::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ucf;
    use crate::vhdl::scan_source;

    fn run(ucf_text: &str, vhdl: &str, allow: bool) -> Vec<Diagnostic> {
        let (u, d) = ucf::parse(ucf_text);
        assert!(d.is_empty(), "{d:?}");
        let scan = scan_source(vhdl, Path::new("top.vhd"));
        check_constraints(
            &u,
            Path::new("top.ucf"),
            scan.entities.first(),
            &Device::nexys2_500k(),
            CheckOptions { allow_unmatched: allow },
        )
    }

    const TOP: &str = "entity t is port(clk : in std_logic; led : out std_logic_vector(1 downto 0)); end t;";

    #[test]
    fn clean_design_has_no_diagnostics() {
        let d = run(
            "NET clk LOC=B8; NET clk TNM_NET=clk; NET \"led<0>\" LOC=J14; NET \"led<1>\" LOC=J15;",
            TOP,
            false,
        );
        assert!(d.is_empty(), "{d:?}");
    }

    #[test]
    fn catches_common_mistakes() {
        let d = run(
            "NET clk LOC=B8;\nNET \"led<0>\" LOC=B8;\nNET \"sw<0>\" LOC=G18;\nNET \"led<5>\" LOC=Z99;\n",
            TOP,
            false,
        );
        let msgs: Vec<String> = d.iter().map(|d| d.to_string()).collect();
        let all = msgs.join("\n");
        assert!(all.contains("pin B8 is assigned to both"), "{all}");
        assert!(all.contains("`sw<0>` is not a port"), "{all}");
        assert!(all.contains("`Z99` is not a pin"), "{all}");
        assert!(all.contains("index 5 is outside"), "{all}");
        assert!(all.contains("without a LOC constraint: led<1>"), "{all}");
    }

    #[test]
    fn output_on_input_only_pin() {
        let top = "entity t is port(clk : in std_logic; sw : in std_logic; led : out std_logic_vector(1 downto 0)); end t;";
        // Inputs on input-only balls (clock B8, switch G18) are fine.
        let ok = "NET clk LOC=B8; NET sw LOC=G18; NET \"led<0>\" LOC=J14; NET \"led<1>\" LOC=J15;";
        assert!(run(ok, top, false).is_empty());
        let d = run(
            "NET clk LOC=B8; NET sw LOC=H18; NET \"led<0>\" LOC=G18; NET \"led<1>\" LOC=J15;",
            top,
            false,
        );
        assert_eq!(d.len(), 1, "{d:?}");
        let msg = d[0].to_string();
        assert!(msg.contains("`led<0>` is an output but G18 is an input-only pin on the XC3S500E"), "{msg}");
        assert!(!msg.contains("1200K board"), "{msg}");
    }

    #[test]
    fn wrong_board_ucf_is_explained() {
        let (u, _) = ucf::parse("NET clk LOC=B8; NET led LOC=E17;");
        let scan = scan_source(
            "entity t is port(clk : in std_logic; led : out std_logic); end t;",
            Path::new("t.vhd"),
        );
        let d = check_constraints(
            &u,
            Path::new("top.ucf"),
            scan.entities.first(),
            &Device::nexys2_1200k(),
            CheckOptions::default(),
        );
        assert_eq!(d.len(), 1, "{d:?}");
        let msg = d[0].to_string();
        assert!(msg.contains("E17 is an input-only pin on the XC3S1200E"), "{msg}");
        assert!(msg.contains("UCF for the 500K board"), "{msg}");
    }

    #[test]
    fn package_typed_port_is_not_flagged() {
        let top = "entity t is port(clk : in std_logic; led : out byte_t); end t;";
        let d = run("NET clk LOC=B8; NET \"led<0>\" LOC=J14; NET \"led<1>\" LOC=J15;", top, false);
        assert!(d.is_empty(), "{d:?}");
        let d = run("NET clk LOC=B8;", top, false);
        assert_eq!(d.len(), 1);
        assert!(d[0].to_string().contains("without a LOC constraint: led"), "{d:?}");
    }

    #[test]
    fn record_port_fields() {
        let top = "entity t is port(clk : in std_logic; r : out rec_t); end t;";
        let d = run("NET clk LOC=B8; NET \"r_a\" LOC = \"J14\"; NET \"r_b<0>\" LOC = \"J15\";", top, false);
        assert!(d.is_empty(), "{d:?}");
        // A known-type port's name is not a prefix for anything.
        let d = run("NET clk LOC=B8; NET \"clk_x\" LOC = \"J14\"; NET r_a LOC=J15;", top, false);
        assert_eq!(d.len(), 1, "{d:?}");
        assert!(d[0].to_string().contains("`clk_x` is not a port"), "{d:?}");
    }

    #[test]
    fn allow_unmatched_downgrades() {
        let d =
            run("NET clk LOC=B8; NET \"led<0>\" LOC=J14; NET \"led<1>\" LOC=J15; NET sw LOC=G18;", TOP, true);
        assert_eq!(d.len(), 1);
        assert_eq!(d[0].severity, Severity::Warning);
    }
}
