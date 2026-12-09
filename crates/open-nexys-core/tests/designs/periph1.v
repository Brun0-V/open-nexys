// The emulator's peripherals, test design 1: VGA colour bars (640x480, 60 Hz), a PS/2
// receiver (the last byte on the LEDs), a PmodKYPD scanner on JA (the key on JC1..4) and a
// PmodENC counter on JB (the count on JC7..10).
module periph1(input clk, input ps2c, input ps2d, output reg [7:0] led = 0,
               output [2:0] red, output [2:0] grn, output [1:0] blu, output hs, output vs,
               output [3:0] col, input [3:0] row, input enca, input encb,
               output reg [3:0] key = 0, output [3:0] count);
  // VGA: a pixel every other cycle.
  reg pe = 0;
  reg [9:0] h = 0, v = 0;
  always @(posedge clk) begin
    pe <= ~pe;
    if (pe) begin
      if (h == 799) begin
        h <= 0;
        v <= (v == 524) ? 0 : v + 1;
      end else h <= h + 1;
    end
  end
  assign hs = ~(h >= 656 && h < 752);
  assign vs = ~(v >= 490 && v < 492);
  wire on = h < 640 && v < 480;
  wire [2:0] k = h[8:6] ^ (v >= 240 ? 3'b111 : 3'b000);
  assign red = on ? {3{k[2]}} : 3'b0;
  assign grn = on ? {3{k[1]}} : 3'b0;
  assign blu = on ? {2{k[0]}} : 2'b0;

  // PS/2: bits read at the clock's falling edges.
  reg [2:0] cs = 3'b111;
  reg [10:0] sh = 0;
  reg [3:0] n = 0;
  always @(posedge clk) begin
    cs <= {cs[1:0], ps2c};
    if (cs[2:1] == 2'b10) begin
      sh <= {ps2d, sh[10:1]};
      if (n == 10) begin
        n <= 0;
        led <= sh[9:2];
      end else n <= n + 1;
    end
  end

  // Keypad: one column low at a time (COL1..COL4 = col[0..3]), 1024 cycles each, the rows
  // read in the middle.
  reg [11:0] t = 0;
  always @(posedge clk) t <= t + 1;
  wire [1:0] c = t[11:10];
  assign col = ~(4'b0001 << c);
  reg [3:0] code;
  always @* begin
    case ({row, c})
      {4'b1110, 2'd0}: code = 4'h1; {4'b1110, 2'd1}: code = 4'h2; {4'b1110, 2'd2}: code = 4'h3; {4'b1110, 2'd3}: code = 4'ha;
      {4'b1101, 2'd0}: code = 4'h4; {4'b1101, 2'd1}: code = 4'h5; {4'b1101, 2'd2}: code = 4'h6; {4'b1101, 2'd3}: code = 4'hb;
      {4'b1011, 2'd0}: code = 4'h7; {4'b1011, 2'd1}: code = 4'h8; {4'b1011, 2'd2}: code = 4'h9; {4'b1011, 2'd3}: code = 4'hc;
      {4'b0111, 2'd0}: code = 4'h0; {4'b0111, 2'd1}: code = 4'hf; {4'b0111, 2'd2}: code = 4'he; {4'b0111, 2'd3}: code = 4'hd;
      default: code = 4'h0;
    endcase
  end
  always @(posedge clk) if (t[9:0] == 512 && row != 4'b1111) key <= code;

  // Encoder: at A's falling edge, B high is clockwise.
  reg [1:0] a = 2'b11;
  reg b = 1;
  reg [3:0] cnt = 0;
  always @(posedge clk) begin
    a <= {a[0], enca};
    b <= encb;
    if (a == 2'b10) cnt <= b ? cnt + 1 : cnt - 1;
  end
  assign count = cnt;
endmodule
