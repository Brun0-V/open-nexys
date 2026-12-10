-- A PmodKYPD (4 x 4 hex keypad) on connector JA of the Digilent Nexys 2.
--
-- The keys typed scroll in from the right of the four-digit display; the LEDs show the
-- last key (LD3..LD0) and whether a key is held (LD7). BTN0 clears the display.
--
-- The keypad's columns are driven low one at a time; a held key pulls its row low while
-- its column is the low one. In the emulator, put a PmodKYPD on JA (it is suggested).
library ieee;
use ieee.std_logic_1164.all;
use ieee.numeric_std.all;

entity pmod_keypad is
    port (
        clk      : in  std_logic;                     -- 50 MHz
        btn      : in  std_logic;                     -- BTN0
        kypd_col : out std_logic_vector(3 downto 0);  -- COL4..COL1, JA1..JA4
        kypd_row : in  std_logic_vector(3 downto 0);  -- ROW4..ROW1, JA7..JA10
        led      : out std_logic_vector(7 downto 0);
        seg      : out std_logic_vector(6 downto 0);  -- CG..CA, lit when 0
        dp       : out std_logic;
        an       : out std_logic_vector(3 downto 0)); -- AN3..AN0, on when 0
end pmod_keypad;

architecture rtl of pmod_keypad is
    -- The keys' values, (row, column): ROW1 is the top row, COL1 the left column.
    type keys_t is array (0 to 3, 0 to 3) of natural range 0 to 15;
    constant KEYS : keys_t := (
        (16#1#, 16#2#, 16#3#, 16#A#),
        (16#4#, 16#5#, 16#6#, 16#B#),
        (16#7#, 16#8#, 16#9#, 16#C#),
        (16#0#, 16#F#, 16#E#, 16#D#));

    signal scan  : unsigned(15 downto 0) := (others => '0');  -- 1.3 ms a column
    signal col   : natural range 0 to 3 := 0;
    signal rows  : std_logic_vector(3 downto 0) := "1111";    -- synchronised
    signal found : boolean := false;                          -- a key in this sweep
    signal code  : natural range 0 to 15 := 0;
    signal held  : boolean := false;

    type digits_t is array (0 to 3) of natural range 0 to 15;
    signal digits : digits_t := (0, 0, 0, 0);                 -- 0: the rightmost
    signal shown  : std_logic_vector(3 downto 0) := "0000";   -- digits typed so far
    signal last   : natural range 0 to 15 := 0;

    signal refresh : unsigned(17 downto 0) := (others => '0');

    -- Segments g..a for a hex digit, 1 = lit.
    function glyph(d : natural) return std_logic_vector is
    begin
        case d is
            when 0 => return "0111111";
            when 1 => return "0000110";
            when 2 => return "1011011";
            when 3 => return "1001111";
            when 4 => return "1100110";
            when 5 => return "1101101";
            when 6 => return "1111101";
            when 7 => return "0000111";
            when 8 => return "1111111";
            when 9 => return "1101111";
            when 10 => return "1110111";  -- A
            when 11 => return "1111100";  -- b
            when 12 => return "0111001";  -- C
            when 13 => return "1011110";  -- d
            when 14 => return "1111001";  -- E
            when others => return "1110001";  -- F
        end case;
    end function;
begin
    -- One column low at a time.
    process (col)
    begin
        kypd_col <= "1111";
        kypd_col(col) <= '0';
    end process;

    process (clk)
        variable hit : boolean;
        variable key : natural range 0 to 15;
    begin
        if rising_edge(clk) then
            rows <= kypd_row;
            scan <= scan + 1;
            -- The rows have settled by the end of a column's time: read them, go on.
            if scan = x"ffff" then
                hit := found;
                key := code;
                for r in 0 to 3 loop
                    if rows(r) = '0' then
                        hit := true;
                        key := KEYS(r, col);
                    end if;
                end loop;
                if col = 3 then
                    -- A sweep done: a key that was not held before is a key press.
                    if hit and not held then
                        last <= key;
                        digits <= (key, digits(0), digits(1), digits(2));
                        shown <= shown(2 downto 0) & '1';
                    end if;
                    held <= hit;
                    found <= false;
                    col <= 0;
                else
                    found <= hit;
                    code <= key;
                    col <= col + 1;
                end if;
            end if;
            if btn = '1' then
                shown <= "0000";
                digits <= (0, 0, 0, 0);
            end if;
        end if;
    end process;

    led(3 downto 0) <= std_logic_vector(to_unsigned(last, 4));
    led(6 downto 4) <= "000";
    led(7) <= '1' when held else '0';

    -- The display: the four digits lit in turn, each about 190 times a second.
    process (clk)
        variable i : natural range 0 to 3;
    begin
        if rising_edge(clk) then
            refresh <= refresh + 1;
            i := to_integer(refresh(17 downto 16));
            an <= "1111";
            if shown(i) = '1' then
                an(i) <= '0';
            end if;
            seg <= not glyph(digits(i));
            dp <= '1';
        end if;
    end process;
end rtl;
