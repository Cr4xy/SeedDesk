//! The scripted footage recorder: a demo script played inside the headless
//! session, every frame composed by the production renderer on the manual
//! clock and kept losslessly, with a sidecar saying where every window and
//! control is in each frame. `docs/agents/reference/FOOTAGE.md` is its manual;
//! `make footage SCRIPT=…` (through `make focused`) is how it is run.

pub(in crate::compositor) mod audio;
mod background;
mod clock;
mod encoder;
mod internet;
mod keyboard;
mod machine;
pub(in crate::compositor) mod player;
pub(in crate::compositor) mod script;
mod sidecar;
#[cfg(test)]
mod tests;
mod theme_artwork;

use anyhow::Context;
use std::path::PathBuf;

/// Validates the script `scripts/footage.py` placed in the requested output
/// directory without starting a headless session, desktop generation or
/// application process. Opt-in: only `make footage` runs it, never a gate.
#[test]
#[ignore = "opt-in footage script validation: a manual diagnostic that make footage runs"]
fn check_script() {
    check_script_in(&recording_directory()).unwrap_or_else(|error| panic!("the script: {error}"));
}

fn check_script_in(directory: &std::path::Path) -> Result<script::Script, script::ScriptError> {
    let text = recording_script(directory);
    script::parse(&text)
}

/// Records the script `scripts/footage.py` placed in the requested output
/// directory. Opt-in: only `make footage` runs it, never a gate.
#[test]
#[ignore = "opt-in footage recording workload: a manual diagnostic that make footage runs"]
fn record_script() {
    // A script with `internet` has its server started here, outside the
    // seal, for as long as the sealed recording runs.
    seeddesk_test_seal::seal_test!(with internet::Outside::for_recording(
        &recording_directory(),
        &recording_script(&recording_directory()),
    )
    .unwrap_or_else(|error| panic!("the recording's internet: {error:#}")));
    let directory = recording_directory();
    let text = recording_script(&directory);
    let script = script::parse(&text).unwrap_or_else(|error| panic!("the script: {error}"));
    let repository_apps = player::RepositoryApps::beside(&directory).unwrap();
    let recording = player::record_with(
        &script,
        &text,
        Some(&directory),
        player::Typing::AsTyped,
        repository_apps,
    )
    .unwrap_or_else(|error| panic!("the recording failed: {error:#}"));
    println!(
        "footage: {} frames recorded into {}",
        recording.frames.len(),
        directory.display()
    );
}

fn recording_directory() -> PathBuf {
    PathBuf::from(
        std::env::var_os("SEEDDESK_APP_FRAME_DIR")
            .expect("make footage names the recording's directory in SEEDDESK_APP_FRAME_DIR"),
    )
}

fn recording_script(directory: &std::path::Path) -> String {
    std::fs::read_to_string(directory.join(player::SCRIPT_FILE))
        .with_context(|| format!("read {}", directory.join(player::SCRIPT_FILE).display()))
        .unwrap()
}
