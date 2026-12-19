// Proc macros read these XMLs without notifying Cargo, so emit rerun-if-changed explicitly.
fn main() {
    println!("cargo:rerun-if-changed=../../protocols/seeddesk-application-performance-v1.xml");
    println!("cargo:rerun-if-changed=../../protocols/seeddesk-footage-clock-v1.xml");
    println!("cargo:rerun-if-changed=../../protocols/seeddesk-host-card-v1.xml");
    println!("cargo:rerun-if-changed=../../protocols/seeddesk-hosted-content-v1.xml");
    println!("cargo:rerun-if-changed=../../protocols/seeddesk-press-trigger-v1.xml");
    println!("cargo:rerun-if-changed=../../protocols/seeddesk-shell-v1.xml");
    println!("cargo:rerun-if-changed=../../protocols/seeddesk-widget-inspector-v1.xml");
    println!("cargo:rerun-if-changed=../../protocols/seeddesk-window-menu-v1.xml");
}
