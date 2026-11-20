-- Self-check stress design for the open flow: every output changes often, and it
-- uses every flip-flop flavour the packer supports.
library ieee;
use ieee.std_logic_1164.all;
use ieee.numeric_std.all;

entity stress is
    port (
        clk : in  std_logic;
        btn : in  std_logic;                     -- sync reset
        ina : in  std_logic_vector(5 downto 0);  -- misc inputs
        led : out std_logic_vector(7 downto 0);
        an  : out std_logic_vector(3 downto 0);
        aux : out std_logic_vector(2 downto 0));
end stress;

architecture rtl of stress is
    signal cnt   : unsigned(7 downto 0) := (others => '0');
    signal lfsr  : std_logic_vector(15 downto 0) := x"ACE1";
    signal sreg  : std_logic_vector(7 downto 0) := (others => '1');
    signal acc   : unsigned(5 downto 0) := (others => '0');
    signal flag  : std_logic := '1';
begin
    -- Sync reset + clock enable (FDRE).
    process (clk) begin
        if rising_edge(clk) then
            if btn = '1' then
                cnt <= (others => '0');
            elsif ina(0) = '0' then
                cnt <= cnt + 1;
            end if;
        end if;
    end process;

    -- Async reset (FDCE / FDPE).
    process (clk, ina(1)) begin
        if ina(1) = '1' then
            lfsr <= x"ACE1";
        elsif rising_edge(clk) then
            lfsr <= lfsr(14 downto 0) & (lfsr(15) xor lfsr(13) xor lfsr(12) xor lfsr(10));
        end if;
    end process;

    -- Plain shift register of inputs, sync set (FDSE).
    process (clk) begin
        if rising_edge(clk) then
            if ina(2) = '1' and ina(3) = '1' then
                sreg <= (others => '1');
            else
                sreg <= sreg(6 downto 0) & (ina(4) xor ina(5) xor lfsr(0));
            end if;
        end if;
    end process;

    -- Accumulator with input-dependent step and a toggling flag.
    process (clk) begin
        if rising_edge(clk) then
            acc <= acc + unsigned(ina(5 downto 2)) + 1;
            if acc(2) = '1' then
                flag <= not flag;
            end if;
        end if;
    end process;

    led <= std_logic_vector(cnt) xor lfsr(7 downto 0);
    an  <= sreg(3 downto 0) when ina(5) = '0' else std_logic_vector(acc(3 downto 0));
    aux <= (flag xor sreg(7)) & (ina(0) and ina(1)) & std_logic(acc(5) or cnt(7));
end rtl;
