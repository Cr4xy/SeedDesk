//! This app has a build script only so that Cargo gives it an `OUT_DIR`,
//! below which its tests keep the files they make when no test runtime gives
//! them a directory of their own. Nothing is generated here.
fn main() {
    println!("cargo:rerun-if-changed=build.rs");
}
