# Open Nexys for VS Code

Build your **Digilent Nexys 2** FPGA designs and load them onto the board without leaving
VS Code. Mistakes in your VHDL and `.ucf` files are underlined as you save.

## Setup

1. **Install the extension.** In VS Code, open *Extensions*
   (<kbd>Ctrl</kbd>+<kbd>Shift</kbd>+<kbd>X</kbd>), search for **Open Nexys** and click
   *Install*. Or install it from the
   [Marketplace page](https://marketplace.visualstudio.com/items?itemName=brun0-v.open-nexys),
   or from a terminal: `code --install-extension brun0-v.open-nexys`.

   No internet access on that computer? Each
   [release](https://github.com/Brun0-V/open-nexys/releases/latest) also has the extension
   as a `.vsix` file: *Extensions* → `…` menu at the top → *Install from VSIX…*.
2. **Let it download the Open Nexys tool.** The first time you use it, it offers to download
   the `open-nexys` command-line tool for you. Say yes. (Already have it? It's found on
   your `PATH`.)
3. **Toolchain:** nothing to install. The downloaded tool already includes the open-source
   tools, which are the default. Install Xilinx ISE 14.7 only if you want to use it instead
   ([guide](https://github.com/Brun0-V/open-nexys/blob/main/docs/INSTALL_ISE.md)).
   To program the board on Windows, install Digilent's free Adept 2 Runtime
   ([guide](https://github.com/Brun0-V/open-nexys/blob/main/docs/PROGRAMMING.md)); on Linux
   nothing is needed.
4. Run **Open Nexys: Show Toolchain Status** from the Command Palette
   (<kbd>Ctrl</kbd>+<kbd>Shift</kbd>+<kbd>P</kbd>) to check that everything is found.

## Usage

Open the folder with your `.vhd` and `.ucf` files (*File → Open Folder…*).

1. **Create the project:** run **Open Nexys: Create Project (nexys.toml)**. It finds your
   files and the top-level entity. (Skip this if the folder already has a `nexys.toml`.)
2. **Check:** save any `.vhd` or `.ucf` file. Mistakes appear underlined and in the
   *Problems* panel (<kbd>Ctrl</kbd>+<kbd>Shift</kbd>+<kbd>M</kbd>), on the exact line.
3. **Build:** press <kbd>Ctrl</kbd>+<kbd>Alt</kbd>+<kbd>B</kbd>, the ▶ button at the top of a
   `.vhd`/`.ucf` file, or the *Open Nexys* item in the status bar. Progress shows in the
   corner; *Cancel* stops it. Errors from ISE land in the *Problems* panel too.
4. **Program:** plug in the board and press <kbd>Ctrl</kbd>+<kbd>Alt</kbd>+<kbd>P</kbd>
   (or ⚡ in the status bar). Use **Open Nexys: Write to Platform Flash** to keep the
   design on the board after power-off (with the board's MODE jumper on ROM).

To simulate, open a testbench file (named `tb_*.vhd` or `*_tb.vhd`) and press its ▷ button, or
run **Open Nexys: Simulate Testbench**. Failed `assert`s land in the *Problems* panel; *Open
waveform* starts Surfer or GTKWave when one is installed.

You can also right-click a `.bit` file in the Explorer to program it.

## All commands

Open the Command Palette (<kbd>Ctrl</kbd>+<kbd>Shift</kbd>+<kbd>P</kbd>) and type
*Open Nexys*:

| Command | |
|---|---|
| Build Bitstream | <kbd>Ctrl</kbd>+<kbd>Alt</kbd>+<kbd>B</kbd> |
| Check Design | run the checks without building |
| Simulate Testbench | runs the testbench with GHDL; needs `open-nexys` 0.7 or later |
| Show RTL Schematic | draws the design's adders, muxes, registers and submodules wired together, in a panel; needs `open-nexys` 0.8 or later |
| Program FPGA (USB) | <kbd>Ctrl</kbd>+<kbd>Alt</kbd>+<kbd>P</kbd>; lost at power-off |
| Write to Platform Flash (USB) | kept after power-off |
| Make Platform Flash Image (.mcs) | for other programming tools |
| Generate Clock (DCM)… | asks for a frequency and writes a clock generator, e.g. 25 MHz for VGA |
| Generate Block RAM / ROM… | creates a memory, optionally filled from a `.coe`/`.hex`/`.mem`/`.bin` file |
| Create Project (nexys.toml) | |
| Select Toolchain (ISE / Open Source) | |
| Show Toolchain Status | what's installed and what's missing |
| Download / Update the open-nexys CLI | |
| Show Build Log | the full output of the last build |

<kbd>Ctrl</kbd>+<kbd>Shift</kbd>+<kbd>B</kbd> also works: it runs the `open-nexys: build` task.

For code completion and *Go to Definition* in VHDL, add a VHDL extension such as
*VHDL LS* or *TerosHDL*. They work fine alongside this one.

## Settings

| Setting | Default | |
|---|---|---|
| `openNexys.backend` | `project` | `open`, `ise`, or whatever `nexys.toml` says (open source if it says nothing) |
| `openNexys.isePath` | (empty) | the ISE folder, if it isn't found automatically |
| `openNexys.checkOnSave` | `true` | run the checks every time you save |
| `openNexys.cliPath` | (empty) | where `open-nexys` is; empty means `PATH`, then the downloaded copy |
| `openNexys.programmer` | `auto` | `usb` (built in), `openfpgaloader` or `adept` |
| `openNexys.cable` | (empty) | openFPGALoader cable, for an external JTAG cable |
| `openNexys.revealLogOnBuild` | `false` | open the build log when a build starts |

## Custom tasks

```json
{
  "version": "2.0.0",
  "tasks": [
    { "type": "open-nexys", "command": "build", "backend": "open", "group": { "kind": "build", "isDefault": true } }
  ]
}
```

`command` is one of `build`, `check`, `program`, `program-flash`. The problem matchers
`$open-nexys`, `$open-nexys-ise` and `$open-nexys-ghdl` are available for your own tasks.

## License

MIT
