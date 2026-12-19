use super::*;
use serde_json::json;

fn render() -> FunctionInfo {
    FunctionInfo {
        name: "render_frame".into(),
        description: "Render one frame of the program.".into(),
        parameters: vec![
            Parameter {
                name: "seconds".into(),
                description: "Where in the program.".into(),
                kind: Type::number(Some(0.0), None),
                required: true,
            },
            Parameter {
                name: "width".into(),
                description: "Picture width.".into(),
                kind: Type::integer(Some(1), Some(4096)),
                required: false,
            },
        ],
        result: Type::Picture,
        destructive: false,
    }
}

fn description() -> Description {
    Description {
        build_id: "unidentified-build".into(),
        commands: vec![CommandInfo {
            command: 3,
            name: "Start".into(),
            group: String::new(),
            detail: String::new(),
            shortcut: "Space".into(),
            enabled: true,
            checked: false,
        }],
        functions: vec![render()],
        controls: Vec::new(),
        controls_complete: true,
    }
}

#[test]
fn requests_keep_their_wire_names() {
    for (request, wire) in [
        (Request::Describe, json!({"call": "describe"})),
        (
            Request::Command { command: 7 },
            json!({"call": "command", "command": 7}),
        ),
        (
            Request::Press {
                control: "start".into(),
                revision: "00ff".into(),
            },
            json!({"call": "press", "control": "start", "revision": "00ff"}),
        ),
        (
            Request::Function {
                function: "seek".into(),
                arguments: json!({"seconds": 2.5}).as_object().unwrap().clone(),
            },
            json!({"call": "function", "function": "seek", "arguments": {"seconds": 2.5}}),
        ),
    ] {
        assert_eq!(serde_json::to_value(&request).unwrap(), wire);
        assert_eq!(serde_json::from_value::<Request>(wire).unwrap(), request);
        request.validate().unwrap();
    }
}

#[test]
fn requests_are_bounded_before_they_are_sent() {
    let named = |function: &str| Request::Function {
        function: function.into(),
        arguments: Map::new(),
    };
    assert!(named("Seek").validate().is_err());
    assert!(named("1seek").validate().is_err());
    assert!(named(&"s".repeat(MAX_NAME_BYTES + 1)).validate().is_err());
    let oversized = Request::Function {
        function: "edit".into(),
        arguments: json!({"code": "x".repeat(MAX_REQUEST_BYTES)})
            .as_object()
            .unwrap()
            .clone(),
    };
    assert!(oversized.validate().is_err());
    let control = Request::Press {
        control: String::new(),
        revision: "1".into(),
    };
    assert!(control.validate().is_err());
}

#[test]
fn arguments_follow_the_declared_parameters() {
    let render = render();
    let arguments = |value: Value| value.as_object().unwrap().clone();
    render
        .check_arguments(&arguments(json!({"seconds": 1.5, "width": 640})))
        .unwrap();
    render
        .check_arguments(&arguments(json!({"seconds": 0})))
        .unwrap();
    for (wrong, why) in [
        (json!({}), "needs the argument seconds"),
        (json!({"seconds": -1}), "outside"),
        (json!({"seconds": "soon"}), "expected a number"),
        (json!({"seconds": 1, "width": 1.5}), "whole number"),
        (
            json!({"seconds": 1, "height": 3}),
            "no parameter named height",
        ),
    ] {
        let error = render.check_arguments(&arguments(wrong)).unwrap_err();
        assert!(error.contains(why), "{error}");
    }
}

#[test]
fn a_function_result_must_be_what_it_declares() {
    let render = render();
    let mut reply = Reply::done(Value::Null);
    assert!(render.check_result(&reply).is_err());
    reply.picture = Some(Picture {
        width: 640,
        height: 360,
    });
    render.check_result(&reply).unwrap();
    render.check_result(&Reply::refused("busy")).unwrap();

    let diagnostics = Type::list(
        Type::Record {
            fields: vec![
                Field {
                    name: "line".into(),
                    description: String::new(),
                    kind: Type::integer(Some(1), None),
                    optional: false,
                },
                Field {
                    name: "hint".into(),
                    description: String::new(),
                    kind: Type::text(200),
                    optional: true,
                },
            ],
        },
        8,
    );
    diagnostics
        .check(&json!([{"line": 3}, {"line": 4, "hint": null}, {"line": 5, "hint": "x"}]))
        .unwrap();
    assert!(diagnostics.check(&json!([{"line": 0}])).is_err());
    assert!(diagnostics.check(&json!([{"hint": "x"}])).is_err());
    assert!(diagnostics
        .check(&json!([{"line": 1, "other": 1}]))
        .is_err());
}

#[test]
fn declarations_are_bounded_and_parameters_take_only_scalars() {
    description().validate().unwrap();
    let mut listed = render();
    listed.parameters[0].kind = Type::list(Type::Boolean, 3);
    assert!(listed.validate().is_err());
    let mut nested = render();
    nested.result = Type::list(
        Type::list(Type::list(Type::list(Type::Boolean, 1), 1), 1),
        1,
    );
    assert!(nested.validate().is_err());
    let mut picture_inside = render();
    picture_inside.result = Type::list(Type::Picture, 2);
    assert!(picture_inside.validate().is_err());
    let mut twice = description();
    twice.functions.push(render());
    assert!(twice.validate().is_err());
    let mut unnamed = description();
    unnamed.functions[0].description = " ".into();
    assert!(unnamed.validate().is_err());
}

#[test]
fn replies_carry_only_what_their_call_permits() {
    let describe = Request::Describe;
    let mut described = Reply::done(Value::Null);
    assert!(described.validate_for(&describe).is_err());
    described.description = Some(description());
    described.validate_for(&describe).unwrap();
    assert!(described
        .validate_for(&Request::Command { command: 3 })
        .is_err());

    let function = Request::Function {
        function: "render_frame".into(),
        arguments: Map::new(),
    };
    Reply::done(json!(4)).validate_for(&function).unwrap();
    assert!(Reply::done(json!(4))
        .validate_for(&Request::Command { command: 3 })
        .is_err());
    let mut refused = Reply::refused("no");
    refused.value = json!(1);
    assert!(refused.validate_for(&function).is_err());
    let mut huge = Reply::done(Value::Null);
    huge.picture = Some(Picture {
        width: 4096,
        height: 4096,
    });
    assert!(huge.validate_for(&function).is_err());
    assert!(Reply::done(json!("x".repeat(MAX_REPLY_BYTES)))
        .validate_for(&function)
        .is_err());
}

#[test]
fn a_png_header_names_its_size_without_decoding() {
    let mut png = b"\x89PNG\r\n\x1a\n\0\0\0\x0dIHDR".to_vec();
    png.extend_from_slice(&640_u32.to_be_bytes());
    png.extend_from_slice(&360_u32.to_be_bytes());
    png.extend_from_slice(&[8, 6, 0, 0, 0, 0, 0, 0, 0]);
    assert_eq!(png_dimensions(&png), Some((640, 360)));
    assert_eq!(png_dimensions(&png[..20]), None);
    png[1] = b'J';
    assert_eq!(png_dimensions(&png), None);
}

fn import() -> FunctionInfo {
    FunctionInfo {
        name: "import_file".into(),
        description: "Bring a file into the library.".into(),
        parameters: vec![
            Parameter {
                name: "file".into(),
                description: "The file to bring in.".into(),
                kind: Type::file(&["audio/*", "video/mp4"], 1000),
                required: true,
            },
            Parameter {
                name: "subtitles".into(),
                description: "Its subtitles.".into(),
                kind: Type::file(&["text/vtt"], 100),
                required: false,
            },
            Parameter {
                name: "title".into(),
                description: "What to call it.".into(),
                kind: Type::text(64),
                required: false,
            },
        ],
        result: Type::Nothing,
        destructive: false,
    }
}

fn delivered(name: &str, size: u64) -> DeliveredFile {
    DeliveredFile {
        name: name.into(),
        size,
    }
}

#[test]
fn a_file_is_a_parameter_with_kinds_and_a_plausible_size() {
    assert!(import().validate().is_ok());
    assert_eq!(
        serde_json::to_value(Type::file(&["audio/*"], 5)).unwrap(),
        json!({"type": "file", "kinds": ["audio/*"], "max_bytes": 5})
    );
    let mut result = import();
    result.result = Type::file(&["audio/*"], 5);
    assert!(result.validate().is_err(), "a result is never a file");
    let mut nested = import();
    nested.result = Type::list(Type::file(&["audio/*"], 5), 2);
    assert!(nested.validate().is_err());
    for kinds in [
        &[][..],
        &["audio"][..],
        &["Audio/*"][..],
        &["*/mp4"][..],
        &["audio/ mp4"][..],
    ] {
        let mut invalid = import();
        invalid.parameters[0].kind = Type::file(kinds, 5);
        assert!(invalid.validate().is_err(), "{kinds:?}");
    }
    let mut empty = import();
    empty.parameters[0].kind = Type::file(&["*/*"], 0);
    assert!(empty.validate().is_err());
}

#[test]
fn the_agent_names_a_file_by_its_absolute_path() {
    let function = import();
    let call = |file: Value| json!({ "file": file }).as_object().unwrap().clone();
    assert!(function
        .check_arguments(&call(json!("/work/take-1/footage.mp4")))
        .is_ok());
    for refused in [
        json!("footage.mp4"),
        json!(3),
        json!(format!("/{}", "a".repeat(4096))),
        json!("/work/a\0b"),
    ] {
        assert!(
            function.check_arguments(&call(refused.clone())).is_err(),
            "{refused}"
        );
    }
    assert!(function
        .check_arguments(&json!({"title": "x"}).as_object().unwrap().clone())
        .is_err());
}

#[test]
fn delivered_files_are_checked_against_their_parameters() {
    let function = import();
    let arguments = |value: Value| value.as_object().unwrap().clone();
    assert!(function
        .check_delivered(
            &arguments(json!({"file": 0, "title": "Take"})),
            &[delivered("take.MP4", 1000)]
        )
        .is_ok());
    assert!(function
        .check_delivered(
            &arguments(json!({"file": 1, "subtitles": 0})),
            &[delivered("take.vtt", 10), delivered("voice.ogg", 10)]
        )
        .is_ok());
    for (value, files, expected) in [
        (
            json!({"file": 0}),
            vec![delivered("take.mkv", 10)],
            "video/x-matroska",
        ),
        (
            json!({"file": 0}),
            vec![delivered("voice.ogg", 1001)],
            "at most 1000",
        ),
        (
            json!({"file": 1}),
            vec![delivered("voice.ogg", 1)],
            "no file arrived",
        ),
        (
            json!({"file": "/work/voice.ogg"}),
            vec![delivered("voice.ogg", 1)],
            "no file arrived",
        ),
        (
            json!({"file": 0, "subtitles": 0}),
            vec![delivered("voice.ogg", 1)],
            "passed twice",
        ),
        (
            json!({"file": 0}),
            vec![delivered("voice.ogg", 1), delivered("other.ogg", 1)],
            "no argument names",
        ),
        (json!({"title": "x"}), vec![], "needs the argument file"),
        (
            json!({"file": 0}),
            vec![delivered("../voice.ogg", 1)],
            "plain file name",
        ),
        (
            json!({"file": 0, "title": 3}),
            vec![delivered("voice.ogg", 1)],
            "title",
        ),
    ] {
        let error = function
            .check_delivered(&arguments(value.clone()), &files)
            .unwrap_err();
        assert!(error.contains(expected), "{value}: {error}");
    }
}

#[test]
fn a_file_kind_follows_its_name() {
    assert_eq!(file_kind("Voice.OGG"), "audio/ogg");
    assert_eq!(file_kind("take.mp4"), "video/mp4");
    assert_eq!(file_kind("script"), "application/octet-stream");
    assert!(kind_matches("audio/*", "audio/ogg"));
    assert!(!kind_matches("audio/*", "video/ogg"));
    assert!(kind_matches("*/*", "application/octet-stream"));
    assert!(kind_matches("video/mp4", "video/mp4"));
    assert!(!kind_matches("video/mp4", "video/webm"));
}
