#[test]
fn console_only_defaults_use_the_hosts_mapping_and_keep_x11_precedence() {
    let root = tempfile::tempdir().unwrap();
    let write = |path: &str, text: &str| {
        let path = root.path().join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        seeddesk_atomic_file::write(path, text).unwrap();
    };
    write("etc/vconsole.conf", "KEYMAP=fixture-console\n");
    write(
        "usr/share/systemd/kbd-model-map",
        "# fixture data\nwrong truncated\nfixture-console de pc105 nodeadkeys -\n",
    );
    let keyboard = super::from_host_files(root.path()).unwrap();
    assert_eq!(
        (&*keyboard.layout, &*keyboard.variant, &*keyboard.options),
        ("de", "nodeadkeys", "")
    );
    write("etc/vconsole.conf", "KEYMAP=not-an-xkb-name\n");
    assert!(super::from_host_files(root.path()).is_none());
    write("etc/vconsole.conf", "KEYMAP=fixture-console\n");
    write(
        "etc/X11/xorg.conf.d/00-keyboard.conf",
        r#"Section "InputClass"
    Identifier "system-keyboard"
    MatchIsKeyboard "on"
    Option "XkbLayout" "gb"
    Option "XkbVariant" "dvorak"
    Option "XkbOptions" "grp:alt_shift_toggle"
EndSection
"#,
    );
    let keyboard = super::from_host_files(root.path()).unwrap();
    assert_eq!(
        (&*keyboard.layout, &*keyboard.variant, &*keyboard.options),
        ("gb", "dvorak", "grp:alt_shift_toggle")
    );
    write("etc/default/keyboard", "XKBLAYOUT=fr\n");
    assert_eq!(super::from_host_files(root.path()).unwrap().layout, "fr");
}

#[test]
fn vconsole_xkb_fields_work_without_a_console_conversion_table() {
    let root = tempfile::tempdir().unwrap();
    std::fs::create_dir(root.path().join("etc")).unwrap();
    seeddesk_atomic_file::write(
        root.path().join("etc/vconsole.conf"),
        "KEYMAP=us\nXKBLAYOUT=es\nXKBVARIANT=dvorak\n",
    )
    .unwrap();
    let keyboard = super::from_host_files(root.path()).unwrap();
    assert_eq!((&*keyboard.layout, &*keyboard.variant), ("es", "dvorak"));
}
