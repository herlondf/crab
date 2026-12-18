//! Põe o ícone do caranguejo no crab.exe.
fn main() {
    println!("cargo:rerun-if-changed=assets/crab.ico");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    let mut res = winresource::WindowsResource::new();
    res.set_icon("assets/crab.ico")
        .set(
            "FileDescription",
            "Crab: um teclado e um mouse para vários computadores",
        )
        .set("ProductName", "Crab");
    // Sem o compilador de recursos (ex.: compilação cruzada com zig), o exe sai sem ícone.
    if let Err(err) = res.compile() {
        println!("cargo:warning=crab.exe sem ícone: {err}");
    }
}
