# IP cores

`open-nexys ip` generates the two cores students reach for most often in ISE's CoreGen.
It writes plain VHDL that works with the ISE backend, GHDL and Yosys.

## Clock generator (DCM)

```
open-nexys ip dcm --freq 75 --name clk75 --add
```

```vhdl
u_clk : entity work.clk75
    port map (clk_in => clk, rst => '0', clk_out => clk75, locked => open);
```

* Uses the Spartan-3E `DCM_SP` frequency synthesizer: `CLKFX = CLKIN × M / D`, with M in
  2–32 and D in 1–32. It picks the pair closest to the requested frequency, within the
  -4 speed grade's 5–311 MHz range. The header comment shows the exact frequency and the
  error, e.g. VGA's 25.175 MHz comes out as 25.000 MHz (−0.7%), the closest possible from 50 MHz.
* The output goes through a global clock buffer (`BUFG`). `locked` goes high once the
  clock is stable.
* Feed it the board oscillator (`clk`, pin B8). ISE derives the output's timing constraint
  from the `PERIOD` on the input clock.
* **The open backend doesn't support DCMs yet**, so build with ISE.

## Block RAM / ROM

```
open-nexys ip mem --kind rom  --width 8  --depth 2048 --init font.coe --name font_rom
open-nexys ip mem --kind ram  --width 16 --depth 512  --name scratch
open-nexys ip mem --kind dual --width 9  --depth 4096 --name framebuf
```

| Kind | Ports |
|---|---|
| `rom` | `clk`, `addr`, `dout` |
| `ram` | `clk`, `we`, `addr`, `din`, `dout` (read-first: a write returns the old value) |
| `dual` | `clk`, `we`, `waddr`, `din`, `raddr`, `dout` (one write and one read port) |

Reads are registered: data appears one clock after the address, which is what lets ISE
use block RAM. The tool prints an estimate of the number of RAMB16 blocks needed (the
XC3S500E has 20, the XC3S1200E 28).

Initial contents (`--init`):

| Extension | Format |
|---|---|
| `.coe` | Xilinx CoreGen: `memory_initialization_radix=16;` and `memory_initialization_vector=…;` |
| `.bin` | raw bytes; words of more than 8 bits are big-endian |
| anything else (`.hex`, `.mem`, `.txt`) | one hex word per line, `$readmemh` style, `//` or `#` comments, `@addr` jumps |

`--add` appends the generated file to `nexys.toml`.

### How the output was checked

* GHDL analyses all generated files.
* Yosys maps the examples above onto exactly the block RAMs the tool predicts: 1 `RAMB16_S9`
  for the 2048×8 ROM, 2 `RAMB16_S9_S9` for the 4096×9 dual-port RAM, 1 `RAMB16_S18` for the
  512×16 RAM. The DCM wrapper maps to one `DCM_SP` and one `BUFG`.
* A testbench checks ROM contents from a `.coe` file, the one-clock read latency and the RAM's
  read-first behaviour.

The open backend synthesizes inferred memories from flip-flops and LUTs, which only fits
small memories; block RAM support there is on the roadmap.
