library ieee; use ieee.std_logic_1164.all; use ieee.numeric_std.all;
entity arith is port(clk: in std_logic; sw: in std_logic_vector(7 downto 0); btn: in std_logic_vector(3 downto 0);
  led: out std_logic_vector(7 downto 0); seg: out std_logic_vector(7 downto 0)); end;
architecture a of arith is
  signal cnt: unsigned(23 downto 0) := (others=>'0');
  type mem_t is array(0 to 1023) of std_logic_vector(7 downto 0);
  signal mem: mem_t;
  type sm_t is array(0 to 15) of std_logic_vector(7 downto 0);
  signal sm: sm_t;
  signal sr: std_logic_vector(15 downto 0);
  signal q, q2: std_logic_vector(7 downto 0);
  signal p: signed(15 downto 0);
begin
  process(clk) begin if rising_edge(clk) then
    cnt <= cnt + unsigned(sw);
    if btn(0)='1' then mem(to_integer(cnt(9 downto 0))) <= sw; end if;
    q <= mem(to_integer(unsigned(sw) & "00"));
    if btn(1)='1' then sm(to_integer(unsigned(sw(3 downto 0)))) <= std_logic_vector(cnt(7 downto 0)); end if;
    sr <= sr(14 downto 0) & btn(2);
    p <= signed(sw) * signed(cnt(7 downto 0));
  end if; end process;
  q2 <= sm(to_integer(unsigned(btn)));
  led <= q xor q2 xor std_logic_vector(p(15 downto 8));
  seg <= std_logic_vector(cnt(23 downto 16)) xor (sr(15) & sr(7) & "000000");
end;
