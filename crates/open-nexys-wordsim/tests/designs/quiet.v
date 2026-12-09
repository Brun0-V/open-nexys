// Registers that are quiet most cycles (loaded from inputs, enabled by slow conditions),
// beside a busy counter: the compiled simulator skips them at the edges where nothing they
// depend on changed. Both clock edges, an asynchronous reset, a memory, registers fed
// straight from an input and from another register (no logic between).
module quiet(input clk, input [7:0] sw, input [3:0] btn,
             output [7:0] led, output [7:0] seg, output [3:0] an, output [1:0] dp);
  reg [15:0] cnt = 0;
  always @(posedge clk) cnt <= cnt + 1;
  reg [7:0] a = 0, b = 0, c = 0, d = 0;
  always @(posedge clk) begin
    a <= sw;
    if (btn[0]) b <= sw ^ 8'h5a;
    if (cnt[15:12] == 4'h3) c <= a + b;
    d <= c ^ {4'b0, btn};
  end
  reg [3:0] e = 0;
  always @(posedge clk or posedge btn[3])
    if (btn[3]) e <= 4'h9; else if (cnt[10:0] == 0) e <= e + 1;
  reg [7:0] mem [0:15];
  reg [7:0] q = 0;
  always @(posedge clk) begin
    if (btn[1]) mem[sw[3:0]] <= a;
    q <= mem[d[3:0]];
  end
  reg [7:0] n = 0;
  always @(negedge clk) n <= d + q;
  reg s1 = 1, s2 = 1, s3 = 0;
  always @(posedge clk) begin
    s1 <= btn[2];
    s2 <= s1;
    if (btn[1]) s3 <= s2;
  end
  assign led = c ^ n;
  assign seg = q ^ {e, e};
  assign an = d[3:0] ^ cnt[15:12];
  assign dp = {s2, s3};
endmodule
