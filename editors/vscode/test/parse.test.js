// Unit tests for the pure helpers (run with `npm test`; needs `npm run compile` first).
const test = require("node:test");
const assert = require("node:assert");
const p = require("../out/parse.js");

test("parses CLI events and ignores other lines", () => {
  const e = p.parseEvent('{"event":"diagnostic","severity":"error","file":"/p/top.ucf","line":12,"message":"x","source":"check"}');
  assert.strictEqual(e.event, "diagnostic");
  assert.strictEqual(e.line, 12);
  assert.strictEqual(p.parseEvent("thread 'main' panicked"), undefined);
  assert.strictEqual(p.parseEvent("{not json"), undefined);
  assert.strictEqual(p.parseEvent('{"no":"event"}'), undefined);
});

test("splits streamed output into lines", () => {
  const s = new p.LineSplitter();
  assert.deepStrictEqual(s.push('{"a":1}\r\n{"b"'), ['{"a":1}']);
  assert.deepStrictEqual(s.push(':2}\npartial'), ['{"b":2}']);
  assert.deepStrictEqual(s.flush(), ["partial"]);
  assert.deepStrictEqual(s.flush(), []);
});

test("version checks", () => {
  assert.deepStrictEqual(p.parseVersion("open-nexys 0.3.0\n"), [0, 3, 0]);
  assert.ok(p.versionAtLeast([0, 3, 0], [0, 3, 0]));
  assert.ok(p.versionAtLeast([1, 0, 0], [0, 3, 0]));
  assert.ok(!p.versionAtLeast([0, 2, 9], [0, 3, 0]));
  assert.strictEqual(p.parseVersion("garbage"), undefined);
});

test("release asset names", () => {
  assert.strictEqual(p.releaseAssetName("win32", "x64"), "open-nexys-windows-x86_64.exe");
  assert.strictEqual(p.releaseAssetName("linux", "x64"), "open-nexys-linux-x86_64");
  assert.strictEqual(p.releaseAssetName("darwin", "arm64"), undefined);
});

test("identifiers and inputs", () => {
  assert.strictEqual(p.clockEntityName(25), "clk_25mhz");
  assert.strictEqual(p.clockEntityName(33.3333), "clk_33_333mhz");
  assert.ok(p.isVhdlIdentifier("clk_25mhz"));
  for (const bad of ["1clk", "clk__a", "clk_", "a-b", ""]) {
    assert.ok(!p.isVhdlIdentifier(bad), bad);
  }
  assert.strictEqual(p.parsePositiveInt(" 64 ", 64), 64);
  assert.strictEqual(p.parsePositiveInt("65", 64), undefined);
  assert.strictEqual(p.parsePositiveInt("8.5", 64), undefined);
});

test("problem matchers in package.json match the CLI's output formats", () => {
  const pkg = require("../package.json");
  const m = Object.fromEntries(pkg.contributes.problemMatchers.map((x) => [x.name, new RegExp(x.pattern.regexp)]));
  const a = m["open-nexys"].exec("error: nexys2.ucf:30: net `sw<0>` is not a port");
  assert.deepStrictEqual([a[1], a[2], a[3]], ["error", "nexys2.ucf", "30"]);
  const b = m["open-nexys-ise"].exec('ERROR:HDLCompiler:806 - "C:/p/top.vhd" Line 42: Syntax error near "end".');
  assert.deepStrictEqual([b[1], b[2], b[3]], ["ERROR", "C:/p/top.vhd", "42"]);
  const c = m["open-nexys-ghdl"].exec("/p/blinky.vhd:30:5:error: missing \";\"");
  assert.deepStrictEqual([c[1], c[2], c[4]], ["/p/blinky.vhd", "30", "error"]);
});

test("every contributed command is registered in extension.ts", () => {
  const fs = require("node:fs");
  const src = fs.readFileSync(require.resolve("../src/extension.ts"), "utf8");
  const pkg = require("../package.json");
  for (const c of pkg.contributes.commands) {
    assert.ok(src.includes(`reg("${c.command}"`), `${c.command} not registered`);
  }
});

test("firstEntity finds the testbench name", () => {
  assert.strictEqual(p.firstEntity("-- entity old is\nentity Tb_Blinky is\nend;"), "Tb_Blinky");
  assert.strictEqual(p.firstEntity("package x is end;"), undefined);
});
