//! `program` against shell-script stand-ins for openFPGALoader and Digilent Adept.
#![cfg(unix)]

use std::collections::HashMap;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use open_nexys_core::flash::{self, StartupClock};
use open_nexys_core::program::{self, ProgramError, ProgramOptions, Target, ToolKind};
use open_nexys_core::CancelToken;

/// A real (open-flow) blinky bitstream, built once.
fn blinky_bit() -> &'static [u8] {
    static BIT: OnceLock<Vec<u8>> = OnceLock::new();
    BIT.get_or_init(|| {
        let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/../open-nexys-fabric/tests/designs/");
        let json = fs::read_to_string(format!("{dir}blinky.json")).unwrap();
        let mut pins = HashMap::new();
        for (p, l) in [("clk", "B8"), ("btn", "B18")] {
            pins.insert(p.to_string(), l.to_string());
        }
        for (i, l) in ["J14", "J15", "K15", "K14", "E17", "P15", "F4", "R4"].iter().enumerate() {
            pins.insert(format!("led<{i}>"), l.to_string());
        }
        let fabric = open_nexys_fabric::Fabric::load().unwrap();
        open_nexys_fabric::pnr::run(&fabric, &json, None, &pins, &Default::default(), &mut |_| {})
            .unwrap()
            .bit
    })
}

fn script(dir: &Path, name: &str, body: &str) -> PathBuf {
    let p = dir.join(name);
    fs::write(&p, format!("#!/bin/sh\necho \"$@\" >> \"{}/calls.log\"\n{body}\n", dir.display())).unwrap();
    fs::set_permissions(&p, fs::Permissions::from_mode(0o755)).unwrap();
    p
}

const DETECT: &str = r#"case "$*" in
  *--detect*)
    case "$*" in *0x0005*) echo "unable to open device"; exit 1;; esac
    printf 'index 0:\n\tidcode 0x1c22093\n\tmanufacturer xilinx\n\tfamily spartan3e\n\tmodel  xc3s500e\n\tirlength 6\nindex 1:\n\tidcode 0x5046093\n\tmanufacturer xilinx\n\tfamily xcf\n\tmodel  xcf04s\n\tirlength 8\n'
    exit 0;;
esac
echo "Load SRAM: DONE""#;

fn setup() -> (tempfile::TempDir, PathBuf) {
    let tmp = tempfile::tempdir().unwrap();
    let bit = tmp.path().join("blinky.bit");
    fs::write(&bit, blinky_bit()).unwrap();
    (tmp, bit)
}

#[test]
fn openfpgaloader_fpga_and_flash() {
    // With a real Nexys 2 attached, openFPGALoader is (correctly) refused for it.
    if program::usb_digilent_pids() == [program::NEXYS2_PID] {
        return;
    }
    let (tmp, bit) = setup();
    let exe = script(tmp.path(), "openFPGALoader", DETECT);
    let opts = ProgramOptions {
        tool: Some(ToolKind::OpenFpgaLoader),
        openfpgaloader: Some(exe),
        ..Default::default()
    };

    // FPGA: the open flow already uses a JTAG start-up clock, so the file is used as is.
    let r = program::program(&bit, Target::Fpga, &opts, &CancelToken::new(), &mut |_| {}).unwrap();
    assert_eq!((r.device.index, r.device.name.as_str()), (0, "xc3s500e"));
    assert_eq!(r.file, bit);

    // Flash: a CCLK copy is written and sent to chain position 1.
    let r = program::program(&bit, Target::Flash, &opts, &CancelToken::new(), &mut |_| {}).unwrap();
    assert_eq!(r.device.index, 1);
    assert_eq!(r.file, tmp.path().join("blinky_flash.bit"));
    assert_eq!(flash::startup_clock(&fs::read(&r.file).unwrap()).unwrap(), StartupClock::Cclk);

    let calls = fs::read_to_string(tmp.path().join("calls.log")).unwrap();
    // Unless a Digilent device is actually plugged in, the known product IDs are tried in
    // turn, except the Nexys 2's 0x0005, which openFPGALoader would hang.
    if program::usb_digilent_pids().is_empty() {
        assert!(!calls.contains("--pid 0x0005"), "{calls}");
        assert!(calls.contains("-c digilent_adept --vid 0x1443 --pid 0x0007 --detect"), "{calls}");
        assert!(calls.contains("--pid 0x0007 --index-chain 0"), "{calls}");
        assert!(calls.contains("--pid 0x0007 --index-chain 1"), "{calls}");
    }
    assert!(calls.lines().any(|l| l.ends_with("blinky_flash.bit")), "{calls}");
}

#[test]
fn adept_flash_uses_mcs() {
    let (tmp, bit) = setup();
    let exe = script(
        tmp.path(),
        "djtgcfg",
        r#"case "$1" in
  enum) printf 'Found 1 device(s)\n\nDevice: Nexys2\n    Product Name:   Nexys2 - 500\n';;
  init) printf 'Initializing scan chain...\nFound 2 device(s):\n    Device 0: XC3S500E\n    Device 1: XCF04S\n';;
  prog) echo "Programming device. Do not touch your board."; echo "Programming succeeded.";;
esac"#,
    );
    let opts = ProgramOptions { tool: Some(ToolKind::Adept), djtgcfg: Some(exe), ..Default::default() };
    let r = program::program(&bit, Target::Flash, &opts, &CancelToken::new(), &mut |_| {}).unwrap();
    assert_eq!(r.file, tmp.path().join("blinky_flash.mcs"));
    let calls = fs::read_to_string(tmp.path().join("calls.log")).unwrap();
    assert!(calls.contains("init -d Nexys2"), "{calls}");
    assert!(calls.contains("prog -d Nexys2 -i 1 -f"), "{calls}");
    // The image holds the CCLK bitstream, bit-swapped.
    let img = flash::read_mcs(&fs::read_to_string(&r.file).unwrap()).unwrap();
    let cclk = fs::read(tmp.path().join("blinky_flash.bit")).unwrap();
    let h = open_nexys_core::bitfile::parse_header(&cclk).unwrap();
    let swapped: Vec<u8> = cclk[h.data_offset..].iter().map(|b| b.reverse_bits()).collect();
    assert_eq!(img, swapped);
}

#[test]
fn reports_missing_board() {
    let (tmp, bit) = setup();
    let exe = script(tmp.path(), "openFPGALoader", "echo \"unable to open device\"; exit 1");
    let opts = ProgramOptions {
        tool: Some(ToolKind::OpenFpgaLoader),
        openfpgaloader: Some(exe),
        pid: Some(0x0005),
        ..Default::default()
    };
    match program::program(&bit, Target::Fpga, &opts, &CancelToken::new(), &mut |_| {}) {
        Err(ProgramError::NoBoard(msg)) => assert!(msg.contains("unable to open device"), "{msg}"),
        other => panic!("unexpected {other:?}"),
    }
}

/// openFPGALoader names 1443:0007 whatever ID it was asked for.
#[test]
fn no_board_names_the_ids_that_were_tried() {
    if !program::usb_digilent_pids().is_empty() {
        return;
    }
    let (tmp, bit) = setup();
    let exe = script(
        tmp.path(),
        "openFPGALoader",
        "echo 'JTAG init failed with: DigilentAdept: failed to open Digilent Adept USB device (1443:0007)'; exit 1",
    );
    let opts = ProgramOptions {
        tool: Some(ToolKind::OpenFpgaLoader),
        openfpgaloader: Some(exe),
        ..Default::default()
    };
    let mut log = Vec::new();
    let e = program::program(&bit, Target::Fpga, &opts, &CancelToken::new(), &mut |l| log.push(l));
    let e = e.unwrap_err().to_string();
    assert!(e.contains("(1443:0007, 1443:0001)"), "{e}");
    let errors: Vec<_> = log.iter().filter(|l| l.contains("failed to open")).collect();
    assert!(errors.len() == 2 && errors[1].ends_with("(1443:0001)"), "{log:?}");
}
