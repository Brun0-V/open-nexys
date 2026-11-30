# IP Cores: Clock Generators and Memories

In ISE, these components are usually generated with CoreGen. Open Nexys can generate them directly as VHDL files that you add to your project.

You can generate them from either interface:

- **VS Code:** use *Open Nexys: Generate Clock (DCM)…* or *Generate Block RAM / ROM…*.
- **Command line:** use `open-nexys ip`.

Add `--add` to automatically include the generated file in your `nexys.toml` project.

## Clock generators

The Nexys 2 provides a 50 MHz clock on pin B8. You can use a DCM to generate a different frequency from this clock.

For example, to generate a 25 MHz clock:

```sh
open-nexys ip dcm --freq 25 --name clk25 --add
```

The command generates a VHDL entity named `clk25`. Instantiate it in your design:

```vhdl
u_clk : entity work.clk25
    port map (clk_in => clk, rst => '0', clk_out => clk25, locked => open);
```

The generated component has the following ports:

- `clk_in`: input clock. Connect this to the board's 50 MHz clock.
- `clk_out`: generated clock.
- `locked`: goes to `'1'` once the generated clock is stable.

Not every frequency can be generated exactly from a 50 MHz input. Open Nexys selects the closest available frequency, prints the result, and records it at the top of the generated file.

The supported output frequency range is 5 to 311 MHz.

> [!IMPORTANT]
> Clock generators require **Xilinx ISE**. They are not supported by the experimental open-source flow.

## Block RAM and ROM

Use `open-nexys ip mem` to generate memory components.

For example:

```sh
open-nexys ip mem --kind rom  --width 8  --depth 2048 --init font.coe --name font_rom --add
open-nexys ip mem --kind ram  --width 16 --depth 512  --name scratch --add
open-nexys ip mem --kind dual --width 9  --depth 4096 --name framebuf --add
```

The main options are:

- `--width`: number of bits per word.
- `--depth`: number of words.
- `--kind`: memory type.

The available memory types expose these ports:

| Kind | Ports |
|---|---|
| `rom` | `clk`, `addr`, `dout` |
| `ram` | `clk`, `we`, `addr`, `din`, `dout` |
| `dual` | `clk`, `we`, `waddr`, `din`, `raddr`, `dout` |

The `dual` type allows a write and a read at different addresses during the same clock cycle.

### Read latency

**Reading takes one clock cycle.** The `dout` port shows the data corresponding to the address supplied on the previous clock edge.

For a `ram`, writing to an address does not immediately change the output to the new value. `dout` shows the value that was stored there before the write.

### Block RAM usage

After generating a memory, Open Nexys reports how many block RAM resources it requires.

The Nexys 2 boards provide:

- **500K:** 20 block RAMs.
- **1200K:** 28 block RAMs.

## Initial memory contents (`--init`)

Use `--init` to initialize a ROM or RAM with data from a file.

Supported formats:

| Extension | Format |
|---|---|
| `.coe` | Xilinx CoreGen format (`memory_initialization_radix=16;` and `memory_initialization_vector=…;`) |
| `.bin` | Raw bytes |
| `.hex`, `.mem`, `.txt` | One hexadecimal word per line. Lines can contain `//` or `#` comments. |

> [!NOTE]
> Large memories require **ISE** to use the FPGA's dedicated block RAM resources. The experimental open-source flow implements memories using logic instead, so only small memories (a few hundred bytes) are practical.
