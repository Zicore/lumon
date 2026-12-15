//! Embed the icon and version for Explorer and the taskbar.

fn main() {
    println!("cargo:rerun-if-changed=assets/icon.ico");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    let mut resource = winresource::WindowsResource::new();
    resource.set_icon("assets/icon.ico");
    resource.set("ProductName", "Lumon");
    resource.set("FileDescription", "Lumon");
    if let Err(error) = resource.compile() {
        // A missing icon does not prevent the app from running, so allow the build to continue.
        println!("cargo:warning=Symbol nicht eingebettet: {error}");
    }
}
