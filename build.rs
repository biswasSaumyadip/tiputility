use std::env;
use std::path::PathBuf;
use std::process::Command;

fn main() {
    println!("cargo:rerun-if-changed=assets/diskwise.ico");
    println!("cargo:rerun-if-changed=assets/diskwise.rc");
    println!("cargo:rerun-if-changed=assets/diskwise.png");
    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }

    let out = PathBuf::from(env::var("OUT_DIR").expect("OUT_DIR"));
    let obj = out.join("diskwise-res.o");
    let status = Command::new("windres")
        .current_dir("assets")
        .args(["diskwise.rc", "-O", "coff", "-o"])
        .arg(&obj)
        .status()
        .unwrap_or_else(|err| panic!("windres is required to embed the DiskWise icon: {err}"));
    if !status.success() {
        panic!("windres failed to compile assets/diskwise.rc");
    }
    println!("cargo:rustc-link-arg={}", obj.display());
}
