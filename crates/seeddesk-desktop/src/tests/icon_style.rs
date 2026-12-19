// Every shell mark comes from the active theme's icon set and is cached per style and per
// spacing/text size so theme or text-size changes never show stale art.

fn adopting_icon_style(edit: impl FnOnce(&mut seeddesk_ui::appearance::theme::Icons)) -> impl Drop {
    let restore = AppearanceGuard::capture();
    let mut theme = seeddesk_ui::appearance::theme::Theme::original();
    edit(&mut theme.icons);
    let mut snapshot = seeddesk_ui::appearance::Snapshot::default();
    snapshot.theme = Some(std::sync::Arc::new(
        seeddesk_ui::appearance::theme::Published {
            accent: snapshot.preferences.accent,
            theme,
        },
    ));
    seeddesk_ui::appearance::adopt(snapshot);
    restore
}

fn ink_laid(runs: &[CoverageRun]) -> u64 {
    runs.iter()
        .map(|run| {
            u64::try_from(run.width * run.height).expect("a run is bounded") * u64::from(run.sample)
        })
        .sum()
}

/// One shell mark of each kind, sampled as the shell samples it on a display
/// scaled far enough that a turned corner on a two-pixel line shows.
fn shell_marks() -> Vec<(&'static str, Vec<CoverageRun>)> {
    vec![
        (
            "bell",
            status_mark_runs(StatusMark::Bell, status_mark_half(), 300).to_vec(),
        ),
        (
            "speaker",
            status_mark_runs(StatusMark::Speaker, status_mark_half(), 300).to_vec(),
        ),
        ("close", title_mark_runs(TitleMark::Close, 300).to_vec()),
        (
            "maximize",
            title_mark_runs(TitleMark::Maximize, 300).to_vec(),
        ),
        ("power", menu_icon_runs(MenuIcon::Power, 300).to_vec()),
        ("search", menu_icon_runs(MenuIcon::Search, 250).to_vec()),
        (
            "terminal",
            window_icon_runs(WindowIcon::Terminal, 300).to_vec(),
        ),
        (
            "mutator",
            window_icon_runs(WindowIcon::Mutator, 300).to_vec(),
        ),
        ("warning", warning_badge_runs(300).to_vec()),
    ]
}

#[test]
fn a_theme_s_icon_style_redraws_the_shell_s_marks_and_original_draws_them_as_before() {
    use seeddesk_ui::appearance::theme::{IconCorners, IconFill};
    let designed = shell_marks();
    {
        let _style = adopting_icon_style(|icons| icons.stroke = 2.0);
        for ((name, heavy), (_, as_designed)) in shell_marks().iter().zip(&designed) {
            if matches!(*name, "speaker" | "warning") {
                // Solids carry no line to make heavier.
                assert_eq!(heavy, as_designed, "{name}");
                continue;
            }
            assert!(
                ink_laid(heavy) > ink_laid(as_designed) + ink_laid(as_designed) / 5,
                "{name} drawn twice as heavy"
            );
        }
    }
    {
        let _style = adopting_icon_style(|icons| icons.corners = IconCorners::Cut);
        for ((name, cut), (_, as_designed)) in shell_marks().iter().zip(&designed) {
            assert_ne!(cut, as_designed, "{name} with its corners cut");
        }
    }
    {
        let _style = adopting_icon_style(|icons| icons.fill = IconFill::Outline);
        for ((name, hollow), (_, as_designed)) in shell_marks().iter().zip(&designed) {
            if matches!(*name, "speaker" | "warning") {
                assert!(
                    ink_laid(hollow) < ink_laid(as_designed),
                    "{name} outlined is hollow"
                );
            }
        }
    }
    // Back on Original, every mark is exactly what it was, whichever kept
    // art the styles above left behind.
    assert_eq!(shell_marks(), designed);
}

fn icon_style_bar() -> DesktopState {
    let mut state = status_state();
    ordinary_status(&state);
    let _ = refresh_status(&state);
    fix_keyboard_clock(fixed_keyboard_clock() + BAR_SETTLE);
    refresh_scene(&mut state);
    state
}

fn icon_style_title_bar() -> DesktopState {
    let mut state = framed_state();
    refresh_scene(&mut state);
    state
}

fn drawn(state: &DesktopState) -> (Vec<SolidSceneElement>, Vec<String>) {
    (
        state.scene.clone(),
        state
            .scene_rasters
            .iter()
            .map(|raster| raster.image.id.clone())
            .collect(),
    )
}

#[test]
fn the_bar_and_a_title_bar_follow_the_theme_s_icon_style() {
    use seeddesk_ui::appearance::theme::{IconCorners, IconFill};
    let bar = icon_style_bar();
    let title = icon_style_title_bar();
    style_gallery::keep_scene(&bar, "icon-style-bar-original");
    style_gallery::keep_scene(&title, "icon-style-title-bar-original");
    let (original_bar, original_title) = (drawn(&bar), drawn(&title));
    {
        let _style = adopting_icon_style(|icons| {
            icons.stroke = 1.6;
            icons.corners = IconCorners::Cut;
            icons.fill = IconFill::Outline;
        });
        let bar = icon_style_bar();
        let title = icon_style_title_bar();
        style_gallery::keep_scene(&bar, "icon-style-bar-cut-heavy-outlined");
        style_gallery::keep_scene(&title, "icon-style-title-bar-cut-heavy-outlined");
        assert_ne!(
            drawn(&bar),
            original_bar,
            "the bar's marks follow the style"
        );
        assert_ne!(
            drawn(&title),
            original_title,
            "the title bar's buttons follow the style"
        );
    }
    assert_eq!(drawn(&icon_style_bar()), original_bar);
    assert_eq!(drawn(&icon_style_title_bar()), original_title);
}

/// The marks whose size the shell's spacing gives them at the person's text
/// size, as the shell samples them on a display at 100 percent.
fn spacing_sized_marks() -> Vec<Vec<CoverageRun>> {
    vec![
        sprout_art(100, 0).to_vec(),
        switcher_sprout_art(100).to_vec(),
        window_icon_runs(WindowIcon::Terminal, 100).to_vec(),
    ]
}

#[test]
fn a_mark_sized_by_the_text_size_is_sampled_again_when_the_text_size_changes() {
    use seeddesk_ui::appearance::{Snapshot, TextSize};
    let _restore = AppearanceGuard::capture();
    let at = |size: TextSize| {
        let mut snapshot = Snapshot::default();
        snapshot.preferences.text_size = size;
        seeddesk_ui::appearance::adopt(snapshot);
    };
    at(TextSize::SMALLEST);
    let small = spacing_sized_marks();
    at(TextSize::LARGEST);
    let after_the_change = spacing_sized_marks();
    SHELL_ART.with(|cache| cache.borrow_mut().clear());
    let sampled_afresh = spacing_sized_marks();
    for (index, ((small, kept), fresh)) in small
        .iter()
        .zip(&after_the_change)
        .zip(&sampled_afresh)
        .enumerate()
    {
        assert_ne!(small, fresh, "mark {index} grows with the text size");
        assert_eq!(
            kept, fresh,
            "mark {index} is drawn at the text size chosen now"
        );
    }
}
