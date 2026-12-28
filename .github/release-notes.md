## Which file do I need?

| File | What it is |
|---|---|
| **`OpenNexys-VERSION.exe`** | **Windows**: the Open Nexys window app with the open-source tools inside. Download and run it; nothing to install. On first start it unpacks the tools to `%LOCALAPPDATA%\open-nexys`. Most people want this one. |
| `open-nexys-VERSION-windows-x86_64.zip` | **Windows**: the window app, the `open-nexys` command-line tool and the open-source tools (in the `tools` folder; keep it next to the executables). Unzip it and add the folder to your `PATH` to use `open-nexys` in a terminal. |
| **`Open_Nexys-VERSION-x86_64.AppImage`** | **Linux**: the window app, the command-line tool and the open-source tools in one file. `chmod +x` it and run it. To use it as the command-line tool, put `cli` before the command: `./Open_Nexys-VERSION-x86_64.AppImage cli build`. |
| `open-nexys-cli-VERSION-linux-x86_64.tar.gz` | **Linux**: the `open-nexys` command-line tool and the open-source tools. Extract it, keep the `tools` folder next to `open-nexys`, and add the folder to your `PATH` (or symlink `open-nexys` into `~/.local/bin`). |
| `open-nexys-X.Y.Z.vsix` | **VS Code extension**, for installing without internet access. Normally, install it from VS Code instead: search for **Open Nexys** in *Extensions* ([Marketplace](https://marketplace.visualstudio.com/items?itemName=brun0-v.open-nexys)). To use this file: *Extensions* → `…` → *Install from VSIX…*. |
| `open-nexys-windows-x86_64.exe` | The bare Windows command-line tool. The VS Code extension downloads this; you don't need it otherwise. |
| `open-nexys-linux-x86_64` | The bare Linux command-line tool. The VS Code extension downloads this; you don't need it otherwise. |

Every download includes the open-source tools (Yosys, GHDL, openFPGALoader) the default flow needs. To build with Xilinx ISE 14.7 WebPACK instead, see the [setup guide](https://github.com/Brun0-V/open-nexys#1-setup).
The bundled tools are unmodified upstream binaries (on Linux, started with a small library of ours that makes Yosys faster); their versions, licenses and source links are in `tools/README.txt` and `tools/licenses/`.
