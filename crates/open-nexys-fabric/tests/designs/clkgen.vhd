library ieee; use ieee.std_logic_1164.all; use ieee.numeric_std.all;
entity clkgen is port(clk: in std_logic; btn: in std_logic_vector(0 downto 0); led: out std_logic_vector(7 downto 0)); end;
architecture a of clkgen is
  signal fast, locked: std_logic; signal cnt: unsigned(27 downto 0) := (others => '0');
begin
  u: entity work.clk75 port map(clk_in => clk, rst => btn(0), clk_out => fast, locked => locked);
  process(fast) begin if rising_edge(fast) then cnt <= cnt + 1; end if; end process;
  led <= std_logic_vector(cnt(27 downto 21)) & locked;
end;
