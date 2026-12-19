//! VM-only helper binary installed exclusively into disposable VM guest images
//! as `/opt/seeddesk/seeddesk-mutator-seed`.

mod vm_chat_seed;

fn main() {
    if std::env::args_os().skip(1).eq(["--seeddesk-build-id"]) {
        println!("{}", seeddesk_core::build_identity::build_id());
        return;
    }
    if let Err(error) = vm_chat_seed::run_cli(std::env::args().skip(1)) {
        eprintln!("{error:#}");
        std::process::exit(1);
    }
}
