-- Comparators on carry chains whose carry-out leaves the chain (`p < x`): PWM on the LEDs.
-- Regression design: the first MUXCY needs BX for its data input while BX also feeds
-- the constant carry-in, and the carry-out leaves through XB/YB (absent in SLICEL).
library ieee;
use ieee.std_logic_1164.all;
use ieee.numeric_std.all;

entity compare is
    port (clk : in std_logic; sw : in std_logic_vector(7 downto 0); led : out std_logic_vector(7 downto 0));
end compare;

architecture rtl of compare is
    signal p : unsigned(7 downto 0) := (others => '0');
    signal pre : unsigned(7 downto 0) := (others => '0');
begin
    process (clk) begin
        if rising_edge(clk) then
            pre <= pre + 1;
            if pre = 0 then p <= p + 1; end if;  -- ~760 Hz PWM
        end if;
    end process;
    g: for i in 0 to 6 generate
        led(i) <= '1' when p < to_unsigned((i + 1) * 32, 9)(7 downto 0) or i = 7 else '0';
    end generate;
    led(7) <= '1' when p < unsigned(sw) else '0';
end rtl;
