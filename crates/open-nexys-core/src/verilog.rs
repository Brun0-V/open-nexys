//! A small Verilog scanner, the counterpart of [`crate::vhdl`] for `.v` files.
//!
//! Like the VHDL scanner, this is not a parser: it finds `module` declarations, their ports
//! (ANSI `module m (input [7:0] a, ...)` headers and classic `module m (a, b); input a;`
//! declarations) and which modules instantiate which, so that the top level can be found and
//! the UCF checked against its ports.

use std::path::Path;

use crate::vhdl::{DesignScan, Entity, Port, PortDir};

pub fn is_verilog(path: &Path) -> bool {
    matches!(path.extension().and_then(|e| e.to_str()).map(str::to_ascii_lowercase).as_deref(), Some("v"))
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Tok {
    Ident(String),
    Number(String),
    Sym(char),
}

struct Token {
    tok: Tok,
    line: usize,
}

impl Token {
    fn ident(&self) -> Option<&str> {
        match &self.tok {
            Tok::Ident(s) => Some(s),
            _ => None,
        }
    }
    fn is(&self, word: &str) -> bool {
        self.ident() == Some(word)
    }
    fn is_sym(&self, c: char) -> bool {
        self.tok == Tok::Sym(c)
    }
}

/// Words that start a statement, so `<word> <name> (` after them is not an instantiation.
const KEYWORDS: &[&str] = &[
    "always",
    "and",
    "assign",
    "begin",
    "buf",
    "case",
    "casex",
    "casez",
    "default",
    "defparam",
    "else",
    "end",
    "endcase",
    "endfunction",
    "endgenerate",
    "endmodule",
    "endtask",
    "for",
    "forever",
    "function",
    "generate",
    "genvar",
    "if",
    "initial",
    "inout",
    "input",
    "integer",
    "localparam",
    "nand",
    "nor",
    "not",
    "or",
    "output",
    "parameter",
    "real",
    "reg",
    "repeat",
    "signed",
    "supply0",
    "supply1",
    "task",
    "time",
    "tri",
    "while",
    "wire",
    "xnor",
    "xor",
    "logic",
    "always_ff",
    "always_comb",
];

fn tokenize(src: &str) -> Vec<Token> {
    let chars: Vec<char> = src.chars().collect();
    let mut toks = Vec::new();
    let mut i = 0;
    let mut line = 1;
    while i < chars.len() {
        let c = chars[i];
        if c == '\n' {
            line += 1;
            i += 1;
        } else if c.is_whitespace() {
            i += 1;
        } else if c == '/' && chars.get(i + 1) == Some(&'/') || c == '`' {
            // Line comments and compiler directives (`timescale, `define, ...).
            while i < chars.len() && chars[i] != '\n' {
                i += 1;
            }
        } else if c == '/' && chars.get(i + 1) == Some(&'*') {
            i += 2;
            while i < chars.len() && !(chars[i] == '*' && chars.get(i + 1) == Some(&'/')) {
                if chars[i] == '\n' {
                    line += 1;
                }
                i += 1;
            }
            i += 2;
        } else if c == '"' {
            i += 1;
            while i < chars.len() && chars[i] != '"' && chars[i] != '\n' {
                if chars[i] == '\\' {
                    i += 1;
                }
                i += 1;
            }
            i += 1;
        } else if c.is_ascii_alphabetic() || c == '_' || c == '$' || c == '\\' {
            let s = i;
            if c == '\\' {
                // Escaped identifier: up to the next whitespace.
                while i < chars.len() && !chars[i].is_whitespace() {
                    i += 1;
                }
            } else {
                while i < chars.len() && (chars[i].is_ascii_alphanumeric() || matches!(chars[i], '_' | '$')) {
                    i += 1;
                }
            }
            toks.push(Token { tok: Tok::Ident(chars[s..i].iter().collect()), line });
        } else if c.is_ascii_digit() || c == '\'' {
            // 42, 8'hFF, 'b1010, 1_000
            let s = i;
            i += 1;
            while i < chars.len()
                && (chars[i].is_ascii_alphanumeric() || matches!(chars[i], '_' | '\'' | '?'))
            {
                i += 1;
            }
            toks.push(Token { tok: Tok::Number(chars[s..i].iter().collect()), line });
        } else {
            toks.push(Token { tok: Tok::Sym(c), line });
            i += 1;
        }
    }
    toks
}

/// Given the index of an opening bracket, the index just past its matching close.
fn skip_group(toks: &[Token], open: usize, o: char, c: char) -> usize {
    let mut depth = 0i32;
    for (j, t) in toks.iter().enumerate().skip(open) {
        if t.is_sym(o) {
            depth += 1;
        } else if t.is_sym(c) {
            depth -= 1;
            if depth == 0 {
                return j + 1;
            }
        }
    }
    toks.len()
}

fn parse_int(t: &Token) -> Option<i64> {
    match &t.tok {
        Tok::Number(n) if n.chars().all(|c| c.is_ascii_digit() || c == '_') => {
            n.replace('_', "").parse().ok()
        }
        _ => None,
    }
}

/// The current declaration's shape while walking a port list.
#[derive(Clone, Copy)]
struct Decl {
    dir: PortDir,
    is_vector: bool,
    range: Option<(i64, i64)>,
}

/// Parse a direction keyword and what follows it (`wire`, `reg`, `signed`, `[7:0]`) starting
/// at `i`. Returns the declaration and the index of the first port name.
fn parse_decl_head(toks: &[Token], mut i: usize) -> Option<(Decl, usize)> {
    let dir = match toks.get(i)?.ident()? {
        "input" => PortDir::In,
        "output" => PortDir::Out,
        "inout" => PortDir::InOut,
        _ => return None,
    };
    i += 1;
    let mut decl = Decl { dir, is_vector: false, range: None };
    while let Some(t) = toks.get(i) {
        if matches!(t.ident(), Some("wire" | "reg" | "logic" | "signed" | "unsigned" | "tri" | "var")) {
            i += 1;
        } else if t.is_sym('[') {
            let end = skip_group(toks, i, '[', ']');
            decl.is_vector = true;
            // [ <int> : <int> ]
            if end == i + 5 && toks[i + 2].is_sym(':') {
                if let (Some(a), Some(b)) = (parse_int(&toks[i + 1]), parse_int(&toks[i + 3])) {
                    decl.range = Some((a, b));
                }
            }
            i = end;
        } else {
            break;
        }
    }
    Some((decl, i))
}

fn port(name: &str, d: Decl) -> Port {
    Port { name: name.to_string(), dir: d.dir, is_vector: d.is_vector, known_type: true, range: d.range }
}

pub fn scan_source(text: &str, file: &Path) -> DesignScan {
    let toks = tokenize(text);
    let mut scan = DesignScan::default();
    let mut i = 0;
    while i < toks.len() {
        if !(toks[i].is("module") || toks[i].is("macromodule")) {
            i += 1;
            continue;
        }
        let Some(name) = toks.get(i + 1).and_then(Token::ident) else {
            i += 1;
            continue;
        };
        let line = toks[i].line;
        let owner = name.to_ascii_lowercase();
        let mut ports: Vec<Port> = Vec::new();
        // Names listed in a non-ANSI header, declared later in the body.
        let mut listed: Vec<String> = Vec::new();
        let mut j = i + 2;
        if toks.get(j).is_some_and(|t| t.is_sym('#')) && toks.get(j + 1).is_some_and(|t| t.is_sym('(')) {
            j = skip_group(&toks, j + 1, '(', ')');
        }
        if toks.get(j).is_some_and(|t| t.is_sym('(')) {
            let end = skip_group(&toks, j, '(', ')');
            let mut k = j + 1;
            let mut decl: Option<Decl> = None;
            while k < end.saturating_sub(1) {
                if let Some((d, next)) = parse_decl_head(&toks, k) {
                    decl = Some(d);
                    k = next;
                    continue;
                }
                if let Some(id) = toks[k].ident() {
                    match decl {
                        Some(d) => ports.push(port(id, d)),
                        None => listed.push(id.to_string()),
                    }
                    // Skip a default value or unpacked dimensions up to the next comma.
                    k += 1;
                    while k < end.saturating_sub(1) && !toks[k].is_sym(',') {
                        if toks[k].is_sym('(') {
                            k = skip_group(&toks, k, '(', ')');
                        } else {
                            k += 1;
                        }
                    }
                }
                k += 1;
            }
            j = end;
        }
        // The body, up to `endmodule`.
        let mut prev_stmt_start = true;
        while j < toks.len() && !toks[j].is("endmodule") {
            let t = &toks[j];
            if let Some((d, mut k)) = parse_decl_head(&toks, j).filter(|_| prev_stmt_start) {
                // input [3:0] a, b;
                while k < toks.len() && !toks[k].is_sym(';') {
                    if let Some(id) = toks[k].ident() {
                        if listed.iter().any(|l| l == id) && !ports.iter().any(|p| p.name == id) {
                            ports.push(port(id, d));
                        }
                    }
                    k += 1;
                }
                j = k + 1;
                prev_stmt_start = true;
                continue;
            }
            // <module> [#(...)] <instance> [ [range] ] (
            if prev_stmt_start {
                if let Some(m) = t.ident().filter(|m| !KEYWORDS.contains(m) && !m.starts_with('$')) {
                    let mut k = j + 1;
                    if toks.get(k).is_some_and(|t| t.is_sym('#')) {
                        k += 1;
                        if toks.get(k).is_some_and(|t| t.is_sym('(')) {
                            k = skip_group(&toks, k, '(', ')');
                        } else {
                            k += 1; // #5
                        }
                    }
                    if toks.get(k).and_then(Token::ident).is_some() {
                        k += 1;
                        if toks.get(k).is_some_and(|t| t.is_sym('[')) {
                            k = skip_group(&toks, k, '[', ']');
                        }
                        if toks.get(k).is_some_and(|t| t.is_sym('(')) {
                            let m = m.to_ascii_lowercase();
                            scan.instantiated_by.insert((m.clone(), Some(owner.clone())));
                            scan.instantiated.insert(m);
                        }
                    }
                }
            }
            prev_stmt_start = t.is_sym(';')
                || matches!(t.ident(), Some("begin" | "end" | "generate" | "endgenerate" | "else"))
                || t.is_sym(':') && j > 0 && toks[j - 1].is("end")
                // `begin : label` (named generate blocks): a statement follows the label.
                || t.ident().is_some() && j >= 2 && toks[j - 1].is_sym(':') && toks[j - 2].is("begin");
            j += 1;
        }
        // Header names never declared in the body: keep them as single-bit inputs.
        for l in listed {
            if !ports.iter().any(|p| p.name == l) {
                ports.push(Port {
                    name: l,
                    dir: PortDir::In,
                    is_vector: false,
                    known_type: false,
                    range: None,
                });
            }
        }
        scan.entities.push(Entity {
            name: name.to_string(),
            file: file.to_path_buf(),
            line,
            ports,
            generics: Vec::new(),
        });
        i = j + 1;
    }
    scan
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ansi_module() {
        let scan = scan_source(
            "`timescale 1ns / 1ps
            // blinky
            module vblinky #(parameter N = 24) (
                input  wire clk,
                input  [3:0] sw, btn,
                output reg [7:0] led = 8'h00,
                output [N-1:0] dbg
            );
              reg [31:0] n;
              always @(posedge clk) n <= n + 1;
              counter #(.W(8)) u_cnt (.clk(clk));
              assign led = n[31:24];
            endmodule",
            Path::new("vblinky.v"),
        );
        assert_eq!(scan.entities.len(), 1);
        let e = &scan.entities[0];
        assert_eq!(e.name, "vblinky");
        assert_eq!(e.line, 3);
        let names: Vec<_> = e.ports.iter().map(|p| p.name.as_str()).collect();
        assert_eq!(names, ["clk", "sw", "btn", "led", "dbg"]);
        assert!(!e.port("clk").unwrap().is_vector);
        assert_eq!(e.port("btn").unwrap().range, Some((3, 0)));
        assert_eq!(e.port("led").unwrap().dir, PortDir::Out);
        assert_eq!(e.port("led").unwrap().range, Some((7, 0)));
        let dbg = e.port("dbg").unwrap();
        assert!(dbg.is_vector && dbg.range.is_none());
        assert!(scan.instantiated.contains("counter"));
    }

    #[test]
    fn instances_in_named_generate_blocks() {
        let src = "module leaf #(parameter N = 1) (input a, output b); assign b = a; endmodule\n\
                   module top (input [3:0] x, output [3:0] y);\n\
                   genvar i;\n\
                   generate for (i = 0; i < 4; i = i + 1) begin : g\n\
                   leaf #(.N(12)) u (.a(x[i]), .b(y[i]));\n\
                   end endgenerate\n\
                   endmodule\n";
        let scan = scan_source(src, Path::new("t.v"));
        assert!(scan.instantiated.contains("leaf"));
    }

    #[test]
    fn classic_module_and_top() {
        let mut scan = scan_source(
            "module top(clk, led);
               input clk;
               output [1:0] led;
               sub s1 (clk, led[0]);
               sub s2 (.c(clk), .o(led[1]));
             endmodule
             module sub(input c, output o); assign o = c; endmodule
             module tb; reg clk; top dut(.clk(clk)); initial $display(\"hi\"); endmodule",
            Path::new("top.v"),
        );
        assert_eq!(scan.entities.len(), 3);
        let top = &scan.entities[0];
        assert_eq!(top.port("led").unwrap().range, Some((1, 0)));
        assert_eq!(top.port("led").unwrap().dir, PortDir::Out);
        assert!(scan.instantiated.contains("sub"));
        assert!(!scan.instantiated.contains("$display"));
        scan.merge(DesignScan::default());
        assert_eq!(scan.guess_top().unwrap().name, "top");
    }
}
