# The open-source flow (no ISE)

`open-nexys build --backend open` turns VHDL + UCF into a Nexys 2 `.bit` file using only
open-source software:

```
 VHDL ──► GHDL + Yosys ──► netlist ──► open-nexys-fabric ─────────────────────────► .bit
          synth_xilinx      (JSON)      pack → place → route → bitgen → self-check
          -family xc3se
```

| Step | Tool | Notes |
|---|---|---|
| VHDL parsing, synthesis | [GHDL](https://github.com/ghdl/ghdl) + [Yosys](https://github.com/YosysHQ/yosys) | from [OSS CAD Suite](https://github.com/YosysHQ/oss-cad-suite-build) |
| Device model, configuration-bit database | [Project Combine](https://codeberg.org/prjunnamed/prjcombine) | embedded; 0BSD/Apache-2.0 |
| Packing, placement, routing | `open-nexys-fabric` | simulated annealing + negotiated-congestion router |
| Bitstream writer | `open-nexys-fabric` | packet format per UG332 |
| Self-check | `open-nexys-fabric` | re-simulates the bitstream against the netlist |

## Setup

1. Install the [OSS CAD Suite](https://github.com/YosysHQ/oss-cad-suite-build/releases)
   (Linux and Windows builds are available) and put its `bin` folder on `PATH`, or set
   `OPEN_NEXYS_YOSYS` to the `yosys` executable.
   **Windows:** the Windows OSS CAD Suite has no GHDL. Also download GHDL
   (`ghdl-mcode-*-ucrt64.zip` from the [GHDL releases](https://github.com/ghdl/ghdl/releases)),
   unzip it and put its `bin` folder on `PATH`, or set `OPEN_NEXYS_GHDL` to `ghdl.exe`. Without
   the Yosys plugin, Open Nexys runs `ghdl --synth --out=verilog` and gives the result to Yosys.
2. `open-nexys doctor` should report the open backend as `ok`.
3. Build with `open-nexys build --backend open`, or set `backend = "open"` in `nexys.toml`,
   or pick *Open source* in the GUI.
4. To load the result onto the board: on **Windows** without ISE, install Digilent's free
   [Adept 2 Runtime](https://digilent.com/reference/software/adept/start). It brings the
   board's USB driver and the library Open Nexys programs through, so `open-nexys program`
   (FPGA) and `open-nexys program --flash` (Platform Flash) work with nothing else. On
   **Linux**, openFPGALoader from the OSS CAD Suite works once the udev rule is in place. See
   [PROGRAMMING.md](PROGRAMMING.md).

## How we know it is right

The flow never saw a Nexys 2 board during development, so it was checked against
ISE output and against itself:

* **Database semantics vs. ISE.** A real ISE-built bitstream for an XC3S500E was decoded
  with the database. Its IOB count matches ISE's map report exactly (23), and its slice
  count nearly matches (344 configured vs. 340 occupied). LUT input order was checked on
  all 38 single-input LUTs. The LED nets were traced through ISE's routing back to their
  flip-flops. The IO, clock-buffer, bank and start-up settings the open flow writes are
  the ones ISE wrote for the same pins, on the same IOB sites.
* **Bitstream writer.** Re-encoding that ISE bitstream from its frames reproduces all
  283,776 bytes exactly, including both CRCs. With a CCLK start-up, the open flow's
  configuration registers equal ISE's (`COR = 0x31e5`).
* **Self-check on every build.** After routing, the circuit is rebuilt *from the
  configuration bits alone*: LUT tables and flip-flop modes are read back from the frames,
  and every input is traced through the switches that are turned on. That circuit is then
  simulated for 2,000 cycles next to a simulation of the Yosys netlist, with random
  inputs. Every flip-flop and every output must agree on every cycle, or the build fails.
  Deliberately corrupted LUT bits, routing switches and flip-flop init values are all caught.
* **Side by side with ISE.** A real Nexys 2 project (PS/2 keyboard → LEDs + 16x2 LCD,
  three VHDL files) was built with both ISE and the open flow. `s3e-tool compare` rebuilt
  both bitstreams into gate-level circuits *from their configuration bits*, including ISE's
  carry chains, F5 muxes, SRL16 shift registers and IOB flip-flops. It then simulated
  4.3 million cycles of a virtual keyboard typing. All 123 output changes (LCD
  initialization, LCD writes, LEDs showing each key's ASCII code) matched cycle for cycle.
* **Tests.** `cargo test -p open-nexys-fabric` runs the flow on committed netlists and
  re-parses the result with Project Combine's strict parser.

* **Real hardware.** Open-flow bitstreams were loaded with `open-nexys program` into a real
  Nexys 2 500K. They were checked by reading the FPGA's pins over JTAG boundary scan
  (SAMPLE), not by eye. All of them behaved correctly, and each took 2-4 s to build:

  | Design | Result |
  |---|---|
  | 8 switches → inverted LEDs, anodes off | LEDs 0xFF, anodes high |
  | 32-bit counter blinky (no carry chains) | counts at the right rate |
  | 4-digit multiplexed 7-segment "3E5A" with decimal point | every digit, segment and DP correct across 60 samples |
  | 16-bit LFSR stepping every 2^22 cycles | 20/20 state transitions correct |
  | 256x8 ROM from a `.coe` (`open-nexys ip mem`), summed in hardware | checksum as expected |

  Designs past the limits below stop with a clear message, e.g. a 1Kx8 RAM ("needs 8444
  slices") or a DCM (reported by `open-nexys check`).

**Still welcome:** reports from other designs and from the Nexys 2 1200K.

## Current limits

| Area | Status |
|---|---|
| Logic | LUT1–LUT4 and flip-flops (sync/async set/reset, clock enable). Yosys runs with `-nocarry -nowidelut -nobram -nolutram -nosrl -nodsp`, so adders become LUT ripple logic and memories become flip-flops. |
| Clocks | One or more clocks, each entering on a global clock pin (B8 is the 50 MHz oscillator) through a BUFG. No DCMs (`open-nexys check` reports them; build those designs with ISE), no logic-generated clocks. |
| IO | LVCMOS25 settings, 12 mA, slow slew (ISE's defaults). `PULLUP` / `PULLDOWN` / `KEEPER` from the UCF are honoured; `IOSTANDARD`, `DRIVE` and `SLEW` are not yet. Inputs and outputs only (no tristate/inout). |
| Timing | **No timing analysis.** Fine for slow logic (LEDs, buttons, UART, PS/2, LCD); designs that push the 50 MHz clock should still use ISE. |
| Device | XC3S500E-FG320 (Nexys 2 500K). The 1200K should only need its IDCODE (already in the table) and testing. |

## Debugging tools

`s3e-tool` (built with the workspace) inspects any Spartan-3E bitstream:

```
s3e-tool stats design.bit       # used tiles per type
s3e-tool decode design.bit      # every configured feature, per tile
s3e-tool trace design.bit       # follow routing back from IO outputs (TRACE=wire names)
s3e-tool roundtrip design.bit   # parse + re-encode, must be byte-identical
s3e-tool regs design.bit        # COR/CTL/IDCODE
s3e-tool pnr net.json pins.ucf out.bit   # run the open flow on a Yosys netlist
s3e-tool compare a.bit b.bit pins.ucf stim.txt CYCLES   # simulate two bitstreams side by side
```
