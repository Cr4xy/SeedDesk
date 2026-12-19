//! Stable text symbols alongside the person's ordinary keyboard layouts.
//!
//! X11 clients query a changed map asynchronously. Restoring a temporary map
//! before that query makes queued text turn into physical keyboard characters.
//! Keep text symbols stable for the grant and select their group on each event.
use super::*;

#[derive(Clone, Copy, Debug)]
pub(super) struct TextStroke {
    pub(super) code: u32,
    pub(super) group: u32,
    pub(super) shift: bool,
}

impl TextStroke {
    pub(super) fn select<D: SeatHandler + 'static>(
        self,
        keyboard: &KeyboardHandle<D>,
        data: &mut D,
    ) {
        keyboard.set_modifier_state(ModifiersState {
            shift: self.shift,
            ..ModifiersState::default()
        });
        keyboard.with_xkb_state(data, |mut state| {
            state.set_layout(smithay::input::keyboard::Layout(self.group));
        });
    }
}

pub(super) struct TextMap {
    pub(super) ordinary: String,
    pub(super) wire: String,
    characters: Vec<char>,
    strokes: BTreeMap<char, TextStroke>,
}

impl TextMap {
    pub(super) fn prepare(previous: Option<&Self>, ordinary: &str, text: &str) -> Result<Self> {
        use std::fmt::Write as _;
        let context = xkb::Context::new(xkb::CONTEXT_NO_FLAGS);
        let original = xkb::Keymap::new_from_string(
            &context,
            ordinary.to_owned(),
            xkb::KEYMAP_FORMAT_TEXT_V1,
            xkb::KEYMAP_COMPILE_NO_FLAGS,
        )
        .context("The keyboard layout could not be prepared.")?;
        let groups = original.num_layouts();
        let keys = (9..=255)
            .filter_map(|code| original.key_get_name(code.into()).map(|name| (code, name)))
            .collect::<Vec<_>>();
        let mut strokes = BTreeMap::new();
        let mut state = xkb::State::new(&original);
        // Restrict added text to ordinary printable key positions because apps may reserve
        // Escape/control keys by physical keycode.
        let text_keys = keys
            .iter()
            .copied()
            .filter(|(code, _)| text_position(*code))
            .filter(|(code, _)| {
                let value = state.key_get_utf8((*code).into());
                let mut characters = value.chars();
                characters
                    .next()
                    .is_some_and(|character| !character.is_control() && characters.next().is_none())
            })
            .collect::<Vec<_>>();
        let shift_mask = 1u32
            .checked_shl(original.mod_get_index("Shift"))
            .unwrap_or(0);
        for group in 0..groups {
            for shift in [false, true] {
                state.update_mask(if shift { shift_mask } else { 0 }, 0, 0, 0, 0, group);
                for (code, _) in &keys {
                    let symbol = state.key_get_one_sym((*code).into());
                    // A dead key describes a compose operation, not the text
                    // character that this operation promises to insert.
                    if xkb::keysym_get_name(symbol).starts_with("dead_") {
                        continue;
                    }
                    let value = state.key_get_utf8((*code).into());
                    let mut value = value.chars();
                    if let Some(character) = value.next().filter(|_| value.next().is_none()) {
                        strokes.entry(character).or_insert(TextStroke {
                            code: *code,
                            group,
                            shift,
                        });
                    }
                }
            }
        }
        if let Some(enter) = strokes.get(&'\r').copied() {
            strokes.insert('\n', enter);
        }
        let mut characters = previous
            .filter(|map| map.ordinary == ordinary)
            .map_or_else(Vec::new, |map| map.characters.clone());
        for character in text.chars() {
            if !strokes.contains_key(&character) && !characters.contains(&character) {
                characters.push(character);
            }
        }
        ensure!(
            characters.is_empty() || groups < 4,
            "These characters need an additional keyboard layout, but all four layout slots are in use. Use ordinary key events or configure fewer layouts before typing this text."
        );
        ensure!(
            characters.len() <= text_keys.len() * 2 * (4 - groups.min(4)) as usize,
            "This session has no more room for new text symbols. Release control and share the window again, or use ordinary key events."
        );
        let mut additions = String::new();
        for (index, pair) in characters.chunks(2).enumerate() {
            let (code, name) = text_keys[index % text_keys.len()];
            let group = groups + (index / text_keys.len()) as u32;
            let symbols = pair
                .iter()
                .map(|character| match character {
                    '\n' | '\r' => "Return".to_owned(),
                    '\t' => "Tab".to_owned(),
                    _ => format!("U{:04X}", u32::from(*character)),
                })
                .collect::<Vec<_>>()
                .join(", ");
            let numbered = group + 1;
            let repeat = if original.key_repeats(code.into()) {
                "yes"
            } else {
                "no"
            };
            let _ = writeln!(additions,
                "key <{name}> {{ repeat={repeat}, type[Group{numbered}]=\"TWO_LEVEL\", symbols[Group{numbered}]=[ {symbols} ], actions[Group{numbered}]=[ NoAction(), NoAction() ] }};"
            );
            for (level, character) in pair.iter().enumerate() {
                strokes.insert(
                    *character,
                    TextStroke {
                        code,
                        group,
                        shift: level == 1,
                    },
                );
            }
        }
        let wire = input_delivery::append_keymap_section(ordinary, "xkb_symbols", &additions)?;
        ensure!(
            xkb::Keymap::new_from_string(
                &context,
                wire.clone(),
                xkb::KEYMAP_FORMAT_TEXT_V1,
                xkb::KEYMAP_COMPILE_NO_FLAGS
            )
            .is_some(),
            "The text could not be added to the keyboard layout."
        );
        Ok(Self {
            ordinary: ordinary.to_owned(),
            wire,
            characters,
            strokes,
        })
    }

    pub(super) fn stroke(&self, character: char) -> TextStroke {
        self.strokes[&character]
    }
}

fn text_position(xkb_code: u32) -> bool {
    matches!(
        xkb_code.checked_sub(8),
        Some(2..=13 | 16..=27 | 30..=41 | 43..=53 | 86)
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    struct KeyboardFixture(SeatState<Self>);

    impl SeatHandler for KeyboardFixture {
        type KeyboardFocus = WlSurface;
        type PointerFocus = WlSurface;
        type TouchFocus = WlSurface;

        fn seat_state(&mut self) -> &mut SeatState<Self> {
            &mut self.0
        }
    }

    #[test]
    fn switching_text_groups_serializes_the_actual_layout() {
        let context = xkb::Context::new(xkb::CONTEXT_NO_FLAGS);
        let original = xkb::Keymap::new_from_names(
            &context,
            "",
            "",
            "de",
            "",
            None,
            xkb::KEYMAP_COMPILE_NO_FLAGS,
        )
        .unwrap()
        .get_as_string(xkb::KEYMAP_FORMAT_TEXT_V1);
        let text = "Take Over: café λ 123 λ1 éAλ1";
        let map = TextMap::prepare(None, &original, text).unwrap();
        let mut data = KeyboardFixture(SeatState::new());
        let mut seat = data.0.new_seat("text test");
        let keyboard = seat.add_keyboard(XkbConfig::default(), 500, 25).unwrap();
        keyboard
            .set_keymap_from_string(&mut data, map.wire.clone())
            .unwrap();
        let wire = xkb::Keymap::new_from_string(
            &context,
            map.wire.clone(),
            xkb::KEYMAP_FORMAT_TEXT_V1,
            xkb::KEYMAP_COMPILE_NO_FLAGS,
        )
        .unwrap();
        let mut client = xkb::State::new(&wire);
        for character in text.chars() {
            let stroke = map.stroke(character);
            stroke.select(&keyboard, &mut data);
            let mods = keyboard.modifier_state().serialized;
            client.update_mask(
                mods.depressed,
                mods.latched,
                mods.locked,
                0,
                0,
                mods.layout_effective,
            );
            assert_eq!(
                client.key_get_utf8(stroke.code.into()),
                character.to_string()
            );
            for state in [KeyState::Pressed, KeyState::Released] {
                keyboard.input::<(), _>(
                    &mut data,
                    stroke.code.into(),
                    state,
                    SERIAL_COUNTER.next_serial(),
                    0,
                    |_, _, _| FilterResult::Forward,
                );
            }
        }
    }

    #[test]
    fn a_full_text_request_uses_only_printable_key_positions() {
        let context = xkb::Context::new(xkb::CONTEXT_NO_FLAGS);
        let original = xkb::Keymap::new_from_names(
            &context,
            "",
            "",
            "de",
            "",
            None,
            xkb::KEYMAP_COMPILE_NO_FLAGS,
        )
        .unwrap()
        .get_as_string(xkb::KEYMAP_FORMAT_TEXT_V1);
        let text = (0x4e00..0x4f00)
            .map(|value| char::from_u32(value).unwrap())
            .collect::<String>();
        let map = TextMap::prepare(None, &original, &text).unwrap();
        let wire = xkb::Keymap::new_from_string(
            &context,
            map.wire.clone(),
            xkb::KEYMAP_FORMAT_TEXT_V1,
            xkb::KEYMAP_COMPILE_NO_FLAGS,
        )
        .unwrap();
        let mut state = xkb::State::new(&wire);
        for character in text.chars() {
            let stroke = map.stroke(character);
            assert!(text_position(stroke.code));
            state.update_mask(u32::from(stroke.shift), 0, 0, 0, 0, stroke.group);
            state.update_key(stroke.code.into(), xkb::KeyDirection::Down);
            assert_eq!(
                state.key_get_utf8(stroke.code.into()),
                character.to_string()
            );
            state.update_key(stroke.code.into(), xkb::KeyDirection::Up);
        }
    }

    #[test]
    fn full_layouts_keep_available_text_and_refuse_missing_symbols_before_input() {
        let context = xkb::Context::new(xkb::CONTEXT_NO_FLAGS);
        let original = xkb::Keymap::new_from_names(
            &context,
            "",
            "",
            "de,us,fr,gr",
            "",
            None,
            xkb::KEYMAP_COMPILE_NO_FLAGS,
        )
        .unwrap()
        .get_as_string(xkb::KEYMAP_FORMAT_TEXT_V1);
        let map = TextMap::prepare(None, &original, "Hello café λ 123").unwrap();
        assert_eq!(map.wire, original);
        assert!(TextMap::prepare(Some(&map), &original, "🙂").is_err());
        assert_eq!(map.wire, original);
    }

    #[test]
    fn exhausting_text_symbols_preserves_the_previous_map() {
        let context = xkb::Context::new(xkb::CONTEXT_NO_FLAGS);
        let original = xkb::Keymap::new_from_names(
            &context,
            "",
            "",
            "de,us,fr",
            "",
            None,
            xkb::KEYMAP_COMPILE_NO_FLAGS,
        )
        .unwrap()
        .get_as_string(xkb::KEYMAP_FORMAT_TEXT_V1);
        let first = (0x4e00..0x4e50)
            .map(|value| char::from_u32(value).unwrap())
            .collect::<String>();
        let more = (0x4f00..0x4f64)
            .map(|value| char::from_u32(value).unwrap())
            .collect::<String>();
        let map = TextMap::prepare(None, &original, &first).unwrap();
        let retained = map.wire.clone();
        assert!(TextMap::prepare(Some(&map), &original, &more).is_err());
        assert_eq!(map.wire, retained);
        assert!(TextMap::prepare(Some(&map), &original, &first).is_ok());
    }

    #[test]
    fn text_banks_preserve_ordinary_layouts_and_prior_text() {
        let context = xkb::Context::new(xkb::CONTEXT_NO_FLAGS);
        for layout in ["de", "de,us", "de,us,fr"] {
            let original = xkb::Keymap::new_from_names(
                &context,
                "",
                "",
                layout,
                "",
                None,
                xkb::KEYMAP_COMPILE_NO_FLAGS,
            )
            .unwrap();
            let ordinary = original.get_as_string(xkb::KEYMAP_FORMAT_TEXT_V1);
            let text = "http://127.0.0.1/form (x^2+y^2-1)^3-x^2*y^3=0 Take Over: café λ\n\t";
            let first = TextMap::prepare(None, &ordinary, text).unwrap();
            let second = TextMap::prepare(Some(&first), &ordinary, "追加").unwrap();
            let augmented = xkb::Keymap::new_from_string(
                &context,
                second.wire.clone(),
                xkb::KEYMAP_FORMAT_TEXT_V1,
                xkb::KEYMAP_COMPILE_NO_FLAGS,
            )
            .unwrap();
            let mut old = xkb::State::new(&original);
            let mut new = xkb::State::new(&augmented);
            for group in 0..original.num_layouts() {
                for mask in [0, 1, 2, 16, 128] {
                    old.update_mask(mask, 0, 0, 0, 0, group);
                    new.update_mask(mask, 0, 0, 0, 0, group);
                    for raw in original.min_keycode().raw()..=original.max_keycode().raw() {
                        assert_eq!(
                            old.key_get_syms(raw.into()),
                            new.key_get_syms(raw.into()),
                            "{layout} group {group} mask {mask} key {raw}"
                        );
                        assert_eq!(
                            original.key_repeats(raw.into()),
                            augmented.key_repeats(raw.into())
                        );
                    }
                }
            }
            for character in text.chars().chain("追加".chars()) {
                let stroke = second.stroke(character);
                if let Some(prior) = first.strokes.get(&character) {
                    assert_eq!((prior.code, prior.group), (stroke.code, stroke.group));
                }
                new.update_mask(if stroke.shift { 1 } else { 0 }, 0, 0, 0, 0, stroke.group);
                new.update_key(stroke.code.into(), xkb::KeyDirection::Down);
                let expected = match character {
                    '\n' | '\r' => '\r',
                    _ => character,
                };
                assert_eq!(new.key_get_utf8(stroke.code.into()), expected.to_string());
                assert_eq!(
                    new.serialize_mods(xkb::STATE_MODS_EFFECTIVE),
                    u32::from(stroke.shift)
                );
                new.update_key(stroke.code.into(), xkb::KeyDirection::Up);
            }
        }
    }
}
