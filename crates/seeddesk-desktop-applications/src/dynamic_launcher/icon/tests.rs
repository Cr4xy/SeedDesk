use super::*;

// Synthetic MIT fixtures encoded by SeedDesk, never upstream sample files.
fn png(width: u32, height: u32) -> Vec<u8> {
    seeddesk_core::png::encode_rgba(
        width,
        height,
        &vec![37; width as usize * height as usize * 4],
    )
    .unwrap()
}

fn chunk(kind: &[u8; 4], data: &[u8]) -> Vec<u8> {
    let mut bytes = Vec::new();
    bytes.extend_from_slice(&(data.len() as u32).to_be_bytes());
    bytes.extend_from_slice(kind);
    bytes.extend_from_slice(data);
    bytes.extend_from_slice(&chunk_crc(&bytes[4..]).to_be_bytes());
    bytes
}

fn repair_crc(bytes: &mut [u8], offset: usize) {
    let length = u32::from_be_bytes(bytes[offset..offset + 4].try_into().unwrap()) as usize;
    let end = offset + length + 12;
    let crc = chunk_crc(&bytes[offset + 4..end - 4]);
    bytes[end - 4..end].copy_from_slice(&crc.to_be_bytes());
}

fn chunk_offset(bytes: &[u8], kind: &[u8; 4]) -> usize {
    let mut offset = SIGNATURE.len();
    while offset + 12 <= bytes.len() {
        if &bytes[offset + 4..offset + 8] == kind {
            return offset;
        }
        let length = u32::from_be_bytes(bytes[offset..offset + 4].try_into().unwrap());
        offset += length as usize + 12;
    }
    panic!("the generated PNG fixture has no requested chunk");
}

fn header_only(width: u32, height: u32) -> Vec<u8> {
    let mut data = Vec::new();
    data.extend_from_slice(&width.to_be_bytes());
    data.extend_from_slice(&height.to_be_bytes());
    data.extend_from_slice(&[8, 6, 0, 0, 0]);
    let mut bytes = SIGNATURE.to_vec();
    bytes.extend_from_slice(&chunk(b"IHDR", &data));
    bytes
}

#[test]
fn png_validation_retains_exact_bytes_metadata_and_consent_pixels() {
    let bytes = seeddesk_core::png::test_png_rows((1, 1), 8, 6, &[0, 21, 42, 63, 128], &[], &[]);
    let icon = validate_png(&bytes).unwrap();
    assert_eq!(icon.bytes(), bytes);
    assert_eq!(icon.format(), "png");
    assert_eq!(icon.size(), 1);
    assert_eq!(
        icon.header(),
        IconHeader {
            encoded_bytes: bytes.len(),
            width: 1,
            height: 1,
            decoded_rgba_bytes: 4
        }
    );
    assert_eq!(
        icon.bitmap(),
        &Bitmap {
            width: 1,
            height: 1,
            pixels: vec![[21, 42, 63, 128]]
        }
    );
    assert_eq!(parse_serialized(&icon.serialized()).unwrap(), icon);
    let copy = icon.clone();
    assert_eq!(copy.bytes().as_ptr(), icon.bytes().as_ptr());
    assert_eq!(
        copy.bitmap() as *const Bitmap,
        icon.bitmap() as *const Bitmap
    );
}

#[test]
fn header_inspection_is_cheap_bounded_and_does_not_claim_a_decode() {
    let bytes = header_only(512, 512);
    let header = inspect_png_header(&bytes).unwrap();
    assert_eq!(header.decoded_rgba_bytes, MAX_RGBA_BYTES);
    assert_eq!((header.width, header.height), (512, 512));
    assert_eq!(header.encoded_bytes, bytes.len());
    assert!(
        validate_png(&bytes).is_err(),
        "a header alone is not an icon"
    );
    let value = Value::Struct(vec![
        Value::Str("bytes".to_owned()),
        Value::Variant(Box::new(Value::Bytes(bytes))),
    ]);
    assert!(matches!(
        serialized_bytes(&value).unwrap(),
        Cow::Borrowed(_)
    ));
    assert_eq!(
        inspect_png_header(&serialized_bytes(&value).unwrap()).unwrap(),
        header
    );
}

#[test]
fn pixel_edge_square_and_decoded_byte_limits_are_enforced() {
    let boundary = validate_png(&png(512, 512)).unwrap();
    assert_eq!(boundary.bitmap().pixels.len() * 4, MAX_RGBA_BYTES as usize);
    for (width, height) in [
        (0, 1),
        (1, 0),
        (2, 1),
        (513, 513),
        (1024, 1),
        (1, 262144),
        (u32::MAX, u32::MAX),
    ] {
        assert_eq!(
            inspect_png_header(&header_only(width, height)).unwrap_err(),
            IconError::InvalidDimensions,
            "{width}x{height}"
        );
        assert!(validate_png(&header_only(width, height)).is_err());
    }
}

#[test]
fn encoded_byte_limit_accepts_the_boundary_and_rejects_the_next_byte() {
    let mut bytes = png(1, 1);
    let mut data = vec![b'a'; MAX_ENCODED_BYTES - bytes.len() - 12];
    data[..10].copy_from_slice(b"Synthetic\0");
    let ancillary = chunk(b"tEXt", &data);
    bytes.splice(33..33, ancillary);
    assert_eq!(bytes.len(), MAX_ENCODED_BYTES);
    assert_eq!(
        validate_png(&bytes).unwrap().header().encoded_bytes,
        MAX_ENCODED_BYTES
    );
    bytes.push(0);
    assert_eq!(inspect_png_header(&bytes).unwrap_err(), IconError::TooLarge);
    assert_eq!(validate_png(&bytes).unwrap_err(), IconError::TooLarge);
    assert_eq!(
        serialized_bytes(&Value::Struct(vec![
            Value::Str("bytes".to_owned()),
            Value::Variant(Box::new(Value::Bytes(bytes)))
        ]))
        .unwrap_err(),
        IconError::TooLarge
    );
}

#[test]
fn jpeg_svg_interlaced_and_unsupported_png_forms_fail_explicitly() {
    for bytes in [
        &b"\xff\xd8\xff\xe0JPEG"[..],
        &b"<svg xmlns=\"http://www.w3.org/2000/svg\"/>"[..],
        &b"not an image"[..],
    ] {
        assert_eq!(
            validate_png(bytes).unwrap_err(),
            IconError::UnsupportedFormat
        );
    }
    let mut interlaced = png(1, 1);
    interlaced[28] = 1;
    repair_crc(&mut interlaced, 8);
    assert_eq!(
        validate_png(&interlaced).unwrap_err(),
        IconError::Interlaced
    );
    for (index, value) in [(24, 3), (25, 5), (26, 1), (27, 1), (28, 2)] {
        let mut unsupported = png(1, 1);
        unsupported[index] = value;
        repair_crc(&mut unsupported, 8);
        assert_eq!(
            validate_png(&unsupported).unwrap_err(),
            IconError::UnsupportedPng
        );
    }
    let mut animation = png(1, 1);
    animation.splice(33..33, chunk(b"acTL", &[0; 8]));
    assert_eq!(
        validate_png(&animation).unwrap_err(),
        IconError::UnsupportedPng
    );
}

#[test]
fn malformed_compressed_data_checksum_and_expansion_sizes_are_rejected() {
    let mut broken_block = png(1, 1);
    let idat = chunk_offset(&broken_block, b"IDAT");
    broken_block[idat + 8 + 2] = 0b111; // Final DEFLATE block with reserved type.
    repair_crc(&mut broken_block, idat);
    assert!(matches!(
        validate_png(&broken_block),
        Err(IconError::Decode(_))
    ));
    let mut broken_adler = png(1, 1);
    let idat = chunk_offset(&broken_adler, b"IDAT");
    let length = u32::from_be_bytes(broken_adler[idat..idat + 4].try_into().unwrap()) as usize;
    broken_adler[idat + 8 + length - 1] ^= 1;
    repair_crc(&mut broken_adler, idat);
    assert!(matches!(
        validate_png(&broken_adler),
        Err(IconError::Decode(_))
    ));
    let mut too_many_rows = png(2, 2);
    too_many_rows[16..20].copy_from_slice(&1_u32.to_be_bytes());
    too_many_rows[20..24].copy_from_slice(&1_u32.to_be_bytes());
    repair_crc(&mut too_many_rows, 8);
    assert!(matches!(
        validate_png(&too_many_rows),
        Err(IconError::Decode(_))
    ));
    let mut too_few_rows = png(1, 1);
    too_few_rows[16..20].copy_from_slice(&2_u32.to_be_bytes());
    too_few_rows[20..24].copy_from_slice(&2_u32.to_be_bytes());
    repair_crc(&mut too_few_rows, 8);
    assert!(matches!(
        validate_png(&too_few_rows),
        Err(IconError::Decode(_))
    ));
}

#[test]
fn png_framing_crc_duplicate_headers_and_trailing_bytes_are_rejected() {
    let good = png(1, 1);
    for length in [0, 8, 12, 32, good.len() - 1, good.len() - 12] {
        assert!(
            validate_png(&good[..length]).is_err(),
            "accepted {length} bytes"
        );
    }
    let mut duplicate = good.clone();
    duplicate.splice(33..33, good[8..33].iter().copied());
    assert!(validate_png(&duplicate).is_err());
    let mut trailing = good.clone();
    trailing.push(0);
    assert!(validate_png(&trailing).is_err());
    let mut wrong_crc = good.clone();
    wrong_crc[29] ^= 1;
    assert!(validate_png(&wrong_crc).is_err());
    let mut enormous_chunk = good.clone();
    enormous_chunk[33..37].copy_from_slice(&u32::MAX.to_be_bytes());
    assert!(validate_png(&enormous_chunk).is_err());
    let mut unknown_critical = good.clone();
    unknown_critical.splice(33..33, chunk(b"ABCD", &[]));
    assert_eq!(
        validate_png(&unknown_critical).unwrap_err(),
        IconError::UnsupportedPng
    );
}

#[test]
fn serialized_bytes_icons_require_the_exact_gicon_shape() {
    let bytes = png(1, 1);
    let compact = Value::Struct(vec![
        Value::Str("bytes".to_owned()),
        Value::Variant(Box::new(Value::Bytes(bytes.clone()))),
    ]);
    let expanded = Value::Struct(vec![
        Value::Str("bytes".to_owned()),
        Value::Variant(Box::new(Value::Array {
            element: "y".to_owned(),
            items: bytes.iter().copied().map(Value::Byte).collect(),
        })),
    ]);
    assert_eq!(
        parse_serialized(&compact).unwrap(),
        parse_serialized(&expanded).unwrap()
    );
    for bad in [
        Value::Variant(Box::new(compact.clone())),
        Value::Bytes(bytes.clone()),
        Value::Struct(vec![
            Value::Str("bytes".to_owned()),
            Value::Bytes(bytes.clone()),
        ]),
        Value::Struct(vec![
            Value::Str("bytes".to_owned()),
            Value::Variant(Box::new(Value::Bytes(bytes.clone()))),
            Value::Byte(0),
        ]),
        Value::Struct(vec![
            Value::ObjectPath("bytes".to_owned()),
            Value::Variant(Box::new(Value::Bytes(bytes.clone()))),
        ]),
        Value::Struct(vec![
            Value::Str("bytes".to_owned()),
            Value::Variant(Box::new(Value::Variant(Box::new(Value::Bytes(bytes))))),
        ]),
        Value::Struct(vec![
            Value::Str("bytes".to_owned()),
            Value::Variant(Box::new(Value::Array {
                element: "y".to_owned(),
                items: vec![Value::Uint32(1)],
            })),
        ]),
        Value::Struct(vec![
            Value::Str("bytes".to_owned()),
            Value::Variant(Box::new(Value::Array {
                element: "u".to_owned(),
                items: vec![Value::Byte(1)],
            })),
        ]),
    ] {
        assert_eq!(
            parse_serialized(&bad).unwrap_err(),
            IconError::InvalidSerialization,
            "{bad:?}"
        );
    }
    for kind in ["file", "themed", "named"] {
        let value = Value::Struct(vec![
            Value::Str(kind.to_owned()),
            Value::Variant(Box::new(Value::Str("untrusted".to_owned()))),
        ]);
        assert_eq!(
            parse_serialized(&value).unwrap_err(),
            IconError::UnsupportedSerialization
        );
    }
}

#[test]
fn supported_sample_types_and_palette_transparency_are_validated() {
    for (colour, channels, depths) in [
        (0, 1, &[1, 2, 4, 8, 16][..]),
        (2, 3, &[8, 16][..]),
        (3, 1, &[1, 2, 4, 8][..]),
        (4, 2, &[8, 16][..]),
        (6, 4, &[8, 16][..]),
    ] {
        for &depth in depths {
            let row_bytes = (channels * depth as usize).div_ceil(8);
            let rows = vec![0; row_bytes + 1];
            let palette: &[u8] = if colour == 3 { &[11, 22, 33] } else { &[] };
            let transparency: &[u8] = match colour {
                0 => &[0, 0],
                2 => &[0; 6],
                3 => &[99],
                _ => &[],
            };
            let bytes = seeddesk_core::png::test_png_rows(
                (1, 1),
                depth,
                colour,
                &rows,
                palette,
                transparency,
            );
            let icon = validate_png(&bytes).unwrap();
            assert_eq!(icon.bitmap().pixels.len(), 1);
            assert_eq!(icon.bytes(), bytes);
            if colour == 3 {
                assert_eq!(icon.bitmap().pixels[0], [11, 22, 33, 99]);
            }
        }
    }
    for (colour, depth, palette, transparency) in [
        (3, 1, vec![], vec![]),
        (3, 1, vec![0; 9], vec![]),
        (3, 1, vec![0; 3], vec![0; 2]),
        (0, 8, vec![0; 3], vec![]),
        (0, 8, vec![], vec![0]),
        (2, 8, vec![], vec![0]),
        (6, 8, vec![], vec![0; 6]),
    ] {
        let bytes = seeddesk_core::png::test_png_rows(
            (1, 1),
            depth,
            colour,
            &[0; 5],
            &palette,
            &transparency,
        );
        assert!(validate_png(&bytes).is_err());
    }
}
