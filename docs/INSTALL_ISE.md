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
*Get Free ISE WebPACK License*. Alternatively, generate it on AMD's licensing site
(<https://www.xilinx.com/getlicense>, free account, product "ISE WebPACK License") and save
the `Xilinx.lic` you download in `C:\.Xilinx` on Windows or `~/.Xilinx` on Linux, or point
`XILINXD_LICENSE_FILE` at it. On Windows, ISE itself only looks in `C:\.Xilinx`; it ignores
`HOME` and your user folder. Open Nexys also accepts `C:\Users\<you>\.Xilinx\Xilinx.lic`
and passes that file to ISE.

Without a license, synthesis and translation still work, but map stops with
`ERROR:Security:9c - No 'ISE' nor 'WebPack' feature ... was available`.
`open-nexys doctor` reports a missing license file.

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

On Windows, the ISE installer also installs Digilent's USB driver and Adept runtime for the
board (keep "Install Cable Drivers" ticked). Open Nexys programs through that runtime
directly, so `open-nexys program` and `open-nexys program --flash` work straight after
installing ISE; `doctor` lists it as `programmer Digilent Adept`. See
[PROGRAMMING.md](PROGRAMMING.md).

## Troubleshooting

* **Windows: the build sits at "Synthesize (XST)" and nothing happens; even `xst -help`
  never returns.** This happens when WSL is installed. WSL registers a network provider,
  `P9NP`. While loading, ISE's `libPortability.dll` lists network drives, and `p9np.dll`
  deadlocks the process before it prints anything. It affects every ISE command-line tool.
  `open-nexys doctor` reports it, and a build stops instead of hanging. The fix is to take `P9NP` out of the network provider order. Run this in an
  **administrator** PowerShell:
  ```powershell
  $k = 'HKLM:\SYSTEM\CurrentControlSet\Control\NetworkProvider'
  foreach ($s in 'Order', 'HwOrder') {
      $o = (Get-ItemProperty "$k\$s").ProviderOrder
      Set-ItemProperty "$k\$s" ProviderOrder (($o -split ',' | Where-Object { $_ -ne 'P9NP' }) -join ',')
  }
  ```
  WSL and `wsl.exe` keep working, but Windows programs (Explorer included) probably can't open
  `\\wsl$` / `\\wsl.localhost` paths while it is removed. To undo, add `P9NP` back after `RDPNP`
  in both values. A WSL update can register it again.
* **Windows: "map hung while starting … restarting it".** Every ISE tool (xst, ngdbuild,
  map, par, trce, bitgen) links the SmartHeap allocator (`SHSMP64.dll`). On recent Windows
  builds its start-up code sometimes spins forever at 100 % CPU walking the process heap,
  before the tool prints anything. On some machines this happens in one start out of every
  two to four. A healthy start prints the tool's banner within about a second, and a fresh
  process usually gets through. So Open Nexys stops a tool that stays silent for 4 s and
  starts it again, up to 10 times (the last few attempts wait 15 s, in case the machine is
  just slow). Each restart costs about 4 s and is shown even with `-q`, and in the GUI next
  to the progress bar. Replacing `libPortability.dll` with `libPortabilityNOSH.dll`,
  the usual fix for the GUI crash below, does not help here: these tools load SmartHeap
  themselves.
* **Windows: the installer's unattended mode (`batchxsetup`) spins forever.** Use the normal
  `xsetup.exe` and accept the UAC prompt. If the graphical installer stops at about 91 %
  (`xwebtalk.exe`), the tools are already installed and you can close it.

* **Linux: `error while loading shared libraries: libXXX.so.N`.** A few ISE tools link
  against old system libraries. Install your distribution's compatibility package
  (for example `libncurses5` / `ncurses-compat-libs`, `libxp6`, `libxtst6`).
* **Paths with spaces or non-ASCII characters.** ISE copes with spaces, but `xst` can't
  open a file whose path has accented characters (`ñ`, `á`, ...). On Windows, Open Nexys
  gives ISE the folders' 8.3 short names (`C:\proj\T20AND~1`) instead, so these projects
  build anyway. If 8.3 names are turned off on that drive (`fsutil 8dot3name query C:`),
  the build stops and says so. Then move the project to a plain path such as
  `C:\fpga\project`, or use the open backend, which doesn't have this limit.
* **"Visual C++ 2008 runtime libraries are not installed" and "This application has
  requested the Runtime to terminate it in an unusual way".** Both are harmless. Every ISE
  tool prints the first when the VC++ 2008 runtime is missing; Open Nexys shows it once, as
  a note (install `vcredist_x64.exe` from ISE's `common\bin\nt64` folder to silence it).
  The second is ISE 14.7's bitgen crashing on exit after it has written the bitstream; when
  the exit code is 0, Open Nexys replaces it with a note saying so.
* **Windows: Project Navigator / PlanAhead crash on startup.** This is the well-known
  `libPortability.dll` problem with ISE's 64-bit GUI on Windows 8+. It doesn't
  affect Open Nexys, which only runs the command-line tools.
