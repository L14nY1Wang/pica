use std::path::Path;

fn main() {
    let dist = Path::new("../../web/dist");
    println!("cargo:rerun-if-changed={}", dist.display());
    for rel in ["index.html", "assets", "icons"] {
        let p = dist.join(rel);
        println!("cargo:rerun-if-changed={}", p.display());
    }
}
