//! Reuse the last build's synthesized netlist when nothing that goes into it has changed
//! (a new pin in the UCF, or a rebuild): synthesis is most of a build's time.
//!
//! The stamp is written after Yosys succeeds and removed before it starts, and it holds the
//! hash of the netlist, so an interrupted run or an edited file is never reused.

use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

#[derive(Serialize, Deserialize)]
struct Stamp {
    key: String,
    netlist: String,
    /// What Yosys printed, to show (and count the warnings of) again.
    output: Vec<String>,
}

pub(super) struct SynthCache {
    stamp: PathBuf,
    netlist: PathBuf,
    /// `None`: this design cannot be cached.
    key: Option<String>,
}

impl SynthCache {
    /// `inputs` are the files the script reads, relative to `work`; `tool` is whatever
    /// identifies the Yosys that runs it.
    pub(super) fn new(work: &Path, top: &str, script: &str, inputs: &[String], tool: &str) -> Self {
        SynthCache {
            stamp: work.join("synth-cache.json"),
            netlist: work.join(format!("{top}.json")),
            key: key(work, script, inputs, tool),
        }
    }

    /// What Yosys printed when it wrote the netlist that is still there, if it would write the
    /// same one now.
    pub(super) fn reuse(&self) -> Option<Vec<String>> {
        let key = self.key.as_ref()?;
        let stamp: Stamp = serde_json::from_slice(&fs::read(&self.stamp).ok()?).ok()?;
        (stamp.key == *key && stamp.netlist == hash_file(&self.netlist)?).then_some(stamp.output)
    }

    /// Before Yosys runs. If the old stamp cannot be removed, its hashes still protect it.
    pub(super) fn clear(&self) {
        let _ = fs::remove_file(&self.stamp);
    }

    /// After Yosys succeeded. Failing to write it only costs the next build its shortcut.
    pub(super) fn store(&self, output: Vec<String>) {
        let (Some(key), Some(netlist)) = (self.key.clone(), hash_file(&self.netlist)) else { return };
        if let Ok(json) = serde_json::to_vec(&Stamp { key, netlist, output }) {
            let _ = fs::write(&self.stamp, json);
        }
    }
}

fn hex(h: Sha256) -> String {
    h.finalize().iter().map(|b| format!("{b:02x}")).collect()
}

fn hash_file(path: &Path) -> Option<String> {
    let mut h = Sha256::new();
    h.update(fs::read(path).ok()?);
    Some(hex(h))
}

fn key(work: &Path, script: &str, inputs: &[String], tool: &str) -> Option<String> {
    let mut h = Sha256::new();
    let mut add = |part: &[u8]| {
        h.update((part.len() as u64).to_le_bytes());
        h.update(part);
    };
    add(env!("CARGO_PKG_VERSION").as_bytes());
    add(tool.as_bytes());
    add(script.as_bytes());
    for name in inputs {
        let bytes = fs::read(work.join(name)).ok()?;
        if reads_files(&String::from_utf8_lossy(&bytes), crate::vhdl::is_vhdl(Path::new(name))) {
            return None;
        }
        add(name.as_bytes());
        add(&bytes);
    }
    Some(hex(h))
}

/// Whether a source may read other files during synthesis (a memory's contents, an include).
/// Those are not in the key. Errs on the side of yes.
fn reads_files(text: &str, vhdl: bool) -> bool {
    let text = text.to_ascii_lowercase();
    if !vhdl {
        return ["`include", "$readmem", "$f"].iter().any(|w| text.contains(w));
    }
    // Reading a file takes a declaration with the reserved word `file`.
    text.lines().any(|l| {
        without_comment(l).split(|c: char| !c.is_ascii_alphanumeric() && c != '_').any(|w| w == "file")
    })
}

/// A VHDL line without its `--` comment ("-- File: x.vhd" is in every other header).
fn without_comment(line: &str) -> &str {
    // Extended identifiers may contain anything: leave such a line whole.
    if line.contains('\\') {
        return line;
    }
    let b = line.as_bytes();
    let (mut i, mut string) = (0, false);
    while i < b.len() {
        match b[i] {
            b'\'' if !string && b.get(i + 1) == Some(&b'"') && b.get(i + 2) == Some(&b'\'') => i += 2,
            b'"' => string = !string,
            b'-' if !string && b.get(i + 1) == Some(&b'-') => return &line[..i],
            _ => {}
        }
        i += 1;
    }
    line
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_sources_that_read_files() {
        assert!(!reads_files("-- File: a.vhd\nentity a is end; -- a file\n", true));
        assert!(!reads_files("signal profile, file_name : bit;", true));
        assert!(reads_files("  FILE f : text open read_mode is \"rom.txt\";", true));
        assert!(reads_files("x <= \"--\"; file f : text;", true));
        assert!(reads_files("x <= '\"'; file f : text; -- \"", true));
        assert!(reads_files("initial $readmemh(\"rom.hex\", rom);", false));
        assert!(reads_files("`include \"defs.vh\"", false));
        assert!(!reads_files("module file(input a);", false));
    }

    #[test]
    fn reuses_only_what_is_unchanged() {
        let dir = tempfile::tempdir().unwrap();
        let w = dir.path();
        let write = |n: &str, t: &str| fs::write(w.join(n), t).unwrap();
        write("a.vhd", "entity a is end;");
        write("top.json", "{}");
        let inputs = ["a.vhd".to_string()];
        let cache = |script: &str, tool: &str| SynthCache::new(w, "top", script, &inputs, tool);
        assert!(cache("s", "t").reuse().is_none(), "nothing built yet");
        cache("s", "t").store(vec!["Warning: w".into()]);
        assert_eq!(cache("s", "t").reuse().unwrap(), ["Warning: w"]);
        assert!(cache("s2", "t").reuse().is_none(), "another script");
        assert!(cache("s", "t2").reuse().is_none(), "another Yosys");
        write("top.json", "{ }");
        assert!(cache("s", "t").reuse().is_none(), "the netlist was changed");
        write("top.json", "{}");
        write("a.vhd", "entity a is end; ");
        assert!(cache("s", "t").reuse().is_none(), "the source was changed");
        write("a.vhd", "entity a is end;");
        assert!(cache("s", "t").reuse().is_some());
        cache("s", "t").clear();
        assert!(cache("s", "t").reuse().is_none());
    }
}
