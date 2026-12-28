# Changelog

## 0.8.5: faster synthesis

Released together with `open-nexys` 0.8.5. The extension itself is unchanged.

- Rebuilding after a change that does not touch the sources, such as moving a pin in the
  `.ucf`, reuses the last netlist and goes straight to place and route. Designs that read
  other files during synthesis (a ROM's contents, an include) are synthesized every time.
- The bundled Linux Yosys no longer reads the processor count from a file about 90,000 times
  per design. In LXC containers, where that is slow, a small build goes from 15 s to 5 s; on
  other Linux systems the gain is much smaller.

## 0.8.4: less compute

Released together with `open-nexys` 0.8.4. The extension itself is unchanged.

- Open-flow builds are much faster: the routing graph is built 4.7× faster and the router
  runs 1.9× faster, cutting a small build from 54 s to 15 s.
- The board emulator starts faster and runs a frame at a time when it is ahead of real
  time; the window repaints only when needed instead of continuously.
- Before opening a waveform, the window checks that twice its size fits in free memory, so
  a very large simulation cannot freeze the computer.
- Releases build once and append the bundled tools. Debug builds keep line tables only,
  making them much smaller.

## 0.8.3: I/O planner

Released together with `open-nexys` 0.8.3. The extension itself is unchanged.

- The desktop app has an *I/O Planner* tab, like Xilinx PlanAhead's: a table of the top
  entity's port bits where each gets a board resource (an LED, a switch, the clock, a Pmod
  pin…) and, if needed, its I/O standard, drive, slew, pull and clock period. The board's
  resources are listed beside it, the used ones crossed out. It reads an existing `.ucf`
  or, with none, matches ports to resources by name, and writes the `.ucf` back.
- `open-nexys ucf -o nexys2.ucf` does the same from the command line.

## 0.8.2: example projects

Released together with `open-nexys` 0.8.2. The extension itself is unchanged.

- Five example projects come with the program: blink, pong and test pictures on VGA, a
  PmodKYPD keypad, and a signal generator with PmodENC and PmodDA2. In the desktop app
  they are under *File → Open example projects*; `open-nexys example <name>` copies one.
- The emulator loads registers that hold a constant, reads arrays with a variable index,
  and blanks digits the design turns off.
- The open flow keeps VHDL port ranges such as `vga_blu(2 downto 1)`, so the `.ucf` pins
  reach the right bits.

## 0.8.1: updates itself

Released together with `open-nexys` 0.8.1. The extension itself is unchanged.

## 0.8.0: board emulator peripherals

Released together with `open-nexys` 0.8.0. The extension itself is unchanged.

## 0.7.5: board emulator runs the sources

Released together with `open-nexys` 0.7.5. The extension itself is unchanged.

- *Emulate board* now runs the design's sources, the way
  [Silinx](https://github.com/pmnmalo/Silinx) does: Yosys reads them as words (an adder is
  one addition, a RAM an array), and the result is compiled to machine code with
  Cranelift. Logic whose inputs did not change is skipped. The `.ucf` says which ports go
  to the switches, buttons, LEDs and display.
- Designs with multipliers, RAM or shift registers run about 100 times faster than in
  0.7.4 (0.004× to 0.5× real time on a slow 2-core PC); counters, PWM and the
  multiplexed display stay at 2× to 3× real time.
- Clocks made by the logic (a divided clock, a button), asynchronous resets, falling
  edges, latches, division and signed arithmetic are modelled.
- When the sources cannot be compiled (a DCM, a signal wider than 64 bits, VHDL without
  GHDL), it runs the `.bit` gate by gate as before; the window says which engine runs and
  why. `open-nexys emulate --bitstream` forces the bitstream.

## 0.7.4: board emulator in real time

Released together with `open-nexys` 0.7.4. The extension itself is unchanged.

- The board emulator keeps up with the real board's 50 MHz clock on typical designs
  (counters, blinking LEDs, a multiplexed display, PWM): 2× to 4× real time measured on a
  slow 2-core PC. It notices the stretches where only a counter's low bits change, records
  how each one ends the first time, and skips it the next time. The result is the same,
  cycle for cycle, as running every cycle.
- Designs with multipliers, shift registers (SRL16) or RAM still run every cycle, so they
  remain far slower than real time.

## 0.7.3: board emulator, AGPL-3.0

Released together with `open-nexys` 0.7.3. The extension itself is unchanged.

`open-nexys` 0.7.3 adds a board emulator and changes the license:

- *Emulate board* runs the built `.bit` on a drawing of the Nexys 2: click the switches,
  hold the buttons (right-click keeps one pressed), and watch the LEDs and the 4-digit
  display light up as the design drives them. The power switch restarts the design. It
  reads the bitstream itself, so no `.ucf` is needed, and it tells the 500K from the 1200K.
- `open-nexys emulate [BIT] -t 1s --sw 0xA5 --btn 0` does the same from the command line
  and prints the LEDs and the display (`--json` too).
- It runs well below real time (a few percent of 50 MHz on a slow PC), models one clock
  (no DCM outputs), and holds pins it does not model (Pmods, FX2) at 0.
- Open Nexys is now under the GNU AGPL-3.0, so that it can use code from
  [Silinx](https://github.com/pmnmalo/Silinx) (the board drawing). Releases up to 0.7.2
  stay under MIT. This extension stays under MIT.

## 0.7.2: built-in waveform viewer

Released together with `open-nexys` 0.7.2. The extension itself is unchanged.

`open-nexys` 0.7.2 adds a waveform viewer to its graphical interface:

- *⏵ Simulate* opens the signals in a window: a signal tree with a filter, zoom with the
  scroll wheel, drag to pan, a cursor that reads every value and jumps between changes
  (←/→), hex/binary/unsigned/signed vectors, state machines by their state names.
- Each `assert`/`report` is marked on the time ruler where it fired.
- Simulating again keeps the chosen signals and zoom. *File › Open waveform file…* opens
  any `.ghw`, `.vcd` or `.fst`.
- A stop-time box next to *⏵ Simulate* (saved as `[sim] stop_time`). When a run is cut off
  at the stop time, the GUI and `open-nexys sim` say so, since later checks never ran.
- Stop times like `1.5s` work (GHDL itself only accepts `1500ms` or `1.5sec`); a stop time
  that is not a time is reported before anything runs.
- Building from source now needs Rust 1.90.

## 0.7.1: RTL viewer UI overhaul

Released together with `open-nexys` 0.7.1.

- New *Open Nexys: Show RTL Schematic* command: draws the design as you wrote it (adders,
  comparators, multiplexers, registers, submodules) in a panel. Search for a signal, click a
  box or wire to follow it, click a stub to jump to its other end, double-click a
  submodule to open it, and go back with the breadcrumb or Backspace. Needs `open-nexys`
  0.7.1 or later.

`open-nexys` 0.7.1 overhauls the RTL schematic in its graphical interface:

- Every signal named once; inputs say which bits go where (`[15:1]: lfsr[14:0]`,
  `[31:8]: r[7] ×24`) and show constant patterns; `?` only for bits driven by nothing.
- Case statements get one input per case next to the select that picks it.
- Wires and register loops never cross boxes or labels; loops get their own lanes.
- Ports in declaration order; module names with generics (`uart_tx (DIV=434)`).
- Very long designs wrap into bands; a minimap in the side panel; big modules open
  zoomed in at their inputs.
- Hovering or clicking a wire lights the whole net; stubs jump to each place they
  arrive; Backspace / Alt+Left go back; a *How to read it* legend.
- Warnings for bits driven twice or not at all; inout pins drawn both ways.

## 0.7.0

Released together with `open-nexys` 0.7.0.

- New *Open Nexys: Simulate Testbench* command, plus a ▷ button on `tb_*.vhd` / `*_tb.vhd`
  files: runs the testbench with GHDL, reports failed `assert`s in the Problems panel and
  opens the waveform in Surfer or GTKWave. Needs `open-nexys` 0.7 or later.
- Windows: when the board has no USB driver yet, the programming error offers *Install
  driver*, which sets up Windows' own WinUSB driver (one administrator prompt) and programs
  again. Adept is no longer needed.

`open-nexys` 0.7.0 also adds a chip layout view to its graphical interface.

## 0.6.3

Released together with `open-nexys` 0.6.3, whose graphical interface colours the build log
and its messages, fits the log to the window, and opens the *.ucf* picker in the folder of
your HDL files. Clearer documentation. No changes to the extension itself.

## 0.6.2

Released together with `open-nexys` 0.6.2, which programs the Nexys 2 with a built-in USB
programmer: on Linux nothing needs to be installed, and the USB permission rule is set up
after a password prompt the first time. The open-source flow also fixes two bugs with
comparisons (`a < b`) on the carry chain. In the extension, `openNexys.programmer` gains a
`usb` option for the built-in programmer.

## 0.6.1

Released together with `open-nexys` 0.6.1, whose downloads include the open-source tools
(Yosys, GHDL, openFPGALoader). The CLI the extension downloads carries them inside and
unpacks them on first use, so the open-source flow works without installing anything else.

## 0.6.0

Released together with `open-nexys` 0.6.0, whose open-source flow is now the default and
handles carry chains, LUT RAM, block RAM, multipliers, DCMs, tristate/`inout` pins and IO
standards, with an estimated timing check. In the extension: *Select Toolchain* lists the
open-source tools first, and the `openNexys.backend` descriptions match the new default.

## 0.5.1

First release on the VS Code Marketplace, published automatically by the release workflow.
No functional changes from 0.5.0.

## 0.5.0

Released together with `open-nexys` 0.5.0 (faster recovery from ISE start-up hangs, full
multi-line ISE errors, non-ASCII project paths, Verilog top-level detection, better UCF
checks). In the extension: notices such as "map hung while starting; restarting it" now
show in the build progress popup, and `Write to flash` only asks you to set the mode jumper
when the FPGA didn't boot from the flash.

## 0.4.1

Released together with `open-nexys` 0.4.1: programming the FPGA and the Platform Flash works
right after installing ISE (or Digilent's Adept Runtime), through the Digilent runtime
Open Nexys now drives itself. No changes to the extension itself.

## 0.4.0

Released together with `open-nexys` 0.4.0 (Windows fixes for ISE builds, the open flow without
Yosys' ghdl plugin, input-only pin checks, testbenches left out of ISE synthesis). No changes to
the extension itself.

## 0.3.0

First release.

- Build, check and program Nexys 2 designs: commands, status bar, Ctrl+Shift+B tasks.
- Problems-panel diagnostics from the design checks (on every save) and from ISE, GHDL and Yosys.
- Program the FPGA or the Platform Flash over USB; `.mcs` images; right-click actions on `.bit` files.
- Clock (DCM) and block RAM/ROM generators.
- UCF syntax highlighting.
- Downloads the `open-nexys` CLI from GitHub releases when it is not installed.
