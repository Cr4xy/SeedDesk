fn main() {
    // wayland-scanner's procedural macros do not tell Cargo which XML they
    // read, so changing the protocol must rebuild its bindings.
    println!("cargo:rerun-if-changed=seeddesk-widget-inspector-v1.xml");
}
