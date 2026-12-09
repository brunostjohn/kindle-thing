//! On macOS, static `ort-sys` CoreML objects use Objective-C `@available(...)` checks that
//! reference Apple Clang's `___isPlatformVersionAtLeast` from `libclang_rt.osx.a`. Under release
//! LTO + `-nodefaultlibs`, rustc doesn't auto-link `clang_rt.osx`, so we wire it cleanly here.

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("macos") {
        return;
    }
    let Ok(out) = std::process::Command::new("clang")
        .arg("--print-resource-dir")
        .output()
    else {
        return;
    };
    if !out.status.success() {
        return;
    }
    let resource_dir = String::from_utf8_lossy(&out.stdout).trim().to_owned();
    let darwin_lib = std::path::PathBuf::from(resource_dir)
        .join("lib")
        .join("darwin");
    if darwin_lib.join("libclang_rt.osx.a").is_file() {
        println!("cargo:rustc-link-search=native={}", darwin_lib.display());
        println!("cargo:rustc-link-lib=static=clang_rt.osx");
    }
}
