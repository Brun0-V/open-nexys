-- A two-channel signal generator: a PmodENC (rotary knob) on JA sets the frequency, a
-- PmodDA2 (two 12-bit DACs) on JB puts out the waves, 0 to 3.3 V.
--
--   the knob       frequency, 1 to 99 kHz (shown on the display); with the PmodENC's
--                  switch up, in steps of 10
--   knob's button  back to 1 kHz
--   SW1..SW0       DAC A's wave: 00 sine, 01 triangle, 10 sawtooth, 11 square (LD0..LD3)
--
-- DAC B always puts out a cosine: the sine a quarter of a period ahead. The DACs are
-- written over SPI 625 000 times a second. In the emulator, the Pmods are suggested from
-- the port names; turn the knob with the mouse and watch DA2 A and B on the oscilloscope.
library ieee;
use ieee.std_logic_1164.all;
use ieee.numeric_std.all;

entity pmod_signal_generator is
    port (
        clk      : in  std_logic;                     -- 50 MHz
        sw       : in  std_logic_vector(1 downto 0);
        enc_a    : in  std_logic;                     -- JA1
        enc_b    : in  std_logic;                     -- JA2
        enc_btn  : in  std_logic;                     -- JA3
        enc_swt  : in  std_logic;                     -- JA4
        da2_sync : out std_logic;                     -- JB1
        da2_dina : out std_logic;                     -- JB2
        da2_dinb : out std_logic;                     -- JB3
        da2_sclk : out std_logic;                     -- JB4
        led      : out std_logic_vector(7 downto 0);
        seg      : out std_logic_vector(6 downto 0);  -- CG..CA, lit when 0
        dp       : out std_logic;
        an       : out std_logic_vector(3 downto 0)); -- AN3..AN0, on when 0
end pmod_signal_generator;

architecture rtl of pmod_signal_generator is
    -- One period of a sine, 256 points of 12 bits.
    type table_t is array (0 to 255) of natural range 0 to 4095;
    constant SINE : table_t := (
        2048, 2098, 2148, 2198, 2248, 2298, 2348, 2398, 2447, 2496, 2545, 2594,
        2642, 2690, 2737, 2784, 2831, 2877, 2923, 2968, 3013, 3057, 3100, 3143,
        3185, 3226, 3267, 3307, 3346, 3385, 3423, 3459, 3495, 3530, 3565, 3598,
        3630, 3662, 3692, 3722, 3750, 3777, 3804, 3829, 3853, 3876, 3898, 3919,
        3939, 3958, 3975, 3992, 4007, 4021, 4034, 4045, 4056, 4065, 4073, 4080,
        4085, 4089, 4093, 4094, 4095, 4094, 4093, 4089, 4085, 4080, 4073, 4065,
        4056, 4045, 4034, 4021, 4007, 3992, 3975, 3958, 3939, 3919, 3898, 3876,
        3853, 3829, 3804, 3777, 3750, 3722, 3692, 3662, 3630, 3598, 3565, 3530,
        3495, 3459, 3423, 3385, 3346, 3307, 3267, 3226, 3185, 3143, 3100, 3057,
        3013, 2968, 2923, 2877, 2831, 2784, 2737, 2690, 2642, 2594, 2545, 2496,
        2447, 2398, 2348, 2298, 2248, 2198, 2148, 2098, 2048, 1997, 1947, 1897,
        1847, 1797, 1747, 1697, 1648, 1599, 1550, 1501, 1453, 1405, 1358, 1311,
        1264, 1218, 1172, 1127, 1082, 1038,  995,  952,  910,  869,  828,  788,
         749,  710,  672,  636,  600,  565,  530,  497,  465,  433,  403,  373,
         345,  318,  291,  266,  242,  219,  197,  176,  156,  137,  120,  103,
          88,   74,   61,   50,   39,   30,   22,   15,   10,    6,    2,    1,
           0,    1,    2,    6,   10,   15,   22,   30,   39,   50,   61,   74,
          88,  103,  120,  137,  156,  176,  197,  219,  242,  266,  291,  318,
         345,  373,  403,  433,  465,  497,  530,  565,  600,  636,  672,  710,
         749,  788,  828,  869,  910,  952,  995, 1038, 1082, 1127, 1172, 1218,
        1264, 1311, 1358, 1405, 1453, 1501, 1550, 1599, 1648, 1697, 1747, 1797,
        1847, 1897, 1947, 1997);

    -- The frequency in kHz as two decimal digits, 01 to 99: what the display shows, and
    -- with a table per digit, the phase step without a multiplier.
    signal tens, ones : unsigned(3 downto 0) := x"0";
    signal at_one     : boolean := true;  -- the frequency is 01

    -- The phase: 2^24 a period, advanced 625 000 times a second by 26 844 a kHz.
    type steps_t is array (0 to 9) of unsigned(23 downto 0);
    constant TENS_STEP : steps_t := (
        to_unsigned(0, 24), to_unsigned(268435, 24), to_unsigned(536871, 24),
        to_unsigned(805306, 24), to_unsigned(1073742, 24), to_unsigned(1342177, 24),
        to_unsigned(1610613, 24), to_unsigned(1879048, 24), to_unsigned(2147484, 24),
        to_unsigned(2415919, 24));
    constant ONES_STEP : steps_t := (
        to_unsigned(0, 24), to_unsigned(26844, 24), to_unsigned(53687, 24),
        to_unsigned(80531, 24), to_unsigned(107374, 24), to_unsigned(134218, 24),
        to_unsigned(161061, 24), to_unsigned(187905, 24), to_unsigned(214748, 24),
        to_unsigned(241592, 24));
    signal inc   : unsigned(23 downto 0) := (others => '0');
    signal phase : unsigned(23 downto 0) := (others => '0');

    signal a_sync, b_sync, btn_sync : std_logic_vector(1 downto 0) := "11";
    signal swt_sync : std_logic_vector(1 downto 0) := "00";

    -- A sample every 80 clocks, worked out over a few of them.
    signal tick    : unsigned(6 downto 0) := (others => '0');
    signal p       : unsigned(11 downto 0) := (others => '0');  -- the phase's top bits
    signal sine_a, sine_b, tri, saw, square : unsigned(11 downto 0) := (others => '0');
    signal shift_a, shift_b : std_logic_vector(15 downto 0) := (others => '0');

    signal refresh : unsigned(17 downto 0) := (others => '0');

    -- Segments g..a for a digit, 1 = lit.
    function glyph(d : unsigned(3 downto 0)) return std_logic_vector is
    begin
        case to_integer(d) is
            when 0 => return "0111111";
            when 1 => return "0000110";
            when 2 => return "1011011";
            when 3 => return "1001111";
            when 4 => return "1100110";
            when 5 => return "1101101";
            when 6 => return "1111101";
            when 7 => return "0000111";
            when 8 => return "1111111";
            when others => return "1101111";
        end case;
    end function;
begin
    -- The knob: each detent is one fall of A, with B still high when turned clockwise.
    -- With the PmodENC's switch up, a detent is 10 kHz.
    process (clk)
    begin
        if rising_edge(clk) then
            a_sync <= a_sync(0) & enc_a;
            b_sync <= b_sync(0) & enc_b;
            btn_sync <= btn_sync(0) & enc_btn;
            swt_sync <= swt_sync(0) & enc_swt;
            if btn_sync(1) = '1' or (tens = 0 and ones = 0) then
                tens <= x"0";             -- back to 1 kHz (and the start)
                ones <= x"1";
            elsif a_sync = "10" then
                if b_sync(1) = '1' then
                    -- Up, to 99 at most.
                    if swt_sync(1) = '1' or (tens /= 9 and ones = 9) then
                        if tens = 9 then
                            ones <= x"9";
                        else
                            tens <= tens + 1;
                            if swt_sync(1) = '0' then
                                ones <= x"0";
                            end if;
                        end if;
                    elsif ones /= 9 then
                        ones <= ones + 1;
                    end if;
                else
                    -- Down, to 1 at least.
                    if swt_sync(1) = '1' then
                        if tens > 1 or (tens = 1 and ones /= 0) then
                            tens <= tens - 1;
                        else
                            tens <= x"0";
                            ones <= x"1";
                        end if;
                    elsif ones = 0 then
                        tens <= tens - 1;
                        ones <= x"9";
                    elsif not at_one then
                        ones <= ones - 1;
                    end if;
                end if;
            end if;
            at_one <= tens = 0 and ones = 1;
            inc <= TENS_STEP(to_integer(tens)) + ONES_STEP(to_integer(ones));
        end if;
    end process;

    -- The samples, and a 16-bit SPI word to each DAC per sample, SCLK at 12.5 MHz: SYNC low
    -- for 16 bits (64 clocks), then high. A bit is sent as SCLK rises and read by the DAC
    -- as it falls. The word: 2 unused bits, 2 power-down bits (00: on), 12 bits of value.
    process (clk)
        variable a : unsigned(11 downto 0);
    begin
        if rising_edge(clk) then
            if tick = 79 then
                tick <= (others => '0');
            else
                tick <= tick + 1;
            end if;
            case to_integer(tick) is
                when 72 =>
                    phase <= phase + inc;
                when 73 =>
                    p <= phase(23 downto 12);
                when 74 =>
                    sine_a <= to_unsigned(SINE(to_integer(p(11 downto 4))), 12);
                    sine_b <= to_unsigned(SINE(to_integer(p(11 downto 4) + 64)), 12);  -- 90 degrees on
                    if p(11) = '0' then
                        tri <= p(10 downto 0) & '0';
                    else
                        tri <= not p(10 downto 0) & '0';
                    end if;
                    saw <= p;
                    square <= (others => not p(11));
                when 75 =>
                    case sw is
                        when "00" => a := sine_a;
                        when "01" => a := tri;
                        when "10" => a := saw;
                        when others => a := square;
                    end case;
                    shift_a <= "0000" & std_logic_vector(a);
                    shift_b <= "0000" & std_logic_vector(sine_b);
                when others =>
                    -- The next bit after each SCLK fall.
                    if tick(1 downto 0) = "11" and tick < 64 then
                        shift_a <= shift_a(14 downto 0) & '0';
                        shift_b <= shift_b(14 downto 0) & '0';
                    end if;
            end case;
            if tick < 64 then
                da2_sync <= '0';
            else
                da2_sync <= '1';
            end if;
            da2_dina <= shift_a(15);
            da2_dinb <= shift_b(15);
            da2_sclk <= not tick(1);    -- high for 2 clocks, low for 2
        end if;
    end process;

    with sw select led <=
        "00000001" when "00",
        "00000010" when "01",
        "00000100" when "10",
        "00001000" when others;

    -- The frequency on the two right digits, "kHz" being left to the reader.
    process (clk)
    begin
        if rising_edge(clk) then
            refresh <= refresh + 1;
            an <= "1111";
            if refresh(17 downto 16) = "00" then
                an(0) <= '0';
                seg <= not glyph(ones);
            elsif refresh(17 downto 16) = "01" and tens /= 0 then
                an(1) <= '0';
                seg <= not glyph(tens);
            else
                seg <= "1111111";
            end if;
            dp <= '1';
        end if;
    end process;
end rtl;
