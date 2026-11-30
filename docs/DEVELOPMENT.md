# Developing Open Nexys

## Building from source

You need [Rust](https://rustup.rs/) (stable, 1.85 or newer).

```
cargo build --release
./target/release/open-nexys --help
./target/release/open-nexys-gui
```

Before sending a change, run what CI runs:

```
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

The VS Code extension lives in `editors/vscode` (`npm ci`, `npm test`, `npm run package`).

## Layout

```
crates/open-nexys-core    library: project file, UCF parser, VHDL/Verilog scanners, checks,
                          ISE and open backends, programming (Digilent Adept, openFPGALoader)
crates/open-nexys-fabric  open flow: device database, packer, placer, router, bitstream writer
crates/open-nexys-cli     the `open-nexys` command
crates/open-nexys-gui     the window app (egui)
editors/vscode            VS Code extension (TypeScript)
packaging/linux           AppImage recipe
assets                    logo (icon.svg; PNG/ICO made by editors/vscode/scripts/app-icons.mjs)
```

Pushing a tag `vX.Y.Z` makes GitHub Actions publish the Windows `.exe`/`.zip`, the Linux
AppImage and tarball, and the `.vsix`.

## Machine-readable output

`check`, `build`, `program` and `doctor` accept `--json`: one JSON object per line
(`stage`, `log`, `diagnostic` with file and line, and a final `result`). The VS Code
extension is built on it.

## The ISE backend

It runs `xst → ngdbuild → map → par → trce → bitgen` with the options ISE Project Navigator
uses for a Spartan-3E project, in `build/ise/`. On Windows it works around several ISE 14.7
problems: tools that hang at start-up (restarted after 4 s of silence), WSL's `P9NP`
network provider (detected by `doctor`), non-ASCII paths (passed as 8.3 short names), and
leftover WebTalk processes that hold the output pipes open.

## The open-source flow

```
 VHDL ──► GHDL + Yosys ──► netlist ──► open-nexys-fabric ─────────────────────────► .bit
          synth_xilinx      (JSON)      pack → place → route → bitgen → self-check
```

| Step | Tool |
|---|---|
| VHDL, synthesis | GHDL + Yosys (`synth_xilinx -family xc3se -nocarry -nowidelut -nobram -nolutram -nosrl -nodsp`); without the Yosys GHDL plugin, `ghdl --synth --out=verilog` feeds Yosys |
| Device model, configuration bits | [Project Combine](https://codeberg.org/prjunnamed/prjcombine), embedded |
| Packing, placement, routing | simulated-annealing placer, negotiated-congestion router |
| Bitstream writer | packet format per Xilinx UG332 |
| Self-check | the bitstream is decoded back into gates and simulated for 2,000 cycles next to the Yosys netlist, with random inputs |

How it was validated:

- An ISE-built XC3S500E bitstream re-encodes from its frames to all 283,776 bytes exactly,
  CRCs included.
- A three-file PS/2 keyboard + LCD project was built with both ISE and the open flow;
  `s3e-tool compare` simulated both bitstreams for 4.3 million cycles and all 123 output
  changes matched cycle for cycle.
- On a real Nexys 2 500K, five designs (switch inverter, 32-bit counter, multiplexed
  7-segment display, LFSR, `.coe` ROM) were checked through JTAG boundary scan.
- `cargo test -p open-nexys-fabric` runs the flow on committed netlists.

Open Nexys never decompiles or copies ISE; ISE outputs are only used as test references.

### `s3e-tool`

Built with the workspace; inspects any Spartan-3E bitstream:

```
s3e-tool stats design.bit       # used tiles per type
s3e-tool decode design.bit      # every configured feature, per tile
s3e-tool trace design.bit       # follow routing back from IO outputs
s3e-tool roundtrip design.bit   # parse + re-encode, must be byte-identical
s3e-tool regs design.bit        # COR/CTL/IDCODE
s3e-tool pnr net.json pins.ucf out.bit   # run the open flow on a Yosys netlist
s3e-tool compare a.bit b.bit pins.ucf stim.txt CYCLES   # simulate two bitstreams side by side
```

## Programming internals

The board's JTAG chain is the FPGA plus an XCF04S Platform Flash. Open Nexys talks to
Digilent's runtime libraries (`dmgr`/`djtg`) directly, with its own JTAG code for loading
the FPGA and for erasing, writing and verifying the flash, or drives openFPGALoader. For
the flash, the bitstream's start-up clock is switched to CCLK (only the option and CRCs
change). `.mcs` files are Intel HEX with bit-swapped bytes, like ISE's `promgen -p mcs`.
