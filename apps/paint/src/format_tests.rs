use super::*;
use seeddesk_app_storage::test_support::Directory;
use std::io::{Seek, SeekFrom, Write};

const FORMER_STILL_CAP: u64 = (16_000_000 * 8 + 8192 * 4 + 64) * 2 + 1024 * 1024;

/// Two one-pixel red frames, built here so the fixture travels with Paint.
fn webp_animation() -> Vec<u8> {
    fn chunk(name: &[u8; 4], data: &[u8]) -> Vec<u8> {
        let mut bytes = name.to_vec();
        bytes.extend_from_slice(&u32::try_from(data.len()).unwrap().to_le_bytes());
        bytes.extend_from_slice(data);
        if data.len() & 1 != 0 {
            bytes.push(0);
        }
        bytes
    }
    // VP8L: one by one, no transforms, colour cache or code groups. Each
    // channel has one literal symbol, so no pixel bits are needed.
    let mut bits = vec![false; 3];
    for symbol in [0_u8, 255, 0, 255, 0] {
        // green, red, blue, alpha, distance
        bits.extend([true, false, true]);
        bits.extend((0..8).map(|bit| symbol & (1 << bit) != 0));
    }
    let mut lossless = vec![0x2f, 0, 0, 0, 0];
    lossless.extend(bits.chunks(8).map(|bits| {
        bits.iter()
            .enumerate()
            .fold(0, |byte, (bit, set)| byte | (u8::from(*set) << bit))
    }));
    let mut frame = vec![0; 16]; // origin and one-by-one dimensions, no blending flags
    frame[12] = 100; // frame duration
    frame.extend(chunk(b"VP8L", &lossless));
    let mut canvas = [0; 10];
    canvas[0] = 2; // animated, one by one
    let mut body = chunk(b"VP8X", &canvas);
    body.extend(chunk(b"ANIM", &[0; 6]));
    body.extend(chunk(b"ANMF", &frame));
    body.extend(chunk(b"ANMF", &frame));
    let mut file = b"RIFF".to_vec();
    file.extend_from_slice(&u32::try_from(body.len() + 4).unwrap().to_le_bytes());
    file.extend_from_slice(b"WEBP");
    file.extend(body);
    file
}

#[test]
fn animations_larger_than_the_still_picture_cap_open_as_their_first_frame() {
    let directory = Directory::new("paint-large-animation");
    let gif = b"GIF89a\x01\x00\x01\x00\x80\x00\x00\xff\x00\x00\x00\x00\x00\x2c\x00\x00\x00\x00\x01\x00\x01\x00\x00\x02\x02\x44\x01\x00";
    let path = directory.join("large.gif");
    let replacement = seeddesk_atomic_file::Replacing::create(&path).unwrap();
    let mut file = replacement.file();
    file.write_all(gif).unwrap();
    // GIF permits zero padding between its blocks. Put its second picture
    // after enough padding to exceed the old whole-file cap.
    file.seek(SeekFrom::Start(FORMER_STILL_CAP + 1)).unwrap();
    file.write_all(&gif[19..]).unwrap();
    file.write_all(&[0x3b]).unwrap();
    replacement.commit().unwrap();
    let expected = decode(gif).unwrap();
    assert_eq!(read(&path).unwrap(), expected);

    let webp = webp_animation();
    let expected = decode(&webp).unwrap();
    assert_eq!((expected.width(), expected.height()), (1, 1));
    assert_eq!(expected.pixel(0, 0), 0xffff_0000);
    let path = directory.join("large.webp");
    let replacement = seeddesk_atomic_file::Replacing::create(&path).unwrap();
    let mut file = replacement.file();
    file.write_all(&webp).unwrap();
    let total = FORMER_STILL_CAP + 1024;
    file.write_all(b"JUNK").unwrap();
    let padding = u32::try_from(total - webp.len() as u64 - 8).unwrap();
    file.write_all(&padding.to_le_bytes()).unwrap();
    file.set_len(total).unwrap();
    file.seek(SeekFrom::Start(4)).unwrap();
    file.write_all(&u32::try_from(total - 8).unwrap().to_le_bytes())
        .unwrap();
    replacement.commit().unwrap();
    assert_eq!(read(&path).unwrap(), expected);
}

#[test]
fn a_nonregular_picture_error_names_the_refused_path() {
    let path = std::path::Path::new("/dev/zero");
    assert_eq!(
        read(path).unwrap_err().render(),
        "Choose a regular picture file.\n/dev/zero"
    );
}

#[test]
fn editing_another_pixel_keeps_png_colour_key_transparency_on_save() {
    let bytes = b"\x89\x50\x4e\x47\x0d\x0a\x1a\x0a\x00\x00\x00\x0d\x49\x48\x44\x52\x00\x00\x00\x02\x00\x00\x00\x01\x08\x02\x00\x00\x00\x7b\x40\xe8\xdd\x00\x00\x00\x06\x74\x52\x4e\x53\x00\x0a\x00\x14\x00\x1e\xc5\x36\x29\xff\x00\x00\x00\x0f\x49\x44\x41\x54\x78\x9c\x63\xe0\x12\x91\xd3\x30\xb2\x01\x00\x02\x37\x00\xd3\x5b\x56\x51\xd8\x00\x00\x00\x00\x49\x45\x4e\x44\xae\x42\x60\x82";
    let mut image = decode(bytes).unwrap();
    assert_eq!(image.pixel(0, 0), 0x000a141e);
    image
        .fill(
            seeddesk_app_drawing::geom::Rect::new(1, 0, 1, 1),
            0xffabcdef,
            crate::image::Paint::Replace,
        )
        .unwrap();
    let saved = decode(&encode(&image).unwrap()).unwrap();
    assert_eq!(saved.pixel(0, 0), 0x000a141e);
    assert_eq!(saved.pixel(1, 0), 0xffabcdef);
}
