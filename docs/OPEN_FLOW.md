# Building Without ISE: The Open-Source Flow

Xilinx ISE is a roughly 6 GB download from 2013. Open Nexys builds bitstreams with open-source tools only, and this is the default backend.

The flow uses [GHDL](https://github.com/ghdl/ghdl) to analyze VHDL, [Yosys](https://github.com/YosysHQ/yosys) to synthesize the design, and Open Nexys to place and route the resulting logic, estimate its timing, and generate the `.bit` file.

> [!WARNING]
> Every supported feature has been tested on a real Nexys 2 500K (see [validation](#5-validation)), but timing is only estimated, and the 1200K board has not been tested yet. See [supported features](#4-supported-features) and [validation](#5-validation). ISE remains available with `--backend ise`.

## 1. Install the toolchain

Every Open Nexys download already includes the tools this flow uses (Yosys, GHDL and openFPGALoader), so there is nothing to install: skip to [verifying the installation](#2-verify-the-installation). The AppImage and the `.zip`/`.tar.gz` archives carry them in a `tools` folder next to the executables; the single Windows `.exe` and the bare CLI that the VS Code extension downloads carry them inside and unpack them on first use (to `%LOCALAPPDATA%\open-nexys` on Windows, `~/.local/share/open-nexys` on Linux).

Install the tools yourself only if you build Open Nexys from source or want other versions. Open Nexys looks for each tool in this order: the location given with an option or environment variable (`OPEN_NEXYS_YOSYS`, `OPEN_NEXYS_GHDL`, `OPEN_NEXYS_OPENFPGALOADER`), the bundled `tools` folder, then `PATH`. Only these three tools are used, so instead of the whole OSS CAD Suite you can also install your distribution's `yosys`, `ghdl` (or `yosys-plugin-ghdl`) and `openfpgaloader` packages.

### Windows

1. Download the latest **OSS CAD Suite** for Windows from its [releases page](https://github.com/YosysHQ/oss-cad-suite-build/releases). Get the `oss-cad-suite-windows-x64-*.exe` installer and run it. It extracts the tools into an `oss-cad-suite` folder.
2. The Windows OSS CAD Suite does not include GHDL. Download it separately from the [GHDL releases](https://github.com/ghdl/ghdl/releases), using the `ghdl-mcode-*-ucrt64.zip` package, and extract it.
3. Add both `bin` directories to your `PATH`:
   - Search Windows for *Edit environment variables for your account*.
   - Select *Path* → *Edit* → *New*.
   - Add the directories, for example `C:\oss-cad-suite\bin` and `C:\ghdl\bin`.
4. Open a new terminal so the updated `PATH` takes effect.
5. To program the board without ISE, install Digilent's [Adept 2 Runtime](https://digilent.com/reference/software/adept/start). See [Programming the board](PROGRAMMING.md). (On Linux, Open Nexys' built-in programmer needs no install.)

### Linux

1. Download the latest **OSS CAD Suite** for Linux from its [releases page](https://github.com/YosysHQ/oss-cad-suite-build/releases).
2. Extract it and add its `bin` directory to your `PATH`:

   ```sh
   tar xzf oss-cad-suite-linux-x64-*.tgz -C ~
   echo 'export PATH="$HOME/oss-cad-suite/bin:$PATH"' >> ~/.bashrc
   ```

3. Open a new terminal to load the updated environment.

The Linux OSS CAD Suite includes both GHDL and openFPGALoader.

To program the board, add the USB permission rule described in [Programming the board](PROGRAMMING.md).

## 2. Verify the installation

Run:

```sh
open-nexys doctor
```

The output should include:

```text
[ok] Open source
```

If the toolchain is not detected, check that the required `bin` directories are on your `PATH` and open a new terminal.

## 3. Select the open-source backend

The open-source backend is the default, so `open-nexys build`, *Build* in the graphical interface, and the VS Code build command use it.

Projects saved by older versions contain `backend = "ise"` in `nexys.toml`. To switch them:

- **Graphical interface:** set *Toolchain* to **Open source**.
- **Command line:** pass `--backend open`, or set `backend = "open"` in the `[build]` section of `nexys.toml`.
- **VS Code:** use *Open Nexys: Select Toolchain* → *Open source*.

Builds typically take a few seconds to a minute. Programming the board works the same way as with ISE.

## 4. Supported features

| Support | Feature | Notes |
|---|---|---|
| <span>✅</span> | Logic, state machines, 7-segment displays, switches, buttons, and LEDs | |
| <span>✅</span> | Counters and adders on the fast carry chain | |
| <span>✅</span> | Block RAM and ROM | Inferred, from `open-nexys ip mem`, or `RAMB16_S*` instances. All widths, single and dual port, initial contents, all three write modes. |
| <span>✅</span> | Small memories in LUT RAM | 16, 32, and 64 deep (single port), 16 deep (dual port), `SRL16`/`SRL16E` shift registers. |
| <span>✅</span> | 18×18 multipliers | `*` in VHDL, `MULT18X18`, `MULT18X18S`, `MULT18X18SIO` with input and output registers. |
| <span>✅</span> | Clock generators (DCMs, `open-nexys ip dcm`, `DCM_SP`) | The CLKFX synthesizer; CLK0, CLK2X, and CLKDV with feedback. |
| <span>✅</span> | Clocks on a global clock pin or from a DCM | The Nexys 2's 50 MHz clock is on pin B8. |
| <span>✅</span> | Tristate outputs and bidirectional (`inout`) pins | |
| <span>✅</span> | `IOSTANDARD`, `DRIVE`, `SLEW`, `PULLUP`, `PULLDOWN`, and `KEEPER` in the UCF | LVTTL and LVCMOS33/25/18/15/12. Wildcards such as `NET "led<*>"` work. |
| <span>⚠️</span> | Timing analysis | Estimated; see [timing](#timing). |
| <span>❌</span> | DCM phase shift and dynamic reconfiguration, multiplier cascade, `MUXF5`–`MUXF8` primitives, differential IO standards | Use ISE instead. |
| <span>⚠️</span> | Nexys 2 1200K | Builds and passes the same checks, but has not yet been tested on a physical board. |

If a design requires an unsupported feature, the build stops and reports the reason.

### Timing

Every build prints an estimate of the longest path between two flip-flops (or block RAMs, multipliers, and so on) and the clock frequency it allows. It compares the estimate with the clock: the `PERIOD` in the UCF, or the board's 50 MHz if there is none, adjusted for DCM outputs.

```text
timing (estimated): longest register-to-register path 7.8 ns (12 logic levels, 3.1 ns routing) -> about 128 MHz; clock 75 MHz: met
```

Logic delays come from Xilinx's public data sheet (DS312). Xilinx does not publish routing delays (they exist only inside ISE), so those are estimated per wire type. Treat the result as a guide: a comfortable margin is fine; close to the limit, check the design with ISE.

## 5. Validation

The open-source flow performs a self-check before saving each bitstream.

- The generated bitstream is decoded back into a circuit and simulated alongside the original design for 2,000 cycles of random inputs, comparing every output and every flip-flop. If the two disagree, the build fails rather than producing an unchecked file.
- The simulator of the original design was itself compared with Yosys' Xilinx simulation models (under Icarus Verilog) on designs using every supported primitive except block RAM, for which Yosys has no model.
- Bitstreams generated by the earlier, logic-only version of this flow have been tested on a real Nexys 2 500K. The FPGA's pins were read back over JTAG while testing switches and LEDs, a counter, a four-digit 7-segment display, an LFSR, and a ROM. All tested designs behaved as expected. For logic-only designs, the current flow writes the same kinds of settings.
- 21 designs covering every supported feature were tested on a real Nexys 2 500K, programmed with the built-in USB programmer, by reading the FPGA's pins over JTAG boundary scan: switches, buttons and logic, a carry-chain counter, a multiplexed 7-segment display, a debounced state machine, PWM comparators, a 24-bit adder, an 18×18 multiplier, inferred and `.coe` block-RAM ROMs, a block RAM filled at start-up, 16-deep LUT RAM, `SRL16E` shift registers, a 100 MHz DCM clock (checked by its counting rate), tristate and `inout` pins with pull-ups, `IOSTANDARD`/`DRIVE`/`SLEW`/`PULLDOWN` wildcards, VGA sync timing, an RS-232 transmitter, a PS/2 receiver and a two-file Verilog LFSR. All behaved as expected.

Reports from additional designs, especially on the Nexys 2 1200K, are welcome. Please [open an issue](https://github.com/Brun0-V/open-nexys/issues) with your results.

For implementation details and further validation results, see [Developing Open Nexys](DEVELOPMENT.md#the-open-source-flow).
