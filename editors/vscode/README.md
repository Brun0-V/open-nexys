# Open Nexys for VS Code

Build, check and program **Digilent Nexys 2** (Spartan-3E XC3S500E / XC3S1200E) FPGA designs without leaving the editor.

It drives the [`open-nexys`](https://github.com/Brun0-V/open-nexys) command-line tool, which builds bitstreams with **Xilinx ISE 14.7 WebPACK** or with an experimental **fully open-source** toolchain (GHDL + Yosys + Open Nexys' own place & route).

## Features

- **Build** with <kbd>Ctrl</kbd>+<kbd>Alt</kbd>+<kbd>B</kbd>, the ▶ button on VHDL/UCF editors, the status-bar item, or <kbd>Ctrl</kbd>+<kbd>Shift</kbd>+<kbd>B</kbd> (`open-nexys: build` task). Progress shows by stage and the build can be cancelled.
- **Problems panel**: every time you save a `.vhd`, `.ucf` or `nexys.toml`, the design checks run and flag mistakes on the exact line, for example a UCF net that isn't a port, a pin that doesn't exist on the FG320 package, two nets on one pin, or a port without a pin. ISE, GHDL and Yosys errors from a build show up there too, pointing at your source files.
- **Program the board over USB**: *Program FPGA* (<kbd>Ctrl</kbd>+<kbd>Alt</kbd>+<kbd>P</kbd>, or ⚡ in the status bar), *Write to Platform Flash* (loads at power-up), *Make .mcs*. Also available by right-clicking a `.bit` file in the Explorer. Uses openFPGALoader or Digilent Adept.
- **IP cores**: *Generate Clock (DCM)…* asks for a frequency and writes a ready-to-use VHDL clock generator. *Generate Block RAM / ROM…* creates memories, optionally filled from a `.coe`, `.hex`, `.mem` or `.bin` file (right-click the data file). Both are added to the project automatically.
- **UCF syntax highlighting**.
- **Create Project** writes a `nexys.toml` from the `.vhd`/`.ucf` files in the folder.

## Requirements

- The `open-nexys` CLI 0.3.0 or newer. The extension offers to **download it** from GitHub releases (Windows and Linux x64), or you can set `openNexys.cliPath`.
- A toolchain, either:
  - [Xilinx ISE 14.7 WebPACK](https://github.com/Brun0-V/open-nexys/blob/main/docs/INSTALL_ISE.md), or
  - [OSS CAD Suite](https://github.com/YosysHQ/oss-cad-suite-build) for the open-source backend (select it with *Open Nexys: Select Toolchain*).
- For programming: [openFPGALoader](https://github.com/trabucayre/openFPGALoader) (also in OSS CAD Suite) or Digilent Adept. See [PROGRAMMING.md](https://github.com/Brun0-V/open-nexys/blob/main/docs/PROGRAMMING.md).

*Open Nexys: Show Toolchain Status* tells you what is installed.

For VHDL language features (completion, go to definition), combine it with a VHDL extension such as TerosHDL or VHDL LS.

## Settings

| Setting | Default | |
|---|---|---|
| `openNexys.cliPath` | (empty) | path to `open-nexys`; empty means `PATH`, then the downloaded copy |
| `openNexys.backend` | `project` | `ise`, `open`, or whatever `nexys.toml` says |
| `openNexys.isePath` | (empty) | ISE folder, if auto-detection fails |
| `openNexys.checkOnSave` | `true` | run the design checks on save |
| `openNexys.programmer` | `auto` | `openfpgaloader` or `adept` |
| `openNexys.cable` | (empty) | openFPGALoader cable (default: the board's own USB port) |
| `openNexys.revealLogOnBuild` | `false` | open the log panel when a build starts |

## Tasks

```json
{
  "version": "2.0.0",
  "tasks": [
    { "type": "open-nexys", "command": "build", "backend": "open", "group": { "kind": "build", "isDefault": true } }
  ]
}
```

`command` is one of `build`, `check`, `program`, `program-flash`. The problem matchers `$open-nexys`, `$open-nexys-ise` and `$open-nexys-ghdl` are available for your own tasks too.

## License

MIT
