//! Drives the ISE backend against shell-script stand-ins for the Xilinx tools.
//! Verifies the command lines, the environment and the generated files without
//! needing a real ISE installation.
#![cfg(unix)]

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;

use open_nexys_core::backend::{check_and_build, BuildError, BuildEvent, ToolPaths};
use open_nexys_core::project::{Project, StartupClk};
use open_nexys_core::CancelToken;

const TOP: &str = r#"
library ieee; use ieee.std_logic_1164.all; use ieee.numeric_std.all;
entity blinky is
  port (clk : in std_logic; led : out std_logic_vector(1 downto 0));
end blinky;
architecture rtl of blinky is
  signal n : unsigned(25 downto 0) := (others => '0');
begin
  process(clk) begin if rising_edge(clk) then n <= n + 1; end if; end process;
  led <= std_logic_vector(n(25 downto 24));
end rtl;
"#;

const UCF: &str = "NET \"clk\" LOC = \"B8\";\nNET \"led<0>\" LOC = \"J14\";\nNET \"led<1>\" LOC = \"J15\";\n";

/// Each fake tool logs its argv and environment and creates the files the next step needs.
fn fake_tool(bin: &Path, name: &str, body: &str) {
    let script = format!(
        "#!/bin/sh\necho \"{name} $*\" >> ../calls.log\necho \"XILINX=$XILINX\" >> ../env.log\necho \"running {name}\"\n{body}\n"
    );
    let p = bin.join(name);
    fs::write(&p, script).unwrap();
    fs::set_permissions(&p, fs::Permissions::from_mode(0o755)).unwrap();
}

fn install_fake_ise(root: &Path, fail_par: bool) {
    let bin = root.join("14.7/ISE_DS/ISE/bin/lin64");
    fs::create_dir_all(&bin).unwrap();
    fs::create_dir_all(root.join("14.7/ISE_DS/ISE/lib/lin64")).unwrap();
    fake_tool(&bin, "xst", "test -f blinky.prj && grep -q 'xc3s500e-4-fg320' blinky.xst && touch blinky.ngc");
    fake_tool(&bin, "ngdbuild", "touch blinky.ngd");
    fake_tool(
        &bin,
        "map",
        "touch blinky_map.ncd blinky.pcf; printf '  Number of occupied Slices:     14 out of   4,656    1%%\\n' > blinky_map.mrp",
    );
    if fail_par {
        fake_tool(
            &bin,
            "par",
            "echo 'ERROR:Place:1018 - A clock IOB / clock component pair have been found'; exit 2",
        );
    } else {
        fake_tool(&bin, "par", "touch blinky.ncd; echo 'All constraints were met.' > blinky.par; echo 'WARNING:Par:288 - something'");
    }
    fake_tool(&bin, "trce", "echo 'Timing errors: 0  Score: 0' > blinky.twr; echo '  Minimum period: 5.0ns (Maximum frequency: 200.000MHz)' >> blinky.twr");
    fake_tool(&bin, "bitgen", "grep -q 'StartUpClk:CClk' blinky.ut && printf 'BIT' > blinky.bit");
}

fn project(dir: &Path) -> Project {
    fs::write(dir.join("blinky.vhd"), TOP).unwrap();
    fs::write(dir.join("nexys2.ucf"), UCF).unwrap();
    let mut p = Project::new(dir);
    p.sources = vec![dir.join("blinky.vhd")];
    p.constraints = Some(dir.join("nexys2.ucf"));
    p.build.backend = open_nexys_core::BackendKind::Ise;
    p.build.startup_clk = StartupClk::Cclk;
    p.build.output = Some(dir.join("out/blinky.bit"));
    p
}

#[test]
fn full_flow_with_fake_tools() {
    let tmp = tempfile::tempdir().unwrap();
    let ise = tmp.path().join("Xilinx");
    install_fake_ise(&ise, false);
    let proj_dir = tmp.path().join("proj");
    fs::create_dir_all(&proj_dir).unwrap();
    let p = project(&proj_dir);

    let tools = ToolPaths { ise: Some(ise.join("14.7")), ..Default::default() };
    let mut events = Vec::new();
    let outcome =
        check_and_build(&p, &tools, CancelToken::new(), &mut |e| events.push(e)).expect("build succeeds");

    assert_eq!(outcome.bitstream, proj_dir.join("out/blinky.bit"));
    assert_eq!(fs::read(&outcome.bitstream).unwrap(), b"BIT");
    assert_eq!(outcome.summary.timing_met, Some(true));
    assert_eq!(outcome.summary.max_frequency.as_deref(), Some("200.000MHz"));
    assert_eq!(outcome.summary.warnings, 1);
    assert_eq!(outcome.summary.utilization[0].1, "14 out of 4,656 1%");

    let stages: Vec<_> = events
        .iter()
        .filter_map(|e| match e {
            BuildEvent::StageStarted { name, .. } => Some(*name),
            _ => None,
        })
        .collect();
    assert_eq!(stages.len(), 6, "{stages:?}");

    let calls = fs::read_to_string(proj_dir.join("build/calls.log")).unwrap();
    let lines: Vec<&str> = calls.lines().collect();
    assert!(lines[0].starts_with("xst -intstyle xflow -ifn blinky.xst"), "{calls}");
    assert!(
        lines[1].contains("-uc ")
            && lines[1].contains("nexys2.ucf")
            && lines[1].contains("-p xc3s500e-fg320-4"),
        "{calls}"
    );
    assert!(
        lines[2].starts_with("map ") && lines[2].contains("-o blinky_map.ncd blinky.ngd blinky.pcf"),
        "{calls}"
    );
    assert!(lines[5].starts_with("bitgen -intstyle xflow -f blinky.ut blinky.ncd"), "{calls}");
    let env = fs::read_to_string(proj_dir.join("build/env.log")).unwrap();
    assert!(env.lines().all(|l| l.ends_with("14.7/ISE_DS/ISE")), "{env}");
}

#[test]
fn failing_stage_reports_hint() {
    let tmp = tempfile::tempdir().unwrap();
    let ise = tmp.path().join("Xilinx");
    install_fake_ise(&ise, true);
    let proj_dir = tmp.path().join("proj");
    fs::create_dir_all(&proj_dir).unwrap();
    let p = project(&proj_dir);
    let tools = ToolPaths { ise: Some(ise), ..Default::default() };
    match check_and_build(&p, &tools, CancelToken::new(), &mut |_| {}) {
        Err(BuildError::StageFailed { stage, code, errors, hint }) => {
            assert!(stage.starts_with("Place"));
            assert_eq!(code, Some(2));
            assert_eq!(errors.len(), 1);
            assert!(hint.unwrap().contains("B8"));
        }
        other => panic!("unexpected: {other:?}"),
    }
}

#[test]
fn precheck_blocks_bad_ucf() {
    let tmp = tempfile::tempdir().unwrap();
    let p = project(tmp.path());
    fs::write(tmp.path().join("nexys2.ucf"), "NET \"clk\" LOC = \"B8\";\nNET \"sw<0>\" LOC = \"G18\";\n")
        .unwrap();
    let r = check_and_build(&p, &ToolPaths::default(), CancelToken::new(), &mut |_| {});
    assert!(matches!(r, Err(BuildError::Precheck(d)) if d.iter().any(|d| d.message.contains("sw<0>"))));
}
