#[test]
fn style_gallery_main_window() {
    seeddesk_app_widgets::style_gallery::profiles(|profile| {
        let window = Window::new();
        let shell = &window.shell;
        let (width, height) = (shell.width, shell.height);
        let area = layout::page(shell);
        let mut pixels = vec![0; (width * height * 4) as usize];
        super::paint::frame(&mut Canvas::new(&mut pixels, width, height, 1), shell);
        let mut page = crate::pages::GalleryAppearance::model(
            Text::new().unwrap(),
            Text::monospace().unwrap(),
            seeddesk_ui::appearance::current(),
            None,
        );
        page.width = area.width;
        page.height = area.height;
        // The screens the desktop reports, which a running page is always
        // told: without them its map stands empty.
        page.outputs = [
            ("card1-DP-1", (0, 0), (1920, 1080), true),
            ("card1-DP-2", (1920, 200), (2560, 1440), false),
        ]
        .map(
            |(name, (x, y), (width, height), selected)| seeddesk_ui::appearance::service::Output {
                name: name.into(),
                x,
                y,
                width,
                height,
                pixel_width: width,
                pixel_height: height,
                scale_percent: 100,
                selected,
            },
        )
        .into();
        page.prepare_print_preview(); // style-gallery: theme
        let mut page_pixels = vec![0; (area.width * area.height * 4) as usize];
        crate::pages::paint_gallery_appearance(
            &mut Canvas::new(&mut page_pixels, area.width, area.height, 1),
            &mut page,
        );
        super::paint::blit(
            &mut pixels,
            width,
            &page_pixels,
            area.width,
            area.height,
            (area.x, area.y),
        );
        super::paint::divider(&mut Canvas::new(&mut pixels, width, height, 1), shell);
        seeddesk_app_widgets::style_gallery::keep(
            &format!("main-{profile}"),
            &pixels,
            width,
            height,
        );
    });
}

// Renders the full unclipped sidebar (window sized tall enough to show every page) to inspect all
// page icons under each theme.
#[test]
fn style_gallery_sidebar() {
    seeddesk_app_widgets::style_gallery::profiles(|profile| {
        let mut window = Window::new();
        let extent = layout::extent(&window.shell);
        let height = window.shell.height + i32::try_from(extent.furthest()).unwrap();
        window.shell.resized(window.shell.width, height);
        let shell = &window.shell;
        assert!(!layout::extent(shell).scrolls(), "{profile}");
        let sidebar = layout::sidebar(shell);
        let (width, height) = (shell.width, shell.height);
        let mut pixels = vec![0; (width * height * 4) as usize];
        super::paint::frame(&mut Canvas::new(&mut pixels, width, height, 1), shell);
        let crop: Vec<u8> = pixels
            .chunks_exact((width * 4) as usize)
            .flat_map(|row| &row[..(sidebar.right() * 4) as usize])
            .copied()
            .collect();
        seeddesk_app_widgets::style_gallery::keep(
            &format!("sidebar-{profile}"),
            &crop,
            sidebar.right(),
            height,
        );
    });
}
