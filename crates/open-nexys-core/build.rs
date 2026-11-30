//! Set `OPEN_NEXYS_EMBED_TOOLS` to a `.tar.zst` of the tool bundle
//! (`packaging/tools/bundle-tools.sh`) to embed it in the executables; they unpack it on
//! first use (see `util::bundled_tools_dir`). Release CI does this for the single Windows .exe.
use std::path::Path;

fn main() {
    println!("cargo::rerun-if-env-changed=OPEN_NEXYS_EMBED_TOOLS");
    println!("cargo::rustc-check-cfg=cfg(embedded_tools)");
    let Some(path) = std::env::var_os("OPEN_NEXYS_EMBED_TOOLS").filter(|p| !p.is_empty()) else {
        return;
    };
    let path = Path::new(&path)
        .canonicalize()
        .unwrap_or_else(|e| panic!("OPEN_NEXYS_EMBED_TOOLS={}: {e}", Path::new(&path).display()));
    println!("cargo::rerun-if-changed={}", path.display());
    println!("cargo::rustc-cfg=embedded_tools");
    println!("cargo::rustc-env=OPEN_NEXYS_TOOLS_ARCHIVE={}", path.display());
}
