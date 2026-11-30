// On Windows, gives docket.exe its icon and name (File Explorer, taskbar).
fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=assets/icon/docket.ico");
    #[cfg(windows)]
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        let mut r = winresource::WindowsResource::new();
        r.set_icon("assets/icon/docket.ico");
        r.set("ProductName", "Docket");
        r.set("FileDescription", "Docket");
        if let Err(e) = r.compile() {
            println!("cargo:warning=docket.exe gets no icon: {e}");
        }
    }
}
