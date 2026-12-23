use super::*;
use std::cell::Cell;

const LIMITS: Limits = Limits {
    max_edge: 4096,
    max_pixels: 4096 * 4096,
};

/// Four plain quarters, so any turn or mirror shows in the corners.
const QUARTERS: [u32; 4] = [0xffe0_2020, 0xff20_c020, 0xff20_20e0, 0xffe0_e0e0];

fn quartered(width: u32, height: u32) -> Vec<u32> {
    (0..height)
        .flat_map(|y| (0..width).map(move |x| (x, y)))
        .map(|(x, y)| QUARTERS[usize::from(x >= width / 2) + 2 * usize::from(y >= height / 2)])
        .collect()
}

/// A JPEG carrying `tag` as its EXIF orientation.
fn photograph(width: u32, height: u32, tag: u8) -> Vec<u8> {
    let bytes = jpeg::encode(width, height, &quartered(width, height), 92).expect("it encodes");
    let mut tagged = bytes[..2].to_vec();
    let exif = [
        b"Exif\0\0II*\0\x08\0\0\0\x01\0\x12\x01\x03\0\x01\0\0\0".as_slice(),
        &[tag, 0, 0, 0, 0, 0, 0, 0],
    ]
    .concat();
    tagged.extend([0xff, 0xe1]);
    tagged.extend((exif.len() as u16 + 2).to_be_bytes());
    tagged.extend(exif);
    tagged.extend(&bytes[2..]);
    tagged
}

fn fitted(bytes: &[u8], edge: i32) -> Fitted {
    decode_fitted(bytes, LIMITS, edge, &|| false).expect("it decodes")
}

fn close(one: u32, other: u32) -> bool {
    [0, 8, 16].into_iter().all(|shift| {
        let channel = |pixel: u32| ((pixel >> shift) & 0xff) as i32;
        (channel(one) - channel(other)).abs() <= 12
    })
}

#[test]
fn a_photograph_is_made_small_before_it_is_turned_and_keeps_its_own_size() {
    for tag in 1..=8 {
        let bytes = photograph(1600, 1200, tag);
        let made = fitted(&bytes, 192);
        let whole = decode(&bytes, LIMITS).expect("it decodes");
        assert_eq!(
            made.original,
            (whole.width(), whole.height()),
            "orientation {tag} states the size it is seen at"
        );
        let (width, height) = (made.picture.width(), made.picture.height());
        assert_eq!(
            (width, height),
            if tag < 5 { (192, 144) } else { (144, 192) },
            "orientation {tag}"
        );
        for (x, y) in [(1, 1), (3, 1), (1, 3), (3, 3)] {
            let small = made.picture.pixel(width * x / 4, height * y / 4);
            let full = whole.pixel(whole.width() * x / 4, whole.height() * y / 4);
            assert!(
                close(small, full),
                "orientation {tag} at {x},{y}: {small:08x} is not {full:08x}"
            );
        }
    }
}

#[test]
fn a_photograph_is_read_at_the_smallest_reduction_that_covers_its_tile() {
    let bytes = photograph(1600, 1200, 1);
    let eighth = jpeg::decode_reduced(&bytes, LIMITS, jpeg::Reduction::Eighth).unwrap();
    assert_eq!(fitted(&bytes, 192).picture, eighth.fitted_within(192, 192));
    let half = jpeg::decode_reduced(&bytes, LIMITS, jpeg::Reduction::Half).unwrap();
    assert_eq!(fitted(&bytes, 800).picture, half);
}

#[test]
fn a_reduced_reading_has_the_same_size_as_the_whole_one_made_small() {
    for (width, height) in [(1601, 1067), (999, 1777), (2400, 3), (200, 50), (64, 64)] {
        let bytes = photograph(width, height, 1);
        let whole = decode(&bytes, LIMITS).unwrap().fitted_within(192, 192);
        let made = fitted(&bytes, 192);
        assert_eq!(
            (made.picture.width(), made.picture.height()),
            (whole.width(), whole.height()),
            "{width} by {height}"
        );
        assert_eq!(made.original, (width as i32, height as i32));
    }
}

#[test]
fn other_formats_fit_the_same_way_and_small_pictures_are_left_alone() {
    let rgba = |width: u32, height: u32| [10, 200, 30, 255].repeat((width * height) as usize);
    let wide = crate::png::encode(800, 200, &rgba(800, 200)).unwrap();
    let made = fitted(&wide, 192);
    assert_eq!((made.picture.width(), made.picture.height()), (192, 48));
    assert_eq!(made.original, (800, 200));
    let small = crate::png::encode(16, 8, &rgba(16, 8)).unwrap();
    assert_eq!(fitted(&small, 192).picture, decode(&small, LIMITS).unwrap());
}

#[test]
fn a_size_past_the_limits_is_refused_as_the_file_states_it() {
    let bytes = photograph(1600, 1200, 1);
    let tight = Limits {
        max_edge: 1000,
        max_pixels: 1_000_000,
    };
    assert_eq!(
        decode_fitted(&bytes, tight, 192, &|| false),
        Err(CancellableError::Failed(Unreadable::TooLarge {
            width: 1600,
            height: 1200
        }))
    );
}

#[test]
fn a_withdrawn_reading_stops_at_every_step() {
    let bytes = photograph(64, 48, 6);
    let counted = Cell::new(0);
    let made = decode_fitted(&bytes, LIMITS, 32, &|| {
        counted.set(counted.get() + 1);
        false
    });
    assert!(made.is_ok());
    for stop_at in 1..=counted.get() {
        let checks = Cell::new(0);
        let stopped = decode_fitted(&bytes, LIMITS, 32, &|| {
            checks.set(checks.get() + 1);
            checks.get() == stop_at
        });
        assert_eq!(stopped, Err(CancellableError::Cancelled), "step {stop_at}");
        assert_eq!(checks.get(), stop_at, "and nothing is asked after it");
    }
}
