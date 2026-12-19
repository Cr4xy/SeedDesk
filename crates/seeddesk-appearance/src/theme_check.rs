//! Validates one explicit bounded source theme; never reads user settings.

use std::{fs::File, io::Read, path::PathBuf};

use crate::appearance::theme::repository::{validate_theme, MAX_THEME_BYTES};

fn run() -> Result<(), String> {
    let mut args = std::env::args_os().skip(1);
    if args.next().as_deref() != Some(std::ffi::OsStr::new("--id")) {
        return Err("expected --id IDENTIFIER --file PATH".to_owned());
    }
    let id = args
        .next()
        .and_then(|id| id.into_string().ok())
        .ok_or("expected a theme identifier")?;
    if args.next().as_deref() != Some(std::ffi::OsStr::new("--file")) {
        return Err("expected --file PATH".to_owned());
    }
    let path = PathBuf::from(args.next().ok_or("expected a theme file")?);
    if args.next().is_some() {
        return Err("unexpected arguments after the theme file".to_owned());
    }
    let metadata = std::fs::symlink_metadata(&path).map_err(|error| error.to_string())?;
    if !metadata.is_file() || metadata.len() > MAX_THEME_BYTES as u64 {
        return Err("the source theme must be a regular file of at most 512 KiB".to_owned());
    }
    let mut written = String::new();
    File::open(&path)
        .map_err(|error| error.to_string())?
        .take(MAX_THEME_BYTES as u64 + 1)
        .read_to_string(&mut written)
        .map_err(|error| error.to_string())?;
    if written.len() > MAX_THEME_BYTES {
        return Err("the source theme is larger than 512 KiB".to_owned());
    }
    validate_theme(&id, &written)?;
    println!("Theme {id} passed source and readability validation.");
    Ok(())
}

pub fn main() -> std::process::ExitCode {
    match run() {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("Theme validation failed: {error}");
            std::process::ExitCode::FAILURE
        }
    }
}
