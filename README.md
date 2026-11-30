<img src="assets/icon.svg" width="64" height="64" alt="">

# Open Nexys

**Build and load FPGA designs for the Digilent Nexys 2 board, on Windows 10/11 and Linux.**

You write your design in VHDL (or Verilog) and say which board pins it uses in a `.ucf`
file. Open Nexys turns that into a `.bit` file and loads it onto the board over USB.

It replaces Xilinx ISE's old and crash-prone Project Navigator with:

- **a simple window**: drop your files in, press *Build*, then *Program FPGA*;
- **a command-line tool**: `open-nexys build`, `open-nexys program`;
- **a VS Code extension**: build and program from the editor, with errors underlined in
  your code.

Before it builds anything, it checks for the usual beginner mistakes (a pin name that
doesn't exist, two signals on the same pin, a UCF line for a signal your design doesn't
have…) and tells you the file and line, in plain words.

Open Nexys is free and open source (MIT).

---

## 1. Setup

### Step 1: Install Open Nexys

Download from the [latest release](https://github.com/Brun0-V/open-nexys/releases/latest):

| You use | Download | Then |
|---|---|---|
| **Windows** | `OpenNexys-vX.Y.Z.exe` (the window app) | Run it. Nothing to install. |
| | `open-nexys-vX.Y.Z-windows-x86_64.zip` (window app + command-line tool) | Unzip it somewhere, e.g. `C:\OpenNexys`. To use `open-nexys` in a terminal, add that folder to your `PATH`. |
| **Linux** | `Open_Nexys-vX.Y.Z-x86_64.AppImage` (window app + command-line tool) | `chmod +x Open_Nexys-*.AppImage`, then run it. To use it as the command-line tool, put `cli` before the command: `./Open_Nexys-*.AppImage cli build`. |
| | `open-nexys-cli-vX.Y.Z-linux-x86_64.tar.gz` (command-line tool only) | Unpack it and put `open-nexys` in a folder on your `PATH`, e.g. `~/.local/bin`. |
| **VS Code** | Nothing to download | In VS Code, open *Extensions* (<kbd>Ctrl</kbd>+<kbd>Shift</kbd>+<kbd>X</kbd>), search for **Open Nexys** and click *Install* ([Marketplace page](https://marketplace.visualstudio.com/items?itemName=brun0-v.open-nexys)). It downloads the command-line tool by itself. See [the extension's guide](editors/vscode/README.md). |

### Step 2: Install a toolchain

Open Nexys runs the tools that actually turn a design into a bitstream. Pick one:

| | **Xilinx ISE 14.7 WebPACK** (recommended) | **Open-source tools** (experimental) |
|---|---|---|
| What it is | The official Xilinx tools, free | GHDL + Yosys, plus Open Nexys' own place & route |
| Download size | ~6 GB | ~1 GB |
| Works for | every Nexys 2 design | simple designs: logic, counters, small ROMs. No DCMs, no block RAM, no timing check |
| Also gives you | the USB driver to program the board (Windows) | nothing else; see [programming](docs/PROGRAMMING.md) |
| Guide | [Installing ISE](docs/INSTALL_ISE.md) | [The open-source flow](docs/OPEN_FLOW.md) |

If you're not sure, install ISE: it handles everything, and on Windows it also sets up
the board's USB driver.

### Step 3: Check it

In the window app, the *Toolchain* line shows a green ✔ when everything is found. From a
terminal:

```
open-nexys doctor
```

```
[ok] Xilinx ISE 14.7 (ise): ISE 14.7 at C:\Xilinx\14.7\ISE_DS\ISE
       license: C:\.Xilinx\Xilinx.lic
[ok] programmer Digilent Adept: C:\WINDOWS\System32\djtg.dll
```

Anything that isn't `ok` comes with an explanation of what to do.

---

## 2. Usage

A design needs two kinds of files:

- one or more **`.vhd`** files (or `.v` for Verilog) with your design;
- one **`.ucf`** file that connects the design's ports to the board's pins, for example
  `NET "led<0>" LOC = "J14";`. Digilent's *Nexys 2 master UCF* lists every pin on the
  board; copy the lines you need.

The [`examples/blinky`](examples/blinky) folder is a complete project to try first.

### With the window app

1. Drag your `.vhd` and `.ucf` files onto the window (or *Add HDL files…* and
   *Choose .ucf…*).
2. Choose your board: **Nexys 2 500K** or **1200K** (it's printed on the FPGA chip:
   XC3S500E or XC3S1200E).
3. Fix anything listed in red under *Checks*.
4. Press **▶ Build bitstream**. A simple design takes 20 seconds to a minute with ISE.
5. Plug in the board, switch it on, and press **⚡ Program FPGA**.

*File → Save project* stores your file list and settings in a `nexys.toml`, so next time
you can just open it.

### With the command line

In the folder with your files:

```
open-nexys init        # once: creates nexys.toml from the .vhd/.ucf files it finds
open-nexys build       # checks the design and makes the .bit file (in build/)
open-nexys program     # loads it onto the board over USB
```

Without a project file, name the files directly:

```
open-nexys build -s top.vhd -s uart.vhd -u nexys2.ucf
```

### With VS Code

Open your project folder, then use the **▶** button on a `.vhd`/`.ucf` file, the
*Open Nexys* item in the status bar, or <kbd>Ctrl</kbd>+<kbd>Alt</kbd>+<kbd>B</kbd> to
build, and <kbd>Ctrl</kbd>+<kbd>Alt</kbd>+<kbd>P</kbd> to program. Mistakes show up in the
*Problems* panel every time you save. See [the extension's guide](editors/vscode/README.md).

### Keep the design on the board after power-off

*Program FPGA* is lost when the board is switched off. To make the board start with your
design every time, write it to the board's flash memory instead:

- window app: **Write to flash**; command line: `open-nexys program --flash`;
- then move the board's **MODE jumper to ROM**.

See [Programming the board](docs/PROGRAMMING.md) for details and USB driver help.

---

## Commands

| Command | What it does |
|---|---|
| `open-nexys build` | check the design, then build the `.bit` file |
| `open-nexys check` | only check the design (takes a second, doesn't run ISE) |
| `open-nexys program` | load the `.bit` file into the FPGA over USB |
| `open-nexys program --flash` | write it to the flash, so it loads at every power-up |
| `open-nexys init` | create a `nexys.toml` project file from the files in the folder |
| `open-nexys doctor` | show which tools were found and what's missing |
| `open-nexys ip dcm --freq 25` | make a clock generator (e.g. 25 MHz from the 50 MHz clock); see [IP cores](docs/IP_CORES.md) |
| `open-nexys ip mem …` | make a block RAM or ROM, optionally filled from a `.coe` file; see [IP cores](docs/IP_CORES.md) |
| `open-nexys mcs design.bit` | make a flash image (`.mcs`) for other programming tools |
| `open-nexys info design.bit` | show which design and chip a `.bit` file is for |

Common options: `--board 500k` or `--board 1200k`, `--top NAME` (when the design has more
than one possible top level), `--backend open` (use the open-source tools), `-q` (less
output). `open-nexys help build` lists them all.

## The project file

`open-nexys init` and the window app write it for you; you rarely need to edit it.

```toml
[project]
name = "blinky"
top = "blinky"            # optional: found automatically when it's obvious
sources = ["blinky.vhd"]
constraints = "nexys2.ucf"

[device]                  # optional: the default is the Nexys 2 500K
part = "xc3s500e"         # "xc3s1200e" for the 1200K board
package = "fg320"
speed = "4"

[build]                   # optional
backend = "ise"           # or "open"
out_dir = "build"
allow_unmatched_constraints = false   # true to keep a full master UCF with unused pins
```

Testbenches can stay in `sources`; they're left out of the build automatically.

## What the checks look like

```
error: nexys2.ucf:30: net `sw<0>` is not a port of top entity `system_top` (comment it out, or allow unmatched constraints)
error: nexys2.ucf:31: pin K14 is assigned to both `led<3>` (line 20) and `led<8>`
error: nexys2.ucf:12: missing ';' at the end of this line (the statement on line 13 was read as part of it)
warning: system_top.vhd:30: top-level port without a LOC constraint: an<3>; ISE will pick a pin at random
```

When ISE itself fails, Open Nexys shows the first error and, for the common ones, a hint
about what to do.

## More

- [Installing ISE 14.7](docs/INSTALL_ISE.md), including fixes for ISE on modern Windows
- [Programming the board](docs/PROGRAMMING.md): USB drivers, flash, Linux permissions
- [IP cores](docs/IP_CORES.md): clock generators, block RAM and ROM
- [The open-source flow](docs/OPEN_FLOW.md): building without ISE
- [Developing Open Nexys](docs/DEVELOPMENT.md): building from source, project layout
- [Roadmap](docs/ROADMAP.md)

Found a problem? [Open an issue](https://github.com/Brun0-V/open-nexys/issues) with the
command you ran and its output.

## License

MIT. The embedded Spartan-3 device database comes from
[Project Combine](https://codeberg.org/prjunnamed/prjcombine) (0BSD/Apache-2.0). Xilinx
ISE is proprietary software from AMD and isn't included.
