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

Open Nexys programs the board through one of these. With no `--tool`, it uses the Digilent
Adept runtime when that sees a board, and openFPGALoader otherwise.

### Digilent Adept runtime (built in, recommended on Windows)

Open Nexys talks to Digilent's runtime libraries (`dmgr` / `djtg`) itself, with its own
JTAG code for the FPGA and the Platform Flash (erase, write, read-back verify, reboot). No
`djtgcfg` or other Adept program is needed, only the runtime, which comes with:

* the **ISE 14.7 installer** (it installs the runtime and the board's USB driver), or
* Digilent's free [Adept 2 Runtime](https://digilent.com/reference/software/adept/start)
  (Windows and Linux), for setups without ISE, e.g. the open flow.

So after installing either, `open-nexys program` and `open-nexys program --flash` work.
A full XC3S500E load takes about 2 s; writing and verifying the flash about 20 s. After
writing the flash, Open Nexys asks the FPGA whether it booted from it and says so.

If the runtime can't be loaded but the Adept Utilities' `djtgcfg` is installed, that is
used instead (`OPEN_NEXYS_DJTGCFG` points to it).

### openFPGALoader (open source)

* Linux: from your distribution, or from the [OSS CAD Suite](https://github.com/YosysHQ/oss-cad-suite-build).
* Windows: OSS CAD Suite, or MSYS2 (`pacman -S mingw-w64-ucrt-x86_64-openFPGALoader`).

Version 1.2 or newer is needed for its `digilent_adept` cable, which talks to the board's
own USB programmer. Open Nexys looks for a Digilent device (USB vendor `1443`) and passes its
product ID, or tries the known IDs in turn. To force one, use `--pid 0x0005`. An external JTAG
cable on the board's JTAG header also works, e.g. `--cable digilent_hs2`.

Force a tool with `--tool adept` or `--tool openfpgaloader`, or point to openFPGALoader with
the `OPEN_NEXYS_OPENFPGALOADER` environment variable.

## Windows: USB drivers

On Windows only one driver can own the board's USB port:

| Driver | Who installs it | Works with |
|---|---|---|
| Digilent Adept (`dmodusb`) | the **ISE 14.7 installer**, the Adept 2 Runtime | Open Nexys (built in), Adept, iMPACT |
| WinUSB | [Zadig](https://zadig.akeo.ie/): pick "Digilent Onboard USB" (`1443:0005`), choose WinUSB | openFPGALoader |

Keep the Digilent driver: Open Nexys uses it directly. Only switch to WinUSB if you want
openFPGALoader specifically; then the Adept runtime no longer sees the board. If
openFPGALoader reports `failed to open Digilent Adept USB device` while the board is plugged
in, it's this driver mismatch; `--tool adept` (or no `--tool`) works.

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
