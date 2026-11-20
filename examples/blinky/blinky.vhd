-- Blinky for the Digilent Nexys 2: the eight LEDs show a binary counter that
-- advances about 3 times per second. Hold BTN0 to reset the counter.
library ieee;
use ieee.std_logic_1164.all;
use ieee.numeric_std.all;

entity blinky is
    port (
        clk : in  std_logic;                     -- 50 MHz on-board oscillator
        btn : in  std_logic;                     -- BTN0, active high
        led : out std_logic_vector(7 downto 0)); -- LD7..LD0
end blinky;

architecture rtl of blinky is
    signal count : unsigned(31 downto 0) := (others => '0');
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

    -- 2^24 cycles at 50 MHz = 0.34 s per step.
    led <= std_logic_vector(count(31 downto 24));
end rtl;
