fn main() {
    println!("cargo:rustc-link-lib=ole32");
    println!("cargo:rustc-link-lib=shell32");
    // Embed the application icon (assets/icon.ico) into the exe so Explorer
    // and taskbar shortcuts show the project icon.
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        let mut res = winres::WindowsResource::new();
        res.set_icon("assets/icon.ico");
        if let Err(e) = res.compile() {
            eprintln!("winres icon embedding failed: {e}");
        }
    }
}
