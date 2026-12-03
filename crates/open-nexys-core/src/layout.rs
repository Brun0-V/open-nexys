//! The placed-and-routed design of an open-flow build, saved next to the bitstream for
//! the GUI's layout view.

use std::path::{Path, PathBuf};

pub use open_nexys_fabric::pnr::layout::{Cell, Layout, Net, SiteKind, Tile};

/// `build/blinky.bit` → `build/blinky.layout.json`.
pub fn path_for(bitstream: &Path) -> PathBuf {
    bitstream.with_extension("layout.json")
}

pub fn save(layout: &Layout, path: &Path) -> std::io::Result<()> {
    let json = serde_json::to_vec(layout).map_err(std::io::Error::other)?;
    std::fs::write(path, json)
}

pub fn load(path: &Path) -> Result<Layout, String> {
    let bytes = std::fs::read(path).map_err(|e| format!("reading {}: {e}", path.display()))?;
    serde_json::from_slice(&bytes).map_err(|e| format!("{}: {e}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn layout_file_round_trips() {
        assert_eq!(path_for(Path::new("build/blinky.bit")), PathBuf::from("build/blinky.layout.json"));
        let dir = tempfile::tempdir().unwrap();
        let l = Layout {
            device: "xc3s500e".into(),
            cols: 36,
            rows: 48,
            nets: vec![Net { name: "n".into(), segments: vec![[1, 2, 3, 4]], switches: 2 }],
            ..Default::default()
        };
        let p = dir.path().join("x.layout.json");
        save(&l, &p).unwrap();
        let back = load(&p).unwrap();
        assert_eq!(back.nets[0].segments, vec![[1, 2, 3, 4]]);
    }
}
