# Regenerate features.expected: python3 expected.py <yosys> (in this folder).
# Expected outputs of features.v from Yosys's own simulator, per cycle (clock low), for
# a few input settings.
import subprocess, sys
Y = sys.argv[1]
sets = [(0xA7, 0b0110), (0x13, 0b1000), (0xFF, 0b0100), (0x5C, 0b0010)]
N = 300
out = []
for sw, btn in sets:
    open('tb.v', 'w').write(f"""module tb(input clk, output [7:0] led, output [6:0] seg, output dp, output [3:0] an);
  features u(.clk(clk), .sw(8'h{sw:02x}), .btn(4'b{btn:04b}), .led(led), .seg(seg), .dp(dp), .an(an));
endmodule
""")
    subprocess.run([Y, '-q', '-p', f'read_verilog features.v tb.v; prep -flatten -top tb; sim -clock clk -n {N} -vcd out.vcd'], check=True, capture_output=True)
    ids = {}
    vals = {}
    rows = []
    t = None
    def snap():
        if vals.get('clk') == '0':
            rows.append(tuple(vals.get(k) for k in ['led', 'seg', 'dp', 'an']))
    for line in open('out.vcd'):
        line = line.strip()
        if line.startswith('$var'):
            p = line.split()
            if p[4] in ('led', 'seg', 'dp', 'an', 'clk'):
                ids[p[3]] = p[4]
        elif line.startswith('#'):
            if t is not None:
                snap()
            t = line
        elif line.startswith('b'):
            v, i = line[1:].split()
            if i in ids: vals[ids[i]] = v
        elif line and line[0] in '01xz' and line[1:] in ids:
            vals[ids[line[1:]]] = line[0]
    snap()
    out.append(f"{sw:02x} {btn:x} " + " ".join("/".join(r) for r in rows))
open('features.expected', 'w').write("\n".join(out) + "\n")
print([len(o.split()) for o in out])
