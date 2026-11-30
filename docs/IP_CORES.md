# IP cores: clocks and memories

In ISE you'd use CoreGen for these. Open Nexys generates them as plain VHDL files you add
to your project. In VS Code, use *Open Nexys: Generate Clock (DCM)…* and *Generate Block
RAM / ROM…*; on the command line, `open-nexys ip`.

Add `--add` to put the new file in your `nexys.toml` automatically.

## Clock generator

The Nexys 2 has a 50 MHz clock (pin B8). To get another frequency:

```
open-nexys ip dcm --freq 25 --name clk25 --add
```

Then use it in your design:

```vhdl
u_clk : entity work.clk25
    port map (clk_in => clk, rst => '0', clk_out => clk25, locked => open);
```

- `clk_in`: connect the board's 50 MHz clock.
- `clk_out`: the new clock.
- `locked`: goes to `'1'` once the new clock is stable.

Not every frequency can be made exactly from 50 MHz; the tool picks the closest one and
prints it (and writes it at the top of the file). Possible range: 5 to 311 MHz.

> Clock generators need **ISE**; the open-source flow doesn't support them yet.

## Block RAM and ROM

```
open-nexys ip mem --kind rom  --width 8  --depth 2048 --init font.coe --name font_rom --add
open-nexys ip mem --kind ram  --width 16 --depth 512  --name scratch --add
open-nexys ip mem --kind dual --width 9  --depth 4096 --name framebuf --add
```

- `--width`: bits per word. `--depth`: number of words.
- `--kind`:

| Kind | Ports |
|---|---|
| `rom` | `clk`, `addr`, `dout` |
| `ram` | `clk`, `we`, `addr`, `din`, `dout` |
| `dual` | `clk`, `we`, `waddr`, `din`, `raddr`, `dout` (write and read at different addresses at the same time) |

**Reading takes one clock cycle:** `dout` shows the data for the address you gave on the
*previous* clock edge. When you write to a `ram`, `dout` shows the value that was there
before.

The tool prints how many block RAMs the memory uses. The 500K board has 20, the 1200K has 28.

### Initial contents (`--init`)

| File | Format |
|---|---|
| `.coe` | Xilinx CoreGen format (`memory_initialization_radix=16;` and `memory_initialization_vector=…;`) |
| `.bin` | raw bytes |
| `.hex`, `.mem`, `.txt` | one hexadecimal word per line; `//` and `#` start comments |

> Large memories need **ISE**. The open-source flow builds memories out of logic, so only
> small ones fit (a few hundred bytes).
