use super::*;
use crate::tests_prelude::test_font;
use crate::themed_text;
use seeddesk_mutator_test_jobs::view::fixtures::{on, titles};

#[test]
fn the_buttons_share_one_sidebar_row() {
    let wishlist = wishlist_button_area(260);
    let test_jobs = test_jobs_button_area(260, true);
    let row = wishlist_row_area(260, true);
    assert_eq!((wishlist.x, wishlist.y, test_jobs.y), (row.x, row.y, row.y));
    assert_eq!(test_jobs.x + test_jobs.width, row.x + row.width);
    assert!(
        wishlist.x + wishlist.width < test_jobs.x,
        "the two buttons never overlap"
    );
    assert_eq!(
        sidebar_target(
            (f64::from(test_jobs.x + 5), f64::from(test_jobs.y + 5)),
            260,
            760,
            0,
            &[],
            false
        ),
        Some(ClickTarget::TestJobs)
    );
    assert!(row.y + row.height < chat_list_top(true));
}

/// An optional offline picture from the production renderer, with synthetic
/// content only, kept in the directory named in `SEEDDESK_APP_FRAME_DIR`
/// (`frontend/headless/frames.rs`).
#[test]
#[ignore = "manual Test Jobs rendering diagnostic"]
fn export_test_jobs_preview() {
    let font = test_font();
    let (width, height) = (1400_u32, 760_u32);
    for tab in TestJobsTab::ALL {
        let mut panel = on(tab);
        panel.unfolded.insert(4);
        if tab == TestJobsTab::Definitions {
            panel.highlighted = Some(1);
            panel.scroll =
                definition_line(&panel, &font, test_jobs_page_width(0, width), 1).unwrap_or(0);
        }
        let mut pixels = vec![0_u8; width as usize * height as usize * 4];
        let mut canvas = Canvas::over(&mut pixels, width as i32, height as i32, 1.0);
        fill(&mut canvas, window_background_color());
        render_test_jobs(
            &mut canvas,
            (width, height),
            &font,
            0,
            20,
            &panel,
            &test_jobs_layout(&panel, &titles, &font, 0, width, height, 20),
        );
        crate::frontend::headless::frames::keep(
            &format!("{tab:?}").to_lowercase(),
            &pixels,
            width,
            height,
        )
        .expect("name the directory for the pictures in SEEDDESK_APP_FRAME_DIR");
    }
}

#[test]
fn both_halves_of_the_sidebar_row_are_labelled_whole_at_the_default_width() {
    let font = test_font();
    let size = themed_text(|typography| typography.sidebar.panel_button);
    let wishlist = wishlist_button_area(crate::frontend::DEFAULT_SIDEBAR_WIDTH);
    let test_jobs = test_jobs_button_area(crate::frontend::DEFAULT_SIDEBAR_WIDTH, true);
    let label = wishlist_button_label(&font, wishlist.width - 28);
    assert_eq!(label, "Wishlist");
    assert!(text_width(&font, label, size) <= (wishlist.width - 28) as f32);
    assert!(text_width(&font, "Test Jobs", size) <= (test_jobs.width - 28) as f32);
    assert_eq!(
        wishlist_button_label(&font, wishlist_button_area(600).width - 28),
        "Harness wishlist",
        "a wide sidebar spells the whole name"
    );
}

#[test]
fn test_jobs_shortens_its_name_rather_than_cutting_it_off() {
    let font = test_font();
    let size = themed_text(|typography| typography.sidebar.panel_button);
    let mut shown = Vec::new();
    for sidebar in MIN_SIDEBAR_WIDTH..=MAX_SIDEBAR_WIDTH {
        let room = test_jobs_button_area(sidebar, true).width - 28;
        let label = test_jobs_button_label(&font, room);
        assert!(
            text_width(&font, label, size) <= room as f32,
            "{label:?} fits a {sidebar} pixel sidebar"
        );
        if shown.last() != Some(&label) {
            shown.push(label);
        }
    }
    assert_eq!(
        shown,
        ["TJ", "T-Jobs", "Test Jobs"],
        "widening the sidebar lengthens the name"
    );
    assert_eq!(
        test_jobs_button_label(&font, 0),
        "TJ",
        "with no room at all the initials stand, as the shortest name"
    );
}
