# Programming the Nexys 2

Programming the board means loading a `.bit` file onto the Nexys 2 through its USB cable. The board's USB port also serves as its programmer, so no additional hardware is required.

## Two ways to program the FPGA

Open Nexys provides two programming modes:

| | **Program FPGA** | **Write to flash** |
|---|---|---|
| Graphical interface | ⚡ *Program FPGA* | *Write to flash* |
| Command line | `open-nexys program` | `open-nexys program --flash` |
| VS Code | *Open Nexys: Program FPGA* (<kbd>Ctrl</kbd>+<kbd>Alt</kbd>+<kbd>P</kbd>) | *Open Nexys: Write to Platform Flash* |
| Typical time | About 5 seconds | About 30 seconds |
| After power-off | **Lost** | **Retained**: the board loads the design at startup. |
| Best for | Testing and development | Keeping a finished design on the board |

To load a design from flash, the board's **MODE jumper must be set to ROM**. After writing the flash, Open Nexys checks whether the FPGA started from it, and shows a warning if the jumper needs to be moved.

By default, `open-nexys program` uses the bitstream specified by the project. To program a different file, pass its path directly:

```sh
open-nexys program design.bit
```

You do not need to prepare a separate `.bit` file for flash programming. Open Nexys adjusts the bitstream automatically.

## Programming requirements

### Windows

Nothing needs to be downloaded: Open Nexys has a built-in programmer for the Nexys 2. On Windows it needs the board to use **WinUSB**, the generic USB driver that comes with Windows 8 and later. The board does not ask for it by itself, so the first time you click **⚡ Program FPGA**, Open Nexys offers to set it up:

1. Click **Install driver** in the dialog.
2. Accept the Windows administrator prompt.
3. Open Nexys binds WinUSB to the board, then programs it.

From the command line, the same setup is:

```sh
open-nexys driver install
```

Nothing is added to Windows' driver store and nothing needs to be signed: Open Nexys picks the *WinUsb Device* entry of Windows' own `winusb.inf`, as you would by hand in Device Manager. Windows remembers the choice for that board on that USB port, so plugging the board into a different port may ask again.

The board appears as two USB devices, and both get the driver: Digilent's firmware (USB ID `1443:0005`) and the built-in programmer's firmware, which it switches to while programming (`16c0:06ad`).

`open-nexys driver status` shows which driver the connected board uses. `open-nexys driver remove` undoes the setup, and Windows then detects the board again with the driver it had before.

If you have **Xilinx ISE** or Digilent's [**Adept 2 Runtime**](https://digilent.com/reference/software/adept/start) installed, the board already has Digilent's driver, and Open Nexys programs it through Adept instead. You don't need the driver setup. Don't run it either: once WinUSB is bound to the board, Adept and ISE iMPACT no longer see it until you run `open-nexys driver remove`.

To verify that the programmer is available, run:

```sh
open-nexys doctor
```

With the board connected, the output includes one of the following:

```text
[ok] programmer built-in USB: built in, Nexys 2 connected (Nexys 2 (Digilent firmware) 1443:0005: WinUSB)
[ok] programmer Digilent Adept
```

### Linux

Nothing needs to be installed: Open Nexys has a built-in programmer for the Nexys 2. If Digilent's [Adept 2 Runtime](https://digilent.com/reference/software/adept/start) is installed, Open Nexys uses it instead.

The first time you program the board, Open Nexys asks for your password, so that your user account can use the board over USB. Depending on your desktop, the prompt appears in a system dialog, in the terminal, or in Open Nexys' own window. This happens only once.

How the built-in programmer works: it loads a small JTAG program into the temporary memory of the board's USB chip, and programs the FPGA through it. Nothing on the board is changed permanently. Until you switch the board off and on again, it shows up as `ixo.de USB-JTAG-IF` (USB ID `16c0:06ad`) instead of a Digilent device.

To set up the USB permission by hand instead, create `/etc/udev/rules.d/52-digilent.rules` with the following contents:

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
| `no Nexys 2 on the USB bus` / `board not found` / `sees no Digilent device` | Check that the USB cable is connected and the board is powered on. Try another cable or USB port. |
| `… is for xc3s500e, but the board has a xc3s1200e` | The bitstream was built for a different FPGA. Select the correct board in the graphical interface, or use `--board 1200k` / `--board 500k`, then rebuild. |
| Windows: `the board has no USB driver yet` | Click **Install driver** when the graphical interface offers it, or run `open-nexys driver install`. |
| Windows: the driver setup fails | Set it up by hand with [Zadig](https://zadig.akeo.ie): *Options → List All Devices*, select the Nexys 2, choose *WinUSB* and click *Install Driver*. Program once so the board switches to `USB-JTAG-IF`, then repeat this for that device. Alternatively, install Digilent's Adept 2 Runtime. |
| Windows: Adept or ISE iMPACT no longer see the board | WinUSB is bound to it. Run `open-nexys driver remove`. |
| Windows: `openFPGALoader … failed to open Digilent Adept USB device` | openFPGALoader cannot access Digilent's driver. Remove `--tool openfpgaloader` and let Open Nexys use the Digilent driver directly. |
| `openFPGALoader cannot program the Nexys 2's USB port` | openFPGALoader's Digilent driver does not support the Nexys 2's USB chip, and using it leaves the board unresponsive until it is switched off and on. Remove `--tool openfpgaloader`. |
| Linux: permission errors | Accept the password prompt. If no prompt appears, add the udev rule above by hand and reconnect the board. |
| Adept no longer sees the board after Open Nexys programmed it | The built-in programmer's firmware is still running in the board's USB chip. Switch the board off and on again. |
| `the FPGA did not boot from it` after writing the flash | Set the MODE jumper to ROM, then press the PROG button or switch the board off and on again. |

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
