-- Multiplexed seven-segment display: "1234" (AN3..AN0), or SW's two nibbles on the right
-- two digits while BTN0 is held. Each digit is on for 16384 cycles in turn; DP on AN0.
-- Used by the board emulator's tests.
library ieee;
use ieee.std_logic_1164.all;
use ieee.numeric_std.all;

entity sevenseg is
    port (
        clk : in std_logic;
        sw  : in std_logic_vector(7 downto 0);
        btn : in std_logic;
        seg : out std_logic_vector(6 downto 0);  -- CA..CG, active low
        dp  : out std_logic;
        an  : out std_logic_vector(3 downto 0)   -- active low
    );
end sevenseg;

architecture rtl of sevenseg is
    signal refresh : unsigned(15 downto 0) := (others => '0');
    signal sel : unsigned(1 downto 0);
    signal nib : unsigned(3 downto 0);
    signal lit : std_logic_vector(6 downto 0);  -- g..a, active high
begin
    process (clk) begin
        if rising_edge(clk) then
            refresh <= refresh + 1;
        end if;
    end process;
    sel <= refresh(15 downto 14);
    nib <= unsigned(sw(3 downto 0)) when btn = '1' and sel = 0 else
           unsigned(sw(7 downto 4)) when btn = '1' and sel = 1 else
           to_unsigned(4 - to_integer(sel), 4);
    with nib select lit <=
        "0111111" when x"0", "0000110" when x"1", "1011011" when x"2", "1001111" when x"3",
        "1100110" when x"4", "1101101" when x"5", "1111101" when x"6", "0000111" when x"7",
        "1111111" when x"8", "1101111" when x"9", "1110111" when x"A", "1111100" when x"B",
        "0111001" when x"C", "1011110" when x"D", "1111001" when x"E", "1110001" when others;
    seg <= not lit;
    dp <= '0' when sel = 0 else '1';
    with sel select an <= "1110" when "00", "1101" when "01", "1011" when "10", "0111" when others;
end rtl;
