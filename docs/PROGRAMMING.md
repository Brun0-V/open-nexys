# Programming the Nexys 2

Programming the board means loading a `.bit` file onto the Nexys 2 through its USB cable. The board's USB port also serves as its programmer, so no additional hardware is required.

## Two ways to program the FPGA

Open Nexys provides two programming modes:

| | **Program FPGA** | **Write to flash** |
|---|---|---|
| Graphical interface | ⚡ *Program FPGA* | *Write to flash* |
| Command line | `open-nexys program` | `open-nexys program --flash` |
| VS Code | *Open Nexys: Program FPGA* (<kbd>Ctrl</kbd>+<kbd>Alt</kbd>+<kbd>P</kbd>) | *Open Nexys: Write to Platform Flash* |
| Typical time | About 2 seconds | About 20 seconds |
| After power-off | **Lost** | **Retained**: the board loads the design at startup. |
| Best for | Testing and development | Keeping a finished design on the board |

To load a design from flash, the board's **MODE jumper must be set to ROM**. Open Nexys checks whether the board started from flash and reports if the jumper needs to be moved.

> [!IMPORTANT]
> Programming the FPGA directly is temporary. To retain the design across power cycles, use **Write to flash** and set the MODE jumper to **ROM**.

By default, `open-nexys program` uses the bitstream specified by the project. To program a different file, pass its path directly:

```sh
open-nexys program design.bit
```

You do not need to prepare a separate `.bit` file for flash programming. Open Nexys adjusts the bitstream automatically.

## Programming requirements

### Windows

Programming works immediately after installing **Xilinx ISE**, because its installer also installs Digilent's USB driver.

If you're using the open-source toolchain without ISE, install Digilent's free [**Adept 2 Runtime**](https://digilent.com/reference/software/adept/start) instead. Make sure to download the *Runtime*, not the *Utilities*. It provides the same USB driver.

To verify that the programmer is available, run:

```sh
open-nexys doctor
```

The output should include:

```text
[ok] programmer Digilent Adept
```

### Linux

Nothing needs to be installed: Open Nexys has a built-in programmer for the Nexys 2. It loads a small JTAG firmware into the RAM of the board's USB chip (never into its memory chips), then programs the FPGA through it. The board shows up as `ixo.de USB-JTAG-IF` (USB ID `16c0:06ad`) until it is switched off and on again, which restores Digilent's firmware. If Digilent's [Adept 2 Runtime](https://digilent.com/reference/software/adept/start) is installed, Open Nexys uses it instead.

Regular users also need permission to use the board over USB. The first time you program it, Open Nexys asks for your password (through your desktop's password prompt, in the terminal, or in its own window) and installs that permission for you. To set it up by hand instead, create `/etc/udev/rules.d/52-digilent.rules` with the following contents:

```udev
SUBSYSTEM=="usb", ATTRS{idVendor}=="1443", MODE="0666"
SUBSYSTEM=="usb", ATTRS{idVendor}=="16c0", ATTRS{idProduct}=="06ad", MODE="0666"
```

Reload the udev rules:

```sh
sudo udevadm control --reload-rules
```

Finally, unplug the board and reconnect it so the new permissions take effect.

## Troubleshooting

| Message or symptom | What to check |
|---|---|
| `board not found` / `sees no Digilent device` | Check that the USB cable is connected and the board is powered on. Try another cable or USB port. |
| `… is for xc3s500e, but the board has a xc3s1200e` | The bitstream was built for a different FPGA. Select the correct board in the graphical interface, or use `--board 1200k` / `--board 500k`, then rebuild. |
| Windows: `openFPGALoader … failed to open Digilent Adept USB device` | openFPGALoader cannot access Digilent's driver. Remove `--tool openfpgaloader` and let Open Nexys use the Digilent driver directly. |
| `openFPGALoader cannot program the Nexys 2's USB port` | openFPGALoader's Digilent driver does not support the Nexys 2's USB chip, and using it leaves the board unresponsive until it is switched off and on. Remove `--tool openfpgaloader`. |
| Linux: permission errors | Accept the password prompt, or check that both lines of the udev rule above are installed and that you reconnected the board after adding it. |
| Adept no longer sees the board after Open Nexys programmed it | The built-in programmer's firmware is still running in the board's USB chip. Switch the board off and on again. |
| Flash was written, but the design does not start | Set the MODE jumper to ROM and press the PROG button, or switch the board off and on again. |

## Command-line options

The programming commands support the following options:

| Option | Description |
|---|---|
| `--tool usb` / `--tool adept` / `--tool openfpgaloader` | Select the programming tool: the built-in programmer, Digilent's Adept runtime, or openFPGALoader (for external JTAG cables). Open Nexys normally chooses one automatically. |
| `--device NAME` | Select a specific board when multiple Digilent devices are connected. |
| `--cable NAME` | Select an external JTAG cable for openFPGALoader, e.g. `digilent_hs2`. |

## Flash image files (`.mcs`)

Other programming tools, including Digilent Adept and ISE iMPACT, can program the flash using an `.mcs` file.

Generate one from a bitstream with:

```sh
open-nexys mcs design.bit
```

In the graphical interface, use *Save .mcs…* instead.
