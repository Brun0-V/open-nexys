//! The example projects bundled with the program (the repository's `examples/`): each
//! one's files are built in, and copied out to a folder of the user's to be opened.

use std::path::{Path, PathBuf};

use crate::project::PROJECT_FILE_NAME;

/// A bundled project.
#[derive(Debug, Clone, Copy)]
pub struct Example {
    /// Its folder's name, as in `examples/`.
    pub name: &'static str,
    pub title: &'static str,
    /// What it does and how to use it, in a sentence or two.
    pub about: &'static str,
    /// (file name, contents).
    pub files: &'static [(&'static str, &'static str)],
}

macro_rules! files {
    ($dir:literal: $($file:literal),+ $(,)?) => {
        &[$(($file, include_str!(concat!(env!("CARGO_MANIFEST_DIR"), "/../../examples/", $dir, "/", $file)))),+]
    };
}

pub const EXAMPLES: &[Example] = &[
    Example {
        name: "blinky",
        title: "Blink",
        about: "The eight LEDs count in binary, about three steps a second; BTN0 starts again. \
                Comes with a testbench for the simulator.",
        files: files!("blinky": "nexys.toml", "blinky.vhd", "tb_blinky.vhd", "nexys2.ucf"),
    },
    Example {
        name: "pong",
        title: "Pong (VGA)",
        about: "Pong on a VGA monitor: BTN3/BTN2 and BTN1/BTN0 move the paddles, the score is on \
                the display, SW0 lets the right paddle play by itself.",
        files: files!("pong": "nexys.toml", "pong.vhd", "nexys2.ucf"),
    },
    Example {
        name: "vga_patterns",
        title: "VGA test pictures",
        about: "Colour bars, all 256 colours, a checkerboard and moving stripes, chosen with \
                SW1..SW0; a square bouncing over them with SW7.",
        files: files!("vga_patterns": "nexys.toml", "vga_patterns.vhd", "nexys2.ucf"),
    },
    Example {
        name: "pmod_keypad",
        title: "Keypad (PmodKYPD)",
        about: "A 4x4 hex keypad on JA: the keys typed scroll across the display, the last one \
                is on the LEDs; BTN0 clears.",
        files: files!("pmod_keypad": "nexys.toml", "pmod_keypad.vhd", "nexys2.ucf"),
    },
    Example {
        name: "pmod_signal_generator",
        title: "Signal generator (PmodENC + PmodDA2)",
        about: "A knob on JA sets 1 to 99 kHz; two DACs on JB put out a sine, triangle, sawtooth \
                or square wave (SW1..SW0) and a cosine. Watch them on the oscilloscope.",
        files: files!("pmod_signal_generator": "nexys.toml", "pmod_signal_generator.vhd", "nexys2.ucf"),
    },
];

pub fn find(name: &str) -> Option<&'static Example> {
    EXAMPLES.iter().find(|e| e.name.eq_ignore_ascii_case(name))
}

/// Where the examples are copied to be opened: `Documents/OpenNexys/examples` (the home
/// folder when there is no Documents folder).
pub fn default_dir() -> Option<PathBuf> {
    let home = crate::util::home_dir();
    // Up to 0.8.5 a Documents folder that had been moved was not found, and they went here.
    let old = home.iter().flat_map(|h| [h.join("Documents"), h.clone()]).map(in_folder).collect();
    let new = in_folder(crate::util::documents_dir().or(home)?);
    Some(keep_using(new, old))
}

fn in_folder(base: PathBuf) -> PathBuf {
    base.join("OpenNexys").join("examples")
}

/// `new`, unless only an `old` folder is there: the user's changed copies are in it.
fn keep_using(new: PathBuf, old: Vec<PathBuf>) -> PathBuf {
    if new.is_dir() {
        return new;
    }
    old.into_iter().find(|d| d.is_dir()).unwrap_or(new)
}

impl Example {
    /// Copy the project into `dir/<name>` and give its project file. Files already there
    /// are kept as they are (the user may have changed them); missing ones are written.
    pub fn install(&self, dir: &Path) -> std::io::Result<PathBuf> {
        let to = dir.join(self.name);
        std::fs::create_dir_all(&to)?;
        for (name, text) in self.files {
            let path = to.join(name);
            if !path.exists() {
                std::fs::write(&path, text)?;
            }
        }
        Ok(to.join(PROJECT_FILE_NAME))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_example_is_a_valid_project() {
        let dir = tempfile::tempdir().unwrap();
        for e in EXAMPLES {
            assert!(e.files.iter().any(|(n, _)| *n == PROJECT_FILE_NAME), "{}", e.name);
            let path = e.install(dir.path()).unwrap();
            let project = crate::project::Project::load(&path).unwrap();
            for src in project.sources.iter().chain(&project.constraints) {
                assert!(src.is_file(), "{}: {} is not bundled", e.name, src.display());
            }
            let analysis = project.analyze();
            assert!(!analysis.has_errors(), "{}: {:?}", e.name, analysis.diagnostics);
            assert_eq!(analysis.top.as_deref(), Some(e.name), "{}", e.name);
        }
    }

    #[test]
    fn stays_in_the_folder_already_used() {
        let dir = tempfile::tempdir().unwrap();
        let (new, old) = (dir.path().join("new"), dir.path().join("old"));
        assert_eq!(keep_using(new.clone(), vec![old.clone()]), new);
        std::fs::create_dir(&old).unwrap();
        assert_eq!(keep_using(new.clone(), vec![old.clone()]), old);
        std::fs::create_dir(&new).unwrap();
        assert_eq!(keep_using(new.clone(), vec![old]), new);
    }

    #[test]
    fn keeps_the_users_changes() {
        let dir = tempfile::tempdir().unwrap();
        let e = find("pong").unwrap();
        let path = e.install(dir.path()).unwrap();
        let src = path.with_file_name("pong.vhd");
        std::fs::write(&src, "-- mine").unwrap();
        std::fs::remove_file(path.with_file_name("nexys2.ucf")).unwrap();
        e.install(dir.path()).unwrap();
        assert_eq!(std::fs::read_to_string(&src).unwrap(), "-- mine");
        assert!(path.with_file_name("nexys2.ucf").is_file(), "a missing file comes back");
    }
}
