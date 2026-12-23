//! Standalone CLI entry point for upgrading legacy external theme files to
//! Theme Bundle 2.0 and declarative JSON manifests.
fn main() -> std::process::ExitCode {
    seeddesk_appearance::theme_convert::main()
}
