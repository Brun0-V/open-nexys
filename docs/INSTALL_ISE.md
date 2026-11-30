# Installing Xilinx ISE 14.7

Open Nexys uses the free **ISE 14.7 WebPACK** toolchain to build bitstreams. You only need to install it; there's no need to open ISE itself. Open Nexys runs the command-line tools in the background, avoiding many of the problems ISE's graphical interface has on modern systems.

## 1. Download ISE

Go to [AMD's downloads page](https://www.xilinx.com/support/download.html) and navigate to *Vivado Archive* → *ISE* → *14.7*. You'll need a free AMD account.

Download the **Full Installer** for your operating system:

| Operating system | Download |
|---|---|
| Windows 10/11 | **Full Installer for Windows 7/XP** (`Xilinx_ISE_DS_Win_14.7_1015_1.tar`). This installer also works on Windows 10 and 11. |
| Linux | **Full Installer for Linux** (`Xilinx_ISE_DS_Lin_14.7_1015_1.tar`). |

> [!WARNING]
> Do not download the package named **ISE 14.7 Windows 10**. Despite its name, it is a Linux virtual machine and cannot build designs for the Nexys 2's FPGA.

## 2. Install ISE

When prompted to select an edition, choose **ISE WebPACK**. This is the free edition.

### Windows

1. Extract the `.tar` archive using a tool such as [7-Zip](https://www.7-zip.org/).
2. Run `xsetup.exe` and accept the Windows permission prompt.
3. Keep the default installation directory: `C:\Xilinx\14.7`.
4. Make sure **Install Cable Drivers** is selected. This installs the USB driver needed to program the board.
5. If the installer appears to hang near the end (around 91%), you can close it. The required files should already be installed.

> [!IMPORTANT]
> Keep **Install Cable Drivers** enabled if you plan to program the Nexys 2 directly from Windows. The driver is also installed with ISE's other components.

### Linux

Extract the archive and launch the installer:

```sh
tar xf Xilinx_ISE_DS_Lin_14.7_1015_1.tar
cd Xilinx_ISE_DS_Lin_14.7_1015_1
sudo ./xsetup
```

Install ISE to `/opt/Xilinx/14.7`. If you run the installer without `sudo`, you can use `~/Xilinx/14.7` instead.

You can skip the cable driver on Linux. See [Programming the board](PROGRAMMING.md) for the required USB programming setup.

## 3. Obtain a free license

ISE requires a license file. Without one, the build may stop with `ERROR:Security:9c`.

1. Visit [AMD's license page](https://www.xilinx.com/getlicense), sign in, and select **ISE WebPACK License**. You can also do this through the installer's *License Manager*.
2. Download the generated `Xilinx.lic` file and save it to the appropriate location:

   - **Windows:** `C:\.Xilinx\Xilinx.lic`
   - **Linux:** `~/.Xilinx/Xilinx.lic`

On Windows, create the `C:\.Xilinx` folder if it doesn't already exist. Make sure to include the leading dot in its name.

## 4. Verify the installation

Run:

```sh
open-nexys doctor
```

The output should include `[ok] Xilinx ISE 14.7` and a `license:` line.

In the graphical interface, the *Toolchain* indicator should turn green.

### Using a custom ISE installation directory

If ISE is installed somewhere other than the default location, you can specify its installation directory in any of these ways:

- **Graphical interface:** enter the path in the *ISE folder* field.
- **Command line:** use `--ise-path`, for example `--ise-path D:\Xilinx\14.7`.
- **Environment variable:** set `OPEN_NEXYS_ISE` to the installation directory.

Any folder inside the ISE installation can be used as the starting path.

---

## Troubleshooting

### Windows: the build hangs at "Synthesize (XST)"

This can happen when **Windows Subsystem for Linux (WSL)** is installed. One of its network components can cause ISE tools to freeze during startup. Open Nexys detects this issue and reports it through `open-nexys doctor`.

To work around it, open **PowerShell as Administrator** and run:

```powershell
$k = 'HKLM:\SYSTEM\CurrentControlSet\Control\NetworkProvider'
foreach ($s in 'Order', 'HwOrder') {
    $o = (Get-ItemProperty "$k\$s").ProviderOrder
    Set-ItemProperty "$k\$s" ProviderOrder (($o -split ',' | Where-Object { $_ -ne 'P9NP' }) -join ',')
}
```

WSL itself will continue to work. However, Windows Explorer will no longer be able to browse WSL files through `\\wsl$` until the change is reversed.

A future WSL update may restore the `P9NP` provider entry. If the problem returns, you may need to apply the workaround again.

> [!CAUTION]
> This workaround modifies Windows' network provider configuration. It affects access to WSL files through Windows Explorer. Make sure you understand this limitation before applying it.

### "… hung while starting; restarting it"

On recent Windows versions, ISE tools can occasionally freeze during startup. Open Nexys detects a tool that produces no output for 4 seconds and starts it again.

No action is required. The build should continue after a short delay.

### "Visual C++ 2008 runtime libraries are not installed" or "terminate it in an unusual way"

These messages are harmless in this context and do not prevent the build from completing. Open Nexys displays them as informational notes.

To resolve the first message, run:

```text
C:\Xilinx\14.7\ISE_DS\common\bin\nt64\vcredist_x64.exe
```

### Project folders containing accented characters (ñ, á, ü, etc.)

ISE cannot reliably open files located in paths containing non-ASCII characters.

On Windows, Open Nexys handles this automatically by using short 8.3 path names. If that workaround is not possible, it reports the problem.

In that case, move the project to a directory with a simple path, such as:

```text
C:\fpga\my-project
```

### Linux: "error while loading shared libraries"

Some ISE tools depend on older system libraries that may not be installed by default.

Install the compatibility packages provided by your distribution. For example:

- **Debian/Ubuntu:** `libncurses5`
- **Fedora:** `ncurses-compat-libs`

You may also need `libxtst6` and `libxp6`, depending on the error reported.

### ISE Project Navigator crashes

ISE Project Navigator is known to crash on Windows 8 and newer.

This does not affect Open Nexys. The application runs ISE's command-line tools directly and never launches Project Navigator.
