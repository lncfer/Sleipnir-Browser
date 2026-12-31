fn main() {
    println!("cargo:rerun-if-changed=assets/icon.ico");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        let mut res = winresource::WindowsResource::new();
        res.set_icon("assets/icon.ico"); // recurso con ID 1
        res.set("ProductName", "Sleipnir");
        res.set("FileDescription", "Navegador Sleipnir");
        res.compile().expect("no se pudo incrustar el icono");
    }
}
