-- Pong on a VGA monitor (640 x 480 at 60 Hz) for the Digilent Nexys 2.
--
--   BTN3 / BTN2   left paddle up / down
--   BTN1 / BTN0   right paddle up / down
--   SW0           the right paddle plays by itself
--   SW7           hold to start again from 0 - 0
--
-- The score is on the four-digit display: the left player on the two left digits, the
-- right player on the two right ones. In the emulator, open the VGA monitor to play.
library ieee;
use ieee.std_logic_1164.all;
use ieee.numeric_std.all;

entity pong is
    port (
        clk     : in  std_logic;                     -- 50 MHz
        btn     : in  std_logic_vector(3 downto 0);
        cpu     : in  std_logic;                     -- SW0
        rst     : in  std_logic;                     -- SW7
        vga_red : out std_logic_vector(2 downto 0);
        vga_grn : out std_logic_vector(2 downto 0);
        vga_blu : out std_logic_vector(2 downto 1);
        hsync   : out std_logic;
        vsync   : out std_logic;
        seg     : out std_logic_vector(6 downto 0);  -- CG..CA, lit when 0
        dp      : out std_logic;
        an      : out std_logic_vector(3 downto 0)); -- AN3..AN0, on when 0
end pong;

architecture rtl of pong is
    -- 640 x 480 at 60 Hz: 800 pixels a line, 525 lines, a pixel every other clock (25 MHz).
    constant H_SYNC_START : natural := 656;
    constant H_SYNC_END   : natural := 752;
    constant V_SYNC_START : natural := 490;
    constant V_SYNC_END   : natural := 492;

    constant PADDLE_H  : natural := 64;
    constant PADDLE_W  : natural := 8;
    constant LEFT_X    : natural := 16;
    constant RIGHT_X   : natural := 616;
    constant BALL      : natural := 8;
    constant SPEED     : natural := 5;   -- paddle, pixels a frame
    constant CPU_SPEED : natural := 3;

    -- Positions are vectors of 10 or 11 bits, not integers: integer arithmetic is 32 bits
    -- wide in synthesis, and its long carry chains would not run at 50 MHz.
    signal pixel  : std_logic := '0';
    signal hc, vc : unsigned(9 downto 0) := (others => '0');

    signal left_y  : unsigned(9 downto 0) := to_unsigned(208, 10);  -- the paddles' tops
    signal right_y : unsigned(9 downto 0) := to_unsigned(208, 10);
    signal ball_x  : signed(10 downto 0) := to_signed(316, 11);     -- the ball's top left
    signal ball_y  : signed(10 downto 0) := to_signed(236, 11);
    signal vx      : signed(3 downto 0) := to_signed(3, 4);         -- pixels a frame
    signal vy      : signed(3 downto 0) := to_signed(2, 4);
    signal wait_frames : unsigned(5 downto 0) := to_unsigned(60, 6);

    -- The game's move, one step a clock after the beam leaves the picture (so that no
    -- step has much logic between registers).
    signal step   : unsigned(2 downto 0) := (others => '0');
    signal hit_l, hit_r : boolean := false;
    signal cpu_up, cpu_down : boolean := false;
    signal dy     : signed(10 downto 0) := (others => '0');  -- the ball below the paddle's top
    signal offset : signed(10 downto 0) := (others => '0');  -- the ball from the paddle's middle

    -- Where the beam is, one clock behind the counters; the picture another clock behind.
    signal in_ball, in_left, in_right, in_net, in_wall, blank : boolean := true;
    signal hs, vs : std_logic := '1';

    type score_t is array (0 to 1) of unsigned(3 downto 0);  -- tens, units
    signal score_l, score_r : score_t := (x"0", x"0");

    signal refresh : unsigned(17 downto 0) := (others => '0');

    function add_point(s : score_t) return score_t is
    begin
        if s(1) = 9 then
            if s(0) = 9 then
                return (x"0", x"0");
            end if;
            return (s(0) + 1, x"0");
        end if;
        return (s(0), s(1) + 1);
    end function;

    -- A paddle moved up / down by n pixels, kept on the screen.
    function up(y : unsigned; n : natural) return unsigned is
    begin
        if y >= n then
            return y - n;
        end if;
        return to_unsigned(0, y'length);
    end function;

    function down(y : unsigned; n : natural) return unsigned is
    begin
        if y + n <= 480 - PADDLE_H then
            return y + n;
        end if;
        return to_unsigned(480 - PADDLE_H, y'length);
    end function;

    -- The ball's new vertical speed after a paddle: the farther from its middle, the
    -- steeper; never flat.
    function bounce(off : signed; now : signed) return signed is
    begin
        if off < -24 then return to_signed(-3, 4);
        elsif off < -8 then return to_signed(-2, 4);
        elsif off < 8 then
            if now = 0 then return to_signed(1, 4); end if;
            return now;
        elsif off < 24 then return to_signed(2, 4);
        else return to_signed(3, 4);
        end if;
    end function;

    -- A beam or paddle position as a signed number, to compare with the ball's.
    function s11(u : unsigned) return signed is
    begin
        return signed(resize(u, 11));
    end function;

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
    -- The beam: pixel and line counters.
    process (clk)
    begin
        if rising_edge(clk) then
            pixel <= not pixel;
            if pixel = '1' then
                if hc = 799 then
                    hc <= (others => '0');
                    if vc = 524 then
                        vc <= (others => '0');
                    else
                        vc <= vc + 1;
                    end if;
                else
                    hc <= hc + 1;
                end if;
            end if;
        end if;
    end process;

    -- The game moves once a frame, when the beam leaves the picture.
    process (clk)
    begin
        if rising_edge(clk) then
            if rst = '1' then
                score_l <= (x"0", x"0");
                score_r <= (x"0", x"0");
                ball_x <= to_signed(316, 11);
                ball_y <= to_signed(236, 11);
                wait_frames <= to_unsigned(60, 6);
                step <= "000";
            elsif step = 0 then
                if pixel = '1' and hc = 0 and vc = 480 then
                    step <= "001";
                end if;
            else
                step <= step + 1;
                case to_integer(step) is
                    when 1 =>
                        -- The computer follows the ball, a little slower than a player.
                        cpu_up <= ball_y + (BALL / 2 + 4) < s11(right_y) + PADDLE_H / 2;
                        cpu_down <= ball_y + BALL / 2 > s11(right_y) + (PADDLE_H / 2 + 4);
                        -- After a point, the ball waits a second in the middle.
                        if wait_frames /= 0 then
                            wait_frames <= wait_frames - 1;
                        end if;
                    when 2 =>
                        -- The paddles.
                        if btn(3) = '1' then
                            left_y <= up(left_y, SPEED);
                        elsif btn(2) = '1' then
                            left_y <= down(left_y, SPEED);
                        end if;
                        if cpu = '1' then
                            if cpu_up then
                                right_y <= up(right_y, CPU_SPEED);
                            elsif cpu_down then
                                right_y <= down(right_y, CPU_SPEED);
                            end if;
                        elsif btn(1) = '1' then
                            right_y <= up(right_y, SPEED);
                        elsif btn(0) = '1' then
                            right_y <= down(right_y, SPEED);
                        end if;
                        if wait_frames /= 0 then
                            step <= "000";
                        end if;
                    when 3 =>
                        ball_x <= ball_x + vx;
                        ball_y <= ball_y + vy;
                    when 4 =>
                        -- The top and bottom walls.
                        if ball_y <= 0 then
                            ball_y <= to_signed(0, 11);
                            vy <= abs vy;
                        elsif ball_y >= 480 - BALL then
                            ball_y <= to_signed(480 - BALL, 11);
                            vy <= -abs vy;
                        end if;
                        -- At a paddle's column, going towards it?
                        hit_l <= vx < 0 and ball_x <= LEFT_X + PADDLE_W and ball_x >= LEFT_X - 4;
                        hit_r <= vx > 0 and ball_x >= RIGHT_X - BALL and ball_x <= RIGHT_X - BALL + 4;
                    when 5 =>
                        if hit_l then
                            dy <= ball_y - s11(left_y);
                        else
                            dy <= ball_y - s11(right_y);
                        end if;
                    when 6 =>
                        -- And at its height?
                        if dy <= -BALL or dy >= PADDLE_H then
                            hit_l <= false;
                            hit_r <= false;
                        end if;
                        offset <= dy - (PADDLE_H / 2 - BALL / 2);
                    when others =>
                        if hit_l then
                            ball_x <= to_signed(LEFT_X + PADDLE_W, 11);
                            vx <= -vx;
                            vy <= bounce(offset, vy);
                        elsif hit_r then
                            ball_x <= to_signed(RIGHT_X - BALL, 11);
                            vx <= -vx;
                            vy <= bounce(offset, vy);
                        elsif ball_x < 0 then
                            -- Out: a point, and the ball is served to the player who lost it.
                            score_r <= add_point(score_r);
                            ball_x <= to_signed(316, 11);
                            ball_y <= to_signed(236, 11);
                            vx <= to_signed(-3, 4);
                            wait_frames <= to_unsigned(60, 6);
                        elsif ball_x > 640 - BALL then
                            score_l <= add_point(score_l);
                            ball_x <= to_signed(316, 11);
                            ball_y <= to_signed(236, 11);
                            vx <= to_signed(3, 4);
                            wait_frames <= to_unsigned(60, 6);
                        end if;
                        step <= "000";
                end case;
            end if;
        end if;
    end process;

    -- The picture in two steps: where the beam is, then its colour (the syncs delayed to
    -- match).
    process (clk)
        variable rgb : std_logic_vector(7 downto 0);
        variable bx, by, ly, ry : signed(10 downto 0);
    begin
        if rising_edge(clk) then
            blank <= hc >= 640 or vc >= 480;
            -- In the ball when the beam is 0 to 7 pixels past its top left corner: the
            -- difference's upper bits all 0 (a subtraction, no adder before a comparator).
            bx := s11(hc) - ball_x;
            by := s11(vc) - ball_y;
            in_ball <= bx(10 downto 3) = 0 and by(10 downto 3) = 0;
            ly := s11(vc) - s11(left_y);
            ry := s11(vc) - s11(right_y);
            in_left <= hc >= LEFT_X and hc < LEFT_X + PADDLE_W and ly(10 downto 6) = 0;
            in_right <= hc >= RIGHT_X and hc < RIGHT_X + PADDLE_W and ry(10 downto 6) = 0;
            in_net <= hc >= 318 and hc < 322 and vc(4) = '0';
            in_wall <= vc < 4 or vc >= 476;
            if hc >= H_SYNC_START and hc < H_SYNC_END then
                hs <= '0';
            else
                hs <= '1';
            end if;
            if vc >= V_SYNC_START and vc < V_SYNC_END then
                vs <= '0';
            else
                vs <= '1';
            end if;

            if blank then
                rgb := x"00";
            elsif in_ball then
                rgb := x"ff";            -- white
            elsif in_left then
                rgb := "11111100";       -- yellow
            elsif in_right then
                rgb := "00011111";       -- cyan
            elsif in_net or in_wall then
                rgb := "01001001";       -- grey
            else
                rgb := "00000001";       -- dark blue
            end if;
            vga_red <= rgb(7 downto 5);
            vga_grn <= rgb(4 downto 2);
            vga_blu <= rgb(1 downto 0);
            hsync <= hs;
            vsync <= vs;
        end if;
    end process;

    -- The score: the four digits lit in turn, each about 190 times a second.
    process (clk)
        variable d : unsigned(3 downto 0);
    begin
        if rising_edge(clk) then
            refresh <= refresh + 1;
            case refresh(17 downto 16) is
                when "00" => d := score_r(1); an <= "1110";
                when "01" => d := score_r(0); an <= "1101";
                when "10" => d := score_l(1); an <= "1011";
                when others => d := score_l(0); an <= "0111";
            end case;
            seg <= not glyph(d);
            if refresh(17 downto 16) = "10" then
                dp <= '0';  -- a dot between the scores
            else
                dp <= '1';
            end if;
        end if;
    end process;
end rtl;
