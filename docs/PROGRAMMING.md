# Programming the board

"Programming" means loading your `.bit` file onto the Nexys 2 over its USB cable. The
board's USB port is also its programmer, so you need nothing but the cable.

## Two ways to load a design

| | **Program FPGA** | **Write to flash** |
|---|---|---|
| Window app | ⚡ *Program FPGA* | *Write to flash* |
| Command line | `open-nexys program` | `open-nexys program --flash` |
| VS Code | *Open Nexys: Program FPGA* (<kbd>Ctrl</kbd>+<kbd>Alt</kbd>+<kbd>P</kbd>) | *Open Nexys: Write to Platform Flash* |
| Takes | about 2 seconds | about 20 seconds |
| After power-off | **lost** | **kept**: the board loads it every time it's switched on |
| Use it for | trying out a design | finishing a design |

To start from the flash, the board's **MODE jumper** must be
on **ROM**. Open Nexys checks whether the board started from the flash and tells you if
the jumper needs moving.

`open-nexys program` uses the project's bitstream. To load any other file:
`open-nexys program design.bit`.

You don't need to prepare the `.bit` file differently for the flash: Open Nexys adjusts
it automatically.

## What you need installed

### Windows

Programming works right after **installing ISE**, because the ISE installer also installs
Digilent's USB driver.

Using the open-source tools without ISE? Install Digilent's free
[**Adept 2 Runtime**](https://digilent.com/reference/software/adept/start) instead (the
*Runtime*, not the *Utilities*). It installs the same driver.

Check with `open-nexys doctor`: it should list `[ok] programmer Digilent Adept`.

### Linux

Install either of:

- Digilent's [**Adept 2 Runtime**](https://digilent.com/reference/software/adept/start)
  (`.deb` and `.rpm` packages), or
- **openFPGALoader**, from your distribution's packages or the
  [OSS CAD Suite](https://github.com/YosysHQ/oss-cad-suite-build).

Then allow normal users to open the board. Create the file
`/etc/udev/rules.d/52-digilent.rules` containing:

```
SUBSYSTEM=="usb", ATTRS{idVendor}=="1443", MODE="0666"
```

and run:

```
sudo udevadm control --reload-rules
```

Unplug the board and plug it back in.

## When it doesn't work

| Message | What to do |
|---|---|
| `board not found` / `sees no Digilent device` | Is the USB cable plugged in and the power switch on? Try another cable or port. |
| `… is for xc3s500e, but the board has a xc3s1200e` | The design was built for the other board. Pick the right board (window app) or use `--board 1200k` / `--board 500k`, then build again. |
| Windows: `openFPGALoader … failed to open Digilent Adept USB device` | openFPGALoader can't use Digilent's driver. Leave out `--tool openfpgaloader`, and Open Nexys uses the Digilent driver directly. |
| Linux: permission errors | The udev rule above is missing, or the board wasn't replugged after adding it. |
| Flash written, but the design doesn't start | Move the MODE jumper to ROM and press the PROG button (or switch the board off and on). |

## Options

| Option | Meaning |
|---|---|
| `--tool adept` / `--tool openfpgaloader` | choose the programming tool (normally picked automatically) |
| `--device NAME` | which board, if several Digilent boards are plugged in |
| `--cable NAME` | an external JTAG cable for openFPGALoader, e.g. `digilent_hs2` |

## Flash image files (`.mcs`)

Other tools (Digilent Adept, ISE's iMPACT) program the flash from a `.mcs` file. Make one
with `open-nexys mcs design.bit`, or *Save .mcs…* in the window app.
