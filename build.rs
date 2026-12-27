//! Coloca o ícone e os dados de versão dentro do executável do Windows.
fn main() {
    println!("cargo:rerun-if-changed=assets/quadra.ico");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        let mut r = winresource::WindowsResource::new();
        r.set_icon("assets/quadra.ico");
        r.set("ProductName", "Quadra");
        r.set("FileDescription", "Quadra");
        r.set("OriginalFilename", "Quadra.exe");
        r.compile().expect("não foi possível embutir o ícone (falta o rc.exe do Windows SDK?)");
    }
}
