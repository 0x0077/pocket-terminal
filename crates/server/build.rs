use std::path::Path;

fn main() {
    println!("cargo:rerun-if-changed=../../web");
    let manifest = std::env::var("CARGO_MANIFEST_DIR").unwrap();
    let bundle = Path::new(&manifest).join("../../web/pkg/pocket_web_bg.wasm");
    if !bundle.exists() {
        panic!("web/pkg is missing: run `sh scripts/build.sh` to build the phone app first");
    }
}
