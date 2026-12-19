use super::{formats, image::Image, tests, Tool};
use crate::test_support::moved;

#[test]
fn dropped_picture_survives_polygon_motion_and_finishing_text() {
    for tool in [Tool::Polygon, Tool::Text] {
        let mut app = tests::app();
        tests::start_draft(&mut app, tool, true);
        let pasted = Image::new(16, 12, 0xff00_00ff).unwrap();
        app.pasted_image(&formats::encode(&pasted).unwrap());
        assert!(app.polygon.is_none() && app.lettering.is_none());
        assert!(app.floating.is_some());
        let floating = app.floating.as_ref().unwrap();
        let spot = (floating.x + 8, floating.y + 6);
        moved(&mut app, spot.0, spot.1);
        app.choose_tool(Tool::Brush);
        app.settle_floating().expect("it lands");
        assert_eq!(
            app.image.pixel(spot.0, spot.1),
            0xff00_00ff,
            "{tool:?} lost the paste"
        );
        let kept = app.image.clone();
        moved(&mut app, 300, 100);
        assert_eq!(app.image, kept);
        app.run(super::Command::Undo);
        assert_ne!(
            app.image.pixel(spot.0, spot.1),
            0xff00_00ff,
            "paste remains separately undoable"
        );
    }
}
