# Nexys 2 USB JTAG firmware

`nexys2_usb_jtag.hex` is firmware for the Cypress FX2 USB chip on the Digilent Nexys 2.
Open Nexys loads it into the chip's RAM (not its EEPROM) to program the board without
Digilent's Adept runtime; switching the board off and on restores Digilent's firmware.

It is Kolja Waschk's `usb_jtag` (USB-Blaster compatible JTAG adapter), with the Nexys 2 pin
mapping and fixes by Sune Mai, as shipped in Andy Ross's `nexys2prog`, unmodified:

- Source: https://github.com/svn2github/ixo-usb-jtag (`usb_jtag/trunk/device/c51`,
  Nexys 2 pins in `hw_nexys.c`; the binary is `nexys2prog/trunk/usb_jtag.hex`)
- Project: http://ixo-jtag.sourceforge.net/
- License: GNU GPL version 2 or later, see `COPYING-usb_jtag.txt`. It runs on the board's
  USB chip as a separate program; the rest of Open Nexys stays under the MIT license.
