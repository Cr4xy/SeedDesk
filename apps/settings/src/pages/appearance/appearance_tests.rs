//! Actual Appearance Control paint and admitted Apply completion. The guest
//! keeps the installed launcher, toolkit readers, PAM and scanout witnesses.

use super::*;
use crate::pages::appearance::{geom::Rect, layout, paint};
use crate::test_support::keep_rendered;
use seeddesk_app_drawing::{canvas::Canvas, text::Align};
use seeddesk_app_storage::test_support::Directory;
use seeddesk_app_ui::inventory::{Value, WorkState};
use seeddesk_app_widgets::theme;
use seeddesk_settings_ui::test_support::{
    inspect::inventory_by_id as inventory_node, rect_centre, CTRL, PLAIN,
};

struct Reset;

impl Drop for Reset {
    fn drop(&mut self) {
        appearance::adopt(Snapshot::default());
        appearance::settle_targets(None);
        repository::adopt_available(Arc::new(AvailableThemes::default()));
    }
}

fn model(preferences: Preferences, width: i32, height: i32) -> App {
    let snapshot = Snapshot {
        preferences,
        ..Snapshot::default()
    };
    appearance::adopt(snapshot.clone());
    appearance::settle_targets(None);
    let mut app = App::model(
        Text::new().unwrap(),
        Text::monospace().unwrap(),
        snapshot,
        None,
    );
    app.page = Page::Background;
    app.resized(width, height);
    app
}

fn serif() -> Preferences {
    Preferences {
        interface_font: InterfaceFont::Serif,
        monospace_font: MonospaceFont::Bold,
        text_size: TextSize::from_percent(130),
        ..Preferences::default()
    }
}

fn draw(app: &mut App) -> Vec<u8> {
    keep_rendered(app.width, app.height, 1, |canvas| paint::frame(canvas, app)).bytes
}

#[track_caller]
fn catalogue_entries(
    entries: &[(&str, String)],
) -> std::sync::Arc<appearance::theme::repository::AvailableThemes> {
    use appearance::theme::repository::{
        AvailableThemes, RepositoryTheme, RepositoryThemes, CATALOGUE_SCHEMA,
    };
    let installed = RepositoryThemes {
        schema: CATALOGUE_SCHEMA,
        themes: entries
            .iter()
            .map(|(id, label)| {
                let mut theme = appearance::theme::Theme::original();
                theme.name = (*id).into();
                theme.label.clone_from(label);
                assert_eq!(theme.validate(), Ok(()));
                RepositoryTheme {
                    request: None,
                    repository: "example-assets-with-a-long-source-name".into(),
                    id: (*id).into(),
                    commit: "a".repeat(40),
                    theme,
                }
            })
            .collect(),
    };
    std::sync::Arc::new(AvailableThemes::of(&installed, None))
}

fn catalogue(ids: &[&str]) -> std::sync::Arc<appearance::theme::repository::AvailableThemes> {
    let entries: Vec<_> = ids
        .iter()
        .map(|id| (*id, format!("A long descriptive theme title for {id}")))
        .collect();
    catalogue_entries(&entries)
}

#[track_caller]
fn send_started(
    answer: mpsc::Sender<Started>,
    live: Option<Result<appearance::Client, String>>,
    catalogue: Option<Result<CatalogueClient, String>>,
) {
    answer
        .send(Started { live, catalogue })
        .unwrap_or_else(|_| panic!("the open page owns the bootstrap receiver"));
}

#[track_caller]
fn fail_query(app: &mut App, requests: &mpsc::Receiver<TestRequest>) {
    let (operation, reply) = requests.try_recv().unwrap();
    assert!(matches!(operation, Operation::Query));
    reply
        .send(Err(Failure::External(
            "The desktop is not answering.".into(),
        )))
        .unwrap();
    assert!(app.poll());
}

#[test]
fn live_catalogue_actions_and_focus_keep_their_references_when_entries_move_or_disappear() {
    let _reset = Reset;
    let mut app = model(serif(), 420, 480);
    app.page = Page::Themes;
    let name = "repository:example-assets-with-a-long-source-name:paper";
    app.adopt_catalogue(catalogue(&["paper", "warm"]));
    let action = Action::theme(name);
    app.activate(action);
    app.focus = Some(action);
    app.pressed = Some(action);
    app.adopt_catalogue(catalogue(&["before", "paper", "warm"]));
    assert_eq!(app.focus, Some(action));
    assert_eq!(app.pressed, Some(action));
    assert_eq!(app.draft.theme.as_str(), name);
    assert_eq!(app.selected(action), Some(true));
    app.adopt_catalogue(catalogue(&["before", "warm"]));
    assert_eq!(app.focus, None);
    assert_eq!(app.pressed, None);
    assert_eq!(
        app.draft.theme.as_str(),
        name,
        "unavailable selection is retained"
    );
    assert!(app
        .unavailable_theme()
        .unwrap()
        .contains("Original is shown"));
    assert_eq!(appearance::theme::current().name, "original");
    app.activate(action);
    assert_eq!(
        app.draft.theme.as_str(),
        name,
        "a stale action cannot select its old neighbour"
    );
    app.adopt_catalogue(catalogue(&["paper", "warm"]));
    assert!(app.unavailable_theme().is_none());
    assert_eq!(
        appearance::theme::current().name,
        name,
        "the saved selection recovers"
    );
}

fn pointer_over_text_size(app: &App) -> (f64, f64) {
    let layout = layout::compute(app);
    let field = layout
        .controls
        .iter()
        .find(|c| c.action == Action::TextSize)
        .expect("visible size field");
    rect_centre(app.text_size_layout(field.area).content)
}

#[test]
fn zooming_over_the_number_field_keeps_the_next_wheel_step_on_it() {
    let _reset = Reset;
    // A longer list must not multiply the movement of the field.
    for width in [420, 720, 900] {
        let mut app = model(
            Preferences {
                text_size: TextSize::from_percent(120),
                ..Preferences::default()
            },
            width,
            1400,
        );
        app.page = Page::Colors;
        let extent = layout::compute(&app).extent;
        app.resized(width, app.height + extent.furthest() as i32);
        let (x, y) = pointer_over_text_size(&app);
        for (notches, percent) in [(-1, 125), (2, 115), (-1, 120)] {
            assert!(app.wheel_at(x, y, Wheel::notches(notches)));
            assert_eq!(app.draft.text_size, TextSize::from_percent(percent));
            assert_eq!(
                layout::compute(&app).hit(x, y),
                Some(Action::TextSize),
                "{width} px at {percent}%"
            );
            assert_eq!(app.scroll.offset(), 0);
        }
    }
}

#[test]
fn changing_size_keeps_the_number_under_the_wheel_and_the_sample_in_view() {
    let _reset = Reset;
    let mut app = model(
        Preferences {
            text_size: TextSize::from_percent(95),
            ..Preferences::default()
        },
        900,
        700,
    );
    app.page = Page::Colors;
    let (x, y) = pointer_over_text_size(&app);
    for (notches, percent) in [(-1, 100), (1, 95)] {
        assert!(app.wheel_at(x, y, Wheel::notches(notches)));
        assert_eq!(app.draft.text_size, TextSize::from_percent(percent));
        let after = layout::compute(&app);
        assert_eq!(after.hit(x, y), Some(Action::TextSize));
        assert!(
            after.preview.intersect(after.body).height
                >= layout::PREVIEW_TOP_INSET + crate::pages::appearance::theme::row_height()
        );
        assert_eq!(app.scroll.offset(), 0);
    }
}

#[test]
fn a_long_catalogue_shows_every_theme_as_a_card_the_keys_bring_into_view() {
    let _reset = Reset;
    let mut app = model(serif(), 900, 660);
    app.page = Page::Themes;
    app.adopt_catalogue(catalogue(&[
        "alpha", "beta", "gamma", "paper", "warm", "winter",
    ]));
    let first = Action::theme("original");
    let last = Action::theme("repository:example-assets-with-a-long-source-name:winter");
    let click = |app: &mut App, action: Action| {
        let layout = layout::compute(app);
        let area = layout
            .controls
            .iter()
            .find(|c| c.action == action)
            .unwrap()
            .shown;
        let (x, y) = rect_centre(area);
        assert_eq!(layout.hit(x, y), Some(action));
        app.press(x, y);
        app.release(x, y);
    };
    let cards: Vec<_> = layout::command_controls(&app)
        .into_iter()
        .filter(|control| matches!(control.action, Action::Theme(_)))
        .collect();
    assert_eq!(
        cards.iter().map(|card| card.action).collect::<Vec<_>>(),
        Group::Theme.answers(&app.themes),
        "the catalogue, in its own order"
    );
    for card in &cards {
        assert_eq!(
            (card.area.width, card.area.height),
            (cards[0].area.width, cards[0].area.height),
            "every card is as large as the others"
        );
    }
    app.focus = Some(first);
    app.key(Key::Field(TextFieldKey::End), PLAIN, None);
    assert_eq!(app.focus, Some(last));
    assert_eq!(app.selected(last), Some(true));
    assert!(app.scroll.offset() > 0, "the last card was under the fold");
    assert_eq!(named(&app, last).shown, named(&app, last).area);
    app.key(Key::Field(TextFieldKey::Home), PLAIN, None);
    click(&mut app, first);
    assert!(app.draft.theme.is_original());
    for shipped in appearance::theme::SHIPPED {
        app.activate(Action::theme(shipped.name));
        assert!(!controls(&app).contains(&Action::ThemePermissions));
        app.activate(Action::ThemePermissions);
        assert!(app.review_theme.is_none());
    }
    // An installed theme with the same local id keeps its own review button.
    let reference = "repository:example-assets-with-a-long-source-name:sailcloth";
    let mut themes = catalogue(&["sailcloth"]);
    let entry = std::sync::Arc::make_mut(&mut themes)
        .themes
        .iter_mut()
        .find(|entry| entry.reference == reference)
        .unwrap();
    entry.request = Some(appearance::theme::repository::RequestedAccess {
        source_sha256: "b".repeat(64),
        read_pointer: true,
        deform_windows: true,
        read_screen: false,
        run_module: false,
        draw_overlay: false,
        react_to_windows: false,
        link_controls: false,
    });
    app.adopt_catalogue(themes);
    app.activate(Action::theme(reference));
    app.scroll_by(isize::MIN / 1000);
    draw(&mut app);
    click(&mut app, Action::ThemePermissions);
    assert_eq!(app.review_theme.take().as_deref(), Some(reference));
    assert!(app.apply_expected.is_none());
}

#[test]
fn repository_theme_choices_wrap_scroll_and_paint_at_large_text_in_a_small_window() {
    let _reset = Reset;
    let mut app = model(serif(), 420, 480);
    app.page = Page::Themes;
    app.adopt_catalogue(catalogue(&[
        "alpha", "beta", "gamma", "paper", "warm", "winter",
    ]));
    app.focus = Some(Action::theme("original"));
    app.key(
        Key::Field(seeddesk_ui::TextFieldKey::End),
        seeddesk_ui::TextFieldModifiers::default(),
        None,
    );
    let action = Action::theme("repository:example-assets-with-a-long-source-name:winter");
    assert_eq!(app.focus, Some(action));
    assert_eq!(
        app.draft.theme.as_str(),
        "repository:example-assets-with-a-long-source-name:winter"
    );
    let layout = layout::compute(&app);
    let control = layout
        .controls
        .iter()
        .find(|control| control.action == action)
        .expect("keyboard choice scrolls into view");
    assert!(
        control.area.width >= 300,
        "long theme/source text has the whole row"
    );
    assert!(control.area.y >= layout.body.y && control.area.bottom() <= layout.body.bottom());
    assert!(control.label.contains("from example-assets"));
    assert_eq!(
        layout.hit(
            f64::from(control.area.x + 10),
            f64::from(control.area.centre_y())
        ),
        Some(action)
    );
    let pixels = draw(&mut app);
    let unchosen: Vec<_> = layout
        .controls
        .iter()
        .filter(|control| {
            matches!(control.action, Action::Theme(_))
                && app.selected(control.action) == Some(false)
        })
        .take(2)
        .collect();
    assert_eq!(unchosen.len(), 2);
    assert_ne!(crop(&pixels, app.width, unchosen[0].area), crop(&pixels, app.width, unchosen[1].area),
        "different long theme titles must stay visually distinguishable, even with the same palette and source");
    assert!(
        crop(&pixels, app.width, control.area)
            .as_chunks::<4>()
            .0
            .iter()
            .any(|pixel| pixel != &pixels[..4]),
        "the actual themed choice paints content"
    );
    let swatches = app.theme_samples();
    let _ = layout::compute(&app);
    let _ = draw(&mut app);
    assert!(
        std::rc::Rc::ptr_eq(&swatches, &app.theme_samples()),
        "drawing and hit testing reuse cached swatches"
    );
}

fn crop(pixels: &[u8], width: i32, area: Rect) -> Vec<u8> {
    (area.y..area.bottom())
        .flat_map(|y| {
            let start = ((y * width + area.x) * 4) as usize;
            pixels[start..start + area.width as usize * 4]
                .iter()
                .copied()
        })
        .collect()
}

fn literal(app: &App, area: Rect, text: &str, mono: bool, ground: u32, size: f32) -> Vec<u8> {
    let mut pixels = vec![0; (app.width * app.height * 4) as usize];
    let mut canvas = Canvas::new(&mut pixels, app.width, app.height, 1);
    canvas.clear(ground);
    let font = if mono { &app.mono_text } else { &app.text };
    font.draw_in(
        &mut canvas,
        area.inset_xy(6, 0),
        Align::Left,
        text,
        size,
        theme::role_text(),
    );
    crop(&pixels, app.width, area)
}

#[test]
fn actual_preview_glyphs_reject_blank_stale_and_wrong_typography() {
    let _reset = Reset;
    for preferences in [Preferences::default(), serif()] {
        let mut app = model(preferences.clone(), 900, 1400);
        app.page = Page::Colors;
        let layout = layout::compute(&app);
        assert!(layout.preview.bottom() <= layout.body.bottom());
        let pixels = draw(&mut app);
        let height = crate::pages::appearance::theme::row_height();
        let size = theme::text_size();
        for (index, text, mono, ground) in [
            (0, "Ordinary interface text", false, theme::role_chrome()),
            (
                1,
                "A-long-filename-with-important-details — 2026.txt",
                false,
                theme::row_selected(),
            ),
            (
                5,
                "Monospace: 0123456789 · source_code.txt",
                true,
                theme::role_chrome(),
            ),
        ] {
            let row = Rect::new(
                layout.preview.x + 10,
                layout.preview.y + 8 + height * index,
                layout.preview.width - 20,
                height,
            );
            let actual = crop(&pixels, app.width, row);
            let expected = literal(&app, row, text, mono, ground, size);
            assert_eq!(actual, expected, "the actual preview drew the wrong {text}");
            assert_ne!(
                actual,
                ground.to_le_bytes().repeat(actual.len() / 4),
                "a blank background cannot pass as typography"
            );

            // Substitute the previous font and size at the *same geometry*.
            // Model state, changed height and a matching background cannot
            // make an old or wrong-font glyph image satisfy this oracle.
            appearance::adopt(Snapshot {
                preferences: if preferences == Preferences::default() {
                    serif()
                } else {
                    Preferences::default()
                },
                ..Snapshot::default()
            });
            let wrong = literal(&app, row, text, mono, ground, theme::text_size());
            assert_ne!(actual, wrong, "the glyph oracle accepted stale typography");
            appearance::adopt(app.saved.clone());
        }
        let button = layout
            .controls
            .iter()
            .find(|control| control.action == Action::PreviewButton)
            .unwrap()
            .area;
        let (x, y) = rect_centre(button);
        assert_eq!(layout.hit(x, y), Some(Action::PreviewButton));
        app.press(x, y);
        app.release(x, y);
        assert_eq!(
            app.preview_clicks, 1,
            "the painted control did not take its release"
        );
        assert_ne!(
            crop(&draw(&mut app), app.width, button),
            crop(&pixels, app.width, button)
        );
    }
}

#[test]
fn actual_preview_clips_before_the_apply_footer_at_the_opening_size() {
    let _reset = Reset;
    for preferences in [Preferences::default(), serif()] {
        let mut app = model(preferences, 900, 700);
        app.page = Page::Colors;
        let layout = layout::compute(&app);
        let apply = layout
            .controls
            .iter()
            .find(|control| control.action == Action::Apply)
            .unwrap();
        assert!(
            layout.preview.intersect(layout.body).height
                >= 8 + crate::pages::appearance::theme::row_height(),
            "the first sample must remain readable as the theme catalogue grows"
        );
        assert!(
            layout.preview.bottom() > layout.body.bottom(),
            "exercise a genuinely clipped preview"
        );
        let gap = Rect::new(
            layout.body.x,
            layout.body.bottom(),
            layout.body.width,
            apply.area.y - layout.body.bottom(),
        );
        assert!(gap.height > 0);
        let pixels = draw(&mut app);
        let expected = crate::theme::role_background()
            .to_le_bytes()
            .repeat((gap.width * gap.height) as usize);
        assert_eq!(
            crop(&pixels, app.width, gap),
            expected,
            "preview paint escaped into the footer"
        );
        let mut spilled = pixels.clone();
        Canvas::new(&mut spilled, app.width, app.height, 1)
            .fill(layout.preview, theme::role_chrome());
        assert_ne!(
            crop(&spilled, app.width, gap),
            expected,
            "the oracle missed an unclipped preview"
        );

        // Below the clipped preview the Apply button is drawn whole: exactly
        // the shared button on its own, compared inside its rounded corners.
        let mut alone = vec![0; (app.width * app.height * 4) as usize];
        {
            let mut canvas = Canvas::new(&mut alone, app.width, app.height, 1);
            canvas.clear(crate::theme::role_background());
            seeddesk_app_widgets::controls::button(
                &mut canvas,
                &app.text,
                apply.area,
                &apply.label,
                &seeddesk_app_widgets::controls::ButtonStyle {
                    label_size: theme::text_size(),
                    ..seeddesk_app_widgets::controls::ButtonStyle::standard(
                        seeddesk_app_widgets::controls::Look::Primary,
                    )
                },
                seeddesk_ui::ButtonState::Idle,
            );
        }
        let inside = apply.area.inset_xy(theme::role_radius(), 0);
        assert_eq!(
            crop(&pixels, app.width, inside),
            crop(&alone, app.width, inside)
        );
    }
}

fn deliver(app: &mut App, reply: Result<Reply, String>) {
    let (sender, receiver) = mpsc::sync_channel(1);
    app.response = Some(receiver);
    app.busy = true;
    sender.send(reply.map_err(Failure::External)).unwrap();
    assert!(app.poll());
}

#[test]
fn apply_work_waits_for_its_own_exact_reply_and_survives_later_observation() {
    let _reset = Reset;
    let mut app = model(Preferences::default(), 900, 1400);
    app.draft = serif();
    let before = app.saved.clone();
    let wanted = app.draft.clone();
    assert!(app.begin_apply(before.revision, wanted.clone()));
    let work = app.apply_work().unwrap();
    assert_eq!(work.state, WorkState::Pending);
    assert!(
        !app.begin_apply(before.revision, Preferences::default()),
        "Apply may be dispatched once"
    );
    let (sender, receiver) = mpsc::sync_channel(1);
    app.response = Some(receiver);
    app.busy = true;
    assert!(!app.poll(), "a held service reply cannot finish Apply");
    assert_eq!(app.saved, before);
    assert_eq!(app.apply_work(), Some(work.clone()));
    let saved = Snapshot {
        revision: before.revision + 1,
        preferences: wanted,
        ..before
    };
    sender
        .send(Ok(Reply::Saved {
            snapshot: saved.clone(),
        }))
        .unwrap();
    assert!(app.poll());
    assert_eq!(app.saved, saved);
    assert_eq!(app.apply_work().unwrap().identity, work.identity);
    assert_eq!(app.apply_work().unwrap().state, WorkState::Succeeded);
    let terminal = app.apply_work();
    deliver(
        &mut app,
        Ok(Reply::Current {
            snapshot: saved,
            outputs: Vec::new(),
            warnings: Vec::new(),
        }),
    );
    assert_eq!(
        app.apply_work(),
        terminal,
        "read-only refresh must retain the terminal receipt"
    );
    assert!(app.begin_apply(app.saved.revision, Preferences::default()));
    assert_ne!(app.apply_work().unwrap().identity, work.identity);
}

#[test]
fn stale_wrong_and_disconnected_apply_answers_fail_without_replacing_the_saved_draft() {
    let _reset = Reset;
    for fault in ["revision", "preferences", "schema", "query", "disconnected"] {
        let mut app = model(Preferences::default(), 900, 1400);
        app.draft = serif();
        let before = app.saved.clone();
        let wanted = app.draft.clone();
        assert!(app.begin_apply(before.revision, wanted.clone()));
        if fault == "disconnected" {
            let (sender, receiver) = mpsc::sync_channel(1);
            app.response = Some(receiver);
            app.busy = true;
            drop(sender);
            assert!(app.poll());
        } else {
            let snapshot = Snapshot {
                schema: if fault == "schema" { 2 } else { before.schema },
                revision: before.revision + u64::from(fault != "revision"),
                preferences: if fault == "preferences" {
                    Preferences::default()
                } else {
                    wanted.clone()
                },
                theme: None,
            };
            let reply = if fault == "query" {
                Reply::Current {
                    snapshot,
                    outputs: Vec::new(),
                    warnings: Vec::new(),
                }
            } else {
                Reply::Saved { snapshot }
            };
            deliver(&mut app, Ok(reply));
        }
        assert_eq!(app.saved, before, "{fault} changed saved choices");
        assert_eq!(app.draft, wanted, "{fault} destroyed the local choices");
        assert_eq!(
            app.apply_work().unwrap().state,
            WorkState::Failed,
            "{fault}"
        );
        assert!(!app.busy);
        assert!(app.notice.is_trouble());
    }
}

#[test]
fn inventory_reports_the_pending_apply_and_exact_public_draft_without_paths() {
    let _reset = Reset;
    let mut app = model(Preferences::default(), 900, 1400);
    app.draft = serif();
    assert!(app.begin_apply(0, app.draft.clone()));
    let inventory = crate::pages::appearance::inspect::inventory(&app, 192);
    assert!(inventory.nodes_complete);
    let root = inventory_node(&inventory, "appearance-window");
    assert_eq!(root.value, Some(Value::scope(None, app.apply_work())));
    let preview = inventory_node(&inventory, "appearance-preview");
    assert_eq!(
        preview.value,
        Some(Value::resource(
            "appearance.preferences",
            &serde_json::to_string(&app.draft).unwrap(),
            "0"
        ))
    );
    let apply = inventory_node(&inventory, "appearance-apply");
    assert_eq!(apply.value, preview.value);
    app.draft.background = Background::Image {
        asset: "/private/chosen-picture.png".into(),
        placement: Placement::Fill,
        position: [500; 2],
        backing: [0; 3],
    };
    let rejected = crate::pages::appearance::inspect::inventory(&app, 192);
    assert!(!serde_json::to_string(&rejected)
        .unwrap()
        .contains("/private/chosen-picture.png"));
    let unknown = Some(Value::resource("", "", ""));
    assert_eq!(
        inventory_node(&rejected, "appearance-preview").value,
        unknown
    );
    app.draft.background = Background::BuiltIn;
    app.draft
        .outputs
        .insert("/private/output-name".into(), Background::BuiltIn);
    let rejected = crate::pages::appearance::inspect::inventory(&app, 192);
    assert_eq!(
        inventory_node(&rejected, "appearance-preview").value,
        unknown
    );
    app.draft.outputs.clear();
    app.page = Page::Colors;
    app.resized(900, 700);
    assert!(
        crate::pages::appearance::inspect::inventory(&app, 192)
            .nodes
            .iter()
            .any(
                |node| node.control_id.as_deref() == Some("appearance-preview")
                    && node.value
                        == Some(Value::resource(
                            "appearance.preferences",
                            &serde_json::to_string(&app.draft).unwrap(),
                            "0"
                        ))
            ),
        "the clipped preview must still expose the exact draft beside Apply"
    );
    // Match the installed imported-picture viewport, including its title-bar
    // deduction. The scrollable preview has no visible pixels here.
    let mut imported = model(Preferences::default(), 900, 670);
    let asset = "0123456789abcdef0123456789abcdef".to_owned();
    imported.preview_asset = Some(Preview::Personal(asset.clone()));
    deliver(
        &mut imported,
        Ok(Reply::Imported {
            asset: asset.clone(),
            width: 800,
            height: 600,
        }),
    );
    assert!(
        matches!(&imported.draft.background, Background::Image { asset: actual, .. } if actual == &asset)
    );
    assert_eq!(
        imported.saved,
        Snapshot::default(),
        "Import is only a draft"
    );
    let layout = layout::compute(&imported);
    assert!(layout.preview.intersect(layout.body).is_empty());
    let inventory = crate::pages::appearance::inspect::inventory(&imported, 192);
    assert!(inventory.nodes_complete);
    assert!(!inventory.nodes.iter().any(|node| node.role == "preview"));
    let apply = inventory_node(&inventory, "appearance-apply");
    assert_eq!(apply.role, "button");
    assert_eq!(
        apply.value,
        Some(Value::resource(
            "appearance.preferences",
            &serde_json::to_string(&imported.draft).unwrap(),
            "0"
        ))
    );
    imported.draft.background = Background::Image {
        asset: "/private/image.png".into(),
        placement: Placement::Fill,
        position: [500; 2],
        backing: [0; 3],
    };
    let refused = crate::pages::appearance::inspect::inventory(&imported, 192);
    assert!(!serde_json::to_string(&refused)
        .unwrap()
        .contains("/private/image.png"));
    assert_eq!(inventory_node(&refused, "appearance-apply").value, unknown);
}

#[test]
fn a_read_whose_answer_is_gone_names_no_save_and_an_apply_does() {
    let _reset = Reset;
    for (applying, shown) in [
        (false, crate::localization::APPEARANCE_ANSWER_GONE),
        (true, crate::localization::APPEARANCE_UNCONFIRMED),
    ] {
        let mut app = model(Preferences::default(), 960, 720);
        if applying {
            assert!(app.begin_apply(app.saved.revision, serif()));
        }
        deliver(
            &mut app,
            Ok(Reply::Unavailable {
                reason: appearance::service::REPLACED.into(),
            }),
        );
        assert_eq!(app.notice.text(), shown);
    }
}

#[test]
fn a_completed_query_retires_its_poll_job() {
    let _reset = Reset;
    let mut app = model(Preferences::default(), 960, 720);
    deliver(&mut app, Ok(Reply::Pending { job: 42 }));
    assert_eq!(app.job, Some(42));
    deliver(
        &mut app,
        Ok(Reply::Current {
            snapshot: Snapshot::default(),
            outputs: Vec::new(),
            warnings: Vec::new(),
        }),
    );
    assert!(app.job.is_none());
    assert!(!app.busy);
    assert!(app.response.is_none());
}

fn repository_catalogue() -> std::sync::Arc<appearance::theme::repository::AvailableThemes> {
    catalogue_entries(&[("dusk", "Dusk".into())])
}

/// Apply on a repository theme applies it at once, as it applies a shipped
/// one: a theme declares no accessibility rules it skips, so there is
/// nothing to ask the person first, and their own settings hold under it.
#[test]
fn a_repository_theme_is_applied_at_once() {
    let _reset = Reset;
    let mut app = model(Preferences::default(), 900, 900);
    app.page = Page::Themes;
    app.adopt_catalogue(repository_catalogue());
    let name = "repository:example-assets-with-a-long-source-name:dusk";
    app.activate(Action::theme(name));
    app.activate(Action::Apply);
    let (_, sent) = app.apply_expected.clone().expect("Apply applies the theme");
    assert_eq!(sent.theme.as_str(), name);
}

/// A home of the test's own, retiring workers before removing its directory.
struct Home(Directory);

impl Home {
    fn new() -> Self {
        Self(Directory::new("appearance-bootstrap"))
    }

    /// The clients a bootstrap makes, made as its worker makes them: on a
    /// thread of their own, whose adopted appearance is not this one's.
    fn clients(&self, preferences: Option<Preferences>) -> (appearance::Client, CatalogueClient) {
        let store = appearance::Store::new(self.0.join("appearance"));
        store.prepare().unwrap();
        if let Some(preferences) = preferences {
            store.commit(0, preferences).unwrap();
        }
        let home = self.0.path.clone();
        std::thread::spawn(move || {
            (
                appearance::Client::new(store).unwrap(),
                CatalogueClient::new(home).unwrap(),
            )
        })
        .join()
        .unwrap()
    }
}

impl Drop for Home {
    fn drop(&mut self) {
        seeddesk_app_storage::owned_work::finish_retirements_for_test();
    }
}

fn answer_query(app: &mut App, requests: &mpsc::Receiver<TestRequest>, saved: Snapshot) {
    let (operation, reply) = requests.try_recv().expect("the page asked the desktop");
    assert!(matches!(operation, Operation::Query), "{operation:?}");
    reply
        .send(Ok(Reply::Current {
            snapshot: saved,
            outputs: Vec::new(),
            warnings: Vec::new(),
        }))
        .unwrap();
    assert!(app.poll());
}

fn controls(app: &App) -> Vec<Action> {
    layout::compute(app)
        .controls
        .iter()
        .map(|control| control.action)
        .collect()
}

#[test]
fn an_opening_page_takes_no_edits_and_asks_nothing_until_its_clients_are_made() {
    let _reset = Reset;
    appearance::adopt(Snapshot::default());
    let home = Home::new();
    let (mut app, bootstraps, requests) = App::opening(None);
    app.resized(900, 700);
    let ((live, catalogue), answer) = bootstraps.try_recv().unwrap();
    assert!(live && catalogue, "one bootstrap makes both clients");
    assert!(app.busy, "the page shows it is preparing");
    let _ = draw(&mut app);
    app.activate(Action::Page(Page::Colors));
    assert_eq!(app.page, Page::Colors, "navigation remains usable");
    assert!(!app.authoritative);
    assert!(matches!(app.preclose(), crate::page::Preclose::Clean));
    app.activate(Action::Apply);
    app.activate(Action::theme("original"));
    assert!(!app.poll(), "nothing arrived");
    assert!(
        requests.try_recv().is_err(),
        "neither Apply nor the first Query runs before the clients are adopted"
    );
    assert!(!controls(&app).contains(&Action::Retry));

    let (client, catalogue) = home.clients(Some(serif()));
    let saved = client.snapshot().clone();
    send_started(answer, Some(Ok(client)), Some(Ok(catalogue)));
    assert!(app.poll());
    assert_eq!(app.saved, saved);
    assert_eq!(app.draft, serif());
    assert!(app.authoritative);
    assert_eq!(
        appearance::current().preferences.text_size,
        serif().text_size,
        "the window's own appearance takes what the worker read"
    );
    assert!(
        app.settle_until.is_some(),
        "changed typography settles the page's targets"
    );
    assert!(app.busy, "the desktop's answer is still awaited");
    answer_query(&mut app, &requests, saved.clone());
    assert!(!app.busy);
    assert!(!app.notice.is_trouble());
    assert!(!controls(&app).contains(&Action::Retry));
    assert!(bootstraps.try_recv().is_err(), "one bootstrap per page");
}

#[test]
fn a_client_that_could_not_be_made_stays_reported_and_retry_makes_only_it() {
    let _reset = Reset;
    let home = Home::new();
    let (mut app, bootstraps, requests) = App::opening(None);
    app.resized(900, 700);
    let (_, answer) = bootstraps.try_recv().unwrap();
    let (client, _catalogue) = home.clients(None);
    let saved = client.snapshot().clone();
    send_started(
        answer,
        Some(Ok(client)),
        Some(Err("The theme list could not be watched.".into())),
    );
    assert!(app.poll());
    answer_query(&mut app, &requests, saved);
    assert_eq!(
        app.catalogue_error.as_deref(),
        Some("The theme list could not be watched."),
        "a catalogue that could not be made is not an empty one"
    );
    assert!(
        app.notice.is_trouble(),
        "the desktop's answer does not take back the failure"
    );
    assert!(app.can_retry());
    assert!(controls(&app).contains(&Action::Retry));
    let live = app.live.as_ref().map(std::ptr::from_ref).unwrap();

    app.activate(Action::Retry);
    let ((live_again, catalogue_again), answer) = bootstraps.try_recv().unwrap();
    assert!(!live_again && catalogue_again, "only the missing client");
    assert!(
        requests.try_recv().is_err(),
        "saved choices are already known"
    );
    assert!(!app.can_retry(), "one bootstrap at a time");
    let (_, catalogue) = home.clients(None);
    send_started(answer, None, Some(Ok(catalogue)));
    assert!(app.poll());
    assert_eq!(
        app.live.as_ref().map(std::ptr::from_ref),
        Some(live),
        "the client already made is kept"
    );
    assert!(app.catalogue.is_some());
    assert!(app.catalogue_error.is_none());
    assert!(app.bootstrap_failure.is_none());
    assert!(!app.notice.is_trouble(), "the mended failure is taken back");
    assert!(!controls(&app).contains(&Action::Retry));
}

#[test]
fn a_stopped_bootstrap_still_asks_the_desktop_and_nothing_is_applied_unread() {
    let _reset = Reset;
    let (mut app, bootstraps, requests) = App::opening(None);
    let (_, answer) = bootstraps.try_recv().unwrap();
    drop(answer);
    assert!(app.poll());
    assert!(app.bootstrap_failure.is_some());
    assert!(app.live.is_none() && app.catalogue.is_none());
    fail_query(&mut app, &requests);
    assert!(!app.authoritative);
    let before = app.draft.clone();
    app.activate(Action::Font);
    app.activate(Action::TextSize);
    assert_eq!(
        app.draft, before,
        "failed reads never enable placeholder edits"
    );
    assert!(!app.action_enabled(Action::Apply));
    assert!(app.action_enabled(Action::Retry));
    assert!(app.action_enabled(Action::Page(Page::Colors)));
    app.resized(900, 700);
    let inventory = crate::pages::appearance::inspect::inventory(&app, 192);
    let apply = inventory_node(&inventory, "appearance-apply");
    let retry = inventory_node(&inventory, "appearance-retry");
    assert!(!apply.interaction.enabled);
    assert!(retry.interaction.enabled);
    app.focus = Some(Action::Retry);
    assert!(app.key(Key::Enter, PLAIN, None));
    let ((live, catalogue), _answer) = bootstraps.try_recv().unwrap();
    assert!(
        live && catalogue,
        "keyboard Retry starts only one bootstrap"
    );
    let (operation, _reply) = requests.try_recv().unwrap();
    assert!(matches!(operation, Operation::Query));
    assert!(bootstraps.try_recv().is_err());
    app.draft = serif();
    app.save_preferences();
    app.request(Operation::Apply {
        expected: 0,
        preferences: serif(),
    });
    assert!(
        requests.try_recv().is_err(),
        "Apply cannot send an unread placeholder"
    );
}

#[test]
fn a_picture_not_yet_sent_is_unsaved_until_save_sends_it_once_after_the_desktop_answers() {
    let _reset = Reset;
    let home = Home::new();
    let picture = "/pictures/sea.png".to_owned();

    let (mut app, bootstraps, requests) = App::opening(Some(picture.clone()));
    assert!(matches!(app.preclose(), crate::page::Preclose::Unsaved(_)));
    app.discard_preferences();
    assert!(matches!(app.preclose(), crate::page::Preclose::Clean));
    let (_, answer) = bootstraps.try_recv().unwrap();
    let (client, catalogue) = home.clients(None);
    let saved = client.snapshot().clone();
    send_started(answer, Some(Ok(client)), Some(Ok(catalogue)));
    assert!(app.poll());
    answer_query(&mut app, &requests, saved.clone());
    assert!(
        requests.try_recv().is_err(),
        "a discarded picture is not sent"
    );

    let (mut app, bootstraps, requests) = App::opening(Some(picture.clone()));
    app.save_preferences();
    assert!(matches!(app.preclose(), crate::page::Preclose::Saving(_)));
    assert!(
        requests.try_recv().is_err(),
        "nothing is sent while preparing"
    );
    let (_, answer) = bootstraps.try_recv().unwrap();
    let (client, catalogue) = home.clients(None);
    send_started(answer, Some(Ok(client)), Some(Ok(catalogue)));
    assert!(app.poll());
    answer_query(&mut app, &requests, saved);
    let (operation, _reply) = requests.try_recv().unwrap();
    assert!(
        matches!(&operation, Operation::Import { path } if *path == picture),
        "{operation:?}"
    );
    assert!(matches!(app.preclose(), crate::page::Preclose::Saving(_)));
    assert!(requests.try_recv().is_err(), "sent exactly once");

    // A desktop that cannot answer never leaves the picture saving forever.
    let (mut app, bootstraps, requests) = App::opening(Some(picture));
    app.save_preferences();
    let (_, answer) = bootstraps.try_recv().unwrap();
    drop(answer);
    assert!(app.poll());
    fail_query(&mut app, &requests);
    assert!(matches!(app.preclose(), crate::page::Preclose::Unsaved(_)));
}

#[test]
fn closing_an_opening_page_waits_for_nothing_and_its_late_bootstrap_finds_it_gone() {
    let _reset = Reset;
    let home = Home::new();
    let (app, bootstraps, _requests) = App::opening(None);
    let (_, answer) = bootstraps.try_recv().unwrap();
    assert!(matches!(app.preclose(), crate::page::Preclose::Clean));
    drop(app);
    seeddesk_app_storage::owned_work::finish_retirements_for_test();
    let (client, catalogue) = home.clients(None);
    assert!(
        answer
            .send(Started {
                live: Some(Ok(client)),
                catalogue: Some(Ok(catalogue)),
            })
            .is_err(),
        "the retired page no longer takes the clients; the worker releases them"
    );
}

#[test]
fn retrying_only_the_live_client_adopts_on_this_thread_without_regressing_a_newer_query() {
    let _reset = Reset;
    let home = Home::new();
    let (mut app, bootstraps, requests) = App::opening(None);
    let (_, answer) = bootstraps.try_recv().unwrap();
    let (_client, catalogue) = home.clients(None);
    send_started(
        answer,
        Some(Err("The saved appearance could not be read.".into())),
        Some(Ok(catalogue)),
    );
    assert!(app.poll());
    fail_query(&mut app, &requests);
    let catalogue = app.catalogue.as_ref().map(std::ptr::from_ref).unwrap();
    app.activate(Action::Retry);
    let ((live, themes), answer) = bootstraps.try_recv().unwrap();
    assert!(live && !themes, "the successful catalogue is retained");
    let (_, query) = requests.try_recv().unwrap();
    let (client, _catalogue) = home.clients(Some(serif()));
    let saved = client.snapshot().clone();
    send_started(answer, Some(Ok(client)), None);
    assert!(app.poll());
    assert_eq!(appearance::current().preferences, serif());
    assert!(
        app.settle_until.is_some(),
        "retry adoption also settles new typography"
    );
    assert_eq!(app.saved, saved);
    // This older answer was issued before the worker's successful read.
    query
        .send(Ok(Reply::Current {
            snapshot: Snapshot::default(),
            outputs: Vec::new(),
            warnings: Vec::new(),
        }))
        .unwrap();
    assert!(app.poll());
    assert_eq!(app.saved, saved);
    assert_eq!(app.draft, serif());
    assert_eq!(
        app.catalogue.as_ref().map(std::ptr::from_ref),
        Some(catalogue)
    );
    assert!(Arc::ptr_eq(&repository::available(), &app.themes));
    assert!(!app.can_retry());
    assert!(!app.editing_blocked());
}

#[test]
fn closing_invalidates_queued_bootstrap_and_query_results_before_the_page_is_dropped() {
    use crate::page::Page as _;
    let _reset = Reset;
    let home = Home::new();
    let (app, bootstraps, requests) = App::opening(None);
    let (_, answer) = bootstraps.try_recv().unwrap();
    let mut page = crate::pages::appearance::adapter::AppearancePage::from_app(app);
    page.closing();
    let (client, catalogue) = home.clients(Some(serif()));
    // Whether the retirement worker has closed the receiver yet is irrelevant:
    // the closed page must never adopt this result or send its initial Query.
    let _ = answer.send(Started {
        live: Some(Ok(client)),
        catalogue: Some(Ok(catalogue)),
    });
    assert!(!page.app_mut().poll());
    assert_eq!(page.app_mut().saved, Snapshot::default());
    assert!(requests.try_recv().is_err());
    assert!(!page.app_mut().action_enabled(Action::Retry));
    page.closing();

    let (mut app, bootstraps, requests) = App::opening(None);
    let (_, answer) = bootstraps.try_recv().unwrap();
    drop(answer);
    assert!(app.poll());
    let (_, query) = requests.try_recv().unwrap();
    app.closing();
    query
        .send(Ok(Reply::Current {
            snapshot: Snapshot {
                preferences: serif(),
                ..Snapshot::default()
            },
            outputs: Vec::new(),
            warnings: Vec::new(),
        }))
        .unwrap();
    assert!(!app.poll());
    assert_eq!(app.saved, Snapshot::default());
    assert!(requests.try_recv().is_err());
}

#[test]
fn the_builtin_preview_shows_the_print_only_on_the_desktop() {
    let _reset = Reset;
    let mut app = model(
        Preferences {
            theme: appearance::theme::ThemeName::new("kohaku").unwrap(),
            ..Preferences::default()
        },
        1000,
        760,
    );
    let empty = draw(&mut app);
    app.prepare_print_preview();
    let expected = appearance::theme::ThemeBackgroundImage::current()
        .expect("kohaku carries a bundle background image");
    assert_eq!(expected.theme_name, "kohaku");
    assert_eq!(expected.asset_id, "koi");
    assert!(expected.rotate_portrait);
    assert_eq!(app.preview_asset, Some(Preview::ThemeImage(expected)));
    let painted = draw(&mut app);
    assert!(
        painted != empty,
        "the built-in preview remained a single colour"
    );
    app.scope = Scope::Lock;
    assert_eq!(app.preview_source(), None);
    app.scope = Scope::Desktop;
    app.draft.background = Background::Solid { rgb: [1, 2, 3] };
    assert_eq!(app.preview_source(), None);
}

#[test]
fn changing_to_a_solid_while_a_preview_loads_discards_the_late_picture() {
    let _reset = Reset;
    let mut app = model(Preferences::default(), 1000, 760);
    let (tx, rx) = mpsc::sync_channel(1);
    app.preview_result = Some(rx);
    let kohaku_bg = appearance::theme::ThemeBackgroundImage::for_theme(
        &appearance::theme::named("kohaku").unwrap(),
    )
    .unwrap();
    app.preview_asset = Some(Preview::ThemeImage(kohaku_bg));
    app.draft.background = Background::Solid { rgb: [32, 45, 67] };
    tx.send(Ok(appearance::Image {
        width: 1,
        height: 1,
        pixels: vec![33, 44, 55, 255],
    }))
    .unwrap();
    app.poll();
    assert!(app.preview_result.is_none());
    assert!(app.preview_asset.is_none());
    assert!(app.preview_image.is_none());
}

#[test]
fn kohaku_print_preview_paints_consistently_at_hidpi_scale() {
    let _reset = Reset;
    let mut app = model(
        Preferences {
            theme: appearance::theme::ThemeName::new("kohaku").unwrap(),
            ..Preferences::default()
        },
        1000,
        760,
    );
    app.prepare_print_preview();
    let bytes = keep_rendered(app.width, app.height, 2, |canvas| {
        paint::frame(canvas, &mut app)
    })
    .bytes;
    let (pixels, _) = bytes.as_chunks::<4>();
    let first = pixels[0];
    assert!(
        pixels.iter().any(|&px| px != first),
        "HiDPI Kōhaku print preview should paint non-uniform pixels"
    );
}

#[test]
fn the_background_preview_is_sampled_once_until_something_it_shows_changes() {
    let _reset = Reset;
    let mut app = model(Preferences::default(), 1000, 760);
    let personal = |position| Background::Image {
        asset: "picture".into(),
        placement: appearance::Placement::Fill,
        position,
        backing: [0; 3],
    };
    app.draft.background = personal([500, 500]);
    app.preview_asset = app.preview_source();
    // Twice as wide as any screen, so its position shows.
    let pixels = (0..64_u32)
        .flat_map(|at| [(at % 16 * 16) as u8, (at / 16 * 60) as u8, 90, 255])
        .collect();
    app.preview_image = Some(appearance::Image {
        width: 16,
        height: 4,
        pixels,
    });
    let sampled = |app: &App| app.preview_samples.borrow().as_ref().unwrap().serial;
    let first = draw(&mut app);
    assert_eq!(sampled(&app), 1);
    assert!(
        draw(&mut app) == first,
        "the kept samples paint the same picture"
    );
    app.pointer_moved(10.0, 10.0);
    draw(&mut app);
    assert_eq!(sampled(&app), 1, "following the pointer samples nothing");

    app.draft.background = personal([0, 500]);
    let moved = draw(&mut app);
    assert_eq!(sampled(&app), 2);
    assert!(moved != first);
    app.outputs = vec![Output {
        name: "A-1".into(),
        x: 0,
        y: 0,
        width: 1000,
        height: 1600,
        pixel_width: 1000,
        pixel_height: 1600,
        scale_percent: 100,
        selected: false,
    }];
    draw(&mut app);
    assert_eq!(
        sampled(&app),
        3,
        "the small picture has another screen's shape"
    );
}

#[test]
fn applying_the_text_size_keeps_the_previewed_theme() {
    let _reset = Reset;
    let mut app = model(Preferences::default(), 1000, 760);
    app.draft.theme = appearance::theme::ThemeName::new("kohaku").unwrap();
    app.page = Page::Colors;
    app.focus = Some(Action::TextSize);
    app.text_size.set_value(120.0);
    assert!(app.run_table_command(10_000));
    let shown = appearance::current();
    assert_eq!(shown.preferences.text_size, TextSize::from_percent(120));
    assert_eq!(
        shown.theme.expect("the preview names its theme").theme.name,
        "kohaku"
    );
}

#[test]
fn resetting_a_half_typed_colour_or_size_leaves_nothing_unsaved() {
    use crate::page::Preclose;
    use crate::pages::appearance::picker::Target;
    let _reset = Reset;
    let mut app = model(Preferences::default(), 1000, 760);
    app.page = Page::Colors;
    for (field, typed, reset) in [
        (Action::ColorHex(Target::Primary), "#12", Action::ResetColor),
        (Action::TextSize, "1 2", Action::ResetTextSize),
    ] {
        app.focus = Some(field);
        app.key(Key::Field(TextFieldKey::SelectAll), CTRL, None);
        app.key(Key::Character, PLAIN, Some(typed));
        assert!(matches!(app.preclose(), Preclose::Unsaved(_)), "{field:?}");
        app.activate(reset);
        assert_eq!(app.preclose(), Preclose::Clean, "{field:?}");
    }
    assert_eq!(app.text_size.text(), "100");
    assert_eq!(
        app.primary_hex.text(),
        appearance::hex_rgb(appearance::ORIGINAL_ACCENT_RGB)
    );
}

#[test]
fn resizing_keeps_the_place_on_the_page_as_far_as_it_reaches() {
    let _reset = Reset;
    let mut app = model(Preferences::default(), 900, 400);
    app.page = Page::Colors;
    let extent = crate::pages::appearance::layout::compute(&app).extent;
    app.scroll.set(40, extent);
    assert_eq!(app.scroll.offset(), 40);
    app.resized(900, 410);
    assert_eq!(app.scroll.offset(), 40);
    app.resized(1400, 4000);
    assert_eq!(app.scroll.offset(), 0, "everything fits");
}

fn named(app: &App, action: Action) -> layout::Control {
    layout::compute(app)
        .controls
        .into_iter()
        .find(|control| control.action == action)
        .unwrap_or_else(|| panic!("{action:?} is in view"))
}

#[test]
fn the_pages_scrollbar_is_drawn_beside_the_rows_and_drags_them() {
    let _reset = Reset;
    for (preferences, width, height) in [
        (Preferences::default(), 900, 660),
        (Preferences::default(), 2600, 700),
        (serif(), 420, 480),
        (
            Preferences {
                high_contrast: true,
                ..Preferences::default()
            },
            900,
            660,
        ),
    ] {
        let mut app = model(preferences, width, height);
        app.page = Page::Colors;
        let placed = layout::compute(&app);
        let bar = placed.bar;
        assert!(bar.is_shown(), "{width}x{height} has more than fits");
        assert!(bar.track.right() <= width && bar.track.x > placed.body.right());
        assert!(bar.track.width >= appearance::metric(8));
        for control in placed.controls.iter().filter(|control| control.scrolls) {
            assert!(control.area.right() <= placed.body.right());
        }
        let pixels = draw(&mut app);
        let ground = crop(
            &pixels,
            width,
            Rect::new(placed.body.right(), bar.thumb.centre_y(), 1, 1),
        );
        assert_ne!(
            crop(
                &pixels,
                width,
                Rect::new(bar.thumb.centre_x(), bar.thumb.centre_y(), 1, 1)
            ),
            ground,
            "the thumb is drawn"
        );

        let (x, y) = rect_centre(bar.thumb);
        assert!(app.press(x, y));
        assert_eq!(app.scroll.offset(), 0, "taking hold moves nothing");
        let travel = f64::from(bar.track.height - bar.thumb.height);
        app.pointer_moved(x + 400.0, y + travel / 2.0);
        assert!(app.scroll.offset() > 0 && app.scroll.offset() < placed.extent.furthest());
        draw(&mut app);
        app.pointer_moved(x, y + travel);
        assert_eq!(app.scroll.offset(), placed.extent.furthest());
        app.release(x, y + travel);
        app.pointer_moved(x, y);
        assert_eq!(app.scroll.offset(), placed.extent.furthest(), "let go");
        assert_eq!(app.focus, None, "nothing under it was pressed");
        draw(&mut app);
    }
    let mut tall = model(Preferences::default(), 900, 2400);
    tall.page = Page::Colors;
    let placed = layout::compute(&tall);
    assert!(!placed.bar.is_shown());
    tall.resized(900, 660);
    assert_eq!(
        layout::compute(&tall).body.width,
        placed.body.width,
        "the gutter is kept whether or not there is anything to scroll"
    );
}

/// A control crossing the top or bottom of the page is cut off there, drawn and pressed as far as
/// it shows, rather than left out whole.
#[test]
fn a_control_crossing_the_pages_edge_is_cut_off_there() {
    let _reset = Reset;
    let mut app = model(Preferences::default(), 900, 420);
    app.page = Page::Colors;
    let body = layout::compute(&app).body;
    let font = layout::command_controls(&app)
        .into_iter()
        .find(|control| control.action == Action::Font)
        .unwrap();
    let cut = font.area.height / 2;
    app.scroll.set(
        usize::try_from(font.area.y + cut - body.y).unwrap(),
        layout::compute(&app).extent,
    );
    let font = named(&app, Action::Font);
    assert_eq!(font.area.y + cut, body.y);
    assert_eq!(
        font.shown,
        Rect::new(font.area.x, body.y, font.area.width, font.area.height - cut)
    );
    let placed = layout::compute(&app);
    let x = f64::from(font.area.centre_x());
    assert_eq!(placed.hit(x, f64::from(body.y)), Some(Action::Font));
    assert_ne!(placed.hit(x, f64::from(body.y - 1)), Some(Action::Font));
    let inspected = crate::pages::appearance::inspect::payload(&app, x, f64::from(body.y + 1))
        .expect("the part that shows answers");
    assert_eq!(inspected.nodes.last().unwrap().label, font.label);

    let pixels = draw(&mut app);
    let row = |y: i32| crop(&pixels, app.width, Rect::new(body.x, y, body.width, 1));
    let plain = |row: &[u8]| {
        row.as_chunks::<4>()
            .0
            .iter()
            .all(|pixel| pixel[..] == row[..4])
    };
    assert!(!plain(&row(body.y)), "its lower half is drawn");
    assert!(
        plain(&row(body.y - 1)),
        "and nothing of it above where the page begins"
    );

    let before = app.draft.interface_font;
    app.press(x, f64::from(body.y + 2));
    app.release(x, f64::from(body.y + 2));
    assert_ne!(
        app.draft.interface_font, before,
        "what shows can be pressed"
    );
}

#[test]
fn a_long_message_has_a_scrollbar_of_its_own() {
    use seeddesk_app_widgets::status_line::Words;
    let _reset = Reset;
    let mut app = model(Preferences::default(), 900, 480);
    app.notice.say(Words::trouble(
        "Read the complete storage error without losing the current choices. ".repeat(120),
    ));
    app.activate(Action::Notice);
    let placed = layout::compute(&app);
    let bar = placed.bar;
    assert!(bar.is_shown() && bar.track.x > placed.body.right());
    let pixels = draw(&mut app);
    assert_ne!(
        crop(
            &pixels,
            app.width,
            Rect::new(bar.thumb.centre_x(), bar.thumb.centre_y(), 1, 1)
        ),
        crop(
            &pixels,
            app.width,
            Rect::new(placed.body.right(), bar.thumb.centre_y(), 1, 1)
        ),
    );
    let (x, y) = rect_centre(bar.thumb);
    app.press(x, y);
    app.pointer_moved(x, f64::from(app.height));
    assert_eq!(app.notice_scroll.offset(), placed.extent.furthest());
    assert_eq!(app.scroll.offset(), 0, "the page behind it stays");
    app.release(x, f64::from(app.height));
    assert!(app.notice_details, "letting go presses nothing");
    draw(&mut app);
}

#[test]
fn a_touchpad_moves_the_page_by_the_pixel() {
    let _reset = Reset;
    let mut app = model(Preferences::default(), 900, 660);
    app.page = Page::Colors;
    let body = layout::compute(&app).body;
    let (x, y) = (f64::from(body.x + 2), f64::from(body.y + 2));
    assert!(app.wheel_at(x, y, Wheel::pixels(5.0)));
    assert_eq!(app.scroll.offset(), 5);
    assert!(!app.wheel_at(x, y, Wheel::pixels(0.5)));
    assert!(app.wheel_at(x, y, Wheel::pixels(0.5)), "halves add up");
    assert_eq!(app.scroll.offset(), 6);
}

/// Every tab in the window around it, at the size the window opens at and at its smallest, with
/// ordinary and 125% text and in high contrast: its first controls are all in view, whole, and
/// nothing on it reaches past the room it was given.
#[test]
fn every_tab_stands_in_the_window_at_every_size_and_contrast() {
    let _reset = Reset;
    for (percent, high_contrast) in [(100, false), (125, false), (100, true)] {
        let preferences = Preferences {
            text_size: TextSize::from_percent(percent),
            high_contrast,
            ..Preferences::default()
        };
        let mut app = model(preferences.clone(), 900, 700);
        app.outputs = vec![Output {
            name: "A-1".into(),
            x: 0,
            y: 0,
            width: 2560,
            height: 1440,
            pixel_width: 2560,
            pixel_height: 1440,
            scale_percent: 100,
            selected: true,
        }];
        let minimum = crate::shell::layout::minimum_window();
        let mut window = crate::test_support::open_page_window(
            1280,
            800,
            crate::page::PageId::Appearance,
            Box::new(crate::pages::appearance::AppearancePage::from_app(app)),
            true,
        );
        window.change_appearance(Snapshot {
            preferences,
            ..Snapshot::default()
        });
        for (width, height) in [(1280, 800), (minimum.0 as i32, minimum.1 as i32)] {
            window.resize(width, height);
            for page in Page::ALL {
                let app =
                    crate::test_support::page_mut::<crate::pages::appearance::AppearancePage>(
                        &mut window,
                        crate::page::PageId::Appearance,
                    )
                    .app_mut();
                app.activate(Action::Page(page));
                let placed = layout::compute(app);
                let what = format!("{page:?} at {width}x{height}, {percent}%");
                let first = placed
                    .controls
                    .iter()
                    .find(|control| control.scrolls)
                    .expect("the tab has controls");
                assert_eq!(first.shown, first.area, "{what}");
                assert!(
                    placed
                        .controls
                        .iter()
                        .all(|control| control.shown.right() <= app.width
                            && control.shown.bottom() <= app.height),
                    "{what}"
                );
                window.repaint();
            }
        }
    }
}
