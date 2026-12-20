# Roadmap

Open Nexys grows in two stages. **Stage A** makes ISE painless to use and is enough to get
bitstreams today. **Stage B** replaces ISE step by step until no proprietary tool is left.
The backend interface (`open_nexys_core::backend::Backend`) is the seam between the two:
front-ends don't care which backend produced the `.bit`.

```
VHDL ─┬─► XST ────────► NGDBuild ─► MAP ─► PAR ─► BitGen ─► .bit     (Stage A: ISE)
      └─► GHDL+Yosys ─► Open Nexys pack/place/route ─► bitstream ─► .bit   (Stage B: fully open)
```

## Stage A: ISE backend

- [x] Project model (`nexys.toml`), CLI and GUI
- [x] Pre-build checks: top-entity detection, UCF syntax, nets vs. ports, FG320 pins, duplicate pins
- [x] ISE flow with the same options Project Navigator uses
- [x] Readable errors with hints for common ISE error codes
- [x] Utilization and timing summary
- [x] `.bit` header reader (`open-nexys info`)
- [x] CI on Linux and Windows, release `.exe` + AppImage
- [x] Program the board over USB (built-in, Digilent Adept or openFPGALoader): `open-nexys program`, see [PROGRAMMING.md](PROGRAMMING.md)
- [x] Platform Flash images (`.mcs`, written natively, no `promgen`) and `program --flash`
- [x] IP cores: DCM clock generator and block RAM/ROM with init files (`open-nexys ip`, see [IP_CORES.md](IP_CORES.md))
- [x] VS Code extension (`editors/vscode`): commands, Problems-panel diagnostics, tasks, UCF highlighting, IP wizards
- [x] I/O Planner (GUI tab and `open-nexys ucf`): pin table with board resources, generates or edits the `.ucf`
- [x] Program-and-verify on real hardware (Nexys 2 500K, checked over JTAG boundary scan)
- [x] Simulation: `open-nexys sim` runs a VHDL testbench with GHDL and writes a waveform
- [x] Chip layout view in the GUI: placement and routing of open-flow builds (`build/<top>.layout.json`)
- [x] RTL schematic (GUI, VS Code, `open-nexys rtl` to SVG): the design's cells and submodules wired up, from Yosys `prep`
- [x] Windows programming without Adept: `open-nexys driver install` binds Windows' own WinUSB to the board (no signing, no driver package); the GUI offers it on first use
- [ ] Hardware test of the Windows driver setup on clean Windows 10 and 11 machines
- [ ] Optional ISE auto-install helper

## Stage B: fully open flow

```
VHDL ─► GHDL+Yosys ─► netlist ─► pack ─► place ─► route ─► bitgen ─► .bit     (the default: see OPEN_FLOW.md)
                                                           └─► self-check, timing estimate
```

It turned out the hardest part (reverse-engineering the chip) was already done:
[Project Combine](https://codeberg.org/prjunnamed/prjcombine) has a complete geometry and
bitstream database for the Spartan-3E family, under 0BSD/Apache-2.0. Open Nexys embeds it.

- [x] B1: synthesis with GHDL + Yosys (`synth_xilinx -family xc3se`)
- [x] B2: device database (Project Combine), checked against an ISE-built bitstream
- [x] B3: bitstream writer, byte-identical to BitGen when re-encoding ISE output
- [x] B4: packer, simulated-annealing placer, negotiated-congestion router
- [x] Self-check: re-simulate every generated bitstream against its netlist
- [x] Hardware test on a real Nexys 2 500K (see OPEN_FLOW.md)
- [x] Carry chains (MUXCY/XORCY) for fast adders and counters
- [x] Block RAM, multipliers, LUT RAM / SRL16
- [x] IOSTANDARD / DRIVE / SLEW from the UCF, tristate and bidirectional pins
- [x] DCMs (clock multiplication/division)
- [x] Timing analysis: *estimated*. Logic delays come from Xilinx's data sheet (DS312);
      routing delays are estimated per wire type, since only ISE's speed files have them.
- [x] Make the open flow the default
- [x] Hardware tests of carry chains, LUT RAM, block RAM, multipliers, DCMs and tristate
      pins (21 designs on a Nexys 2 500K, see OPEN_FLOW.md)
- [ ] Hardware tests on a Nexys 2 1200K
- [ ] Measured routing delays, to make the timing estimate exact
- [ ] Wide-LUT muxes (MUXF5–MUXF8), DCM phase shift, differential IO standards

### Not taking ISE apart

Open Nexys never decompiles or copies ISE. The open flow uses only Project Combine's
published database and Xilinx's public documentation (UG332 for the packet format). ISE
outputs serve purely as test references.
