use crate::{canvas::Canvas, geom::Rect};
use seeddesk_app_media::frame_png::*;
fn painted(scale: i32) -> (Vec<u8>, i32, i32) {
    let (width, height) = (20 * scale, 10 * scale);
    let mut bytes = vec![0_u8; usize::try_from(width * height * 4).expect("a small frame")];
    let mut canvas = Canvas::new(&mut bytes, width, height, scale);
    canvas.fill(Rect::new(0, 0, 16, 10), 0xffff_ffff);
    canvas.fill(Rect::new(2, 2, 4, 4), 0xffff_0000);
    canvas.fill_blended(Rect::new(16, 0, 4, 10), 0xff00_00ff, 0.5);
    (bytes, width, height)
}

#[test]
fn a_frame_reads_back_as_the_picture_that_was_painted() {
    let (bytes, width, height) = painted(1);
    let file = encode(&bytes, width, height).expect("a frame encodes");
    let limits = crate::png::Limits {
        max_edge: 64,
        max_pixels: 4_096,
    };
    let read = crate::png::decode(&file, limits).expect("and reads back");
    assert_eq!((read.width, read.height), (20, 10));
    let at = |x: u32, y: u32| {
        let offset = ((y * read.width + x) * 4) as usize;
        <[u8; 4]>::try_from(&read.rgba[offset..offset + 4]).expect("four bytes")
    };
    assert_eq!(at(0, 0), [0xff, 0xff, 0xff, 0xff], "white stays white");
    assert_eq!(at(3, 3), [0xff, 0, 0, 0xff], "and red red");
    // Half of blue laid over nothing is premultiplied in the buffer; the
    // picture says blue, half there.
    let [red, green, blue, alpha] = at(18, 5);
    assert_eq!((red, green), (0, 0));
    assert!(blue >= 0xfe, "blue at full strength, not darkened: {blue}");
    assert!((0x7f..=0x80).contains(&alpha), "half there: {alpha}");
}
