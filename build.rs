fn main() {
    println!("cargo:rerun-if-changed=assets/Info.plist");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("macos") {
        let manifest_dir = std::env::var("CARGO_MANIFEST_DIR").unwrap();
        let plist = std::path::Path::new(&manifest_dir).join("assets/Info.plist");
        println!(
            "cargo:rustc-link-arg-bin=kindle-thing=-Wl,-sectcreate,__TEXT,__info_plist,{}",
            plist.display()
        );
    }
}
