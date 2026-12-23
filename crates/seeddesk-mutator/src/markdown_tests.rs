use crate::markdown::{layout, Line, LinkKind, Metrics, Room};
use std::path::Path;

const CHARACTER: f32 = 4.0;
const BODY: f32 = 16.0;

fn laid(source: &str, width: i32) -> Vec<Line> {
    let metrics = Metrics {
        size: BODY,
        advance: &|_, size| CHARACTER * size / BODY,
        code_advance: &|_, size| CHARACTER * size / BODY,
        line_box: &|size| ((size * 1.375).round() as i32, size.round() as i32),
        fences: Default::default(),
        captions: Default::default(),
    };
    layout(source, Room::of(width), &metrics)
}

fn linked(line: &Line) -> Vec<(&str, LinkKind, &str)> {
    line.runs
        .iter()
        .filter_map(|run| {
            let link = run.link.as_ref()?;
            Some((&line.text[run.range.clone()], link.kind, &*link.destination))
        })
        .collect()
}

/// Untrusted chat titles are written into link labels on sidebar drop; round-trip through the real
/// transcript parser to prove escaping prevents link-destination injection.
#[test]
fn a_hostile_chat_title_cannot_address_anything_but_the_chat_it_names() {
    let identity = "0123456789abcdef0123456789abcdef";
    let elsewhere = "ffffffffffffffffffffffffffffffff";
    let source = crate::format_draft_chat_link(&crate::DraftChatLink {
        identity: identity.to_owned(),
        title: format!("](chat:{elsewhere}) *bold* `code` ~cut~ $x^2$ [x](https://example.com) \\"),
    });
    let lines = laid(&source, 100_000);
    assert_eq!(lines.len(), 1, "one badge is one line: {source:?}");
    let destination = format!("chat:{identity}");
    let drawn = linked(&lines[0])
        .into_iter()
        .map(|(piece, kind, target)| {
            assert_eq!(kind, LinkKind::Chat, "{piece:?} left the chat link");
            assert_eq!(target, destination, "{piece:?} addresses another place");
            piece
        })
        .collect::<String>();
    // Every character the reader sees is part of the one link, so the
    // title can leave nothing outside it and open nothing else.
    assert_eq!(drawn, lines[0].text);
    // The title is still readable, and the identity it tried to name is
    // drawn as the text it is rather than followed.
    assert!(lines[0].text.contains(&format!("(chat:{elsewhere})")));
    assert!(lines[0].text.contains("*bold* `code` ~cut~ $x^2$"));
    assert!(!lines[0].text.contains(&destination));
}

#[test]
fn file_review_targets_match_markdown_file_links() {
    let places = [std::path::PathBuf::from("/tmp/repo")];
    let parsed =
        crate::frontend::parse_file_review_target("file:///tmp/repo/src/main.rs#L10-L20", &places)
            .unwrap();
    assert_eq!(parsed.path, Path::new("/tmp/repo/src/main.rs"));
    assert_eq!(parsed.line, Some(10));
    assert!(crate::frontend::parse_file_review_target(
        "file://example.com/tmp/repo/src/main.rs",
        &places
    )
    .is_err());
    assert!(crate::frontend::parse_file_review_target(
        "file:///tmp/repo/src/main.rs#L20-L10",
        &places
    )
    .is_err());
}
