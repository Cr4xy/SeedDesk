//! Builds the headless recorder this window installs on other machines, so the
//! window carries it and SeedDesk keeps one executable for Task Manager.
//!
//! The recorder is this app's own second package (`recorder/`), built on the
//! window's measuring crate (`metrics/`). It is built here by the same Cargo, from the
//! same lockfile, into a target directory of its own below this build's output,
//! and the window includes its bytes (`remote::RECORDER`). Its digest becomes
//! its version, which names the file on the other machine and tells the window
//! when the one there is older than the one it carries.

use std::env;
use std::path::PathBuf;
use std::process::Command;

fn main() {
    let manifest = PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").expect("manifest directory"));
    let output = PathBuf::from(env::var_os("OUT_DIR").expect("output directory"));
    println!("cargo:rerun-if-changed=recorder");
    println!("cargo:rerun-if-changed=metrics");
    println!("cargo:rerun-if-changed=gpu-probe");
    println!("cargo:rerun-if-changed=Cargo.lock");
    let target = output.join("recorder-target");
    let status = Command::new(env::var_os("CARGO").expect("the Cargo building this app"))
        .args([
            "build",
            "--release",
            "--locked",
            "--offline",
            "-p",
            "task-manager-recorder",
        ])
        .arg("--manifest-path")
        .arg(manifest.join("Cargo.toml"))
        .arg("--target-dir")
        .arg(&target)
        .env_remove("CARGO_TARGET_DIR")
        .status()
        .expect("Cargo for the headless recorder");
    assert!(status.success(), "the headless recorder did not build");
    let built = target.join("release/task-manager-recorder");
    std::fs::copy(&built, output.join("task-manager-recorder")).expect("the carried recorder");
    let bytes = std::fs::read(&built).expect("the headless recorder's executable");
    // FNV-1a: a version that changes whenever the bytes do, which is all the
    // name of the file on the other machine has to say.
    let digest = bytes.iter().fold(0xcbf2_9ce4_8422_2325_u64, |hash, byte| {
        (hash ^ u64::from(*byte)).wrapping_mul(0x0000_0100_0000_01b3)
    });
    println!("cargo:rustc-env=TASK_MANAGER_RECORDER_VERSION={digest:016x}");
}
