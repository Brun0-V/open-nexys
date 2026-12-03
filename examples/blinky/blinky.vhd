-- Blinky for the Digilent Nexys 2: the eight LEDs show a binary counter that
-- advances about 3 times per second. Hold BTN0 to reset the counter.
library ieee;
use ieee.std_logic_1164.all;
use ieee.numeric_std.all;

entity blinky is
    generic (
        -- The LEDs show count bits SHIFT+7..SHIFT. 2^24 cycles at 50 MHz = 0.34 s per step;
        -- the testbench uses a small value so the LEDs move within a few clocks.
        SHIFT : natural := 24);
    port (
        clk : in  std_logic;                     -- 50 MHz on-board oscillator
        btn : in  std_logic;                     -- BTN0, active high
        led : out std_logic_vector(7 downto 0)); -- LD7..LD0
end blinky;

architecture rtl of blinky is
    signal count : unsigned(SHIFT + 7 downto 0) := (others => '0');
begin
    process (clk)
    begin
        if rising_edge(clk) then
            if btn = '1' then
                count <= (others => '0');
            else
                count <= count + 1;
            end if;
        end if;
    end process;

    led <= std_logic_vector(count(SHIFT + 7 downto SHIFT));
end rtl;
