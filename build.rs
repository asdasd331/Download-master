//! Embeds the app icon (rendered by `src/icon_art.rs`) into the Windows executable.
#[path = "src/icon_art.rs"]
mod icon_art;

fn main() {
    println!("cargo:rerun-if-changed=src/icon_art.rs");
    println!("cargo:rerun-if-changed=build.rs");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    let out = std::path::PathBuf::from(std::env::var("OUT_DIR").expect("OUT_DIR"));
    let ico_path = out.join("app.ico");
    std::fs::write(&ico_path, icon_art::ico(&[16, 24, 32, 48, 64, 128, 256])).expect("write ico");
    let mut res = winresource::WindowsResource::new();
    res.set_icon(ico_path.to_str().expect("utf-8 path"));
    res.set("ProductName", "Download Master");
    res.set("FileDescription", "Download Master");
    if let Err(e) = res.compile() {
        // Never fail the build over a missing resource compiler; the exe just has no icon.
        println!("cargo:warning=could not embed icon: {e}");
    }
}
