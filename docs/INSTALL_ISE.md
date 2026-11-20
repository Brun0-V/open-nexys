# Installing Xilinx ISE 14.7 for Open Nexys

Until the open-source backend can place, route and write bitstreams (see
[ROADMAP.md](ROADMAP.md)), Open Nexys uses the free **ISE 14.7 WebPACK**
command-line tools. It doesn't use the ISE GUI at all, which avoids most of the
problems ISE has on modern systems.

## 1. Download the right installer

Download "ISE Design Suite 14.7" from AMD's download page (Vivado Archive → ISE
→ 14.7). You need a free AMD account.

| Your OS | Download | Notes |
|---|---|---|
| Linux | **Full Installer for Linux** (`Xilinx_ISE_DS_Lin_14.7_1015_1.tar`) | |
| Windows 10/11 | **Full Installer for Windows 7/XP** (`Xilinx_ISE_DS_Win_14.7_1015_1.tar`) | Works on Windows 10/11. |

> ⚠️ **Don't use the "ISE 14.7 Windows 10" download.** It's a Linux virtual
> machine that only supports Spartan-6, so it can't target the Nexys 2's Spartan-3E.

## 2. Install

Choose the **ISE WebPACK** edition. It is free and supports the XC3S500E and XC3S1200E.

* **Windows:** extract the `.tar` (with 7-Zip) and run `xsetup.exe`. Keep the default
  path `C:\Xilinx\14.7`. If the installer seems to hang at the very end, while
  installing drivers or WebTalk, you can close it; the tools are already installed.
* **Linux:** `tar xf Xilinx_ISE_DS_Lin_14.7_1015_1.tar && cd Xilinx_ISE_DS_Lin_14.7_1015_1 && sudo ./xsetup`.
  Install to `/opt/Xilinx/14.7`, or to `~/Xilinx/14.7` without sudo.
  You can skip the cable driver installation; Open Nexys doesn't need it.

### License

WebPACK needs a free license file. In the installer's license manager, choose
*Get Free ISE WebPACK License*. Alternatively, generate it on AMD's licensing site and
point `XILINXD_LICENSE_FILE` at the `Xilinx.lic` you download. If `xst` complains
about a license, this is why.

## 3. Check that Open Nexys finds it

```
open-nexys doctor
```

It looks in, in order:

1. `--ise-path DIR`, or the *ISE folder* field in the GUI
2. the `OPEN_NEXYS_ISE` environment variable
3. the `XILINX` environment variable (set by ISE's `settings64` scripts)
4. `C:\Xilinx`, `D:\Xilinx`, `E:\Xilinx`, `/opt/Xilinx`, `/tools/Xilinx`, `/usr/local/Xilinx`, `~/Xilinx`

The path can be the `Xilinx` folder, the version folder (`14.7`), `ISE_DS`, `ISE_DS/ISE`,
or even `ISE_DS/ISE/bin/lin64`. Open Nexys finds the tools from any of them and sets up the
environment that `settings64.sh` / `settings64.bat` would.

## Troubleshooting

* **Linux: `error while loading shared libraries: libXXX.so.N`.** A few ISE tools link
  against old system libraries. Install your distribution's compatibility package
  (for example `libncurses5` / `ncurses-compat-libs`, `libxp6`, `libxtst6`).
* **Paths with spaces or non-ASCII characters.** ISE copes with spaces in most
  places, but accented characters in a project path have been known to break `xst`. If a
  build fails very early for no clear reason, try a plain path such as `C:\fpga\project`.
* **Windows: Project Navigator / PlanAhead crash on startup.** This is the well-known
  `libPortability.dll` problem with ISE's 64-bit GUI on Windows 8+. It doesn't
  affect Open Nexys, which only runs the command-line tools.
