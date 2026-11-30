library ieee; use ieee.std_logic_1164.all; use ieee.numeric_std.all;
entity memio is port(clk: in std_logic; sw: in std_logic_vector(7 downto 0); btn: in std_logic_vector(3 downto 0);
  led: out std_logic_vector(7 downto 0); seg: out std_logic_vector(7 downto 0);
  tri_o: out std_logic; bidir: inout std_logic_vector(1 downto 0)); end;
architecture a of memio is
  component RAM16X1S generic(INIT: bit_vector(15 downto 0) := x"0000"); port(O: out std_logic; A0,A1,A2,A3,D,WCLK,WE: in std_logic); end component;
  component RAM32X1S generic(INIT: bit_vector(31 downto 0) := x"00000000"); port(O: out std_logic; A0,A1,A2,A3,A4,D,WCLK,WE: in std_logic); end component;
  component RAM64X1S generic(INIT: bit_vector(63 downto 0) := x"0000000000000000"); port(O: out std_logic; A0,A1,A2,A3,A4,A5,D,WCLK,WE: in std_logic); end component;
  component SRL16E generic(INIT: bit_vector(15 downto 0) := x"0000"); port(Q: out std_logic; A0,A1,A2,A3,CE,CLK,D: in std_logic); end component;
  component MULT18X18SIO generic(AREG, BREG, PREG: integer := 1; B_INPUT: string := "DIRECT");
    port(P: out std_logic_vector(35 downto 0); BCOUT: out std_logic_vector(17 downto 0); A, B, BCIN: in std_logic_vector(17 downto 0);
         CEA, CEB, CEP, CLK, RSTA, RSTB, RSTP: in std_logic); end component;
  signal cnt: unsigned(15 downto 0) := (others=>'0');
  signal r0, r1, r2, r3, s0: std_logic;
  signal p: std_logic_vector(35 downto 0);
  type mem_t is array(0 to 511) of std_logic_vector(15 downto 0);
  signal mem: mem_t := (0 => x"1234", 1 => x"abcd", 5 => x"5555", others => x"00f0");
  signal qa, qb: std_logic_vector(15 downto 0);
  signal bidir_in: std_logic_vector(1 downto 0);
begin
  process(clk) begin if rising_edge(clk) then
    cnt <= cnt + 1;
    if btn(3) = '1' then mem(to_integer(cnt(8 downto 0))) <= std_logic_vector(cnt) xor (sw & sw); end if;
    qa <= mem(to_integer(cnt(8 downto 0)));
    qb <= mem(to_integer(unsigned(sw) & btn(0)));
  end if; end process;
  u0: RAM16X1S generic map(INIT => x"A5C3") port map(O => r0, A0 => sw(0), A1 => sw(1), A2 => sw(2), A3 => sw(3), D => btn(0), WCLK => clk, WE => btn(1));
  u0b: RAM16X1S generic map(INIT => x"0F0F") port map(O => s0, A0 => sw(0), A1 => sw(1), A2 => sw(2), A3 => sw(3), D => btn(2), WCLK => clk, WE => btn(1));
  u1: RAM32X1S generic map(INIT => x"DEADBEEF") port map(O => r1, A0 => sw(0), A1 => sw(1), A2 => sw(2), A3 => sw(3), A4 => sw(4), D => btn(2), WCLK => clk, WE => btn(1));
  u2: RAM64X1S generic map(INIT => x"0123456789ABCDEF") port map(O => r2, A0 => sw(0), A1 => sw(1), A2 => sw(2), A3 => sw(3), A4 => sw(4), A5 => sw(5), D => btn(0), WCLK => clk, WE => btn(2));
  u3: SRL16E generic map(INIT => x"8001") port map(Q => r3, A0 => sw(4), A1 => sw(5), A2 => sw(6), A3 => sw(7), CE => btn(3), CLK => clk, D => sw(0));
  u4: MULT18X18SIO generic map(AREG => 1, BREG => 0, PREG => 1) port map(P => p, BCOUT => open,
      A => "0000000000" & sw, B => "00" & std_logic_vector(cnt), BCIN => (others => '0'),
      CEA => btn(0), CEB => '1', CEP => '1', CLK => clk, RSTA => '0', RSTB => '0', RSTP => btn(3));
  led <= (r0, r1, r2, r3, s0, p(20), p(9), p(3)) xor qa(7 downto 0);
  seg <= qb(15 downto 8) xor qa(15 downto 8) xor p(31 downto 24);
  tri_o <= cnt(3) when sw(7) = '1' else 'Z';
  bidir(0) <= cnt(4) when btn(2) = '1' else 'Z';
  bidir(1) <= sw(1) when btn(1) = '1' else 'Z';
  bidir_in <= bidir;
end;
