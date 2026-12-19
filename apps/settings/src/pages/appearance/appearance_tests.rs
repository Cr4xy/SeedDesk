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
    inspect::inventory_by_id as inventory_node, rect_centre, PLAIN,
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
    app.page = Page::Appearance;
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
        app.page = Page::Appearance;
        let extent = layout::compute(&app).extent;
        app.resized(width, app.height + extent.furthest() as i32);
        let (x, y) = pointer_over_text_size(&app);
        for (notches, percent) in [(-1, 125), (2, 115), (-1, 120)] {
            assert!(app.wheel_at(x, y, notches, 3 * notches as isize));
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
fn changing_size_does_not_fold_the_catalogue_between_wheel_steps() {
    let _reset = Reset;
    let mut app = model(
        Preferences {
            text_size: TextSize::from_percent(95),
            ..Preferences::default()
        },
        900,
        700,
    );
    app.page = Page::Appearance;
    let (x, y) = pointer_over_text_size(&app);
    assert!(controls(&app).contains(&Action::ToggleThemeList));
    for (notches, percent) in [(-1, 100), (1, 95)] {
        assert!(app.wheel_at(x, y, notches, 3 * notches as isize));
        assert_eq!(app.draft.text_size, TextSize::from_percent(percent));
        let after = layout::compute(&app);
        assert_eq!(after.hit(x, y), Some(Action::TextSize));
        assert!(controls(&app).contains(&Action::ToggleThemeList));
        assert!(
            after.preview.intersect(after.body).height
                >= layout::PREVIEW_TOP_INSET + crate::pages::appearance::theme::row_height()
        );
        assert_eq!(app.scroll.offset(), 0);
    }
}

#[test]
fn a_long_catalogue_keeps_fonts_visible_and_every_theme_reachable() {
    let _reset = Reset;
    let mut app = model(serif(), 900, 660);
    app.page = Page::Appearance;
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
            .area;
        let (x, y) = rect_centre(area);
        assert_eq!(layout.hit(x, y), Some(action));
        app.press(x, y);
        app.release(x, y);
    };
    let folded = |app: &App, selected: Action| {
        let visible = controls(app);
        assert_eq!(app.scroll.offset(), 0);
        for action in [
            selected,
            Action::ToggleThemeList,
            Action::TextSize,
            Action::Font,
            Action::Mono,
        ] {
            assert!(visible.contains(&action), "{action:?} must be visible");
        }
        let commands: Vec<_> = app
            .command_targets()
            .into_iter()
            .map(|(action, _)| action)
            .filter(|action| matches!(action, Action::Theme(_)))
            .collect();
        assert_eq!(commands, Group::Theme.answers(&app.themes));
    };
    folded(&app, first);
    assert!(!controls(&app).contains(&last));
    app.focus = Some(first);
    app.key(Key::Field(TextFieldKey::End), PLAIN, None);
    folded(&app, last);
    assert_eq!(app.focus, Some(last));
    assert_eq!(app.selected(last), Some(true));
    click(&mut app, Action::ToggleThemeList);
    assert_eq!(
        app.selected(last),
        Some(true),
        "opening the list only browses"
    );
    click(&mut app, first);
    assert!(app.draft.theme.is_original());
    click(&mut app, Action::ToggleThemeList);
    folded(&app, first);
    assert!(!controls(&app).contains(&Action::ThemePermissions));
    for shipped in appearance::theme::SHIPPED {
        let theme = shipped.name;
        app.activate(Action::theme(theme));
        folded(&app, Action::theme(theme));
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
    folded(&app, Action::theme(reference));
    click(&mut app, Action::ThemePermissions);
    assert_eq!(app.review_theme.take().as_deref(), Some(reference));
    assert!(app.apply_expected.is_none());
}

#[test]
fn repository_theme_choices_wrap_scroll_and_paint_at_large_text_in_a_small_window() {
    let _reset = Reset;
    let mut app = model(serif(), 420, 480);
    app.page = Page::Appearance;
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
        app.page = Page::Appearance;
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
        app.page = Page::Appearance;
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
    app.page = Page::Appearance;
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
    app.page = Page::Appearance;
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
    app.activate(Action::Page(Page::Appearance));
    assert_eq!(app.page, Page::Appearance, "navigation remains usable");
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
    assert!(app.action_enabled(Action::Page(Page::Appearance)));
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
    assert_eq!(app.preview_asset, Some(Preview::Print(DesktopPrint::Koi)));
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
    app.preview_asset = Some(Preview::Print(DesktopPrint::Koi));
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
