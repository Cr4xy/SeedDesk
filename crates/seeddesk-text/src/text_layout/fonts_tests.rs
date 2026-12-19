use super::*;

#[test]
fn compressed_emoji_keeps_the_complete_original_face_and_one_byte_owner() {
    let decoded = emoji_bytes();
    assert_eq!(decoded, EMOJI_BYTES);
    assert!(std::ptr::eq(decoded, emoji_bytes()));
    assert!(std::ptr::eq(face(EMOJI).unwrap(), face(EMOJI).unwrap()));
}

#[test]
fn compressed_math_keeps_the_complete_original_face_and_one_byte_owner() {
    let decoded = math_bytes();
    assert_eq!(decoded, MATH_BYTES);
    assert!(std::ptr::eq(decoded, math_bytes()));
    assert!(std::ptr::eq(face(MATH).unwrap(), face(MATH).unwrap()));
}

#[test]
fn compressed_display_and_devanagari_faces_preserve_their_bytes_and_owners() {
    for (read, original) in [
        (
            sans_bytes as fn() -> &'static [u8],
            include_bytes!("../../fonts/DejaVuSans.ttf").as_slice(),
        ),
        (
            serif_bytes,
            include_bytes!("../../fonts/DejaVuSerif.ttf").as_slice(),
        ),
        (
            mono_bytes,
            include_bytes!("../../fonts/DejaVuSansMono.ttf").as_slice(),
        ),
        (
            mono_bold_bytes,
            include_bytes!("../../fonts/DejaVuSansMono-Bold.ttf").as_slice(),
        ),
        (devanagari_bytes, DEVANAGARI_BYTES),
    ] {
        assert_eq!(read(), original);
        assert!(std::ptr::eq(read(), read()));
    }
}

#[test]
fn shared_cjk_asset_preserves_exact_bytes_identity_and_coverage() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("fonts/NotoSansCJKsc-Regular.otf");
    let bytes = read_cjk(&path).unwrap();
    assert_eq!(bytes.len(), CJK_LENGTH);
    let face = FontFace::from_bytes(CJK, &bytes, 0).unwrap();
    let line = super::super::shape_line(
        "漢字中文かな한글",
        &[face],
        24.0,
        super::super::Direction::Auto,
        None,
    );
    assert!(!line.glyphs.is_empty());
    assert!(line
        .glyphs
        .iter()
        .all(|glyph| glyph.face == CJK && glyph.glyph != 0));
    let mut changed = bytes.into_vec();
    changed[CJK_LENGTH / 2] ^= 1;
    assert!(validate_cjk(&changed).is_err());
    assert!(validate_cjk(&changed[..CJK_LENGTH - 1]).is_err());
    assert!(read_cjk(&path.join("absent")).is_err());
    assert!(read_cjk(path.parent().unwrap()).is_err());
}

#[test]
fn installed_font_directory_is_exclusive_and_build_layouts_have_sibling_assets() {
    assert_eq!(
        cjk_candidates(
            Some("/installed/fonts".into()),
            Some("/build/seeddesk".into())
        ),
        vec![PathBuf::from("/installed/fonts/cjk.otf")]
    );
    let paths = cjk_candidates(None, Some("/build/release/seeddesk".into()));
    assert_eq!(
        &paths[..3],
        &[
            PathBuf::from("/build/release/seeddesk-font-cjk"),
            PathBuf::from("/build/release/fonts/cjk.otf"),
            PathBuf::from("/build/fonts/cjk.otf"),
        ]
    );
    // The catalogue keeps one immutable byte owner and parsed face per process.
    let first = face(CJK).unwrap();
    assert!(std::ptr::eq(first, face(CJK).unwrap()));
    let a = cjk_bytes().unwrap();
    assert!(std::ptr::eq(a, cjk_bytes().unwrap()));
}

fn scratch(name: &str) -> PathBuf {
    let directory =
        std::env::temp_dir().join(format!("seeddesk-ui-fonts-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&directory);
    std::fs::create_dir_all(&directory).unwrap();
    directory
}

#[test]
fn a_program_started_without_seeddesk_runs_without_the_cjk_face() {
    // A release binary downloaded on its own: no installed directory, and
    // nothing beside it. Production adds no checkout path to these.
    let downloads = scratch("standalone");
    let executable = downloads.join("bin").join("standalone-app");
    let paths = runtime_cjk_candidates(Some(&executable));
    assert!(!paths.is_empty());
    assert_eq!(load_cjk(false, paths).unwrap(), None);
    // A location below a file rather than a directory is just as absent.
    seeddesk_atomic_file::write(downloads.join("bin"), b"not a directory").unwrap();
    assert_eq!(
        load_cjk(false, runtime_cjk_candidates(Some(&executable))).unwrap(),
        None
    );
    std::fs::remove_dir_all(&downloads).unwrap();
}

#[test]
fn seeddesk_named_and_damaged_faces_are_still_refused() {
    let runtime = scratch("refused");
    let error = load_cjk(true, cjk_candidates(Some(runtime.clone()), None)).unwrap_err();
    assert!(
        error.contains("Reinstall the complete SeedDesk runtime"),
        "{error}"
    );
    // A copy beside the executable that is not the bundled face is a broken
    // installation, not a program running on its own.
    seeddesk_atomic_file::write(runtime.join(CJK_ASSET), b"not the face").unwrap();
    let executable = runtime.join("seeddesk-mutator");
    let error = load_cjk(false, runtime_cjk_candidates(Some(&executable))).unwrap_err();
    assert!(error.contains("missing or damaged"), "{error}");
    std::fs::remove_file(runtime.join(CJK_ASSET)).unwrap();
    std::fs::copy(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("fonts/NotoSansCJKsc-Regular.otf"),
        runtime.join(CJK_ASSET),
    )
    .unwrap();
    let loaded = load_cjk(false, runtime_cjk_candidates(Some(&executable)))
        .unwrap()
        .unwrap();
    assert_eq!(loaded.len(), CJK_LENGTH);
    std::fs::remove_dir_all(&runtime).unwrap();
}

/// Han unification: the bundled face draws 誤 differently for mainland China,
/// Japan, Korea and Taiwan, and the shaping language picks which.
#[test]
fn chinese_characters_take_the_declared_implied_or_preferred_regional_forms() {
    use super::super::{shape_line, Direction, Language, Paragraph};
    // The process's one parsed face: parsing it again costs hundreds of MiB.
    let faces = [face(CJK).unwrap().clone()];
    let form = |text: &str, language: Language<'_>| {
        let at = text.find('誤').unwrap();
        let line = shape_line(text, &faces, 24.0, Direction::Auto, language);
        line.glyphs
            .iter()
            .find(|g| g.source.start == at)
            .unwrap()
            .glyph
    };
    let declared = |tag| Language {
        declared: Some(tag),
        preferred_han: None,
    };
    let preferred = |tag| Language {
        declared: None,
        preferred_han: Some(tag),
    };
    let none = Language::default();
    let mainland = form("誤", none);
    let [japanese, korean, taiwan] = ["ja", "ko", "zh-TW"].map(|tag| form("誤", declared(tag)));
    let mut distinct = vec![mainland, japanese, korean, taiwan];
    distinct.sort_unstable();
    distinct.dedup();
    assert_eq!(
        distinct.len(),
        4,
        "every region has its own form: {distinct:?}"
    );
    assert_eq!(form("誤り", none), japanese);
    assert_eq!(form("誤り", preferred("zh-TW")), japanese);
    assert_eq!(form("誤 한국", preferred("zh-TW")), korean);
    assert_eq!(form("誤", preferred("zh-TW")), taiwan);
    assert_eq!(form("誤り", declared("zh-TW")), taiwan);
    // A row of a paragraph knows the kana in its other rows.
    let paragraph = Paragraph::new("誤\nり".into(), Direction::Auto);
    let row = paragraph.shape_range(0..3, &faces, 24.0, none).unwrap();
    assert_eq!(row.glyphs[0].glyph, japanese);
    // Other scripts shape as with no language at all, preference or not.
    let latin = |language| shape_line("Ag", &faces, 24.0, Direction::Auto, language);
    assert_eq!(latin(preferred("ja")), latin(none));
}
