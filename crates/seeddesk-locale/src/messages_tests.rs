use super::*;

static WINDOWS: Catalog = Catalog::new(
    "windows",
    r#"{
    "{count} windows": {"one": "{count} window", "other": "{count} windows"},
    "Current time: {time}": "Current time: {time}"
}"#,
    r#"{
    "{count} windows": {"one": "{count} Fenster", "other": "{count} Fenster"},
    "Current time: {time}": "Aktuelle Uhrzeit: {time}"
}"#,
);
fn format(
    language: Language,
    key: &str,
    arguments: &[(&str, &str)],
    count: Option<u64>,
) -> Result<String, String> {
    WINDOWS.format(language, key, arguments, count)
}

#[test]
fn interpolation_is_not_reinterpreted_and_plurals_use_the_language() {
    assert_eq!(
        format(
            Language::German,
            "{count} windows",
            &[("count", "1")],
            Some(1)
        )
        .unwrap(),
        "1 Fenster"
    );
    assert_eq!(
        format(
            Language::English,
            "{count} windows",
            &[("count", "2")],
            Some(2)
        )
        .unwrap(),
        "2 windows"
    );
    assert_eq!(
        format(
            Language::German,
            "Current time: {time}",
            &[("time", "{count} ä")],
            None
        )
        .unwrap(),
        "Aktuelle Uhrzeit: {count} ä"
    );
}

static COMPONENT: Catalog = Catalog::new(
    "test",
    r#"{
    "open": "Open", "greeting": "Hello {name}",
    "items": {"one": "{count} item in {path}", "other": "{count} items in {path}"}
}"#,
    r#"{
    "items": {"one": "{count} Eintrag in {path}", "other": "{count} Einträge in {path}"},
    "greeting": "Hallo {name}", "open": "Öffnen"
}"#,
);

#[test]
fn component_catalogs_cache_and_select_explicit_keys_only() {
    assert_eq!(COMPONENT.component(), "test");
    COMPONENT.validate().unwrap();
    let first = COMPONENT.parsed().unwrap() as *const Catalogs;
    assert_eq!(COMPONENT.parsed().unwrap() as *const Catalogs, first);
    assert_eq!(COMPONENT.static_text(Language::German, "open"), "Öffnen");
    assert_eq!(COMPONENT.text(Language::English, "open").unwrap(), "Open");
    for key in ["Open", "Öffnen", "greeting", "items", "/external/path"] {
        assert!(COMPONENT.text(Language::German, key).is_err(), "{key}");
    }
    assert_eq!(
        COMPONENT
            .format(
                Language::German,
                "greeting",
                &[("name", "Open {name} /tmp/file")],
                None
            )
            .unwrap(),
        "Hallo Open {name} /tmp/file"
    );
    for (count, english, german) in [
        (0, "items", "Einträge"),
        (1, "item", "Eintrag"),
        (2, "items", "Einträge"),
        (u64::MAX, "items", "Einträge"),
    ] {
        for (language, noun) in [(Language::English, english), (Language::German, german)] {
            let number = count.to_string();
            assert_eq!(
                COMPONENT
                    .plural(
                        language,
                        "items",
                        count,
                        &[("count", &number), ("path", "{opaque}")]
                    )
                    .unwrap(),
                format!("{number} {noun} in {{opaque}}")
            );
        }
    }
    assert!(COMPONENT.plural(Language::English, "open", 1, &[]).is_err());
    assert!(COMPONENT
        .format(Language::English, "items", &[], None)
        .is_err());
    assert!(COMPONENT
        .format(Language::German, "greeting", &[], None)
        .is_err());
    assert!(COMPONENT
        .format(
            Language::German,
            "greeting",
            &[("name", "a"), ("name", "b")],
            None
        )
        .is_err());
}

#[test]
fn validation_rejects_broken_catalogs_in_both_languages_and_keeps_the_error() {
    for (english, german) in [
        ("bad", r#"{"a":"A"}"#),
        ("{}", "{}"),
        (r#"{"a":"A"}"#, r#"{"b":"B"}"#),
        (r#"{"a":"A","a":"B"}"#, r#"{"a":"A"}"#),
        (
            r#"{"a":{"one":"A","one":"B","other":"C"}}"#,
            r#"{"a":{"one":"A","other":"B"}}"#,
        ),
        (r#"{"a":"A"}"#, r#"{"a":{"one":"A","other":"B"}}"#),
        (r#"{"":"A"}"#, r#"{"":"A"}"#),
        (r#"{"a":""}"#, r#"{"a":"A"}"#),
        (r#"{"a":"A"}"#, r#"{"a":"   "}"#),
        (r#"{"a":"{x}"}"#, r#"{"a":"{y}"}"#),
        (r#"{"a":"{x}"}"#, r#"{"a":"{x"}"#),
        (r#"{"a":"A}"}"#, r#"{"a":"A}"}"#),
        (r#"{"a":"{}"}"#, r#"{"a":"{}"}"#),
        (r#"{"a":"{{x}}"}"#, r#"{"a":"{{x}}"}"#),
        (r#"{"a":"{two words}"}"#, r#"{"a":"{two words}"}"#),
        (r#"{"a":{"other":"A"}}"#, r#"{"a":{"other":"A"}}"#),
        (
            r#"{"a":{"one":"A","other":""}}"#,
            r#"{"a":{"one":"A","other":"B"}}"#,
        ),
        (
            r#"{"a":{"one":"A","other":"B"}}"#,
            r#"{"a":{"one":"A","other":"{x}"}}"#,
        ),
        (
            r#"{"a":{"one":"A","other":"B","few":"C"}}"#,
            r#"{"a":{"one":"A","other":"B","few":"C"}}"#,
        ),
    ] {
        let catalog = Catalog::new("broken", english, german);
        let error = catalog.validate().unwrap_err();
        assert!(error.starts_with("broken:"), "{error}");
        assert_eq!(catalog.validate().unwrap_err(), error);
    }
}

#[test]
fn message_size_limits_are_checked_before_expanding_opaque_values() {
    let value = "x".repeat(ARGUMENT_BYTES + 1);
    assert!(COMPONENT
        .format(Language::English, "greeting", &[("name", &value)], None)
        .is_err());
    let pattern = "{x}".repeat(5);
    let message = Message::Text(pattern);
    let value = "x".repeat(ARGUMENT_BYTES);
    assert!(render(&message, Language::English, &[("x", &value)], None).is_err());
    let message = Message::Text("{x}".repeat(4));
    assert_eq!(
        render(&message, Language::English, &[("x", &value)], None)
            .unwrap()
            .len(),
        MESSAGE_BYTES
    );
    assert!(placeholders(&"x".repeat(MESSAGE_BYTES + 1)).is_err());
}

#[test]
fn a_key_the_catalog_lacks_is_its_own_text() {
    assert_eq!(COMPONENT.text_or_key(Language::German, "open"), "Öffnen");
    assert_eq!(
        COMPONENT.text_or_key(Language::German, "user supplied"),
        "user supplied"
    );
}

#[test]
fn retained_messages_rerender_the_template_and_preserve_opaque_bytes() {
    let detail = "Öffnen/{name}\n2026-10-14T18:58:40Z\t1.25e-3\0".to_owned();
    let message = OwnedMessage::new(&COMPONENT, "greeting", &[("name", &detail)], None);
    let english = message.render(Language::English).unwrap();
    let german = message.clone().render(Language::German).unwrap();
    assert_eq!(
        english.strip_prefix("Hello ").unwrap().as_bytes(),
        detail.as_bytes()
    );
    assert_eq!(
        german.strip_prefix("Hallo ").unwrap().as_bytes(),
        detail.as_bytes()
    );
    assert_eq!(message.render(Language::English).unwrap(), english);
    let plural = OwnedMessage::new(
        &COMPONENT,
        "items",
        &[("count", "2"), ("path", "{path}")],
        Some(2),
    );
    assert_eq!(
        plural.render(Language::German).unwrap(),
        "2 Einträge in {path}"
    );
    assert!(OwnedMessage::new(&COMPONENT, "greeting", &[], None)
        .render(Language::German)
        .is_err());
    assert!(OwnedMessage::new(&COMPONENT, "missing", &[], None)
        .render(Language::German)
        .is_err());
    let long = "x".repeat(ARGUMENT_BYTES + 1);
    assert!(
        OwnedMessage::new(&COMPONENT, "greeting", &[("name", &long)], None)
            .render(Language::German)
            .is_err()
    );
}

#[test]
fn retained_message_equality_uses_catalog_identity_and_opaque_arguments() {
    static ANOTHER: Catalog = Catalog::new("test", r#"{"open":"Open"}"#, r#"{"open":"Öffnen"}"#);
    let message = OwnedMessage::new(&COMPONENT, "open", &[], None);
    assert_eq!(message, message.clone());
    assert_ne!(message, OwnedMessage::new(&ANOTHER, "open", &[], None));
    assert_ne!(
        message,
        OwnedMessage::new(&COMPONENT, "greeting", &[], None)
    );
    assert_ne!(
        message,
        OwnedMessage::new(&COMPONENT, "open", &[("unused", "opaque")], None)
    );
    assert_ne!(message, OwnedMessage::new(&COMPONENT, "open", &[], Some(1)));
}

#[test]
fn plural_forms_can_omit_an_unused_display_count_without_changing_language_parity() {
    let catalog = Catalog::new(
        "natural plural",
        r#"{"items":{"one":"An item","other":"{count} items"}}"#,
        r#"{"items":{"one":"Ein Eintrag","other":"{count} Einträge"}}"#,
    );
    catalog.validate().unwrap();
    assert_eq!(
        catalog
            .plural(Language::German, "items", 1, &[("count", "1")])
            .unwrap(),
        "Ein Eintrag"
    );
    assert_eq!(
        catalog
            .plural(Language::German, "items", 2, &[("count", "2")])
            .unwrap(),
        "2 Einträge"
    );
    assert!(
        catalog.plural(Language::German, "items", 2, &[]).is_err(),
        "the selector count does not supply a display argument"
    );
}

static CONTEXT: Catalog = Catalog::new(
    "context",
    r#"{"error":"Could not open {path}: {source}","wrap":"[{source}]"}"#,
    r#"{"error":"{path} konnte nicht geöffnet werden: {source}","wrap":"({source})"}"#,
);

#[test]
fn owned_message_arguments_rerender_the_source_in_the_context_language() {
    let detail = "Open {source} /tmp/Öffnen.txt";
    let source = OwnedMessage::new(&COMPONENT, "greeting", &[("name", detail)], None);
    let context = OwnedMessage::new(&CONTEXT, "error", &[("path", "/tmp/{path}.txt")], None)
        .with_message_argument("source", source);
    assert_eq!(context, context.clone());
    assert_eq!(
        context.render(Language::English).unwrap(),
        format!("Could not open /tmp/{{path}}.txt: Hello {detail}")
    );
    assert_eq!(
        context.render(Language::German).unwrap(),
        format!("/tmp/{{path}}.txt konnte nicht geöffnet werden: Hallo {detail}")
    );
    assert_eq!(
        context.render(Language::English).unwrap(),
        format!("Could not open /tmp/{{path}}.txt: Hello {detail}")
    );
    let changed = OwnedMessage::new(&CONTEXT, "error", &[("path", "/tmp/{path}.txt")], None)
        .with_message_argument("source", OwnedMessage::new(&COMPONENT, "open", &[], None));
    assert_ne!(
        context, changed,
        "equality includes source message identity"
    );
}

#[test]
fn owned_message_composition_bounds_depth_and_rendered_argument_size() {
    let mut message = OwnedMessage::new(&COMPONENT, "open", &[], None);
    for _ in 1..MESSAGE_DEPTH {
        message =
            OwnedMessage::new(&CONTEXT, "wrap", &[], None).with_message_argument("source", message);
    }
    assert_eq!(
        message.render(Language::English).unwrap(),
        format!(
            "{}Open{}",
            "[".repeat(MESSAGE_DEPTH - 1),
            "]".repeat(MESSAGE_DEPTH - 1)
        )
    );
    let too_deep =
        OwnedMessage::new(&CONTEXT, "wrap", &[], None).with_message_argument("source", message);
    assert!(too_deep
        .render(Language::English)
        .unwrap_err()
        .contains("nesting"));
    let detail = "x".repeat(ARGUMENT_BYTES);
    let source = OwnedMessage::new(&COMPONENT, "greeting", &[("name", &detail)], None);
    assert!(source.render(Language::English).is_ok());
    let oversized =
        OwnedMessage::new(&CONTEXT, "wrap", &[], None).with_message_argument("source", source);
    assert!(oversized
        .render(Language::English)
        .unwrap_err()
        .contains("argument is too long"));
}

#[test]
fn retained_byte_accounting_includes_spare_capacity_and_nested_opaque_storage() {
    let handle = std::mem::size_of::<OwnedMessage>();
    let body = std::mem::size_of::<OwnedMessageInner>();
    let slot = std::mem::size_of::<(String, Argument)>();
    assert_eq!(
        OwnedMessage::new(&COMPONENT, "open", &[], None).retained_bytes(),
        handle + body
    );

    let mut name = String::with_capacity(32);
    name.push_str("name");
    let mut detail = String::with_capacity(256);
    detail.push_str("{opaque} /tmp/Öffnen.txt");
    let mut arguments = Vec::with_capacity(4);
    let source_heap = body + arguments.capacity() * slot + name.capacity() + detail.capacity();
    arguments.push((name, Argument::Opaque(detail)));
    let source = OwnedMessage(Box::new(OwnedMessageInner {
        catalog: &COMPONENT,
        key: "greeting",
        arguments,
        count: None,
    }));
    assert_eq!(
        source.retained_bytes(),
        handle + source_heap,
        "counts capacities including unused vector slots"
    );

    let mut name = String::with_capacity(24);
    name.push_str("source");
    let mut arguments = Vec::with_capacity(3);
    let context_bytes = handle + body + arguments.capacity() * slot + name.capacity() + source_heap;
    arguments.push((name, Argument::Message(source)));
    let context = OwnedMessage(Box::new(OwnedMessageInner {
        catalog: &CONTEXT,
        key: "wrap",
        arguments,
        count: None,
    }));
    assert_eq!(
        context.retained_bytes(),
        context_bytes,
        "boxed source body is counted exactly once"
    );
    assert_eq!(
        context.render(Language::German).unwrap(),
        "(Hallo {opaque} /tmp/Öffnen.txt)"
    );
    assert_eq!(
        context.retained_bytes(),
        context_bytes,
        "static catalog parse and render temporaries are excluded"
    );

    let mut nested = OwnedMessage::new(&COMPONENT, "open", &[], None);
    for _ in 1..MESSAGE_DEPTH {
        nested =
            OwnedMessage::new(&CONTEXT, "wrap", &[], None).with_message_argument("source", nested);
    }
    assert_ne!(nested.retained_bytes(), usize::MAX);
    nested = OwnedMessage::new(&CONTEXT, "wrap", &[], None).with_message_argument("source", nested);
    assert_eq!(
        nested.retained_bytes(),
        usize::MAX,
        "deeper trees conservatively exceed any finite budget"
    );
}

static TRANSLATED: Catalog = Catalog::new(
    "translated",
    r#"{
    "open": "Open", "greeting": "Hello {name}", "only": "Only in English",
    "files": {"one": "{count} file", "other": "{count} files"}
}"#,
    r#"{
    "open": "Öffnen", "greeting": "Hallo {name}", "only": "Nur auf Englisch",
    "files": {"one": "{count} Datei", "other": "{count} Dateien"}
}"#,
)
.with_translations(&[
    (
        "pl",
        r#"{
    "open": "Otwórz", "greeting": "Cześć {name}",
    "files": {"one": "{count} plik", "few": "{count} pliki", "many": "{count} plików", "other": "{count} pliku"}
}"#,
    ),
    ("ja", r#"{"files": {"other": "{count} 個のファイル"}}"#),
]);

#[test]
fn added_languages_translate_what_they_have_and_show_english_for_the_rest() {
    TRANSLATED.validate().unwrap();
    assert_eq!(
        TRANSLATED.translated().collect::<Vec<_>>(),
        [Language::Polish, Language::Japanese]
    );
    assert_eq!(TRANSLATED.static_text(Language::Polish, "open"), "Otwórz");
    assert_eq!(
        TRANSLATED.static_text(Language::Polish, "only"),
        "Only in English"
    );
    assert_eq!(TRANSLATED.static_text(Language::Japanese, "open"), "Open");
    // A language the catalog does not translate at all is English.
    assert_eq!(TRANSLATED.static_text(Language::French, "open"), "Open");
    assert_eq!(
        TRANSLATED
            .format(Language::Polish, "greeting", &[("name", "Ola")], None)
            .unwrap(),
        "Cześć Ola"
    );
    for (count, expected) in [
        (1, "1 plik"),
        (3, "3 pliki"),
        (5, "5 plików"),
        (22, "22 pliki"),
        (25, "25 plików"),
    ] {
        let shown = count.to_string();
        assert_eq!(
            TRANSLATED
                .plural(Language::Polish, "files", count, &[("count", &shown)])
                .unwrap(),
            expected
        );
    }
    assert_eq!(
        TRANSLATED
            .plural(Language::Japanese, "files", 1, &[("count", "1")])
            .unwrap(),
        "1 個のファイル"
    );
    // English's own rules choose a fallback English form.
    assert_eq!(
        TRANSLATED
            .plural(Language::French, "files", 1, &[("count", "1")])
            .unwrap(),
        "1 file"
    );
    assert!(TRANSLATED.text(Language::Polish, "missing").is_err());
}

#[test]
fn added_translations_must_fit_their_english_and_name_an_added_language() {
    const ENGLISH: &str =
        r#"{"a": "Open {path}", "n": {"one": "One file", "other": "{count} files"}}"#;
    const GERMAN: &str =
        r#"{"a": "{path} öffnen", "n": {"one": "Eine Datei", "other": "{count} Dateien"}}"#;
    for (tag, added) in [
        ("fr", "{}"),
        ("fr", r#"{"gone": "Parti"}"#),
        ("fr", r#"{"a": "Ouvrir {chemin}"}"#),
        (
            "fr",
            r#"{"a": {"one": "Ouvrir {path}", "many": "Ouvrir {path}", "other": "Ouvrir {path}"}}"#,
        ),
        ("fr", r#"{"n": "{count} fichiers"}"#),
        (
            "fr",
            r#"{"n": {"one": "Un fichier", "other": "{count} fichiers"}}"#,
        ),
        (
            "fr",
            r#"{"n": {"one": "Un fichier", "many": "{count} de fichiers", "other": "Des fichiers"}}"#,
        ),
        (
            "fr",
            r#"{"n": {"one": "{x}", "many": "{count} de fichiers", "other": "{count} fichiers"}}"#,
        ),
        ("ja", r#"{"n": {"one": "1", "other": "{count}"}}"#),
        ("de", r#"{"a": "{path} öffnen"}"#),
        ("en", r#"{"a": "Open {path}"}"#),
        ("xx", r#"{"a": "Open {path}"}"#),
        ("pt-BR", r#"{"a": "Abrir {path}"}"#),
    ] {
        let translations: &'static [(&'static str, &'static str)] =
            Box::leak(Box::new([(tag, added)]));
        // Each case is its own catalog; leaking a few bytes keeps the
        // declaration static, as real catalogs are.
        let catalog = Catalog::new("added", ENGLISH, GERMAN).with_translations(translations);
        let error = catalog.validate().unwrap_err();
        assert!(error.starts_with("added"), "{tag} {added}: {error}");
    }
    let catalog = Catalog::new("twice", ENGLISH, GERMAN).with_translations(&[
        ("fr", r#"{"a": "Ouvrir {path}"}"#),
        ("fr", r#"{"a": "Ouvrir {path}"}"#),
    ]);
    assert!(catalog.validate().is_err());
    let fine = Catalog::new("fine", ENGLISH, GERMAN).with_translations(&[(
        "fr",
        r#"{"n": {"one": "Un fichier", "many": "{count} de fichiers", "other": "{count} fichiers"}}"#,
    )]);
    fine.validate().unwrap();
}

#[test]
fn preparing_a_language_leaves_unused_translations_unparsed() {
    let catalog = Catalog::new("lazy", r#"{"open":"Open"}"#, r#"{"open":"Öffnen"}"#)
        .with_translations(&[("fr", r#"{"open":"Ouvrir"}"#), ("ja", "invalid JSON")]);
    catalog.prepare(Language::English).unwrap();
    assert!(catalog.added.iter().all(|parsed| parsed.get().is_none()));
    catalog.prepare(Language::French).unwrap();
    assert_eq!(catalog.text(Language::French, "open").unwrap(), "Ouvrir");
    for language in Language::ALL {
        assert_eq!(
            catalog.added[language.index()].get().is_some(),
            language == Language::French,
            "{}",
            language.tag()
        );
    }
    // Bad unused translations still fail explicit validation and fail when
    // selected, without preventing another language from being prepared.
    assert!(catalog.prepare(Language::Japanese).is_err());
    assert!(catalog.validate().is_err());
}

/// An installed file as `scripts/localization_catalogs.py` writes it, for
/// `{tag: {component: catalog source}}` in tag order.
fn indexed(sections: &[(&str, serde_json::Value)]) -> Vec<u8> {
    let mut index = serde_json::Map::new();
    let mut body = Vec::new();
    for (tag, section) in sections {
        let section = section.to_string();
        index.insert(
            (*tag).into(),
            serde_json::json!([body.len(), section.len()]),
        );
        body.extend_from_slice(section.as_bytes());
    }
    let mut image = shared::FORMAT.to_vec();
    image.extend_from_slice(serde_json::Value::Object(index).to_string().as_bytes());
    image.push(b'\n');
    image.extend_from_slice(&body);
    image
}

#[test]
fn installed_shared_catalogs_yield_one_catalog_and_keep_only_what_fits() {
    let bundle = indexed(&[
        (
            "fr",
            serde_json::json!({
                "fixture": "{\"open\": \"Ouvrir\", \"greeting\": \"Bonjour {nom}\", \"gone\": \"Parti\"}",
                "other": "{\"a\": \"Autre\"}"
            }),
        ),
        ("ja", serde_json::json!({"fixture": "{\"open\": \"開く\"}"})),
    ]);
    let french = shared::pick(&bundle, "fixture", "fr").unwrap();
    assert!(french.contains("Ouvrir"));
    assert_eq!(
        shared::pick(&bundle, "fixture", "ja").as_deref(),
        Some("{\"open\": \"開く\"}")
    );
    assert_eq!(shared::pick(&bundle, "fixture", "pl"), None);
    assert_eq!(shared::pick(&bundle, "missing", "fr"), None);
    assert_eq!(shared::pick(b"[]", "fixture", "fr"), None);
    assert_eq!(shared::pick(b"not json", "fixture", "fr"), None);
    let absent = std::env::temp_dir().join("seeddesk-no-such-shared-catalogs/catalogs.json");
    assert_eq!(shared::read(&absent, "fixture", "fr"), None);
    let english: Messages = serde_json::from_str::<UniqueMap<Message>>(
        r#"{"open": "Open", "greeting": "Hello {name}"}"#,
    )
    .unwrap()
    .0;
    // The installed runtime may come from another build than this program:
    // a mismatched placeholder and an unknown key are skipped, not refused.
    let fitting = shared::fitting(&english, &french, Language::French);
    assert_eq!(fitting.keys().collect::<Vec<_>>(), ["open"]);
    assert!(shared::fitting(&english, "not json", Language::French).is_empty());
}

#[test]
fn an_installed_file_is_read_by_its_index_and_an_unindexed_one_whole() {
    let directory = std::env::temp_dir().join(format!(
        "seeddesk-locale-shared-catalogs-{}",
        std::process::id()
    ));
    std::fs::create_dir_all(&directory).unwrap();
    let path = directory.join(shared::INSTALLED);
    let bundle = indexed(&[
        (
            "fr",
            serde_json::json!({"fixture": "{\"open\": \"Ouvrir\"}"}),
        ),
        (
            "pl",
            serde_json::json!({"fixture": "{\"open\": \"Otwórz\"}"}),
        ),
    ]);
    #[allow(clippy::disallowed_methods)]
    // atomic-write: exempt private unit-test fixture read synchronously on the next line
    std::fs::write(&path, &bundle).unwrap();
    assert_eq!(
        shared::read(&path, "fixture", "pl").as_deref(),
        Some("{\"open\": \"Otwórz\"}")
    );
    assert_eq!(shared::read(&path, "fixture", "ja"), None);
    // An index naming bytes past the end of the file yields nothing.
    let mut short = bundle.clone();
    short.truncate(short.len() - 1);
    #[allow(clippy::disallowed_methods)]
    // atomic-write: exempt private unit-test fixture read synchronously on the next line
    std::fs::write(&path, &short).unwrap();
    assert_eq!(shared::read(&path, "fixture", "pl"), None);
    assert_eq!(shared::pick(&short, "fixture", "pl"), None);
    // A section larger than one language may be is not read.
    let mut oversize = shared::FORMAT.to_vec();
    oversize.extend_from_slice(b"{\"fr\":[0,16777217]}\n{}");
    #[allow(clippy::disallowed_methods)]
    // atomic-write: exempt private unit-test fixture read synchronously on the next line
    std::fs::write(&path, &oversize).unwrap();
    assert_eq!(shared::read(&path, "fixture", "fr"), None);
    // A runtime installed before the file was indexed by language.
    let unindexed = serde_json::json!({"fixture": {"fr": "{\"open\": \"Ouvrir\"}"}}).to_string();
    #[allow(clippy::disallowed_methods)]
    // atomic-write: exempt private unit-test fixture read synchronously on the next line
    std::fs::write(&path, &unindexed).unwrap();
    assert_eq!(
        shared::read(&path, "fixture", "fr").as_deref(),
        Some("{\"open\": \"Ouvrir\"}")
    );
    assert_eq!(
        shared::pick(unindexed.as_bytes(), "fixture", "fr").as_deref(),
        Some("{\"open\": \"Ouvrir\"}")
    );
    std::fs::remove_dir_all(&directory).unwrap();
}

#[test]
fn what_a_translation_leaves_out_is_named() {
    let english =
        r#"{"Open": "Open", "Save": "Save", "items": {"one": "{count}", "other": "{count}"}}"#;
    assert_eq!(
        untranslated(english, r#"{"Save": "Enregistrer"}"#).unwrap(),
        ["Open", "items"]
    );
    assert!(untranslated(english, english).unwrap().is_empty());
    assert!(untranslated(english, "{").is_err());
}
