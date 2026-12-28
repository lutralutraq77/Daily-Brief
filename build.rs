//! Gives the Windows programs their icon, drawn by the same code the app uses.

#[path = "src/icon.rs"]
mod icon;

use std::path::PathBuf;
use std::{env, fs};

fn main() {
    println!("cargo::rerun-if-changed=src/icon.rs");
    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    let path = PathBuf::from(env::var_os("OUT_DIR").expect("set by cargo")).join("icon.ico");
    fs::write(&path, icon::ico()).expect("write the icon");
    winresource::WindowsResource::new()
        .set_icon(path.to_str().expect("a UTF-8 path"))
        .set("ProductName", "Daily Brief")
        .set("FileDescription", "Daily Brief")
        .compile()
        .expect("compile the Windows resources");
}
