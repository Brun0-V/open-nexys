//! Embed the logo in the Windows executable so Explorer, shortcuts and the taskbar show it.

fn main() {
    println!("cargo:rerun-if-changed=../../assets/icon.ico");
    #[cfg(windows)]
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        let mut res = winresource::WindowsResource::new();
        res.set_icon("../../assets/icon.ico");
        if let Err(e) = res.compile() {
            // A missing resource compiler only costs the Explorer icon; the window icon is
            // set at run time anyway.
            println!("cargo:warning=could not embed the Windows icon: {e}");
        }
    }
}
