// The emulator's peripherals, test design 2: a PmodSSD on JA showing "2" (left) and "1"
// (right), a PmodDA2 on JB's top row playing a ramp (A up, B down), a PmodSWT and a PmodBTN
// on JC on the LEDs.
module periph2(input clk, output [3:0] ssd_lo, output [3:0] ssd_hi,
               output sync, output dina, output dinb, output sclk,
               input [3:0] swt, input [3:0] btn, output [7:0] led);
  reg [12:0] m = 0;
  always @(posedge clk) m <= m + 1;
  wire left = m[12];
  // Segments a..g, lit when 1.
  wire [6:0] seg = left ? 7'b1011011 : 7'b0000110;
  assign ssd_lo = seg[3:0];
  assign ssd_hi = {left, seg[6:4]};

  // SPI words of 16 bits, 4 cycles a bit, then 16 cycles of SYNC high.
  reg [6:0] t = 0;
  reg [11:0] code = 0;
  always @(posedge clk) begin
    t <= (t == 79) ? 0 : t + 1;
    if (t == 79) code <= code + 1;
  end
  wire [3:0] bitn = t[5:2];
  assign sync = t >= 64;
  assign sclk = sync ? 1'b1 : ~t[1];
  wire [15:0] wa = {4'b0000, code};
  wire [15:0] wb = {4'b0000, ~code};
  assign dina = wa[15 - bitn];
  assign dinb = wb[15 - bitn];

  assign led = {btn, swt};
endmodule
