//! Application-level tests for the extracted input page family.
#[test]
fn the_settings_window_lifts_shortcut_scope_to_its_only_root_owner() {
    use crate::page::PageId;
    use seeddesk_app_drawing::text::Text;
    use seeddesk_app_widgets::field_input::{Clipboard, Input};

    crate::pages::keyboard::fixture::stand_a_desktop_up(Default::default());
    let mut shell = crate::shell::Shell::new(Text::new().unwrap());
    shell.resized(1200, 760);
    let mut input = Input::new(Clipboard::default());
    shell.select(PageId::Keyboard, &mut input, &mut |_| {
        Box::new(crate::pages::keyboard::KeyboardPage::new(
            Text::new().unwrap(),
            crate::pages::keyboard::app::View::AppShortcuts,
        ))
    });
    shell.current().unwrap().show(&crate::activation::Show {
        section: crate::activation::SECTION_SHORTCUTS.into(),
        device: None,
    });
    let answer = crate::shell::inspect::inventory(&mut shell, 512).unwrap();
    assert_eq!(answer["nodes_complete"], true);
    let nodes = answer["nodes"].as_array().unwrap();
    let scopes = nodes
        .iter()
        .filter(|node| node["value"]["kind"] == "scope")
        .collect::<Vec<_>>();
    assert_eq!(scopes.len(), 1);
    let root = scopes[0];
    assert_eq!(root["role"], "window");
    assert!(root["parent"].is_null());
    assert_eq!(root["control_id"], "settings-window");
    assert_eq!(root["value"]["complete"], true);
    assert!(nodes
        .iter()
        .any(|node| node["label"] == "Application shortcuts"));
}

#[test]
fn shortcut_actions_and_periodic_observation_use_the_installed_desktop() {
    use crate::page::Page;
    use crate::pages::keyboard::{app::View, service, KeyboardPage};
    use seeddesk_app_drawing::text::Text;
    use std::{
        cell::Cell,
        rc::Rc,
        time::{Duration, Instant},
    };

    // This crate consumes input as a dependency, so cfg(test) is absent there.
    // A thread-local callback proves both worker entries stay with the fixture.
    let requests = Rc::new(Cell::new(0));
    let observed = requests.clone();
    service::stand_a_desktop_up(move |body| {
        let request: serde_json::Value = serde_json::from_slice(body).unwrap();
        assert_eq!(request["service"], "application_shortcuts");
        assert_eq!(request["operation"], "query");
        observed.set(observed.get() + 1);
        Ok(serde_json::to_vec(&serde_json::json!({"version":1,"rows":[],"application":null,"reason":null,"next":null,"revision":1})).unwrap())
    });
    let mut page = KeyboardPage::new(Text::new().unwrap(), View::AppShortcuts);
    assert_eq!(
        requests.get(),
        1,
        "initial foreground read used the fixture"
    );
    page.poll(None, Instant::now());
    let due = Instant::now() + Duration::from_secs(2);
    page.poll(None, due);
    assert_eq!(
        requests.get(),
        2,
        "periodic observation used the same fixture"
    );
    page.poll(None, due);
    assert_eq!(
        requests.get(),
        2,
        "accepting an observation starts no extra query"
    );
}

mod mouse {
    use crate::pages::mouse::{fixture, layout, test_support::controlled_buttons, MousePage};
    use crate::test_support::{open_page_window, page_mut};
    use smithay_client_toolkit::seat::pointer::{BTN_LEFT, BTN_MIDDLE, BTN_RIGHT};
    #[test]
    fn practice_lamps_follow_presses_and_passive_middle_holds_through_the_window() {
        let app = fixture::app(fixture::two_devices());
        let (monitor, readings) = controlled_buttons();
        let mut window = open_page_window(
            1280,
            800,
            crate::page::PageId::Mouse,
            Box::new(MousePage::controlled(app, monitor)),
            true,
        );
        let page_area = crate::shell::layout::page(&window.app().shell);
        let practice = layout::compute(
            page_mut::<MousePage>(&mut window, crate::page::PageId::Mouse).test_app(),
        )
        .practice;
        let (x, y) = (
            f64::from(page_area.x + practice.pad.x + practice.pad.width / 2),
            f64::from(page_area.y + practice.pad.centre_y()),
        );
        window.move_to(x, y);
        let assert_lamps =
            |window: &mut seeddesk_app_window::shell::test::TestWindow<crate::Settings>,
             wanted: [bool; 3]| {
                let page = page_mut::<MousePage>(window, crate::page::PageId::Mouse);
                assert_eq!(page.test_app().practice.buttons, wanted);
                for (index, lamp) in practice.lamps.iter().enumerate() {
                    let payload = window
                        .inspect(
                            f64::from(page_area.x + lamp.x + 6),
                            f64::from(page_area.y + lamp.centre_y()),
                        )
                        .unwrap();
                    let expected = format!(
                        "{}: {}",
                        crate::pages::mouse::model::BUTTON_NAMES[index],
                        if wanted[index] { "held" } else { "not held" }
                    );
                    assert!(
                        payload["nodes"]
                            .as_array()
                            .unwrap()
                            .iter()
                            .any(|node| node["label"] == expected),
                        "{payload}"
                    );
                    let colour = window
                        .frame()
                        .at(page_area.x + lamp.x + 6, page_area.y + lamp.centre_y());
                    assert_eq!(
                        colour == crate::pages::mouse::theme::accent(),
                        wanted[index]
                    );
                }
            };
        assert_lamps(&mut window, [false; 3]);
        for (button, index) in [(BTN_LEFT, 0), (BTN_MIDDLE, 1), (BTN_RIGHT, 2)] {
            window.press(button);
            let mut held = [false; 3];
            held[index] = true;
            assert_lamps(&mut window, held);
            window.release(button);
            assert_lamps(&mut window, [false; 3]);
        }
        // Autoscroll keeps the middle press from wl_pointer; only the passive
        // stream arrives while it is held. A primary press starts a fresh
        // trail without extinguishing either held lamp.
        *readings.lock().unwrap() = Some([false, true, false]);
        window.advance(std::time::Duration::ZERO);
        assert_lamps(&mut window, [false, true, false]);
        window.press(BTN_RIGHT).press(BTN_LEFT);
        assert_lamps(&mut window, [true; 3]);
        window.release(BTN_LEFT).release(BTN_RIGHT);
        *readings.lock().unwrap() = Some([false; 3]);
        window.advance(std::time::Duration::ZERO);
        assert_lamps(&mut window, [false; 3]);
        window.ask_to_close();
    }
}
