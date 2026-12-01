//! Gives both programs the BookReader Server icon and name (Task Manager, Start menu, Startup apps).
fn main() {
    println!("cargo:rerun-if-changed=installer/BookReader.ico");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        let mut res = winresource::WindowsResource::new();
        res.set_icon("installer/BookReader.ico");
        res.set("ProductName", "BookReader Server");
        res.set("FileDescription", "BookReader Server");
        if let Err(e) = res.compile() {
            println!("cargo:warning=the icon wasn't embedded: {e}");
        }
    }
}
