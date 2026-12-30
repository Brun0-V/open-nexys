<h1><img src="assets/icon.svg" width="80" height="80" alt="" align="absmiddle">&nbsp;Open Nexys</h1>

**Build and program FPGA designs for the Digilent Nexys 2 board on Windows 10/11 and Linux.**

Write your design in VHDL or Verilog, assign its ports to board pins in a `.ucf` file, and let Open Nexys handle the rest. It checks your design, builds the bitstream, and programs the FPGA over USB.

Open Nexys offers several ways to build and program your designs:

- **Graphical interface:** add your files, build the bitstream, and program the FPGA without leaving the window.
- **Command line:** run `open-nexys build` and `open-nexys program` from your terminal.
- **VS Code integration:** build and program directly from your editor, with diagnostics displayed in the Problems panel.

Before building, Open Nexys checks your design and pin constraints for common mistakes, such as invalid pin assignments, conflicting pins, or constraints that refer to ports that don't exist. Errors include file and line information, so you don't have to dig through the tools' output.

Open Nexys is free and open source under the GNU Affero General Public License v3 (AGPL-3.0).

---

## 1. Setup

### Step 1: Download Open Nexys

Download the latest version from the [releases page](https://github.com/Brun0-V/open-nexys/releases/latest).

<table>
<thead>
<tr>
<th>You use</th>
<th>Download</th>
<th>Instructions</th>
</tr>
</thead>
<tbody>
<tr>
<td rowspan="2"><strong>Windows</strong></td>
<td><code>OpenNexys-vX.Y.Z.exe</code><br>(graphical interface + open-source tools)</td>
<td>Run the executable. No installation is required. On first start it unpacks the open-source tools it carries to <code>%LOCALAPPDATA%\open-nexys</code>.</td>
</tr>
<tr>
<td><code>open-nexys-vX.Y.Z-windows-x86_64.zip</code><br>(graphical interface + CLI + open-source tools)</td>
<td>Extract it to a folder of your choice, such as <code>C:\OpenNexys</code>, keeping the <code>tools</code> folder next to the executables. To run <code>open-nexys</code> from a terminal, add that folder to your <code>PATH</code>.</td>
</tr>
<tr>
<td rowspan="2"><strong>Linux</strong></td>
<td><code>Open_Nexys-vX.Y.Z-x86_64.AppImage</code><br>(graphical interface + CLI + open-source tools)</td>
<td>Make it executable with <code>chmod +x Open_Nexys-*.AppImage</code>, then run it. To use the CLI, append <code>cli</code> before the command, e.g. <code>./Open_Nexys-*.AppImage cli build</code>.</td>
</tr>
<tr>
<td><code>open-nexys-cli-vX.Y.Z-linux-x86_64.tar.gz</code><br>(CLI + open-source tools)</td>
<td>Extract the archive somewhere, such as <code>~/.local/share/open-nexys</code>, keeping the <code>tools</code> folder next to <code>open-nexys</code>. Then add that folder to your <code>PATH</code> or symlink <code>open-nexys</code> into <code>~/.local/bin</code>.</td>
</tr>
<tr>
<td><strong>VS Code</strong></td>
<td>Nothing to download</td>
<td>Open <em>Extensions</em> (<kbd>Ctrl</kbd>+<kbd>Shift</kbd>+<kbd>X</kbd>), search for <strong>Open Nexys</strong>, and click <em>Install</em>. The extension automatically downloads the CLI, which includes the open-source tools. See the <a href="editors/vscode/README.md">extension's guide</a> or its <a href="https://marketplace.visualstudio.com/items?itemName=brun0-v.open-nexys">Marketplace page</a>.</td>
</tr>
</tbody>
</table>

#### Updates

You only download Open Nexys once. Each time the graphical interface opens, it asks GitHub whether there is a newer release. If there is, a bar at the top offers **Update now**: the new version is downloaded, checked against the SHA-256 GitHub publishes for it, put in place of the file or folder you are running, and started again with **Restart now**. **Help → Check for updates** checks on demand, and **Help → Check for updates at startup** turns the automatic check off. From the command line, `open-nexys update` does the same (`--check` only reports), including inside the AppImage (`./Open_Nexys-*.AppImage cli update`).

This works for every release file above. A copy built from source is only told that a new release exists. If you installed into a folder you cannot write to, such as `C:\Program Files`, download the new release by hand. Set `OPEN_NEXYS_NO_UPDATE_CHECK=1` to never check. The VS Code extension itself updates through the Marketplace; to get a newer CLI for it, run its *Open Nexys: Download / Update the open-nexys CLI* command.

### Step 2: Choose a toolchain

Open Nexys relies on external tools to synthesize the design. Choose one of the following toolchains:

| | **Open-source toolchain** (default) | **Xilinx ISE 14.7 WebPACK** |
|---|---|---|
| What it is | GHDL + Yosys, with Open Nexys' own place-and-route implementation | The official Xilinx toolchain, available for free |
| Download size | Included in every download above | ~6 GB |
| Supported designs | Logic, counters and adders, LUT RAM, block RAM and ROMs, multipliers, DCM clock generators, tristate and `inout` pins, IO standards | All Nexys 2 designs |
| Timing check | Estimated from the data sheet | Exact |
| USB driver for programming on Windows | Set up by Open Nexys on first use (Windows' own WinUSB, one administrator prompt); see [programming the board](docs/PROGRAMMING.md) | Included |
| USB driver for programming on Linux | Not needed: Open Nexys has a built-in programmer | Not needed |
| Installation guide | [The open-source flow](docs/OPEN_FLOW.md) | [Installing ISE](docs/INSTALL_ISE.md) |

> [!NOTE]
> The open-source toolchain is the default. Its timing numbers are estimates; see [validation](docs/OPEN_FLOW.md#5-validation) for what has been tested on a real board. For designs with tight timing, or if something behaves differently on the board, build with ISE (`--backend ise`).

### Step 3: Verify your setup

The graphical interface displays a green checkmark next to *Toolchain* when all required tools are found.

You can also check your installation from a terminal:

```sh
open-nexys doctor
```

A successful check looks something like this:

```text
[ok] Open source (open): GHDL + Yosys at C:\OpenNexys\tools\bin\yosys.exe
[ok] programmer Digilent Adept: C:\WINDOWS\System32\djtg.dll
```

On Linux, the programmer line reads `[ok] programmer built-in USB`.

If something is missing or misconfigured, `doctor` reports it along with instructions to help you fix it.

---

## 2. Usage

Every project needs HDL source files and a `.ucf` file to assign the design's ports to physical pins.

- One or more **`.vhd`** files (or `.v` files for Verilog) containing your design.
- A **`.ucf`** file specifying the pin assignments. For example, `NET "led<0>" LOC = "J14";` assigns a port to a board pin. The Digilent *Nexys 2 master UCF* lists all available pin assignments; copy the lines you need, or let the **I/O Planner** write the file for you (see below).

### Example projects

Open Nexys comes with five complete projects to start from. In the graphical interface, **File → Open example projects** opens one. On the command line, `open-nexys example` lists them and `open-nexys example pong` copies one into the current folder.

| Example | What it does |
|---|---|
| [Blink](examples/blinky) | The eight LEDs count in binary; BTN0 starts again. Comes with a testbench for the simulator. |
| [Pong (VGA)](examples/pong) | Pong on a VGA monitor: BTN3/BTN2 and BTN1/BTN0 move the paddles, the score is on the display, SW0 lets the right paddle play by itself. |
| [VGA test pictures](examples/vga_patterns) | Colour bars, all 256 colours, a checkerboard and moving stripes (SW1..SW0), and a bouncing square (SW7). |
| [Keypad (PmodKYPD)](examples/pmod_keypad) | A 4×4 hex keypad on JA: the keys typed scroll across the display. |
| [Signal generator (PmodENC + PmodDA2)](examples/pmod_signal_generator) | A knob on JA sets 1 to 99 kHz; two DACs on JB put out a sine, triangle, sawtooth or square wave and a cosine, to watch on the emulator's oscilloscope. |

All five run on the emulated board as well as on a real one. Each opened example is copied to `Documents/OpenNexys/examples`, or to `OpenNexys/examples` in your home folder if there is no `Documents` folder; **Show the examples folder** in the same menu opens it. Your changes to the copy are kept: opening the example again opens your copy.

### Using the graphical interface

1. Add your `.vhd` and `.ucf` files by dragging them into the window, or use *Add HDL files…* and *Choose .ucf…*.
2. Select your board: **Nexys 2 500K** or **1200K**. The FPGA chip marking identifies which version you have: XC3S500E or XC3S1200E.
3. No `.ucf` yet? Click **Generate with I/O Planner…** (see below).
4. Fix any issues reported under *Checks*.
5. Click **▶ Build bitstream**. A simple design typically takes about 20 seconds to build (a minute or more with ISE).
6. Connect the board, switch it on, and click **⚡ Program FPGA**. On Linux, the first time you do this Open Nexys asks for your password to allow access to the board over USB.

The **I/O Planner** tab lists every port bit of your top entity (`led<0>`, `led<1>`, …) in a table. For each one you pick a **board resource** (an LED, a switch, the 50 MHz clock, a Pmod pin…) and, if you need them, the I/O standard, drive, slew, pull-up and clock period. The board's resources are listed on the right; the ones already used are crossed out, and clicking one places the selected port on it.

- With no `.ucf` yet, ports are matched to resources by name to start you off: `clk` goes to the oscillator, `led` to LD0–LD7, `sw` to the switches, and `btn`, `seg`, `an`, `dp`, `hsync`/`vsync`, `vga_red`… to theirs.
- With a `.ucf`, the table shows what it says, and you can edit it there.
- **Save .ucf** writes the file and uses it in the project. It rewrites the whole file, so comments in a `.ucf` you wrote by hand are not kept (you are asked first).
- Problems (two ports on one pin, an output on an input-only pin…) show up in red as you go.
- Switching between the 500K and 1200K boards moves LD4–LD7 to the other board's pins.

To simulate, add a testbench (an entity without ports) to the sources and click **⏵ Simulate**. Open Nexys runs it with GHDL, reports failed `assert`s and opens the **waveform viewer**: pick signals from the tree on the left, scroll to zoom, drag to pan and click to place a cursor that reads every value (←/→ jump to the selected signal's previous/next change). Vectors show in hex, binary or decimal (right-click a name), state machines by their state names, and each `assert`/`report` is marked on the time ruler where it fired. **File › Open waveform file…** opens any `.ghw`, `.vcd` or `.fst`; **Open in Surfer** hands the run to [Surfer](https://surfer-project.org) or GTKWave when one is installed.

A testbench's clock usually runs forever, so the simulation stops after the time in the box next to **⏵ Simulate** (1 ms unless you change it; `[sim] stop_time` in `nexys.toml`, `--stop-time` on the command line). If the run was cut off there, the result says so: checks later in the testbench never ran. Simulating seconds of a 50 MHz clock takes minutes and writes a waveform of hundreds of megabytes, so give counters and dividers a generic and set it small in the testbench, and stop the clock when the test is done so the run ends by itself.

**RTL schematic** shows your design as you wrote it: the adders, comparators, multiplexers, registers and submodules, wired together, before they become LUTs and flip-flops. It needs no build (only the sources and a top entity). Click a box to follow its wires and see its parameters, double-click a submodule to open it, and type a name to find a signal. Clocks and signals used in many places are drawn as short named stubs instead of long wires.

**Emulate board** needs no build, only the sources and the UCF. It runs the design on a drawing of the Nexys 2 (the board art is from [Silinx](https://github.com/pmnmalo/Silinx)): click a switch to flip it, hold a button with the mouse (right-click keeps it pressed) and watch the LEDs and the display. Like Silinx, it runs the design's sources: Yosys reads them at word level and Open Nexys compiles the netlist to machine code (with [Cranelift](https://cranelift.dev)), where an adder is one addition and logic whose inputs did not change is skipped. Typical designs run at or above the board's real 50 MHz, and designs with multipliers, RAM and shift registers run at a good fraction of it. Clocks made by the logic, asynchronous resets, falling edges and latches work; the UCF says which ports are on which pins. If the sources cannot be compiled (a primitive it has no model of, such as a DCM), it runs the built bitstream gate by gate instead, more slowly; that also works for ISE bitstreams. FX2 pins read 0.

The emulated board also has:

- **A VGA monitor**: it reads the 8-bit colour and the syncs, finds the mode (640×480 at 60 Hz, 800×600 at 72 Hz) and shows the picture at 320×240. It opens by itself when the design drives HSYNC.
- **A PS/2 keyboard**: with **⌨ Keyboard** on, this computer's keys go to the PS/2 port as scan code set 2 (while no text field has the focus). You can also type text and send it.
- **Pmod modules** on JA–JD, one per row or a 12-pin one per connector: PmodLED, PmodSWT, PmodBTN, PmodENC (turn its knob with the mouse wheel), PmodDA2 (two 12-bit DACs on SPI), PmodSSD (two-digit display) and PmodKYPD (4×4 keypad). It suggests modules from the design's port names.
- **An oscilloscope** with four channels. A channel can probe any pin the design drives or reads, a VGA colour (analog) or a DA2 output. It has a 1-2-5 timebase from 100 ns/div, an edge trigger (Auto, Normal or Single), and measures frequency and duty cycle, or Vpp for analog channels.

In real time the emulator runs the cycles the 50 MHz clock owes since the last slice, as Silinx does. A computer too slow for that drops the backlog rather than falling further behind, and the status line shows the rate it reached. `open-nexys emulate -t 1s --sw 0xA5 --btn 0` does the same on the command line (`--bitstream` for the bitstream).

After a build with the open-source toolchain, **View layout** (or *View → Chip layout*) shows where each slice, block RAM and pin ended up on the chip and how the nets are routed between them. Type a name such as `led` to find a pin, cell or net; scroll to zoom and drag to move.

Use *File → Save project* to save your file list and settings to a `nexys.toml` file. You can then reopen the project without having to add your files again.

### Using the command line

Run the following commands from your project folder:

```sh
open-nexys init        # Creates nexys.toml from the files in the folder
open-nexys build       # Checks the design and generates the .bit file in build/
open-nexys sim         # Runs the testbench and opens the waveform
open-nexys program     # Programs the FPGA over USB
```

You can also build a design without a project file by specifying the source and constraint files directly:

```sh
open-nexys build -s top.vhd -s uart.vhd -u nexys2.ucf
```

To make a `.ucf` from the command line, `open-nexys ucf -o nexys2.ucf` writes one for the top entity. It keeps the pins of the project's `.ucf` if there is one, matches the other ports to board resources by name (like the I/O Planner), and lists what's left unassigned.

### Using VS Code

Open your project folder in VS Code. You can build and program using the **▶** button on a `.vhd` or `.ucf` file, the *Open Nexys* item in the status bar, or the following keyboard shortcuts:

- <kbd>Ctrl</kbd>+<kbd>Alt</kbd>+<kbd>B</kbd> to build.
- <kbd>Ctrl</kbd>+<kbd>Alt</kbd>+<kbd>P</kbd> to program the FPGA.

Diagnostics are reported in the *Problems* panel whenever you save a file.

See the [extension's guide](editors/vscode/README.md) for more details.

### Programming the FPGA's flash

Programming the FPGA directly is temporary: the design is lost when the board is powered off. To have it load automatically at startup, write the bitstream to the board's flash memory instead.

1. Set the board's **MODE jumper to ROM**. With the jumper on JTAG, the board ignores the flash at startup.
2. Use **Write to flash** in the graphical interface, or run `open-nexys program --flash`.

After writing, Open Nexys checks that the FPGA started from the flash, and shows a warning if the jumper needs to be moved.

See [Programming the board](docs/PROGRAMMING.md) for further details, including USB driver installation and troubleshooting.

---

## 3. Commands

| Command | Description |
|---|---|
| `open-nexys build` | Checks the design and generates the `.bit` file. |
| `open-nexys check` | Checks the design without running the toolchain. Takes about a second. |
| `open-nexys sim` | Runs the testbench with GHDL, writes a waveform (`build/sim/<testbench>.ghw`) and opens it in Surfer or GTKWave if one is installed. Fails when an `assert` of severity `error` or `failure` fires. `--testbench NAME` picks one of several, `--stop-time 5ms` simulates longer (default 1 ms). |
| `open-nexys rtl` | Draws the RTL schematic of the top entity as an SVG (`build/rtl/<top>.svg`). `--module NAME` draws a submodule, `--list` lists them. |
| `open-nexys program` | Programs the FPGA with the `.bit` file over USB. |
| `open-nexys program --flash` | Writes the bitstream to flash memory so it loads at startup. |
| `open-nexys driver install` | Windows: sets up the board's USB driver for the built-in programmer (done for you the first time you program from the graphical interface). `driver status` shows it, `driver remove` undoes it. |
| `open-nexys init` | Creates a `nexys.toml` project file from the files in the folder. |
| `open-nexys ucf -o nexys2.ucf` | Writes a `.ucf` for the top entity, matching ports to board resources by name. `--fresh` ignores the existing `.ucf`. |
| `open-nexys doctor` | Checks which tools are installed and reports anything missing. |
| `open-nexys ip dcm --freq 25` | Generates a clock generator, e.g. 25 MHz from a 50 MHz clock. See [IP cores](docs/IP_CORES.md). |
| `open-nexys ip mem …` | Generates block RAM or ROM, optionally initialized from a `.coe` file. See [IP cores](docs/IP_CORES.md). |
| `open-nexys mcs design.bit` | Generates a flash image (`.mcs`) for use with other programming tools. |
| `open-nexys info design.bit` | Displays information about the design and FPGA the bitstream was built for. |
| `open-nexys example` | Lists the example projects. `open-nexys example NAME` copies one into the current folder (`--dir` for another). |
| `open-nexys update` | Updates Open Nexys in place to the latest release. `--check` only says whether there is one. |

Common options include `--board 500k` or `--board 1200k`, `--top NAME` to specify the top-level entity when it cannot be determined automatically, `--backend ise` to use ISE instead of the open-source toolchain, and `-q` for quieter output.

Run `open-nexys help build` for the full list of options.

---

## 4. The project file

Open Nexys automatically creates `nexys.toml` when you run `open-nexys init` or save a project in the graphical interface. You rarely need to edit it manually.

```toml
[project]
name = "blinky"
top = "blinky"            # Optional: detected automatically when possible
sources = ["blinky.vhd"]
constraints = "nexys2.ucf"

[device]                  # Optional: defaults to the Nexys 2 500K
part = "xc3s500e"         # "xc3s1200e" for the 1200K board
package = "fg320"
speed = "4"

[build]                   # Optional
backend = "open"          # (default) or "ise"
out_dir = "build"
allow_unmatched_constraints = false   # true to keep a full master UCF with unused pins

[sim]                     # Optional, for `open-nexys sim`
top = "tb_blinky"         # Detected automatically when there is a single testbench
stop_time = "1ms"         # How long to simulate
```

Testbenches can be included in `sources`; Open Nexys automatically excludes them from the build. [examples/blinky](examples/blinky) has one.

---

## 5. Diagnostics

Here are some examples of errors and warnings reported by Open Nexys:

```text
error: nexys2.ucf:30: net `sw<0>` is not a port of top entity `system_top` (comment it out, or allow unmatched constraints)
error: nexys2.ucf:31: pin K14 is assigned to both `led<3>` (line 20) and `led<8>`
error: nexys2.ucf:12: missing ';' at the end of this line (the statement on line 13 was read as part of it)
warning: system_top.vhd:30: top-level port without a LOC constraint: an<3>; the open-source flow stops with an error, and ISE would place it on a random pin
```

These checks help catch mistakes in the source files and pin assignments before the build starts. When a tool fails (ISE in particular), Open Nexys reports the first error and, where possible, suggests how to fix it.

---

## 6. Further documentation

- [Installing ISE 14.7](docs/INSTALL_ISE.md): installation instructions and fixes for running ISE on modern Windows.
- [Programming the board](docs/PROGRAMMING.md): USB drivers, flash programming, and Linux permissions.
- [IP cores](docs/IP_CORES.md): clock generators, block RAM, and ROM.
- [The open-source flow](docs/OPEN_FLOW.md): building designs without ISE.
- [Developing Open Nexys](docs/DEVELOPMENT.md): building from source and project structure.
- [Roadmap](docs/ROADMAP.md): planned features and development goals.

Found a problem? [Open an issue](https://github.com/Brun0-V/open-nexys/issues) and include the command you ran, its output, and any relevant files or details that could help reproduce the problem.

---

## License

Open Nexys is licensed under the GNU Affero General Public License, version 3 (AGPL-3.0-only); see [LICENSE](LICENSE).

Versions up to and including 0.7.2 were released under the MIT license, and those releases stay available under it. Code contributed under the MIT license keeps its original notice: Copyright (c) 2026 Open Nexys contributors.

The embedded Spartan-3 device database is derived from [Project Combine](https://codeberg.org/prjunnamed/prjcombine) (0BSD/Apache-2.0). Xilinx ISE is proprietary software from AMD and is not included.
