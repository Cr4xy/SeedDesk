//! Close requests through the real Application, without any backend worker.
use super::*;
use crate::pages::appearance::{
    app::{self as appearance_app, Action, App, TestRequest},
    picker, AppearancePage,
};
use seeddesk_app_widgets::field_input::Host;
use seeddesk_app_window::shell::test::TestWindow;
use seeddesk_ui::appearance::{
    self,
    service::{Operation, Reply},
    InterfaceFont, Snapshot, TextSize,
};
use smithay_client_toolkit::seat::keyboard::Keysym;
use smithay_client_toolkit::seat::pointer::BTN_LEFT;
use std::sync::mpsc;

#[track_caller]
fn open_window(app: App, hidden: bool) -> TestWindow<Settings> {
    appearance::adopt(Snapshot::default());
    crate::test_support::open_settings_window(900, 700, |shell, _| {
        shell.install_page(PageId::Appearance, Box::new(AppearancePage::from_app(app)));
        if hidden {
            shell.selected = PageId::Mouse;
        }
    })
}

fn open_controlled(hidden: bool) -> (TestWindow<Settings>, mpsc::Receiver<TestRequest>) {
    let (model, requests) = App::controlled();
    (open_window(model, hidden), requests)
}

#[track_caller]
fn app(window: &mut TestWindow<Settings>) -> &mut App {
    crate::test_support::page_mut::<AppearancePage>(window, PageId::Appearance).app_mut()
}

fn finish_closed_window(mut window: TestWindow<Settings>) {
    assert!(!window.is_open(window.window()));
    // TestWindow marks the last surface closed but retains the Application.
    // The production loop then delivers this callback before dropping it.
    window.with(|settings, desk| settings.closing(desk));
}

fn question(
    window: &mut TestWindow<Settings>,
) -> &seeddesk_app_documents::document::Question<seeddesk_app_documents::document::Unsaved> {
    window.app_mut().shell.leaving.question().unwrap()
}

fn edited(action: Action, raw: &str) -> (App, mpsc::Receiver<TestRequest>) {
    let (mut app, requests) = App::controlled();
    app.page = match action {
        Action::Path | Action::ColorHex(picker::Target::Background) => {
            appearance_app::Page::Background
        }
        _ => appearance_app::Page::Colors,
    };
    app.focus = Some(action);
    match action {
        Action::Path => {
            app.path.set(raw);
        }
        Action::TextSize => {
            app.text_size.field_mut().set(raw);
        }
        Action::ColorHex(picker::Target::Primary) => {
            app.primary_hex.set(raw);
        }
        Action::ColorHex(picker::Target::Background) => {
            app.background_hex.set(raw);
        }
        Action::PreviewField => {
            app.preview_field.set(raw);
        }
        _ => unreachable!(),
    }
    app.text_field_changed();
    (app, requests)
}

fn saved(operation: Operation) -> Reply {
    let Operation::Apply {
        expected,
        preferences,
    } = operation
    else {
        panic!("Apply expected");
    };
    Reply::Saved {
        snapshot: Snapshot {
            revision: expected + 1,
            preferences,
            ..Snapshot::default()
        },
    }
}

#[test]
fn the_window_protects_permission_pages_and_releases_ordinary_pages() {
    let (model, _requests) = App::controlled();
    let mut window = open_window(model, false);
    window.turn();
    assert!(!window.declares_host_card());
    // Protection starts even before the page's worker answers.
    for (page, declared) in [
        (PageId::AssetRepositories, true),
        (PageId::Account, true),
        (PageId::Camera, true),
        (PageId::ScreenSharing, true),
        (PageId::Bluetooth, true),
        (PageId::Mouse, false),
        (PageId::SecurityKeys, true),
        (PageId::Keyrings, true),
        (PageId::Network, true),
        (PageId::Installations, true),
        (PageId::OwnFiles, true),
        (PageId::Appearance, false),
    ] {
        if page != PageId::Appearance {
            window.app_mut().shell.install_page(
                page,
                Box::new(DraftPage(draft_state(DraftState::default()))),
            );
        }
        window.with(|settings, desk| {
            settings
                .shell
                .select(page, desk.fields(), &mut |_| unreachable!("it is open"));
        });
        window.turn();
        assert_eq!(window.app_mut().shell.selected, page);
        assert_eq!(window.declares_host_card(), declared, "{page:?}");
        assert_eq!(
            window.desk().submitted_host_card(window.window()),
            declared.then_some(page as u32)
        );
    }
}

#[test]
fn a_permission_form_keeps_its_pixels_focus_and_hit_target_on_live_theme_changes() {
    use seeddesk_ui::appearance::theme::{Published, Theme, ThemeName};
    let _restore = seeddesk_settings_ui::test_support::AppearanceGuard::capture();
    for high_contrast in [false, true] {
        let mut original = Snapshot::default();
        original.preferences.high_contrast = high_contrast;
        appearance::adopt(original.clone());
        let page = PageId::AssetRepositories;
        let mut window =
            crate::test_support::open_page_window(900, 700, page, kept_draft(page), true);
        window.focus(true).key(Keysym::Tab).key(Keysym::Tab);
        let id = window.window();
        let focus = window.app().focus_geometry(id).expect("Save has focus");
        assert!(focus.target.starts_with("page-"));
        let area = focus.rectangle.expect("Save is on the page");
        let x = f64::from(area.x + area.width / 2);
        let y = f64::from(area.y + area.height / 2);
        let protected = window.repaint();
        for name in ["kohaku", "vitrail", "original"] {
            let mut snapshot = original.clone();
            snapshot.preferences.theme = ThemeName::new(name).unwrap();
            if name == "original" {
                let mut theme = Theme::original();
                theme.spacing.settings.form_margin = 70;
                snapshot.theme = Some(std::sync::Arc::new(Published {
                    accent: snapshot.preferences.accent,
                    theme,
                }));
            }
            window.change_appearance(snapshot);
            assert!(
                window.frame() == protected,
                "{name} changed the trusted frame"
            );
            assert_eq!(window.app().focus_geometry(id), Some(focus.clone()));
            assert!(window.inspect(x, y).unwrap()["nodes"]
                .as_array()
                .unwrap()
                .iter()
                .any(|node| node["label"] == "Save"));
            assert!(!appearance::TrustedSurface::active());
        }
    }
}

#[test]
fn a_close_question_takes_input_only_after_its_own_frame() {
    use seeddesk_app_window::shell::test::CTRL_SHIFT;
    let mut window = crate::test_support::open_page_window(
        900,
        700,
        PageId::WindowRules,
        kept_draft(PageId::WindowRules),
        true,
    );
    window.focus(true);
    assert!(!window.declares_host_card());
    window.chord(CTRL_SHIFT, Keysym::p);
    assert!(!window.app().shell.keyboard, "the command sheet has focus");
    window.ask_to_close_in_dispatch();
    assert!(!window.declares_host_card());
    window.key(Keysym::Escape);
    assert!(window.app().shell.leaving.asking());
    assert!(window.declares_host_card());
    assert!(window.app().shell.keyboard, "the question has focus");
    window.key(Keysym::Escape);
    assert!(!window.app().shell.leaving.asking());
    assert!(!window.declares_host_card());
}

#[test]
fn settings_close_keeps_hidden_drafts_and_uses_one_modal_question() {
    let (mut model, requests) = App::controlled();
    model.draft.interface_font = InterfaceFont::Serif;
    let mut window = open_window(model, true);
    let id = window.window();
    window.ask_to_close();
    assert!(window.is_open(id));
    assert_eq!(
        question(&mut window).message(),
        "Changes to the appearance settings are lost if the window closes without saving them."
    );
    let before = question(&mut window)
        .choices()
        .iter()
        .map(|c| c.label.clone())
        .collect::<Vec<_>>();
    assert_eq!(before, ["Don't save", "Cancel", "Save"]);
    window.ask_to_close();
    assert_eq!(question(&mut window).choices().len(), 3);
    assert!(requests.try_recv().is_err());
    window.chord(seeddesk_app_window::shell::test::CTRL, Keysym::Page_Down);
    window.key(Keysym::F8);
    window.type_text("search");
    window.with(|settings, desk| {
        settings.show(
            desk,
            activation::Show {
                section: "sound".into(),
                device: None,
            },
        );
    });
    assert_eq!(window.app().shell.selected, PageId::Mouse);
    assert!(window.app().shell.search.text().is_empty());
    assert_eq!(window.app().shell.command_table().commands.len(), 3);
    let save = question(&mut window).placed().unwrap().buttons[2];
    assert!(window
        .inspect(f64::from(save.centre_x()), f64::from(save.centre_y()))
        .unwrap()["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .any(|n| n["label"] == "Save"));
    let inventory = shell::inspect::inventory(&mut window.app_mut().shell, 100).unwrap();
    assert_eq!(
        inventory["nodes"][0]["value"]["modal"]["identity"],
        "settings-close"
    );
    window.key(Keysym::Escape);
    assert!(window.is_open(id));
    assert_eq!(app(&mut window).draft.interface_font, InterfaceFont::Serif);
    assert!(window.app().shell.leaving.question().is_none());
    window.ask_to_close().key(Keysym::Tab).key(Keysym::Return);
    assert!(!window.is_open(id));
    assert!(requests.try_recv().is_err());
}

#[test]
fn a_release_from_before_the_close_question_cannot_answer_it() {
    let (model, requests) = edited(Action::ColorHex(picker::Target::Primary), "#12");
    let mut window = open_window(model, true);
    window.move_to(500.0, 400.0).press(BTN_LEFT).ask_to_close();
    let save = question(&mut window).placed().unwrap().buttons[2];
    window
        .move_to(f64::from(save.centre_x()), f64::from(save.centre_y()))
        .release(BTN_LEFT);
    assert!(requests.try_recv().is_err());
    assert!(window.app().shell.leaving.asking());
    window.key(Keysym::Escape);
    assert_eq!(app(&mut window).primary_hex.text(), "#12");
}

#[test]
fn close_save_validates_raw_fields_and_imports_a_new_path_first() {
    for (action, raw) in [
        (Action::ColorHex(picker::Target::Primary), "#12"),
        (Action::TextSize, "-"),
    ] {
        let (model, requests) = edited(action, raw);
        let mut window = open_window(model, false);
        let id = window.window();
        window.ask_to_close().key(Keysym::Return);
        assert!(window.is_open(id));
        assert!(!window.app().shell.leaving.asking());
        assert!(requests.try_recv().is_err());
        let model = app(&mut window);
        assert!(!model.notice.is_empty());
        match action {
            Action::TextSize => assert_eq!(model.text_size.text(), raw),
            Action::Path => assert_eq!(model.path.text(), raw),
            _ => assert_eq!(model.primary_hex.text(), raw),
        }
        assert_eq!(model.focus, Some(action));
    }
    let (model, requests) = edited(Action::TextSize, "9999");
    let mut window = open_window(model, false);
    let id = window.window();
    window.ask_to_close().key(Keysym::Return);
    let (operation, send) = requests.try_recv().unwrap();
    let Operation::Apply { preferences, .. } = &operation else {
        panic!("Apply");
    };
    assert_eq!(preferences.text_size.percent(), TextSize::MAXIMUM_PERCENT);
    send.send(Ok(saved(operation))).unwrap();
    window.turn();
    assert!(!window.is_open(id));

    let (model, requests) = edited(Action::Path, "/pictures/new.png");
    let mut window = open_window(model, true);
    let id = window.window();
    window.ask_to_close().key(Keysym::Return);
    let (operation, send) = requests.try_recv().unwrap();
    assert!(matches!(operation, Operation::Import { path } if path == "/pictures/new.png"));
    send.send(Ok(Reply::Imported {
        asset: "a".repeat(32),
        width: 2,
        height: 2,
    }))
    .unwrap();
    window.turn();
    let (operation, send) = requests.try_recv().unwrap();
    assert!(
        matches!(&operation, Operation::Apply { preferences, .. } if matches!(preferences.background, appearance::Background::Image { .. }))
    );
    send.send(Ok(saved(operation))).unwrap();
    window.turn();
    assert!(!window.is_open(id));
}

#[test]
fn a_close_waits_for_its_apply_and_cancel_withdraws_it_immediately() {
    for cancel in [false, true] {
        let (mut model, requests) = App::controlled();
        model.draft.interface_font = InterfaceFont::Serif;
        model.save_preferences();
        let (operation, send) = requests.try_recv().unwrap();
        let mut window = open_window(model, true);
        let id = window.window();
        window.ask_to_close();
        assert_eq!(
            question(&mut window).message(),
            "Applying your appearance changes…"
        );
        assert_eq!(question(&mut window).choices().len(), 1);
        window.ask_to_close();
        assert!(requests.try_recv().is_err());
        send.send(Ok(Reply::Pending { job: 41 })).unwrap();
        window.turn();
        let (poll, send) = requests.try_recv().unwrap();
        assert!(matches!(poll, Operation::Poll { job: 41 }));
        if cancel {
            window.key(Keysym::Escape);
            assert!(!window.app().shell.leaving.asking());
        }
        send.send(Ok(saved(operation))).unwrap();
        window.turn();
        assert_eq!(window.is_open(id), cancel);
        if cancel {
            assert_eq!(app(&mut window).preclose(), page::Preclose::Clean);
        }
    }
}

/// The desktop words a reload and a replaced change for every caller of its
/// appearance service; Settings says what to do about each in its own words,
/// and passes any other reason on as the desktop gave it.
#[test]
fn a_reload_answer_gets_settings_own_advice() {
    for (reason, shown) in [
        (
            appearance::service::RELOADED,
            localization::APPEARANCE_RELOADED,
        ),
        (
            appearance::service::REPLACED,
            localization::APPEARANCE_UNCONFIRMED,
        ),
        (
            "Appearance changed in another window.",
            "Appearance changed in another window.",
        ),
    ] {
        let (model, requests) = edited(Action::ColorHex(picker::Target::Primary), "#123456");
        let mut window = open_window(model, true);
        window.ask_to_close().key(Keysym::Return);
        let (_, send) = requests.try_recv().unwrap();
        send.send(Ok(Reply::Unavailable {
            reason: reason.into(),
        }))
        .unwrap();
        window.turn();
        assert_eq!(app(&mut window).notice.text(), shown);
    }
}

#[test]
fn failures_and_newer_edits_cannot_finish_the_close_attempt() {
    for failure in 0..5 {
        let (model, requests) = edited(Action::ColorHex(picker::Target::Primary), "#123456");
        let mut window = open_window(model, true);
        let id = window.window();
        window.ask_to_close().key(Keysym::Return);
        let (operation, send) = requests.try_recv().unwrap();
        match failure {
            0 => send
                .send(Err(
                    "The desktop did not answer; the result is uncertain.".into()
                ))
                .unwrap(),
            1 => send
                .send(Ok(Reply::Unavailable {
                    reason: "Appearance changed in another window.".into(),
                }))
                .unwrap(),
            2 => send
                .send(Ok(Reply::Saved {
                    snapshot: Snapshot::default(),
                }))
                .unwrap(),
            3 => send
                .send(Ok(Reply::Current {
                    snapshot: Snapshot::default(),
                    outputs: Vec::new(),
                    warnings: Vec::new(),
                }))
                .unwrap(),
            _ => drop(send),
        }
        window.turn();
        assert!(window.is_open(id));
        assert!(!window.app().shell.leaving.asking());
        assert_eq!(app(&mut window).primary_hex.text(), "#123456");
        assert!(matches!(
            app(&mut window).preclose(),
            page::Preclose::Unsaved(_)
        ));
        assert!(!app(&mut window).notice.is_empty());
        assert!(requests.try_recv().is_err());
        let _ = operation;
    }
    let (mut model, requests) = App::controlled();
    model.draft.interface_font = InterfaceFont::Serif;
    let mut window = open_window(model, true);
    let id = window.window();
    window.ask_to_close().key(Keysym::Return);
    let (operation, send) = requests.try_recv().unwrap();
    app(&mut window).draft.interface_font = InterfaceFont::Sans;
    send.send(Ok(saved(operation))).unwrap();
    window.turn();
    assert!(window.is_open(id));
    assert_eq!(app(&mut window).draft.interface_font, InterfaceFont::Sans);
    assert!(matches!(
        app(&mut window).preclose(),
        page::Preclose::Unsaved(_)
    ));
}

#[test]
fn a_refused_close_save_reveals_and_focuses_the_hidden_appearance_draft() {
    for malformed in [true, false] {
        let raw = if malformed { "#12" } else { "#123456" };
        let (model, requests) = edited(Action::ColorHex(picker::Target::Primary), raw);
        let mut window = open_window(model, true);
        let id = window.window();
        window.ask_to_close().key(Keysym::Return);
        if malformed {
            assert!(requests.try_recv().is_err());
        } else {
            let (_, send) = requests.try_recv().unwrap();
            send.send(Err(
                "The desktop did not answer; the result is uncertain.".into()
            ))
            .unwrap();
            window.turn();
        }
        assert!(window.is_open(id));
        assert_eq!(window.app().shell.selected, PageId::Appearance);
        assert_eq!(window.app().shell.focus, shell::Focus::Page);
        assert_eq!(app(&mut window).primary_hex.text(), raw);
        assert!(!app(&mut window).notice.is_empty());
        assert!(!window.app().shell.leaving.asking());
        window.ask_to_close().key(Keysym::Tab).key(Keysym::Return);
        assert!(!window.is_open(id));
        assert!(matches!(app(&mut window).preclose(), page::Preclose::Clean));
        assert!(requests.try_recv().is_err());
    }
}

#[test]
fn cancel_by_pointer_keeps_the_hidden_draft_and_sends_no_save() {
    let (model, requests) = edited(Action::ColorHex(picker::Target::Primary), "#12");
    let mut window = open_window(model, true);
    let id = window.window();
    window.ask_to_close();
    let cancel = question(&mut window).placed().unwrap().buttons[1];
    window
        .move_to(f64::from(cancel.centre_x()), f64::from(cancel.centre_y()))
        .press(BTN_LEFT)
        .release(BTN_LEFT);
    assert!(window.is_open(id));
    assert!(window.app().shell.leaving.question().is_none());
    assert_eq!(window.app().shell.selected, PageId::Mouse);
    assert_eq!(app(&mut window).primary_hex.text(), "#12");
    assert!(requests.try_recv().is_err());
}

#[test]
fn a_newer_live_snapshot_keeps_raw_text_and_cannot_complete_an_older_close_save() {
    let (model, requests) = edited(Action::ColorHex(picker::Target::Primary), "#123456");
    let mut window = open_window(model, true);
    let id = window.window();
    window.ask_to_close().key(Keysym::Return);
    let (operation, send) = requests.try_recv().unwrap();
    let draft = {
        let model = app(&mut window);
        model.focus = Some(Action::TextSize);
        model.text_size.field_mut().set("-");
        model.text_field_changed();
        let draft = model.draft.clone();
        let mut newer = Snapshot {
            revision: 3,
            ..Snapshot::default()
        };
        newer.preferences.interface_font = InterfaceFont::Serif;
        model.adopt_live_snapshot(newer);
        draft
    };
    send.send(Ok(saved(operation))).unwrap();
    window.turn();
    assert!(window.is_open(id));
    assert_eq!(window.app().shell.selected, PageId::Appearance);
    assert_eq!(window.app().shell.focus, shell::Focus::Page);
    assert_eq!(app(&mut window).draft, draft);
    assert_eq!(app(&mut window).text_size.text(), "-");
    assert_eq!(app(&mut window).primary_hex.text(), "#123456");
    assert!(app(&mut window).notice.is_empty());
    assert!(matches!(
        app(&mut window).preclose(),
        page::Preclose::Unsaved(_)
    ));
}

#[test]
fn an_empty_picture_path_is_no_pending_edit_and_does_not_block_other_changes() {
    for path in ["", "   "] {
        let (model, requests) = edited(Action::Path, path);
        let mut window = open_window(model, true);
        let id = window.window();
        window.ask_to_close();
        assert!(!window.is_open(id));
        assert!(requests.try_recv().is_err());
        let (mut model, requests) = edited(Action::Path, path);
        model.draft.interface_font = InterfaceFont::Serif;
        let mut window = open_window(model, true);
        let id = window.window();
        window.ask_to_close().key(Keysym::Return);
        let (operation, send) = requests.try_recv().unwrap();
        assert!(matches!(&operation, Operation::Apply { .. }));
        send.send(Ok(saved(operation))).unwrap();
        window.turn();
        assert!(!window.is_open(id));
    }
}

#[test]
fn clean_and_preview_only_closes_are_immediate_and_the_question_fits_large_text() {
    let (model, requests) = edited(Action::PreviewField, "sample only");
    let mut clean = open_window(model, true);
    let id = clean.window();
    clean.ask_to_close();
    assert!(!clean.is_open(id));
    assert!(requests.try_recv().is_err());
    let (model, _) = edited(Action::ColorHex(picker::Target::Primary), "#1");
    let mut window = open_window(model, true);
    window.ask_to_close();
    let large = Snapshot {
        preferences: appearance::Preferences {
            text_size: TextSize::from_percent(TextSize::MAXIMUM_PERCENT),
            ..Default::default()
        },
        ..Default::default()
    };
    window.change_appearance(large);
    let (width, height) = layout::minimum_window();
    let (width, height) = (
        i32::try_from(width).unwrap(),
        i32::try_from(height).unwrap(),
    );
    window.resize(width, height).set_scale(2);
    let placed = question(&mut window).placed().unwrap();
    for button in &placed.buttons {
        assert!(
            button.x >= 0 && button.y >= 0 && button.right() <= width && button.bottom() <= height
        );
    }
    let panel = placed.panel;
    assert!(
        window.frame().count_other_than(
            seeddesk_app_drawing::geom::Rect::new(
                panel.x * 2,
                panel.y * 2,
                panel.width * 2,
                panel.height * 2
            ),
            0
        ) > 0
    );
}

#[derive(Default)]
struct DraftState {
    dirty: bool,
    saving: bool,
    stop_on_prepare: bool,
    prepares: usize,
    close_cancels: usize,
    closed: usize,
    saves: usize,
    discards: usize,
    keyboard: bool,
}
struct DraftPage(std::sync::Arc<std::sync::Mutex<DraftState>>);
impl Page for DraftPage {
    fn prepare_close(&mut self) {
        let mut state = self.0.lock().unwrap();
        state.prepares += 1;
        state.saving = state.saving || state.stop_on_prepare;
    }
    fn cancel_close(&mut self) {
        self.0.lock().unwrap().close_cancels += 1;
    }
    fn closing(&mut self) {
        self.0.lock().unwrap().closed += 1;
    }
    fn preclose(&self) -> page::Preclose<'_> {
        let state = self.0.lock().unwrap();
        if state.saving {
            page::Preclose::Saving("the test settings")
        } else if state.dirty {
            page::Preclose::Unsaved("the test settings")
        } else {
            page::Preclose::Clean
        }
    }
    fn save_before_close(&mut self) {
        let mut state = self.0.lock().unwrap();
        state.saves += 1;
        state.saving = true;
    }
    fn discard_before_close(&mut self) {
        let mut state = self.0.lock().unwrap();
        state.discards += 1;
        state.dirty = false;
    }
    crate::test_support::stub_page_methods! {
        keyboard_focus: |page: &mut Self, _, focused| {
            page.0.lock().unwrap().keyboard = focused;
            true
        },
    }
}

fn draft_state(state: DraftState) -> std::sync::Arc<std::sync::Mutex<DraftState>> {
    std::sync::Arc::new(std::sync::Mutex::new(state))
}

#[track_caller]
fn install_network_tabs(
    window: &mut TestWindow<Settings>,
    first: &std::sync::Arc<std::sync::Mutex<DraftState>>,
    second: &std::sync::Arc<std::sync::Mutex<DraftState>>,
) {
    let tabs = crate::tabbed::Tabbed::new(
        Text::new().unwrap(),
        page::entry(PageId::Network).tabbed(),
        vec![
            Box::new(DraftPage(first.clone())),
            Box::new(DraftPage(second.clone())),
        ],
    );
    window
        .app_mut()
        .shell
        .install_page(PageId::Network, Box::new(tabs));
}

#[test]
fn first_close_prepares_all_hidden_tabs_before_waiting_and_tears_down_only_when_clean() {
    let (mut window, _requests) = open_controlled(true);
    let id = window.window();
    let first = draft_state(DraftState::default());
    let second = draft_state(DraftState {
        stop_on_prepare: true,
        ..Default::default()
    });
    install_network_tabs(&mut window, &first, &second);
    window.ask_to_close();
    assert!(window.is_open(id));
    assert!(window.app().shell.leaving.waiting());
    assert_eq!(first.lock().unwrap().prepares, 1);
    assert_eq!(second.lock().unwrap().prepares, 1);
    window.ask_to_close();
    assert_eq!(second.lock().unwrap().prepares, 1);
    assert_eq!(second.lock().unwrap().closed, 0);
    second.lock().unwrap().saving = false;
    window.turn();
    assert!(!window.is_open(id));
    finish_closed_window(window);
    assert_eq!(first.lock().unwrap().closed, 1);
    assert_eq!(second.lock().unwrap().closed, 1);
}

#[test]
fn cancelling_close_notifies_the_page_and_a_late_stop_cannot_close_the_window() {
    let (mut window, _requests) = open_controlled(true);
    let id = window.window();
    let state = draft_state(DraftState {
        stop_on_prepare: true,
        ..Default::default()
    });
    window
        .app_mut()
        .shell
        .install_page(PageId::Bluetooth, Box::new(DraftPage(state.clone())));
    window.ask_to_close().key(Keysym::Escape);
    assert_eq!(state.lock().unwrap().close_cancels, 1);
    {
        let mut state = state.lock().unwrap();
        state.saving = false;
        state.stop_on_prepare = false;
    }
    window.turn();
    assert!(window.is_open(id));
    assert_eq!(state.lock().unwrap().closed, 0);
    window.ask_to_close();
    assert!(!window.is_open(id));
    assert_eq!(state.lock().unwrap().prepares, 2);
    finish_closed_window(window);
    assert_eq!(state.lock().unwrap().closed, 1);
}

#[test]
fn discarding_one_tab_waits_for_another_tabs_admitted_work() {
    let (mut window, _requests) = open_controlled(true);
    let id = window.window();
    let draft = draft_state(DraftState {
        dirty: true,
        ..Default::default()
    });
    let work = draft_state(DraftState {
        saving: true,
        ..Default::default()
    });
    install_network_tabs(&mut window, &draft, &work);
    window.ask_to_close().key(Keysym::Tab).key(Keysym::Return);
    assert!(window.is_open(id));
    assert_eq!(draft.lock().unwrap().discards, 1);
    assert_eq!(work.lock().unwrap().discards, 0);
    assert!(window.app().shell.leaving.waiting());
    work.lock().unwrap().saving = false;
    window.turn();
    assert!(!window.is_open(id));
}

/// A form whose model keeps its draft whatever happens, as Window Rules does
/// with a rule it could save, Language & Region after a refused save, and
/// Tablet with a tablet attached.
struct KeptDraft;
impl seeddesk_control_ui::Model for KeptDraft {
    fn view(&self) -> seeddesk_control_ui::View {
        seeddesk_control_ui::View {
            title: String::new(),
            rows: vec![seeddesk_control_ui::Row::button("save", "Save", true)],
            notice: None,
        }
    }
    fn action(&mut self, _: seeddesk_control_ui::Action) {}
    fn refresh(&mut self) {}
    fn unsaved(&self) -> Option<seeddesk_control_ui::leaving::UnsavedForm> {
        Some(seeddesk_control_ui::leaving::UnsavedForm {
            what: "the kept draft".into(),
            save: "save".into(),
        })
    }
}

fn kept_draft(id: PageId) -> Box<dyn Page> {
    Box::new(crate::form::FormPage::new(
        Text::new().unwrap(),
        page::entry(id).title,
        Box::new(KeptDraft),
        Box::new(|| {}),
    ))
}

#[test]
fn dont_save_closes_over_every_form_page_draft_at_once() {
    // Every form page is a FormPage: shown, hidden, and as a tab.
    let mut window = crate::test_support::open_page_window(
        900,
        700,
        PageId::WindowRules,
        kept_draft(PageId::WindowRules),
        true,
    );
    let id = window.window();
    for hidden in [PageId::Language, PageId::Tablet] {
        window
            .app_mut()
            .shell
            .install_page(hidden, kept_draft(hidden));
    }
    let clean_tab = draft_state(DraftState::default());
    let tabs = crate::tabbed::Tabbed::new(
        Text::new().unwrap(),
        page::entry(PageId::Network).tabbed(),
        vec![
            Box::new(DraftPage(clean_tab.clone())),
            kept_draft(PageId::Network),
        ],
    );
    window
        .app_mut()
        .shell
        .install_page(PageId::Network, Box::new(tabs));

    window.ask_to_close().key(Keysym::Escape);
    assert!(window.is_open(id));
    assert!(!window.app().shell.leaving.asking());
    window.ask_to_close();
    assert!(window.is_open(id));
    assert!(question(&mut window).message().contains("the kept draft"));

    window.key(Keysym::Tab).key(Keysym::Return);
    assert!(
        !window.is_open(id),
        "Don't save closes Settings instead of asking again"
    );
    finish_closed_window(window);
    assert_eq!(clean_tab.lock().unwrap().discards, 0);
}

#[test]
fn final_close_receipt_waits_for_work_that_became_pending_after_the_answer() {
    for callback in [false, true] {
        let (mut window, _requests) = open_controlled(true);
        let id = window.window();
        let state = draft_state(DraftState::default());
        window
            .app_mut()
            .shell
            .install_page(PageId::Bluetooth, Box::new(DraftPage(state.clone())));
        window.app_mut().shell.leaving.may_close();
        state.lock().unwrap().saving = true;
        let painted = window.painted();
        follow_final_close(&mut window, callback);
        assert!(window.is_open(id));
        assert!(window.app().shell.leaving.waiting());
        assert_eq!(question(&mut window).choices().len(), 1);
        assert!(window.painted() > painted);
        assert_eq!(state.lock().unwrap().prepares, 0);
        state.lock().unwrap().saving = false;
        follow_final_close(&mut window, callback);
        assert!(!window.is_open(id));
        finish_closed_window(window);
        assert_eq!(state.lock().unwrap().closed, 1);
    }
}

fn follow_final_close(window: &mut TestWindow<Settings>, callback: bool) {
    if callback {
        window.desk().handle().insert_idle(|window| {
            Settings::with_page::<DraftPage>(window, PageId::Bluetooth, |_| false);
        });
        window.dispatch();
    } else {
        window.turn();
    }
}

#[test]
fn late_work_after_a_final_close_receipt_shows_a_review_that_cancel_can_withdraw() {
    for callback in [false, true] {
        let (mut window, _requests) = open_controlled(true);
        let id = window.window();
        let state = draft_state(DraftState {
            saving: true,
            ..Default::default()
        });
        window
            .app_mut()
            .shell
            .install_page(PageId::Bluetooth, Box::new(DraftPage(state.clone())));
        window.app_mut().shell.leaving.may_close();
        let painted = window.painted();
        follow_final_close(&mut window, callback);
        assert!(window.is_open(id));
        assert!(window.app().shell.leaving.waiting());
        assert_eq!(question(&mut window).choices().len(), 1);
        assert!(window.painted() > painted);
        {
            let mut state = state.lock().unwrap();
            state.saving = false;
            state.dirty = true;
        }
        let painted = window.painted();
        follow_final_close(&mut window, callback);
        assert!(window.is_open(id));
        assert!(!window.app().shell.leaving.waiting());
        assert_eq!(
            question(&mut window)
                .choices()
                .iter()
                .map(|choice| choice.label.as_str())
                .collect::<Vec<_>>(),
            ["Don't save", "Cancel", "Save"]
        );
        assert!(window.painted() > painted);
        assert_eq!(window.app().shell.selected, PageId::Mouse);
        assert_eq!(state.lock().unwrap().close_cancels, 0);
        window.key(Keysym::Escape);
        assert!(!window.app().shell.leaving.asking());
        assert_eq!(state.lock().unwrap().close_cancels, 1);
        state.lock().unwrap().dirty = false;
        follow_final_close(&mut window, callback);
        assert!(window.is_open(id));
        assert_eq!(state.lock().unwrap().closed, 0);
    }
}

#[test]
fn a_failed_close_save_prefers_the_shown_unsaved_page() {
    let (mut window, requests) = open_controlled(true);
    let id = window.window();
    let hidden = draft_state(DraftState {
        dirty: true,
        ..Default::default()
    });
    let shown = draft_state(DraftState {
        dirty: true,
        ..Default::default()
    });
    window
        .app_mut()
        .shell
        .install_page(PageId::Appearance, Box::new(DraftPage(hidden.clone())));
    window
        .app_mut()
        .shell
        .install_page(PageId::Mouse, Box::new(DraftPage(shown.clone())));
    window.ask_to_close().key(Keysym::Return);
    hidden.lock().unwrap().saving = false;
    shown.lock().unwrap().saving = false;
    window.turn();
    assert!(window.is_open(id));
    assert_eq!(window.app().shell.selected, PageId::Mouse);
    assert_eq!(window.app().shell.focus, shell::Focus::Page);
    assert_eq!(hidden.lock().unwrap().close_cancels, 1);
    assert_eq!(shown.lock().unwrap().close_cancels, 1);
    assert!(shown.lock().unwrap().keyboard);
    assert!(!hidden.lock().unwrap().keyboard);
    assert!(requests.try_recv().is_err());
}

#[test]
fn a_failed_close_save_reveals_the_unsaved_tab_and_gives_it_the_keyboard() {
    for shown in [false, true] {
        for first_dirty in [false, true] {
            let (mut window, requests) = open_controlled(true);
            let id = window.window();
            let first = draft_state(DraftState {
                dirty: first_dirty,
                ..Default::default()
            });
            let second = draft_state(DraftState {
                dirty: true,
                ..Default::default()
            });
            install_network_tabs(&mut window, &first, &second);
            if shown {
                window.app_mut().shell.selected = PageId::Network;
            }
            window.ask_to_close().key(Keysym::Return);
            first.lock().unwrap().saving = false;
            second.lock().unwrap().saving = false;
            window.turn();
            assert!(window.is_open(id));
            assert_eq!(window.app().shell.selected, PageId::Network);
            assert_eq!(window.app().shell.focus, shell::Focus::Page);
            assert_eq!(first.lock().unwrap().keyboard, first_dirty);
            assert_eq!(second.lock().unwrap().keyboard, !first_dirty);
            assert!(requests.try_recv().is_err());
        }
    }
}

#[test]
fn every_open_hidden_page_participates_without_opening_another_service() {
    for outcome in 0..3 {
        let (mut window, requests) = open_controlled(true);
        let id = window.window();
        let state = draft_state(DraftState {
            dirty: true,
            ..Default::default()
        });
        window
            .app_mut()
            .shell
            .install_page(PageId::Keyrings, Box::new(DraftPage(state.clone())));
        window.ask_to_close();
        assert!(question(&mut window)
            .message()
            .contains("the test settings"));
        assert_eq!(window.app_mut().shell.opened().count(), 2);
        window.key(Keysym::Return);
        assert_eq!(state.lock().unwrap().saves, 1);
        window.ask_to_close();
        assert_eq!(state.lock().unwrap().saves, 1);
        if outcome == 1 {
            window.key(Keysym::Escape);
        }
        {
            let mut state = state.lock().unwrap();
            state.saving = false;
            state.dirty = outcome == 2;
        }
        window.turn();
        assert_eq!(window.is_open(id), outcome != 0);
        assert!(requests.try_recv().is_err());
        if outcome == 2 {
            window.ask_to_close().key(Keysym::Tab).key(Keysym::Return);
            assert!(!window.is_open(id));
            assert_eq!(state.lock().unwrap().discards, 1);
        }
    }
}

#[path = "localization_tests.rs"]
mod localization_tests;
#[test]
fn settings_search_composes_through_its_real_routed_host_and_keeps_preedit_out_of_search() {
    let (model, _requests) = App::controlled();
    let mut window = open_window(model, false);
    window.type_text("wall");
    let context = window
        .text_input_context()
        .expect("search is a registered target")
        .clone();
    assert_eq!(context.purpose, seeddesk_ui::composition::Purpose::Search);
    let hits = window.app().shell.hits.clone();
    let serial = window.text_input_serial();
    window
        .text_input_preedit("候補", 0, 6)
        .text_input_done(serial);
    assert_eq!(window.app().shell.search.text(), "wall");
    assert_eq!(
        window.app().shell.hits,
        hits,
        "transient text runs no persistent search callback"
    );
    assert_eq!(window.app().shell.search.preedit().unwrap().text, "候補");
    let serial = window.text_input_serial();
    window.text_input_commit("paper").text_input_done(serial);
    assert_eq!(window.app().shell.search.text(), "wallpaper");
    assert!(window
        .app()
        .shell
        .hits
        .contains(&crate::shell::search::Hit::Page(PageId::Appearance)));
    window.chord(seeddesk_app_window::shell::test::CTRL, Keysym::z);
    assert_eq!(window.app().shell.search.text(), "wall");
    let serial = window.text_input_serial();
    window
        .text_input_preedit("discard", 0, 7)
        .text_input_done(serial);
    window.key(Keysym::Tab);
    assert!(window.app().shell.search.preedit().is_none());
    assert_eq!(window.app().shell.search.text(), "wall");
}

#[track_caller]
fn printers(window: &mut TestWindow<Settings>) -> &mut crate::pages::printers::app::App {
    crate::test_support::page_mut::<crate::pages::printers::PrintersPage>(window, PageId::Printers)
        .app_mut()
}

#[test]
fn unsaved_printer_choices_are_kept_on_close_and_asked_about_only_when_that_fails() {
    use crate::pages::printers::{app::Target, drafts::Keeper, PrintersPage};
    for refused in [false, true] {
        let (model, requests) = App::controlled();
        let mut window = open_window(model, true);
        let id = window.window();
        let directory =
            seeddesk_app_storage::test_support::Directory::new("settings-printer-close");
        let blocker = directory.join("blocked");
        if refused {
            directory.write("blocked", b"not a directory");
        }
        let mut page = crate::pages::printers::app::App::empty(Text::new().unwrap());
        page.keep_with_for_test(Keeper::held_for_test(Some(blocker.join("drafts"))));
        page.activate(Target::AddTab);
        page.name.set("Office");
        window
            .app_mut()
            .shell
            .install_page(PageId::Printers, Box::new(PrintersPage::from_app(page)));
        window.ask_to_close();
        assert!(window.is_open(id));
        assert!(
            window.app().shell.leaving.waiting(),
            "no question while the copy is written"
        );
        assert_eq!(printers(&mut window).run_keeper_for_test(), 1);
        window.turn();
        if !refused {
            assert!(!window.is_open(id));
            finish_closed_window(window);
            continue;
        }
        assert!(window.is_open(id));
        assert_eq!(window.app().shell.selected, PageId::Printers);
        assert!(printers(&mut window).message.contains("could not be kept"));
        window.ask_to_close();
        assert!(question(&mut window)
            .message()
            .contains("the printer choices"));
        window.key(Keysym::Escape);
        assert!(window.is_open(id));
        assert_eq!(printers(&mut window).name.text(), "Office");
        std::fs::remove_file(&blocker).unwrap();
        window.ask_to_close().key(Keysym::Return);
        assert!(window.app().shell.leaving.waiting());
        assert_eq!(printers(&mut window).run_keeper_for_test(), 1);
        window.turn();
        assert!(!window.is_open(id));
        finish_closed_window(window);
        assert!(requests.try_recv().is_err());
    }
}

/// The Settings shell lends its Input to this page just as it does to a
/// production page. No backend or worker timing participates in the test.
struct InputPage {
    fields: [seeddesk_app_widgets::field::Field; 2],
    active: usize,
    text: Text,
    unclaimed: Vec<u32>,
}
impl seeddesk_app_widgets::field_input::Host for InputPage {
    fn text_field(&self) -> Option<seeddesk_app_widgets::field_input::View<'_>> {
        Some(seeddesk_app_widgets::field_input::View {
            field: &self.fields[self.active],
            text: &self.text,
            area: seeddesk_app_drawing::geom::Rect::new(10, 10, 300, 30),
            size: 20.0,
        })
    }
    fn text_field_mut(&mut self) -> Option<&mut seeddesk_app_widgets::field::Field> {
        Some(&mut self.fields[self.active])
    }
}
impl Page for InputPage {
    fn resized(&mut self, _: i32, _: i32) {}
    fn set_scale(&mut self, scale: i32) {
        self.text.set_scale(scale);
    }
    fn poll(
        &mut self,
        input: Option<&mut seeddesk_app_widgets::field_input::Input>,
        now: Instant,
    ) -> bool {
        input.is_some_and(|input| input.poll(self, now))
    }
    fn paint(&mut self, canvas: &mut Canvas) {
        seeddesk_app_widgets::field_input::paint_line(
            canvas,
            &self.text,
            &self.fields[self.active],
            seeddesk_app_drawing::geom::Rect::new(10, 10, 300, 30),
            20.0,
            true,
            0xffffffff,
            0xff123456,
            0xffffffff,
        );
    }
    fn key(
        &mut self,
        input: &mut seeddesk_app_widgets::field_input::Input,
        event: &smithay_client_toolkit::seat::keyboard::KeyEvent,
        modifiers: Modifiers,
    ) -> bool {
        if input.key(
            self,
            event.keysym.raw(),
            event.utf8.as_deref(),
            seeddesk_app_widgets::keys::modifiers(modifiers),
        ) {
            return true;
        }
        self.unclaimed.push(event.keysym.raw());
        false
    }
    fn keyboard_focus(
        &mut self,
        input: &mut seeddesk_app_widgets::field_input::Input,
        focused: bool,
    ) -> bool {
        input.focus(self, focused);
        true
    }
    fn pointer(
        &mut self,
        _: &mut seeddesk_app_widgets::field_input::Input,
        _: &smithay_client_toolkit::seat::pointer::PointerEventKind,
        _: (f64, f64),
        _: Modifiers,
    ) -> bool {
        false
    }
    fn hovered_button_state(&mut self) -> Option<seeddesk_ui::ButtonState> {
        None
    }
    fn inspect(&mut self, _: f64, _: f64) -> Option<serde_json::Value> {
        None
    }
    fn inventory(&mut self, _: u32) -> Option<serde_json::Value> {
        None
    }
    fn as_any_mut(&mut self) -> &mut dyn std::any::Any {
        self
    }
}

#[test]
fn settings_self_routed_pending_input_survives_a_field_switch_without_reinterpretation() {
    let layouts = seeddesk_app_widgets::field_input::test::Layouts::hold();
    let (model, _requests) = App::controlled();
    let mut window = open_window(model, false);
    let line = "word ".repeat(1400);
    let mut first = seeddesk_app_widgets::field::Field::new(line.as_str());
    first.place_caret(2000, false);
    window.with(|settings, desk| {
        settings.shell.install_page(
            PageId::Appearance,
            Box::new(InputPage {
                fields: [first, seeddesk_app_widgets::field::Field::new("short")],
                active: 0,
                text: Text::new().unwrap(),
                unclaimed: Vec::new(),
            }),
        );
        settings.shell.focus_on(shell::Focus::Page, desk.fields());
        settings.shell.keyboard_entered(desk.fields(), true);
    });
    window.key(Keysym::Left).type_text("yz");
    let page = window
        .app_mut()
        .shell
        .page_mut::<InputPage>(PageId::Appearance)
        .unwrap();
    assert_eq!(page.fields[0].text(), line);
    assert_eq!(page.fields[1].text(), "short");
    page.active = 1;
    window.turn();
    let page = window
        .app_mut()
        .shell
        .page_mut::<InputPage>(PageId::Appearance)
        .unwrap();
    assert_eq!(page.fields[0].text(), line);
    assert_eq!(page.fields[1].text(), "shortyz");
    assert_eq!(
        page.unclaimed,
        [Keysym::Left.raw()],
        "the old move goes to host handling once"
    );
    while layouts.step() {}
}

/// The pointer rests on a control while the page is busy, and the work that
/// made it so ends under it: the pointer looks like what is under it now,
/// with no move of its own.
#[test]
fn a_resting_pointer_shows_the_control_that_becomes_usable_under_it() {
    let (model, _requests) = App::controlled();
    let mut window = open_window(model, false);
    let offered = (0..700)
        .step_by(20)
        .flat_map(|y| (300..900).step_by(20).map(move |x| (x, y)))
        .find(|(x, y)| {
            window.move_to(f64::from(*x), f64::from(*y));
            // Only a control the page's busyness takes away, not its tabs.
            let usable = window.cursor();
            app(&mut window).busy = true;
            window.move_to(f64::from(*x), f64::from(*y));
            let taken = window.cursor();
            app(&mut window).busy = false;
            usable != taken
        })
        .expect("the page has a control its busyness switches off");
    app(&mut window).busy = true;
    window.move_to(f64::from(offered.0), f64::from(offered.1));
    let taken = window.cursor();
    app(&mut window).busy = false;
    window.turn();
    assert_ne!(window.cursor(), taken, "the hand is back without a move");
}
