## Which file do I need?

| File | What it is |
|---|---|
| **`OpenNexys-VERSION.exe`** | **Windows**: the Open Nexys window app. Download and run it; nothing to install. Most people want this one. |
| `open-nexys-VERSION-windows-x86_64.zip` | **Windows**: the window app *and* the `open-nexys` command-line tool, plus the README and license. Unzip it and add the folder to your `PATH` to use `open-nexys` in a terminal. |
| **`Open_Nexys-VERSION-x86_64.AppImage`** | **Linux**: the window app and the command-line tool in one file. `chmod +x` it and run it. To use it as the command-line tool, put `cli` before the command: `./Open_Nexys-VERSION-x86_64.AppImage cli build`. |
| `open-nexys-cli-VERSION-linux-x86_64.tar.gz` | **Linux**: only the `open-nexys` command-line tool, plus the README and license. Put `open-nexys` in a folder on your `PATH`, e.g. `~/.local/bin`. |
| `open-nexys-X.Y.Z.vsix` | **VS Code extension**, for installing without internet access. Normally, install it from VS Code instead: search for **Open Nexys** in *Extensions* ([Marketplace](https://marketplace.visualstudio.com/items?itemName=brun0-v.open-nexys)). To use this file: *Extensions* → `…` → *Install from VSIX…*. |
| `open-nexys-windows-x86_64.exe` | The bare Windows command-line tool. The VS Code extension downloads this; you don't need it otherwise. |
| `open-nexys-linux-x86_64` | The bare Linux command-line tool. The VS Code extension downloads this; you don't need it otherwise. |

You also need a toolchain to build with: the open-source tools (the default) or Xilinx ISE 14.7 WebPACK.
See the [setup guide](https://github.com/Brun0-V/open-nexys#1-setup).
