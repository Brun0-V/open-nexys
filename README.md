<img src="assets/icon.svg" width="64" height="64" alt="">

# Open Nexys

**Turn VHDL + UCF files into a `.bit` file for the Digilent Nexys 2, on Windows 10/11 and Linux.**

Open Nexys is an open-source (MIT) toolchain front-end for the Nexys 2 board
(Xilinx Spartan-3E XC3S500E / XC3S1200E). It comes as a command-line tool and a GUI,
each a single native program with nothing else to install.

| | Status |
|---|---|
| Project files, CLI, GUI | ✅ |
| Pre-build checks (top entity, UCF syntax, nets vs. ports, FG320 pins, duplicate pins) for VHDL and Verilog | ✅ |
| Bitstreams with the **ISE 14.7 WebPACK** backend | ✅ needs ISE installed ([guide](docs/INSTALL_ISE.md)) |
| Bitstreams with the **fully open-source** backend (GHDL + Yosys → own place & route → own bitstream writer) | 🧪 experimental, no ISE needed; works on a real Nexys 2 500K ([details](docs/OPEN_FLOW.md)) |

The open backend has no timing analysis yet and handles plain logic (LUTs and flip-flops),
not block RAM, carry chains or DCMs. Every bitstream it writes is re-simulated against the
design before it is saved. Its bitstreams have been loaded into a real Nexys 2 500K and
checked pin by pin over JTAG (switches and LEDs, counters, a multiplexed 7-segment display,
an LFSR, a ROM). Reports from other designs and from the 1200K board are welcome. See the
[roadmap](docs/ROADMAP.md).

## Quick start

1. Install a toolchain and check that it's found. Either ISE 14.7 WebPACK ([how](docs/INSTALL_ISE.md)),
   or, for the open backend, the [OSS CAD Suite](https://github.com/YosysHQ/oss-cad-suite-build)
   on your `PATH`. Then run:
   ```
   open-nexys doctor
   ```
2. Build:
   ```
   open-nexys build -s top.vhd -s uart.vhd -u nexys2.ucf -o top.bit
   open-nexys build --backend open ...     # without ISE
   ```
   or create a project file once and just run `build`:
   ```
   cd my-project
   open-nexys init        # writes nexys.toml from the .vhd/.ucf files it finds
   open-nexys build
   ```
3. Load it onto the board over USB (works right after installing ISE, or with the Digilent Adept Runtime or openFPGALoader):
   ```
   open-nexys program            # into the FPGA
   open-nexys program --flash    # into the Platform Flash, so it loads at power-up
   ```
   See [docs/PROGRAMMING.md](docs/PROGRAMMING.md).

### GUI

Run `open-nexys-gui` (Windows: `OpenNexys.exe`; Linux: run the AppImage with no arguments).
Drop your `.vhd` and `.ucf` files on the window, check the issues it reports, and press
**Build bitstream**. Then **Program FPGA**, **Write to flash** or **Save .mcs…**.

### VS Code

The [Open Nexys extension](editors/vscode) adds Build / Check / Program commands, errors in the
Problems panel (checked on every save), a status-bar button, Ctrl+Shift+B tasks, UCF syntax
highlighting and the IP-core generators. It downloads the CLI for you if needed. Install the
`.vsix` from the [latest release](https://github.com/Brun0-V/open-nexys/releases/latest)
(*Extensions → … → Install from VSIX*).

## Commands

| Command | What it does |
|---|---|
| `open-nexys build [PROJECT]` | check, then synthesize → translate → map → place & route → timing → bitgen |
| `open-nexys check [PROJECT]` | only the fast checks; nothing is run through ISE |
| `open-nexys init [DIR]` | create `nexys.toml` from the HDL/UCF files in a folder |
| `open-nexys doctor` | show which toolchains were found |
| `open-nexys info FILE.bit` | print a bitstream's header (design, part, date) |
| `open-nexys program [FILE.bit] [--flash]` | load the board over USB: FPGA or Platform Flash ([details](docs/PROGRAMMING.md)) |
| `open-nexys mcs FILE.bit` | make a Platform Flash image (`.mcs`) |
| `open-nexys ip dcm --freq 75` | generate a DCM clock generator ([details](docs/IP_CORES.md)) |
| `open-nexys ip mem --kind rom --width 8 --depth 2048 --init data.coe` | generate a block RAM/ROM |

Add `--json` to `check`, `build`, `program` or `doctor` for machine-readable output: one JSON event
per line (stages, log lines, diagnostics with file and line, final result). Editor integrations use it.

Useful options: `--top NAME`, `--board 500k|1200k`, `--startup-clk jtag|cclk`
(`cclk` for Platform Flash), `--allow-unmatched-constraints` (keep a full master UCF),
`--ise-path DIR`, `--backend ise|open`, `-q`.

## Project file

```toml
[project]
name = "blinky"
top = "blinky"            # optional: detected when there is one obvious top entity
sources = ["blinky.vhd"]
constraints = "nexys2.ucf"

[device]                  # optional, defaults to the Nexys 2 500K
part = "xc3s500e"
package = "fg320"
speed = "4"

[build]                   # optional
backend = "ise"
startup_clk = "jtag"      # "cclk" when the design boots from Platform Flash
out_dir = "build"
allow_unmatched_constraints = false
```

Testbenches can stay in `sources`: a file whose entities have no ports and are not instantiated
by the design is left out of ISE synthesis (XST rejects `wait for` and other simulation-only code).

See [`examples/blinky`](examples/blinky) for a complete project.

## What the checks catch

Before spending a minute in ISE, `check` and `build` catch the usual mistakes, with file and line:

```
error: nexys2.ucf:30: net `sw<0>` is not a port of top entity `system_top` (comment it out, or allow unmatched constraints)
error: nexys2.ucf:31: pin K14 is assigned to both `led<3>` (line 20) and `led<8>`
error: nexys2.ucf:31: net `led<8>`: index 8 is outside port `led` (0 to 7)
error: nexys2.ucf:14: `led<4>` is an output but E17 is an input-only pin on the XC3S1200E (it can drive on the Nexys 2 500K: is this UCF for the 500K board? ...)
warning: system_top.vhd:30: top-level port without a LOC constraint: an<3>; ISE will pick a pin at random
```

When ISE itself fails, Open Nexys shows the first error and, for the common error codes, a hint.

## Building from source

Requires Rust (stable, 1.80+).

```
cargo build --release
./target/release/open-nexys --help
./target/release/open-nexys-gui
```

Layout:

```
crates/open-nexys-core   library: project model, UCF parser, VHDL scanner, checks, backends
crates/open-nexys-fabric open flow: device database, packer, placer, router, bitstream writer
editors/vscode           VS Code extension (TypeScript)
crates/open-nexys-cli    the `open-nexys` command
crates/open-nexys-gui    the GUI (egui)
packaging/linux          AppImage recipe
docs/                    ISE install guide, roadmap
```

Pushing a tag `vX.Y.Z` makes GitHub Actions publish a Windows zip and `.exe` plus a Linux AppImage.

## License

MIT. The embedded Spartan-3 device database comes from
[Project Combine](https://codeberg.org/prjunnamed/prjcombine) (0BSD/Apache-2.0); see
`crates/open-nexys-fabric/data/`. Xilinx ISE is proprietary software from AMD and isn't
distributed with Open Nexys.
