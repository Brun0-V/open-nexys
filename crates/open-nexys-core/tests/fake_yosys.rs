//! When the open flow runs Yosys again and when it reuses the last netlist, with a shell
//! script in place of Yosys that hands out a committed netlist.
#![cfg(unix)]

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;

use open_nexys_core::backend::{check_and_build, BuildEvent, ToolPaths};
use open_nexys_core::project::Project;
use open_nexys_core::CancelToken;

/// Build, and return (Yosys runs so far, warnings, bitstream configuration, whether it was reused).
fn build(project: &Project, tools: &ToolPaths, dir: &Path) -> (usize, usize, Vec<u8>, bool) {
    let mut reused = false;
    let out = check_and_build(project, tools, CancelToken::new(), &mut |e| {
        if let BuildEvent::Output { line, .. } = e {
            reused |= line.starts_with("Sources unchanged");
        }
    })
    .unwrap();
    let runs = fs::read_to_string(dir.join("runs")).unwrap().lines().count();
    let bit = fs::read(&out.bitstream).unwrap();
    // The header holds the date.
    let sync = bit.windows(4).position(|w| w == [0xaa, 0x99, 0x55, 0x66]).unwrap();
    (runs, out.summary.warnings, bit[sync..].to_vec(), reused)
}

#[test]
fn synthesizes_again_only_when_something_changed() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let designs = concat!(env!("CARGO_MANIFEST_DIR"), "/../open-nexys-fabric/tests/designs");
    let (vhd, ucf) = (dir.join("compare.vhd"), dir.join("compare.ucf"));
    fs::copy(format!("{designs}/compare.vhd"), &vhd).unwrap();
    fs::copy(format!("{designs}/compare.ucf"), &ucf).unwrap();
    let yosys = dir.join("yosys");
    let install = |note: &str| {
        // `-s` is the synthesis; anything else is the probe for the GHDL plugin.
        let script = format!(
            "#!/bin/sh\n# {note}\ncase \"$*\" in *-s*) ;; *) exit 0 ;; esac\necho run >> '{0}/runs'\n\
             echo 'warning: from Yosys'\n[ ! -f '{0}/fail' ] || exit 1\ncp '{designs}/compare.json' .\n",
            dir.display()
        );
        fs::write(&yosys, script).unwrap();
        fs::set_permissions(&yosys, fs::Permissions::from_mode(0o755)).unwrap();
    };
    install("one");
    let tools = ToolPaths { yosys: Some(yosys.clone()), ..Default::default() };
    let mut project = Project::new(dir);
    project.sources = vec![vhd.clone()];
    project.constraints = Some(ucf.clone());

    let (runs, warnings, bit, reused) = build(&project, &tools, dir);
    assert_eq!((runs, reused), (1, false));
    assert_eq!(warnings, 1);

    // Nothing changed: the same warnings and bitstream without running Yosys.
    assert_eq!(build(&project, &tools, dir), (1, warnings, bit.clone(), true));

    // Another UCF (two LEDs swapped) reaches the bitstream through the reused netlist.
    let text = fs::read_to_string(&ucf).unwrap();
    let swapped = text.replace("J14", "TMP").replace("J15", "J14").replace("TMP", "J15");
    assert_ne!(swapped, text);
    fs::write(&ucf, swapped).unwrap();
    let (runs, _, other, reused) = build(&project, &tools, dir);
    assert_eq!((runs, reused), (1, true));
    assert_ne!(other, bit);

    // A changed source, then another Yosys: synthesized again.
    let source = fs::read_to_string(&vhd).unwrap();
    fs::write(&vhd, format!("{source}\n")).unwrap();
    assert_eq!(build(&project, &tools, dir).0, 2);
    install("another version");
    assert_eq!(build(&project, &tools, dir).0, 3);

    // A failed run is not remembered.
    fs::write(&vhd, format!("{source}\n\n")).unwrap();
    fs::write(dir.join("fail"), "").unwrap();
    assert!(check_and_build(&project, &tools, CancelToken::new(), &mut |_| {}).is_err());
    fs::remove_file(dir.join("fail")).unwrap();
    assert_eq!(build(&project, &tools, dir).0, 5);
}
