-- Test pictures on a VGA monitor (640 x 480 at 60 Hz) for the Digilent Nexys 2.
--
--   SW1..SW0  the picture: 00 colour bars, 01 all 256 colours, 10 a checkerboard,
--             11 moving stripes
--   SW7       a square bouncing over the picture
--
-- The board's VGA port has 8 bits of colour: 3 of red, 3 of green and 2 of blue.
-- The LEDs show the switches. In the emulator, open the VGA monitor to see the picture.
library ieee;
use ieee.std_logic_1164.all;
use ieee.numeric_std.all;

entity vga_patterns is
    port (
        clk     : in  std_logic;                     -- 50 MHz
        sw      : in  std_logic_vector(7 downto 0);
        led     : out std_logic_vector(7 downto 0);
        vga_red : out std_logic_vector(2 downto 0);
        vga_grn : out std_logic_vector(2 downto 0);
        vga_blu : out std_logic_vector(2 downto 1);
        hsync   : out std_logic;
        vsync   : out std_logic);
end vga_patterns;

architecture rtl of vga_patterns is
    -- 640 x 480 at 60 Hz: 800 pixels a line, 525 lines, a pixel every other clock (25 MHz).
    signal pixel  : std_logic := '0';
    signal hc, vc : unsigned(9 downto 0) := (others => '0');

    -- The 256-colour picture is 16 x 16 cells of 40 x 30 pixels: which cell the beam is in.
    signal cell_x, cell_y : unsigned(3 downto 0) := (others => '0');
    signal in_x           : natural range 0 to 39 := 0;
    signal in_y           : natural range 0 to 29 := 0;

    signal frame : unsigned(7 downto 0) := (others => '0');

    -- The bouncing square, 64 pixels: the beam is in it when it is 0 to 63 pixels past its
    -- top left corner, i.e. the difference's upper bits are all 0.
    constant SIZE : natural := 64;
    signal sq_x  : unsigned(9 downto 0) := to_unsigned(100, 10);
    signal sq_y  : unsigned(9 downto 0) := to_unsigned(60, 10);
    signal right, down : boolean := true;

    -- The picture in two steps: the pattern and where the beam is, then the colour.
    signal pattern : std_logic_vector(7 downto 0) := (others => '0');
    signal in_square, on_border, blank : boolean := false;
    signal hs, vs : std_logic := '1';
begin
    led <= sw;

    process (clk)
    begin
        if rising_edge(clk) then
            pixel <= not pixel;
            if pixel = '1' then
                if hc = 799 then
                    hc <= (others => '0');
                    cell_x <= (others => '0');
                    in_x <= 0;
                    if vc = 524 then
                        vc <= (others => '0');
                        cell_y <= (others => '0');
                        in_y <= 0;
                        frame <= frame + 1;
                    else
                        vc <= vc + 1;
                        if in_y = 29 then
                            in_y <= 0;
                            cell_y <= cell_y + 1;
                        else
                            in_y <= in_y + 1;
                        end if;
                    end if;
                else
                    hc <= hc + 1;
                    if in_x = 39 then
                        in_x <= 0;
                        cell_x <= cell_x + 1;
                    else
                        in_x <= in_x + 1;
                    end if;
                end if;
            end if;
        end if;
    end process;

    -- The square moves 3 pixels a frame and bounces off the edges.
    process (clk)
    begin
        if rising_edge(clk) then
            if pixel = '1' and hc = 0 and vc = 480 then
                if right then
                    if sq_x >= 640 - SIZE - 3 then right <= false; else sq_x <= sq_x + 3; end if;
                else
                    if sq_x < 3 then right <= true; else sq_x <= sq_x - 3; end if;
                end if;
                if down then
                    if sq_y >= 480 - SIZE - 2 then down <= false; else sq_y <= sq_y + 2; end if;
                else
                    if sq_y < 2 then down <= true; else sq_y <= sq_y - 2; end if;
                end if;
            end if;
        end if;
    end process;

    -- The picture, two clocks behind the counters (the syncs too, so they stay in step).
    process (clk)
        variable bar    : unsigned(2 downto 0);
        variable dx, dy : unsigned(10 downto 0);
        variable rgb    : std_logic_vector(7 downto 0);
    begin
        if rising_edge(clk) then
            case sw(1 downto 0) is
                when "00" =>
                    -- Eight bars of 80 pixels: white, yellow, cyan, green, magenta, red, blue,
                    -- black; a ramp from black to white under them.
                    bar := cell_x(3 downto 1);
                    if vc < 400 then
                        bar := not bar;
                        pattern <= bar(1) & bar(1) & bar(1) & bar(2) & bar(2) & bar(2) & bar(0) & bar(0);
                    else
                        pattern <= std_logic_vector(bar & bar & bar(2 downto 1));
                    end if;
                when "01" =>
                    pattern <= std_logic_vector(cell_y & cell_x);
                when "10" =>
                    if (hc(5) xor vc(5)) = '1' then
                        pattern <= x"ff";
                    else
                        pattern <= "00100101";
                    end if;
                when others =>
                    pattern <= std_logic_vector(hc(7 downto 0) + vc(7 downto 0) + frame);
            end case;
            dx := resize(hc, 11) - sq_x;
            dy := resize(vc, 11) - sq_y;
            in_square <= sw(7) = '1' and dx(10 downto 6) = 0 and dy(10 downto 6) = 0;
            -- A 4-pixel border: within 4 pixels of either edge.
            on_border <= dx(5 downto 2) = "0000" or dx(5 downto 2) = "1111"
                         or dy(5 downto 2) = "0000" or dy(5 downto 2) = "1111";
            blank <= hc >= 640 or vc >= 480;
            if hc >= 656 and hc < 752 then
                hs <= '0';
            else
                hs <= '1';
            end if;
            if vc >= 490 and vc < 492 then
                vs <= '0';
            else
                vs <= '1';
            end if;

            if blank then
                rgb := x"00";
            elsif in_square and on_border then
                rgb := x"ff";        -- white
            elsif in_square then
                rgb := "11100000";   -- red
            else
                rgb := pattern;
            end if;
            vga_red <= rgb(7 downto 5);
            vga_grn <= rgb(4 downto 2);
            vga_blu <= rgb(1 downto 0);
            hsync <= hs;
            vsync <= vs;
        end if;
    end process;
end rtl;
