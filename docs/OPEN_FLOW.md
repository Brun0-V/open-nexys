# Building without ISE (open-source flow)

ISE is a 6 GB download from 2013. Open Nexys can also build bitstreams with open-source
tools only: [GHDL](https://github.com/ghdl/ghdl) reads the VHDL,
[Yosys](https://github.com/YosysHQ/yosys) turns it into logic, and Open Nexys itself
places it on the chip and writes the `.bit` file.

It's **experimental**: it works on real boards, but only for simpler designs (see
[what works](#what-works) below). For anything else, use ISE.

## Setup

### Windows

1. Download the latest **OSS CAD Suite** for Windows from its
   [releases page](https://github.com/YosysHQ/oss-cad-suite-build/releases)
   (`oss-cad-suite-windows-x64-*.exe`). Run it; it unpacks to a folder `oss-cad-suite`.
2. The Windows OSS CAD Suite doesn't include GHDL, so get it separately: from the
   [GHDL releases](https://github.com/ghdl/ghdl/releases), download
   `ghdl-mcode-*-ucrt64.zip` and unzip it.
3. Add both `bin` folders to your `PATH`: search Windows for *Edit environment variables
   for your account* → *Path* → *Edit* → *New*, and add for example
   `C:\oss-cad-suite\bin` and `C:\ghdl\bin`. Open a new terminal afterwards.
4. To program the board without ISE, install Digilent's
   [Adept 2 Runtime](https://digilent.com/reference/software/adept/start)
   (see [Programming](PROGRAMMING.md)).

### Linux

1. Download the latest **OSS CAD Suite** for Linux from its
   [releases page](https://github.com/YosysHQ/oss-cad-suite-build/releases) and unpack it:
   ```
   tar xzf oss-cad-suite-linux-x64-*.tgz -C ~
   echo 'export PATH="$HOME/oss-cad-suite/bin:$PATH"' >> ~/.bashrc
   ```
   Open a new terminal afterwards. It includes GHDL and openFPGALoader.
2. To program the board, add the USB permission rule from [Programming](PROGRAMMING.md).

### Check

```
open-nexys doctor
```

should show `[ok] Open source (experimental)`.

## Use it

- Window app: set *Toolchain* to **Open source (experimental)**.
- Command line: `open-nexys build --backend open`, or put `backend = "open"` in the
  `[build]` section of `nexys.toml`.
- VS Code: *Open Nexys: Select Toolchain* → *Open source*.

Builds take a few seconds. Programming works exactly as with ISE.

## What works

| | |
|---|---|
| ✅ Logic, counters, state machines, 7-segment displays, switches, buttons, LEDs | |
| ✅ One or more clocks entering on a clock pin (the board's 50 MHz clock is B8) | |
| ✅ `PULLUP` / `PULLDOWN` in the UCF | |
| ✅ Small memories and ROMs (built from logic) | a few hundred bytes at most |
| ❌ Clock generators (DCMs, `open-nexys ip dcm`) | `check` tells you; use ISE |
| ❌ Block RAM, multipliers, large memories | use ISE |
| ❌ Bidirectional (`inout`) pins | use ISE |
| ❌ Timing analysis | it doesn't check that the design is fast enough. Fine for LEDs, buttons, UART, PS/2, LCD; for designs that push the 50 MHz clock, use ISE. |
| ⚠️ Nexys 2 1200K board | should work, but hasn't been tested on a real board yet |

If a design needs something on the ❌ list, the build stops with a message saying so.

## How it's checked

- Every bitstream is rebuilt into a circuit from its configuration bits and simulated
  side by side with the original design before it's saved. If they ever disagree, the
  build fails instead of giving you a broken file.
- Bitstreams built this way were loaded into a real Nexys 2 500K and the FPGA's pins were
  read back over JTAG: switches and LEDs, a counter, a 4-digit 7-segment display, an LFSR
  and a ROM all behaved exactly as designed.

Reports from other designs, and especially from the 1200K board, are welcome:
[open an issue](https://github.com/Brun0-V/open-nexys/issues).

The technical details are in [Developing Open Nexys](DEVELOPMENT.md#the-open-source-flow).
