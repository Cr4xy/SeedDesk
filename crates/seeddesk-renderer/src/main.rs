//! Hot-reloadable render daemon binary: runs without DRM master, libseat, or Wayland client FDs,
//! communicating with the SeedDesk broker solely via a pre-connected SOCK_SEQPACKET socket and a
//! sealed 4 MiB SceneRing memfd.

fn main() {
    if let Err(error) = seeddesk_renderer::run_cli(std::env::args_os().skip(1)) {
        eprintln!("seeddesk-renderer failed: {error:#}");
        std::process::exit(2);
    }
}
