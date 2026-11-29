# Programming the board

```
open-nexys program                 # load the project's bitstream into the FPGA (lost at power-off)
open-nexys program --flash         # write it to the Platform Flash (loads at every power-up)
open-nexys program design.bit      # any .bit file, from ISE or the open flow
open-nexys mcs design.bit          # just make a Platform Flash image (design.mcs)
```

The GUI has the same actions: **Program FPGA**, **Write to flash** and **Save .mcs…**.

The Nexys 2's USB port is also its programmer. Its JTAG chain holds two devices: the
FPGA (XC3S500E or XC3S1200E) and the XCF04S Platform Flash. Open Nexys detects the chain,
picks the right device and adjusts the bitstream's start-up clock automatically:

| Target | Start-up clock needed | What Open Nexys does |
|---|---|---|
| FPGA over JTAG | JTAG clock | uses the file as is, or writes `name_jtag.bit` |
| Platform Flash | CCLK | uses the file as is, or writes `name_flash.bit` / `.mcs` |

The adjusted copy has exactly the same configuration frames; only the start-up option
and the CRCs change. The conversion was checked on an ISE bitstream: changing its clock
and changing it back reproduces ISE's file byte for byte.

To boot from the flash, set the board's **mode jumper to ROM** (instead of JTAG), then
power-cycle the board or press its PROG button.

## Tools

Open Nexys drives one of these (it tries openFPGALoader first):

### openFPGALoader (open source)

* Linux: from your distribution, or from the [OSS CAD Suite](https://github.com/YosysHQ/oss-cad-suite-build).
* Windows: OSS CAD Suite, or MSYS2 (`pacman -S mingw-w64-ucrt-x86_64-openFPGALoader`).

Version 1.2 or newer is needed for its `digilent_adept` cable, which talks to the board's
own USB programmer. Open Nexys looks for a Digilent device (USB vendor `1443`) and passes its
product ID, or tries the known IDs in turn. To force one, use `--pid 0x0005`. An external JTAG
cable on the board's JTAG header also works, e.g. `--cable digilent_hs2`.

### Digilent Adept

Install [Adept 2 and the Adept Utilities](https://digilent.com/reference/software/adept/start)
(Windows and Linux). Open Nexys runs `djtgcfg` from `PATH` or its default install folder.
It programs the Platform Flash from an `.mcs` image, which Open Nexys generates.

Force a tool with `--tool openfpgaloader` or `--tool adept`, or point to it with the
`OPEN_NEXYS_OPENFPGALOADER` / `OPEN_NEXYS_DJTGCFG` environment variables.

## Windows: USB drivers

On Windows only one driver can own the board's USB port, and the two tools need different ones:

| Driver | Who installs it | Works with |
|---|---|---|
| Digilent Adept (`dmodusb`) | the Adept Runtime, and the **ISE 14.7 installer** (cable drivers) | Adept (`djtgcfg`), iMPACT |
| WinUSB | [Zadig](https://zadig.akeo.ie/): pick "Digilent Onboard USB" (`1443:0005`), choose WinUSB | openFPGALoader |

After installing ISE, the board usually already has the Adept driver. Then install the
**Adept 2 Utilities** (which provide `djtgcfg`) from Digilent's Adept page, and `open-nexys program` uses them.
If openFPGALoader reports `failed to open Digilent Adept USB device` while the board is plugged in,
it's this driver mismatch.

## Linux: USB permissions

Without a udev rule, only root can open the board. Create `/etc/udev/rules.d/52-digilent.rules`:

```
SUBSYSTEM=="usb", ATTRS{idVendor}=="1443", MODE="0666"
```

then run `sudo udevadm control --reload-rules`, and unplug and replug the board.

### Proxmox / LXC containers

A container doesn't see the host's USB devices unless they're passed through. On the
**Proxmox host**, add to `/etc/pve/lxc/<CTID>.conf`:

```
lxc.cgroup2.devices.allow: c 189:* rwm
lxc.mount.entry: /dev/bus/usb dev/bus/usb none bind,optional,create=dir
```

Also add the udev rule above **on the host**: in an unprivileged container the device
nodes keep the host's permissions. Then restart the container (`pct reboot <CTID>`).
`ls /dev/bus/usb` inside the container should now list the buses.

## The `.mcs` format

`open-nexys mcs` writes the same format as ISE's `promgen -p mcs`: Intel HEX with
16-byte records and extended linear address records. Each byte is bit-swapped, as the
serial flash expects, so the sync word appears as `5599AA66`. iMPACT and Adept can load it.
A full XC3S500E bitstream uses 283,776 of the XCF04S's 524,288 bytes.
