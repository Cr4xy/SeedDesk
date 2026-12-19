use super::*;
use crate::recovery::Copy;
use crate::test_support::{plain_floating, BLUE, GIB, RED};

fn floating_picture(lifted: bool) -> App {
    let mut app = tests::app();
    app.image = Image::new(20, 16, image::WHITE).unwrap();
    let area = Rect::new(2, 3, 4, 5);
    app.image.fill(area, RED, image::Paint::Replace).unwrap();
    app.history.forget();
    app.touched();
    if lifted {
        app.selection = Some(area);
        assert!(app.lift_selection(area));
    } else {
        app.floating = Some(plain_floating(Image::new(4, 5, BLUE).unwrap(), 2, 3));
    }
    app.floating.as_mut().unwrap().x = -5;
    app.floating.as_mut().unwrap().y = -4;
    app
}

#[test]
fn canvas_resize_undo_and_escape_keep_lifted_and_pasted_pixels_floating() {
    for lifted in [false, true] {
        for escape in [false, true] {
            for area in [
                Rect::new(0, 0, 28, 22),
                Rect::new(-8, 0, 28, 16),
                Rect::new(0, -6, 20, 22),
                Rect::new(-8, -6, 28, 22),
            ] {
                let mut app = floating_picture(lifted);
                let picture = app.image.clone();
                let piece = app.floating.clone();
                app.recanvas_to(area);
                let resized = app.image.clone();
                let resized_piece = app.floating.clone();
                let floating = app.floating.as_ref().unwrap();
                assert_eq!(floating.x, -5 - area.x);
                assert_eq!(floating.y, -4 - area.y);
                if escape {
                    app.run_window_command(301);
                } else {
                    app.undo_step();
                }
                assert_eq!(app.image, picture);
                assert_eq!(app.floating, piece);
                app.redo_step();
                assert_eq!(app.image, resized);
                assert_eq!(app.floating, resized_piece);
                app.undo_step();
                app.undo_step();
                assert!(app.floating.is_none());
                assert_eq!(
                    app.image.pixel(2, 3),
                    RED,
                    "taking back a lifted move fills its hole"
                );
            }
        }
    }
}

#[test]
fn an_off_canvas_piece_can_grow_room_to_the_left_and_top_and_then_land_whole() {
    for lifted in [false, true] {
        let mut app = floating_picture(lifted);
        let piece = app.floating.as_ref().unwrap().image.clone();
        app.recanvas_to(Rect::new(-8, -6, 28, 22));
        assert!(app.floating.is_some());
        app.settle_floating().expect("it lands");
        assert_eq!(app.image.cropped(Rect::new(3, 2, 4, 5)).unwrap(), piece);
        app.undo_step();
        assert!(
            app.floating.is_some(),
            "undo retains the resize's floating state"
        );
    }
}

#[test]
fn recovery_keeps_floating_pixels_position_and_lift_origin_and_escape_behavior() {
    for lifted in [false, true] {
        for resized in [false, true] {
            let mut original = floating_picture(lifted);
            if resized {
                original.recanvas_to(Rect::new(-8, -6, 28, 22));
            }
            let copy = original.recovery_copy();
            let expected_image = original.image.clone();
            let expected_piece = original.floating.clone();
            // Copy-time clones stay independent while the writer encodes.
            original
                .image
                .fill(original.image.bounds(), BLUE, image::Paint::Replace)
                .unwrap();
            original.floating.as_mut().unwrap().x = 17;
            let bytes = copy.encode().unwrap();
            let decoded = Copy::decode(&bytes).unwrap();
            assert_eq!(decoded.image, expected_image);
            assert_eq!(decoded.floating, expected_piece);
            let mut recovered = tests::app();
            recovered.recover(&document::Recovery {
                name: "drawing".into(),
                path: None,
                bytes,
            });
            assert_eq!(recovered.image, expected_image);
            assert_eq!(recovered.floating, expected_piece);
            recovered.run_window_command(301);
            if resized {
                assert!(recovered.floating.is_some());
                assert_eq!(
                    (recovered.image.width(), recovered.image.height()),
                    (20, 16)
                );
                recovered.run_window_command(301);
            }
            assert!(recovered.floating.is_none());
            assert_eq!(recovered.image.pixel(2, 3), RED);
        }
    }
}

#[test]
fn recovered_piece_can_move_and_land_without_losing_off_canvas_pixels() {
    let app = floating_picture(true);
    let expected = app.floating.as_ref().unwrap().image.clone();
    let bytes = app.recovery_copy().encode().unwrap();
    let mut recovered = tests::app();
    recovered.recover(&document::Recovery {
        name: "drawing".into(),
        path: None,
        bytes,
    });
    recovered.floating.as_mut().unwrap().x = 10;
    recovered.floating.as_mut().unwrap().y = 9;
    recovered.settle_floating().expect("it lands");
    assert_eq!(
        recovered.image.cropped(Rect::new(10, 9, 4, 5)).unwrap(),
        expected
    );
}

#[test]
fn plain_png_copies_remain_plain_and_old_copies_recover() {
    let mut app = floating_picture(false);
    app.floating = None;
    let plain = formats::encode(&app.image).unwrap();
    assert_eq!(app.recovery_copy().encode().unwrap(), plain);
    let old = Copy::decode(&plain).unwrap();
    assert_eq!(old.image, app.image);
    assert!(old.floating.is_none());
}

#[test]
fn malformed_recovery_is_rejected_before_any_window_state_changes() {
    let original = floating_picture(true);
    let bytes = original.recovery_copy().encode().unwrap();
    for malformed in [
        &bytes[..bytes.len() - 1],
        &bytes[..20],
        b"SDPAINT\x01\xff\xff\xff\xff\xff\xff\xff\xff".as_slice(),
    ] {
        let mut app = floating_picture(false);
        let image = app.image.clone();
        let floating = app.floating.clone();
        app.recover(&document::Recovery {
            name: "drawing".into(),
            path: None,
            bytes: malformed.to_vec(),
        });
        assert_eq!(app.image, image);
        assert_eq!(app.floating, floating);
        assert!(app.status.is_trouble());
    }
    let mut extra = bytes;
    extra.push(1);
    assert!(Copy::decode(&extra).is_err());
}

#[test]
fn a_recovery_copy_needing_more_memory_than_is_free_is_refused_plainly_both_ways() {
    use seeddesk_app_media::picture::memory::with_free;
    // A lifted shape the size of a large picture: its membership is a byte
    // a pixel, asked about before it is allocated.
    let copy = with_free(Some(GIB), || {
        let image = Image::new(2_000, 2_000, image::WHITE).unwrap();
        let shape = Arc::new(image.flood_area(0, 0, 0).unwrap());
        // A lifted piece keeps the picture from before the move.
        let original = Arc::new(image.clone());
        Copy {
            image,
            draft: None,
            selection: Some(shape.bounds()),
            floating: Some(Floating {
                image: Image::new(4, 4, BLUE).unwrap(),
                x: 0,
                y: 0,
                lifted: Some(shape.bounds()),
                origin: Some((original, shape.bounds())),
            }),
            shape: Some(shape),
            origin_shape: None,
            before: None,
        }
    });
    let says_how_much = |trouble: crate::messages::Notice| {
        let text = trouble.render();
        assert!(
            text.starts_with("This 2000 × 2000 picture needs about")
                && text.ends_with("Close other programs and try again."),
            "{text}"
        );
    };
    says_how_much(with_free(Some(1 << 20), || copy.encode()).err().unwrap());
    let bytes = with_free(Some(GIB), || copy.encode()).unwrap();
    says_how_much(
        with_free(Some(1 << 20), || Copy::decode(&bytes))
            .err()
            .unwrap(),
    );
    let read = with_free(Some(GIB), || Copy::decode(&bytes)).unwrap();
    assert_eq!(read.image, copy.image);
    assert_eq!(read.shape.unwrap().bounds(), copy.shape.unwrap().bounds());
}
