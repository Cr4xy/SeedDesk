use super::*;

fn keymap(options: &str) -> xkb::Keymap {
    let context = xkb::Context::new(xkb::CONTEXT_NO_FLAGS);
    xkb::Keymap::new_from_names(
        &context,
        "evdev",
        "pc105",
        "us",
        "",
        Some(options.into()),
        xkb::KEYMAP_COMPILE_NO_FLAGS,
    )
    .unwrap()
}

#[test]
fn physical_projection_uses_the_accepted_remap_and_deduplicates_devices() {
    let map = keymap("ctrl:swapcaps");
    let caps = Keycode::new(58 + 8);
    let control = Keycode::new(29 + 8);
    let alt = Keycode::new(56 + 8);
    let mods = project_physical_modifiers(&map, [caps, caps, alt]);
    assert!(mods.ctrl && mods.alt);
    assert!(!mods.shift && !mods.logo);
    assert_eq!(mods, project_physical_modifiers(&map, [alt, caps]));
    assert!(!project_physical_modifiers(&map, [control, alt]).ctrl);
    assert_eq!(
        project_physical_modifiers(&map, []),
        ShortcutModifiers::default()
    );
}

#[test]
fn projection_never_reads_synthetic_or_latched_state() {
    let map = keymap("");
    let mut synthetic = xkb::State::new(&map);
    synthetic.update_key(Keycode::new(29 + 8), xkb::KeyDirection::Down);
    synthetic.update_key(Keycode::new(125 + 8), xkb::KeyDirection::Down);
    assert!(synthetic.mod_name_is_active(xkb::MOD_NAME_CTRL, xkb::STATE_MODS_EFFECTIVE));
    assert_eq!(
        project_physical_modifiers(&map, []),
        ShortcutModifiers::default()
    );
    assert_eq!(
        project_physical_modifiers(&map, [Keycode::new(42 + 8)]),
        ShortcutModifiers {
            shift: true,
            ..ShortcutModifiers::default()
        }
    );
}
