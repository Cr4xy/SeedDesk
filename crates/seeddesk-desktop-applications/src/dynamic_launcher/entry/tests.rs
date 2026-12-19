use super::*;

const OWNED_ICON: &str = "/owned/icon.png";

#[track_caller]
fn entry(command: &str, fields: &str) -> ValidatedEntry {
    parse(format!("[Desktop Entry]\nType=Application\nExec={command}\n{fields}").as_bytes())
        .unwrap()
}

fn render_approved(entry: &ValidatedEntry) -> Result<String, EntryError> {
    entry.render("Approved", Path::new(OWNED_ICON))
}

fn expansion<'a>(name: &'a str, files: &'a [&'a str], uris: &'a [&'a str]) -> Expansion<'a> {
    Expansion {
        name,
        icon_path: Path::new(OWNED_ICON),
        desktop_file: None,
        files,
        uris,
    }
}

#[track_caller]
fn expand(entry: &ValidatedEntry) -> Vec<String> {
    entry
        .exec()
        .expand(Expansion {
            name: "Approved %f \"name\"",
            icon_path: Path::new("/owned icons/approved%u.png"),
            desktop_file: Some(Path::new("/owned entries/approved.desktop")),
            files: &[],
            uris: &[],
        })
        .unwrap()
}

#[track_caller]
fn assert_rejects_fields(cases: &[&str]) {
    for fields in cases {
        let text = format!("[Desktop Entry]\nType=Application\nExec=browser\n{fields}\n");
        assert!(parse(text.as_bytes()).is_err(), "accepted {fields:?}");
    }
}

#[test]
fn approved_metadata_replaces_deceptive_install_values_and_localizations() {
    let parsed = entry("browser %c %i", "Name=Unapproved\nName[de]=Also unapproved\nIcon=/untrusted/icon.png\nIcon[de]=untrusted-theme\n");
    let text = parsed
        .render(
            "Approved %f \"name\"",
            Path::new("/owned icons/approved%u.png"),
        )
        .unwrap();
    assert!(text.contains("Name=Approved\\s%f\\s\"name\"\n"));
    assert!(text.contains("Icon=/owned\\sicons/approved%u.png\n"));
    assert!(!text.contains("unapproved") && !text.contains("Unapproved"));
    assert!(!text.contains("[de]") && !text.contains("untrusted"));
    assert_eq!(
        expand(&parsed),
        [
            "browser",
            "Approved %f \"name\"",
            "--icon",
            "/owned icons/approved%u.png"
        ]
    );
    let reparsed = parse(text.as_bytes()).unwrap();
    assert_eq!(parsed.exec(), reparsed.exec());
}

#[test]
fn duplicate_groups_keys_invalid_utf8_and_controls_are_rejected() {
    assert_rejects_fields(&[
        "Exec=other",
        "Name=x\nName=x",
        "Name[de]=x\nName[de]=y",
        "[Desktop Entry]",
        "[Desktop Action bad]\nExec=other",
        "Broken",
        "Name=x\0y",
        "Name=x\ty",
        "Name[de][en]=x",
    ]);
    for text in [
        "Type=Application\n[Desktop Entry]\nExec=browser\n",
        "[Desktop Entry]\nType=Application\nExec=browser\r",
        "[Desktop Entry]\nType=Link\nExec=browser\n",
        "[Desktop Entry]\nExec=browser\n",
        "[Desktop Entry]\nType=Application\n",
    ] {
        assert!(parse(text.as_bytes()).is_err(), "accepted {text:?}");
    }
    assert_eq!(parse(b"\xff").unwrap_err(), EntryError::InvalidUtf8);
    assert_eq!(
        parse(&vec![b'a'; MAX_ENTRY_BYTES + 1]).unwrap_err(),
        EntryError::TooLarge
    );
    assert!(
        parse(b"# Synthetic entry\r\n[Desktop Entry]\r\nType=Application\r\nExec=browser\r\n")
            .is_ok()
    );
}

#[test]
fn desktop_escapes_are_strict_and_canonical_strings_round_trip() {
    let parsed = entry(
        "browser",
        r"Comment=Two\swords\\end
GenericName[de]=Beispiel
Keywords=semi\;colon;two\swords;100%;\;
Categories=Network;WebBrowser
MimeType=text/html;
TryExec=/opt/browser
StartupWMClass=Example
StartupNotify=true
Version=1.5
",
    );
    let text = render_approved(&parsed).unwrap();
    assert_eq!(parse(text.as_bytes()).unwrap(), parsed);
    assert_eq!(parsed.try_exec(), Some("/opt/browser"));
    assert!(text.contains("Keywords=semi\\;colon;two\\swords;100%;\\;;\n"));
    assert_rejects_fields(&[
        r"Comment=bad\q",
        r"Icon=bad\q",
        r"Name=bad\",
        r"Comment=bad\n",
        r"Keywords=bad\r;",
        "Categories=非ASCII;",
        "Hidden=TRUE",
    ]);
}

#[test]
fn exec_quotes_preserve_whole_argv_and_two_escape_stages() {
    let source = r#"/opt/browser "" "two words" "\\$HOME \\\\ \\` \\"" 100%%f"#;
    let parsed = entry(source, "");
    assert_eq!(parsed.command_source(), source);
    assert_eq!(parsed.exec().executable(), "/opt/browser");
    assert_eq!(
        expand(&parsed),
        ["/opt/browser", "", "two words", "$HOME \\ ` \"", "100%f"]
    );
    let literal: &ExecArgument = &parsed.exec().arguments()[4];
    assert_eq!(literal.parts, [ExecPart::Literal("100%f".to_owned())]);
}

#[test]
fn malformed_exec_quoting_reserved_characters_and_unknown_codes_fail() {
    for source in [
        "",
        "\"\"",
        "browser \"unfinished",
        "browser half\"quote\"",
        "browser \"quoted\"suffix",
        "browser 'single'",
        "browser $HOME",
        "browser ~user",
        "browser x;y",
        "browser a|b",
        "browser a&b",
        "browser >file",
        "browser *",
        "browser ?",
        "browser #comment",
        "browser (arg)",
        "browser `command`",
        "browser %",
        "browser %x",
        "browser %1",
        "browser \"%c\"",
        "browser \"%f\"",
        "browser \"$HOME\"",
        "browser \"`command`\"",
        r"browser \q",
        r#"browser "\\q""#,
        "browser=bad",
        "relative/browser",
        "%c arg",
        "%i arg",
        "browser 非ASCII",
        r"browser arg\n",
        r"browser arg\t",
        r"browser arg\r",
    ] {
        assert!(exec::parse_exec(source).is_err(), "accepted {source:?}");
    }
}

#[test]
fn field_codes_remain_typed_and_expand_once_without_resources() {
    let parsed = entry(
        "browser --name=%c --entry=%k %i %u %%f %d %D %n %N %v %m",
        "",
    );
    assert!(parsed.exec().arguments()[4]
        .parts
        .contains(&ExecPart::Field(FieldCode::Uri)));
    assert_eq!(
        expand(&parsed),
        [
            "browser",
            "--name=Approved %f \"name\"",
            "--entry=/owned entries/approved.desktop",
            "--icon",
            "/owned icons/approved%u.png",
            "%f",
        ]
    );
    for code in ["%f", "%F", "%u", "%U"] {
        assert_eq!(
            expand(&entry(&format!("browser {code} end"), "")),
            ["browser", "end"]
        );
    }
    assert_eq!(
        expand(&entry("browser before%fafter", "")),
        ["browser", "beforeafter"]
    );
}

#[test]
fn resource_expansion_preserves_boundaries_and_rejects_multiple_or_embedded_lists() {
    for source in [
        "browser %f %f",
        "browser %f %u",
        "browser %F %U",
        "browser x%F",
        "browser %Utail",
        "browser --icon=%i",
        "browser %F%c",
    ] {
        assert!(exec::parse_exec(source).is_err(), "accepted {source:?}");
    }
    let files = ["/one file%u", "/two\"files"];
    let uris = [
        "https://example.invalid/a%20b?x=%f",
        "https://example.invalid/other",
    ];
    for (code, expected) in [
        ("%F", vec!["browser", files[0], files[1]]),
        ("%U", vec!["browser", uris[0], uris[1]]),
        ("--file=%f", vec!["browser", "--file=/one file%u"]),
        ("%u", vec!["browser", uris[0]]),
    ] {
        let parsed = entry(&format!("browser {code}"), "");
        assert_eq!(
            parsed
                .exec()
                .expand(expansion("Approved", &files, &uris))
                .unwrap(),
            expected
        );
    }
    assert_eq!(
        entry("browser %k", "")
            .exec()
            .expand(expansion("Approved", &[], &[]))
            .unwrap(),
        ["browser"]
    );
}

#[test]
fn supported_visibility_is_preserved_and_malformed_visibility_fails() {
    let parsed = entry(
        "browser",
        "Hidden=true\nNoDisplay=true\nOnlyShowIn=SeedDesk;Other;\nNotShowIn=Elsewhere;\n",
    );
    let rendered = render_approved(&parsed).unwrap();
    assert_eq!(parse(rendered.as_bytes()).unwrap(), parsed);
    assert!(rendered.contains("Hidden=true\n") && rendered.contains("NoDisplay=true\n"));
    assert!(
        rendered.contains("OnlyShowIn=SeedDesk;Other;\n")
            && rendered.contains("NotShowIn=Elsewhere;\n")
    );
    assert_rejects_fields(&[
        "Hidden=0",
        "NoDisplay=TRUE",
        "OnlyShowIn=SeedDesk;\nOnlyShowIn=Other;",
        "OnlyShowIn=SeedDesk;\nNotShowIn=SeedDesk;",
        "NotShowIn=Elsewhere;;",
        "OnlyShowIn=two words;",
        r"OnlyShowIn=bad\q;",
        "NotShowIn=非ASCII;",
    ]);
    assert!(render_approved(&entry("browser", "OnlyShowIn=\nNotShowIn=\n")).is_ok());
}

#[test]
fn unsupported_execution_keys_fail_and_parse_never_authorizes_a_command() {
    assert_rejects_fields(&[
        "Terminal=true",
        "DBusActivatable=true",
        "Path=/arbitrary",
        "Actions=Other;",
        "ExecArg=--new",
        "X-Run-Command=other",
        "Exec[de]=other",
        "TryExec=relative/program",
    ]);
    assert!(render_approved(&entry("browser", "Terminal=false\nDBusActivatable=false\n")).is_ok());
    // The API only returns source and argv for the parent to authorize. Even a
    // syntactically valid arbitrary executable gains no binding here.
    assert_eq!(
        entry("/arbitrary/new-program arg", "").exec().executable(),
        "/arbitrary/new-program"
    );
}

#[test]
fn rendering_and_expansion_reject_invalid_approved_metadata() {
    let parsed = entry("browser %c %i", "");
    for name in ["", "   ", "Name\0bad", "Name\nHidden=true"] {
        assert!(parsed.render(name, Path::new(OWNED_ICON)).is_err());
        assert!(parsed.exec().expand(expansion(name, &[], &[])).is_err());
    }
    assert!(validate_name(&"a".repeat(MAX_NAME_BYTES + 1)).is_err());
    for icon in [
        "relative.png",
        "/owned/icon.svg",
        "/owned/../icon.png",
        "/owned/icon.png\nHidden=true",
    ] {
        assert!(parsed.render("Approved", Path::new(icon)).is_err());
    }
    assert!(parsed
        .exec()
        .expand(expansion("Approved", &["NUL\0resource"], &[]))
        .is_err());
}

#[test]
fn bound_absolute_commands_preserve_single_pass_arguments_and_availability() {
    let executable = Path::new("/opt/frozen images/browser$`%\"\\binary");
    for source in [
        r#"browser "" "two words" "\\$HOME \\\\ \\` \\"" 100%%f %c %i %k"#,
        "browser --resource=%f",
        "browser %U",
    ] {
        let original = entry(source, "TryExec=browser\nNoDisplay=false\n");
        let bound = original.with_executable(executable).unwrap();
        let values = || Expansion {
            name: "Approved %u name",
            icon_path: Path::new("/owned/icon%f.png"),
            desktop_file: Some(Path::new("/owned/entry.desktop")),
            files: &["/one %c file"],
            uris: &["https://example.org/%f"],
        };
        let before = original.exec().expand(values()).unwrap();
        let after = bound.exec().expand(values()).unwrap();
        assert_eq!(&before[1..], &after[1..]);
        assert_eq!(after[0], executable.to_str().unwrap());
        assert_eq!(bound.try_exec(), executable.to_str());
        let rendered = render_approved(&bound).unwrap();
        assert_eq!(parse(rendered.as_bytes()).unwrap(), bound);
        assert_eq!(original.exec().executable(), "browser");
    }
}

#[test]
fn binding_an_executable_checks_shape_without_resolving_paths_or_granting_authority() {
    let parsed = entry("browser %c", "");
    for path in [
        "browser",
        "./browser",
        "/opt/../browser",
        "/opt/browser=bad",
        "/opt/非ASCII",
        "/opt/browser\n",
    ] {
        assert!(parsed.with_executable(Path::new(path)).is_err(), "{path:?}");
    }
    // Syntax normalization performs no filesystem lookup. Only the caller's
    // authenticated current-image/recipe policy may choose this pathname.
    assert!(parsed
        .with_executable(Path::new("/nonexistent/policy-selected/browser"))
        .is_ok());
}
