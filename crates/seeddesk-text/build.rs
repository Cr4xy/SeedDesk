use std::{env, fs, path::PathBuf};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    println!("cargo:rerun-if-changed=fonts/NotoSansMath-Regular.ttf");
    println!("cargo:rerun-if-changed=fonts/NotoColorEmoji-COLRv1.ttf");
    println!("cargo:rerun-if-changed=fonts/NotoSansDevanagari.ttf");
    println!("cargo:rerun-if-changed=fonts/DejaVuSans.ttf");
    println!("cargo:rerun-if-changed=fonts/DejaVuSerif.ttf");
    println!("cargo:rerun-if-changed=fonts/DejaVuSansMono.ttf");
    println!("cargo:rerun-if-changed=fonts/DejaVuSansMono-Bold.ttf");
    let directory = PathBuf::from(env::var_os("OUT_DIR").ok_or("Cargo did not name OUT_DIR")?);
    for (font, output) in [
        ("fonts/NotoSansMath-Regular.ttf", "math-font.zlib"),
        ("fonts/NotoColorEmoji-COLRv1.ttf", "emoji-font.zlib"),
        ("fonts/NotoSansDevanagari.ttf", "devanagari-font.zlib"),
        ("fonts/DejaVuSans.ttf", "sans-font.zlib"),
        ("fonts/DejaVuSerif.ttf", "serif-font.zlib"),
        ("fonts/DejaVuSansMono.ttf", "mono-font.zlib"),
        ("fonts/DejaVuSansMono-Bold.ttf", "mono-bold-font.zlib"),
    ] {
        let original = fs::read(font)?;
        let compressed = miniz_oxide::deflate::compress_to_vec_zlib(&original, 9);
        seeddesk_atomic_file::write(directory.join(output), &compressed)?;
    }
    Ok(())
}
