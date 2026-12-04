// Every kind of cell and clocking the compiled simulator handles, for its tests: the
// interpreter and the machine code must agree cycle by cycle.
module features(input clk, input [7:0] sw, input [3:0] btn,
                output [7:0] led, output [6:0] seg, output dp, output [3:0] an);
  reg [3:0] div = 0;
  always @(posedge clk) div <= div + 1;
  // A clock made by the logic.
  reg [7:0] slow = 0;
  always @(posedge div[3]) slow <= slow + 1;
  // Asynchronous reset.
  reg [7:0] ar = 0;
  always @(posedge clk or posedge btn[0]) if (btn[0]) ar <= 8'h5a; else ar <= ar ^ sw ^ div;
  // Falling edge.
  reg [7:0] neg = 0;
  always @(negedge clk) neg <= neg - 3;
  // A latch.
  reg [7:0] lat = 0;
  always @* if (btn[1]) lat = sw;
  // Signed arithmetic and shifts.
  wire signed [7:0] s = sw;
  wire signed [15:0] prod = s * $signed(slow);
  wire [7:0] sh = (sw >>> btn[3:2]) ^ ($signed(sw) >>> btn[3:2]) ^ (sw << slow[2:0]);
  // Memory: initial contents, a write port, a synchronous and an asynchronous read.
  reg [7:0] mem [0:15];
  integer i;
  initial for (i = 0; i < 16; i = i + 1) mem[i] = i * 37 + 5;
  reg [7:0] rd = 0;
  always @(posedge clk) begin
    if (btn[2]) mem[sw[3:0]] <= ar;
    rd <= mem[slow[3:0]];
  end
  wire [7:0] ard = mem[div];
  // Division, comparison, reductions, a case (pmux).
  wire [7:0] dv = btn[3] ? sw / (slow | 8'd1) : sw % ({5'd0, slow[2:0]} + 8'd1);
  reg [6:0] pat;
  always @* case (slow[2:0] ^ sw[2:0])
    3'd0: pat = 7'h3f; 3'd1: pat = 7'h06; 3'd2: pat = 7'h5b; 3'd5: pat = 7'h6d;
    default: pat = sw[6:0];
  endcase
  // A register with enable and synchronous reset.
  reg [7:0] en = 0;
  always @(posedge clk) if (btn[3]) en <= 0; else if (div == 4'd9) en <= en + sw;
  assign led = ar ^ neg ^ lat ^ prod[11:4] ^ sh ^ rd ^ dv ^ ard ^ en;
  assign seg = pat ^ {7{(sw < slow) ^ ($signed(sw) < $signed(slow))}};
  assign dp = ^sw ~^ &slow;
  assign an = div ^ {sw[7], |sw[6:0], btn[1:0]};
endmodule
