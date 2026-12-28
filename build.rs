//! Draws the icon and embeds it in the .exe.

#[path = "src/icons.rs"]
mod icons;

use std::{env, fs, path::PathBuf};

fn main() {
    println!("cargo:rerun-if-changed=src/icons.rs");
    println!("cargo:rerun-if-changed=build.rs");
    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    // An .ico file is a small directory followed by PNG images.
    let images: Vec<(u32, Vec<u8>)> = [16, 24, 32, 48, 64, 256]
        .into_iter()
        .map(|size| (size, icons::png(size)))
        .collect();
    let mut ico = vec![0, 0, 1, 0, images.len() as u8, 0];
    let mut offset = 6 + 16 * images.len();
    for (size, data) in &images {
        let side = if *size == 256 { 0 } else { *size as u8 };
        ico.extend([side, side, 0, 0, 1, 0, 32, 0]);
        ico.extend((data.len() as u32).to_le_bytes());
        ico.extend((offset as u32).to_le_bytes());
        offset += data.len();
    }
    for (_, data) in &images {
        ico.extend(data);
    }
    let path = PathBuf::from(env::var("OUT_DIR").unwrap()).join("t2remote.ico");
    fs::write(&path, ico).expect("write icon");
    let mut resource = winresource::WindowsResource::new();
    resource.set_icon(path.to_str().expect("icon path"));
    resource.compile().expect("embed icon");
}
