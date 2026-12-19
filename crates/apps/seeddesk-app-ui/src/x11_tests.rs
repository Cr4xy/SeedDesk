use super::encode_pixel;
#[test]
fn canonical_bgra_converts_to_native_truecolor_masks_and_preserves_drag_alpha() {
    assert_eq!(
        encode_pixel(&[0x12, 0x34, 0x56, 0x78], [0xff0000, 0xff00, 0xff], 0),
        0x563412
    );
    assert_eq!(
        encode_pixel(
            &[0x12, 0x34, 0x56, 0x78],
            [0xff0000, 0xff00, 0xff],
            0xff000000
        ),
        0x78563412
    );
    assert_eq!(
        encode_pixel(&[0, 0, 255, 255], [0xf800, 0x7e0, 0x1f], 0),
        0xf800
    );
    assert_eq!(
        encode_pixel(&[0, 255, 0, 255], [0xf800, 0x7e0, 0x1f], 0),
        0x7e0
    );
    assert_eq!(
        encode_pixel(&[255, 255, 255, 255], [0xf800, 0x7e0, 0x1f], 0),
        0xffff
    );
    assert_eq!(
        encode_pixel(&[1, 2, 3, 255], [0xff, 0xff00, 0xff0000], 0),
        0x010203
    );
}
