#[test]
fn style_gallery_main_window() {
    seeddesk_app_file_browser::style_gallery::profiles(|profile| {
        let scratch = seeddesk_app_file_browser::test_support::Directory::new("style-gallery");
        scratch.write("notes.txt", "A document");
        scratch.write("report.txt", "Another document");
        for name in ["notes.txt", "report.txt"] {
            std::fs::File::open(scratch.join(name))
                .unwrap()
                .set_times(std::fs::FileTimes::new().set_modified(
                    std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_000),
                ))
                .unwrap();
        }
        // The main window's browser and painter, with local data read once.
        // No disk watch or preview worker can change this fixture mid-frame.
        let mut app = super::browser(
            seeddesk_app_file_browser::text::Text::new().unwrap(),
            scratch.path.clone(),
            scratch.path.clone(),
            &super::Kept::default(),
        );
        super::finish_fixture_listing(&mut app);
        assert_eq!(app.row_count(), 2, "the fixture's directory is loaded");
        app.select(0);
        assert_eq!(app.selection_count(), 1, "a file is visibly selected");
        app.resized(1000, 700);
        // Keep the displayed breadcrumb independent of the scratch path.
        app.directory = std::path::PathBuf::from("/home/gallery/Documents");
        let mut pixels = vec![0; (app.width * app.height * 4) as usize];
        seeddesk_app_file_browser::paint::frame(
            &mut seeddesk_app_file_browser::canvas::Canvas::new(
                &mut pixels,
                app.width,
                app.height,
                1,
            ),
            &app,
        );
        seeddesk_app_file_browser::style_gallery::keep(
            &format!("main-{profile}"),
            &pixels,
            app.width,
            app.height,
        );
    });
}
