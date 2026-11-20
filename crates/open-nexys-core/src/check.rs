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
use crate::vhdl::Entity;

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
        let unmatched = if opts.allow_unmatched { Severity::Warning } else { Severity::Error };
        match top.port(base) {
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
                        "top-level port without a LOC constraint: {list}; ISE will pick a pin at random"
                    ))
                    .at(&top.file, top.line),
                );
            }
        }
    }
    diags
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
    fn allow_unmatched_downgrades() {
        let d =
            run("NET clk LOC=B8; NET \"led<0>\" LOC=J14; NET \"led<1>\" LOC=J15; NET sw LOC=G18;", TOP, true);
        assert_eq!(d.len(), 1);
        assert_eq!(d[0].severity, Severity::Warning);
    }
}
