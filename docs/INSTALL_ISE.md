# Installing Xilinx ISE 14.7

Open Nexys uses the free **ISE 14.7 WebPACK** tools to build bitstreams. You only need to
install them; you never have to open ISE itself. Open Nexys runs its command-line tools
in the background, which avoids most of ISE's problems on modern computers.

## 1. Download

1. Go to AMD's downloads page: <https://www.xilinx.com/support/download.html>, then
   *Vivado Archive* → *ISE* → *14.7*. You need a free AMD account.
2. Download the **Full Installer** for your system:

| Your computer | Download |
|---|---|
| Windows 10 or 11 | **Full Installer for Windows 7/XP** (`Xilinx_ISE_DS_Win_14.7_1015_1.tar`). It works on Windows 10/11. |
| Linux | **Full Installer for Linux** (`Xilinx_ISE_DS_Lin_14.7_1015_1.tar`) |

> ⚠️ **Don't download "ISE 14.7 Windows 10".** Despite its name, it's a Linux virtual
> machine that can't build for the Nexys 2's chip.

## 2. Install

When the installer asks, choose the **ISE WebPACK** edition (it's the free one).

**Windows**

1. Extract the `.tar` file (for example with [7-Zip](https://www.7-zip.org/)).
2. Run `xsetup.exe` and accept the Windows permission prompt.
3. Keep the default folder, `C:\Xilinx\14.7`.
4. Keep **Install Cable Drivers** ticked: it installs the USB driver for the board.
5. If the installer seems stuck near the end (around 91 %), you can close it; everything
   needed is already installed.

**Linux**

```
tar xf Xilinx_ISE_DS_Lin_14.7_1015_1.tar
cd Xilinx_ISE_DS_Lin_14.7_1015_1
sudo ./xsetup
```

Install to `/opt/Xilinx/14.7` (or `~/Xilinx/14.7` if you run it without `sudo`). You can
skip the cable driver; Linux doesn't need it (see [Programming](PROGRAMMING.md) instead).

## 3. Get the free license

ISE needs a free license file, or the build stops halfway with `ERROR:Security:9c`.

1. Go to <https://www.xilinx.com/getlicense>, sign in, and choose **ISE WebPACK License**.
   (The installer's *License Manager* window can do the same.)
2. You get a file called `Xilinx.lic`. Save it in:
   - Windows: `C:\.Xilinx\Xilinx.lic` (create the folder `C:\.Xilinx`; note the dot)
   - Linux: `~/.Xilinx/Xilinx.lic`

## 4. Check

```
open-nexys doctor
```

You should see `[ok] Xilinx ISE 14.7`, and a `license:` line. In the window app, the
*Toolchain* line turns green.

If ISE is installed somewhere unusual, tell Open Nexys where: the *ISE folder* box in the
window app, `--ise-path D:\Xilinx\14.7` on the command line, or the `OPEN_NEXYS_ISE`
environment variable. Any folder inside the installation works.

---

## Troubleshooting

### Windows: the build sits at "Synthesize (XST)" forever

This happens when **WSL** (Windows Subsystem for Linux) is installed: one of its parts
makes every ISE tool freeze as it starts. `open-nexys doctor` warns about it. To fix it,
open **PowerShell as administrator** and run:

```powershell
$k = 'HKLM:\SYSTEM\CurrentControlSet\Control\NetworkProvider'
foreach ($s in 'Order', 'HwOrder') {
    $o = (Get-ItemProperty "$k\$s").ProviderOrder
    Set-ItemProperty "$k\$s" ProviderOrder (($o -split ',' | Where-Object { $_ -ne 'P9NP' }) -join ',')
}
```

WSL keeps working. The only side effect: Windows Explorer can't browse your WSL files
(`\\wsl$`) until you undo it. A WSL update may bring the problem back; run it again then.

### "… hung while starting; restarting it"

On recent Windows versions, ISE's tools sometimes freeze right as they start. Open Nexys
notices within 4 seconds and starts the tool again, so the build still finishes. You
don't need to do anything; it only costs a few seconds.

### "Visual C++ 2008 runtime libraries are not installed" / "terminate it in an unusual way"

Both are harmless and the build is fine. Open Nexys shows each as a short note. To get rid
of the first, run `vcredist_x64.exe` from `C:\Xilinx\14.7\ISE_DS\common\bin\nt64`.

### Project folders with accents (ñ, á, ü…)

ISE can't open files in such folders. On Windows, Open Nexys works around it
automatically. If it can't (it will tell you), move the project to a folder with a plain
name, such as `C:\fpga\my-project`.

### Linux: "error while loading shared libraries"

A few ISE tools need old system libraries. Install your distribution's compatibility
packages, for example `libncurses5` (Debian/Ubuntu) or `ncurses-compat-libs` (Fedora),
plus `libxtst6` and `libxp6` if asked for.

### The ISE program itself (Project Navigator) crashes

That's a known ISE problem on Windows 8 and newer. It doesn't affect Open Nexys, which
never starts it.
