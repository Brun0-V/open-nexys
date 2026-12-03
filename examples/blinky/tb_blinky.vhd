-- Testbench for blinky: run it with `open-nexys sim`.
-- With SHIFT = 2 the LEDs count up once every 4 clocks instead of every 0.34 s.
library ieee;
use ieee.std_logic_1164.all;
use ieee.numeric_std.all;

entity tb_blinky is
end tb_blinky;

architecture sim of tb_blinky is
    signal clk : std_logic := '0';
    signal btn : std_logic := '1';
    signal led : std_logic_vector(7 downto 0);
    constant PERIOD : time := 20 ns;  -- 50 MHz
begin
    clk <= not clk after PERIOD / 2;

    dut : entity work.blinky
        generic map (SHIFT => 2)
        port map (clk => clk, btn => btn, led => led);

    process
    begin
        wait for 3 * PERIOD;
        assert led = x"00" report "BTN0 does not clear the LEDs" severity error;

        wait until falling_edge(clk);
        btn <= '0';
        for i in 1 to 4 * 10 loop
            wait until falling_edge(clk);
        end loop;
        assert unsigned(led) = 10
            report "LEDs show " & integer'image(to_integer(unsigned(led))) & " after 40 clocks, expected 10"
            severity error;

        report "blinky testbench done";
        std.env.finish;
    end process;
end sim;
