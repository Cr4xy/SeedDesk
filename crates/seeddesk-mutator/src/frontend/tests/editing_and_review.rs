use super::*;
use crate::frontend::headless::HeadlessMutator;

fn lines_of(added: usize, removed: usize) -> Option<ChangedLines> {
    Some(ChangedLines { added, removed })
}

fn work_of(ws: &ChatWorkspace) -> ChatWork {
    chat_work(&ws.path, &ws.base_oid, &ws.base_branch).unwrap()
}

fn subjects(work: &ChatWork) -> Vec<&str> {
    work.commits.iter().map(|c| c.subject.as_str()).collect()
}

fn file_paths(work: &ChatWork) -> Vec<&str> {
    work.files.iter().map(|f| f.path.as_str()).collect()
}

fn listed<'a>(work: &'a ChatWork, path: &str) -> &'a ChangedFile {
    work.files
        .iter()
        .find(|f| f.path == path)
        .unwrap_or_else(|| panic!("{path} not listed in {:?}", work.files))
}

/// [`test_repository`] with its `main` checked out in a linked worktree, as
/// a chat's work is: the Changes card reads only linked worktrees. Answers
/// the main checkout and the linked worktree.
fn linked_test_repository() -> (tempfile::TempDir, PathBuf, PathBuf) {
    let (temporary, main) = test_repository();
    run_git(&main, &["checkout", "-q", "--detach"]);
    let linked = temporary.path().join("linked");
    run_git(
        &main,
        &["worktree", "add", "-q", linked.to_str().unwrap(), "main"],
    );
    (temporary, main, linked)
}

fn repository_with_a_shared_file(chat_id: u64) -> (tempfile::TempDir, PathBuf, ChatWorkspace) {
    let (temporary, repository) = test_repository();
    fs::create_dir_all(repository.join("notes")).unwrap();
    commit_file(
        &repository,
        "notes/shared.txt",
        "a\nb\nc\nd\ne\nf\ng\nh\n",
        "a file both sides will touch",
    );
    let workspace = ChatWorkspace::create(&repository, chat_id).unwrap();
    (temporary, repository, workspace)
}

fn merge_canonical_into(workspace: &ChatWorkspace) -> crate::IncomingMerge {
    let incoming =
        crate::resolve_merge_source(crate::MergeSource::Canonical, &workspace.canonical_root)
            .unwrap();
    crate::merge_into_worktree(
        &workspace.git_places(),
        &incoming,
        &canonical_described(),
        &mut |_| {},
    )
    .unwrap()
}

fn chat_places(files: &[&str]) -> (tempfile::TempDir, [PathBuf; 2]) {
    let workspace = tempfile::tempdir().unwrap();
    let places = [
        workspace.path().join("SeedDesk"),
        workspace.path().to_path_buf(),
    ];
    for file in files {
        let path = workspace.path().join(file);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        seeddesk_atomic_file::write(path, "text\n").unwrap();
    }
    (workspace, places)
}

fn arrow(chat: &mut Chat, back: bool) -> bool {
    let Some(step) = chat.recall_step(back) else {
        return false;
    };
    let _snapshot = chat.begin_draft_mutation().unwrap();
    chat.try_recall(step).unwrap();
    true
}

fn edit(chat: &mut Chat, edited: impl FnOnce(&mut Chat)) {
    let _snapshot = chat.begin_draft_mutation().unwrap();
    edited(chat);
}

fn spoke(chat: &mut Chat, speaker: Speaker, text: &str) {
    chat.messages.push(test_message(speaker, text));
}

fn chat_that_was_written_in(said: &[&str]) -> Chat {
    let mut chat = Chat::new(ChatAgent::chosen(AgentModel::CodexSol));
    for text in said {
        spoke(&mut chat, Speaker::User, text);
        spoke(&mut chat, Speaker::Agent, "an answer");
    }
    chat
}

fn vm_screen_notice_drawn(pixels: &[Vec<(u8, u8, u8)>], layout: &VmScreenLayout) -> bool {
    let band = layout.notice(0).unwrap();
    let fill = (
        vm_screen_notice_color().0,
        vm_screen_notice_color().1,
        vm_screen_notice_color().2,
    );
    let rows = || {
        pixels[usize::try_from(band.y).unwrap()..usize::try_from(band.y + band.height).unwrap()]
            .iter()
            .flat_map(|row| {
                row[usize::try_from(layout.picture.x).unwrap()
                    ..usize::try_from(layout.picture.x + layout.picture.width).unwrap()]
                    .iter()
            })
    };
    rows().any(|p| *p == fill) && rows().any(|p| p.0 > 120 && p.1 > 120)
}

fn click_local_image_link(w: &mut HeadlessMutator, path: &Path) {
    let index = w.mutator.active_chat.unwrap();
    w.mutator.chats[index].chat =
        answered(&format!("[Screenshot of that section]({})", path.display()));
    w.mutator.frames.invalidate();
    w.draw();
    let m = &w.mutator;
    let entry = &m.chats[index];
    let layout = layout_transcript(
        &m.font,
        &entry.chat,
        m.sidebar_width,
        m.transcript_width(),
        m.question_transcript_height(),
        m.transcript_top(),
        m.thinking_step.is_some(),
        chat_background_tasks_block(entry),
        m.field_rows(),
        m.scale,
    );
    let placed = placed_transcript_lines(
        &layout,
        m.sidebar_width,
        m.transcript_width(),
        layout.offset_from_end(entry.chat.scroll),
    );
    let (line, run) = placed
        .iter()
        .find_map(|l| {
            l.line
                .runs
                .iter()
                .find(|r| r.link.is_some())
                .map(|r| (l, r))
        })
        .expect("clickable screenshot link");
    let pos = (
        f64::from(line.left + run.x)
            + f64::from(text_width(
                &m.font,
                &line.line.text[run.range.clone()],
                line.line.size,
            )) / 2.0,
        f64::from(line.top + line.line.height / 2),
    );
    assert!(matches!(
        m.click_target(pos),
        Some(ClickTarget::TranscriptLink(_))
    ));
    w.click(pos);
}

fn dispatch_window() -> (HeadlessMutator, usize) {
    let mut w = HeadlessMutator::open_with_providers();
    let index = w.store_started_chat("0000000000000000000000000000d225", "Begin");
    w.attach_host(index);
    w.mutator.select_chat(index);
    w.focus();
    w.draw();
    while w.host_request().is_some() {}
    (w, index)
}

fn dispatch_request(w: &mut HeadlessMutator) -> FrontendHostOperationRequest {
    std::iter::from_fn(|| w.host_request())
        .find(|r| matches!(r.command, ChatHostWireCommand::Dispatch { .. }))
        .expect("admitted Dispatch")
}

#[test]
fn projection_reclamation_and_rollback_snapshots() {
    // Aggregate projection reclaims optional undo while preserving the entire paste.
    {
        let mut chat = Chat::new(ChatAgent::chosen(AgentModel::CodexSol));
        type_into(&mut chat.input_history, &mut chat.input, "old draft");
        let before = chat.draft_projection_snapshot().unwrap();
        let limit = chat.retained_projection_bytes();
        let paste = format!("{}é", "x".repeat(1024 * 1024 + 17));
        assert!(chat
            .input_history
            .try_paste(&mut chat.input, &paste)
            .unwrap());
        assert_eq!(
            settle_projection_mutation(&mut chat, before, 0, limit),
            ProjectionMutationOutcome::KeptWithoutUndo
        );
        assert_eq!(chat.input.text(), format!("old draft{paste}"));
        assert!(chat.input_history.undo.is_empty());
    }

    // Rollback snapshots reserve text fallibly without cloning rich items.
    {
        let mut chat = Chat::new(ChatAgent::chosen(AgentModel::CodexSol));
        for _ in 0..40 {
            let _ = chat
                .input_history
                .try_paste(&mut chat.input, &"x".repeat(32 * 1024))
                .unwrap();
        }
        for _ in 0..20 {
            let _ = chat.input_history.try_undo(&mut chat.input).unwrap();
        }
        let without_pictures = chat.rollback_snapshot_bytes();
        for offset in 0..=PICTURE_MARK_LAST - PICTURE_MARK_FIRST {
            let mark = char::from_u32(PICTURE_MARK_FIRST + offset).unwrap();
            let mut rich = picture(mark, "/state/large-thumbnail.png", 190, 60);
            rich.image.rgb = vec![7; 190 * 60 * 3 * PICTURE_SAMPLE as usize];
            chat.pictures.push(rich);
        }
        assert_eq!(chat.rollback_snapshot_bytes(), without_pictures);
        let snapshot = chat.draft_projection_snapshot().unwrap();
        assert_eq!(snapshot.pictures_len, chat.pictures.len());
        assert_eq!(
            snapshot
                .input
                .text()
                .len()
                .saturating_add(snapshot.input_history.rollback_snapshot_bytes()),
            without_pictures
        );
    }

    // Switching away reclaims volatile undo/selection/unused-rich/markdown state and keeps the unsent draft.
    {
        let mark = char::from_u32(PICTURE_MARK_FIRST).unwrap();
        let unused = char::from_u32(PICTURE_MARK_FIRST + 1).unwrap();
        let mut chat = Chat::new(ChatAgent::chosen(AgentModel::CodexSol));
        chat.input = Editor::with_text(format!("unsent {mark}"));
        assert!(chat
            .input_history
            .try_paste(&mut chat.input, " with undo history")
            .unwrap());
        chat.pictures.push(picture(mark, "/state/kept.png", 10, 10));
        chat.pictures
            .push(picture(unused, "/state/undo-only.png", 10, 10));
        let mut selection = LineSelection::begin(TextPosition { line: 0, byte: 0 });
        selection.drag_to(TextPosition { line: 0, byte: 3 });
        chat.selection = Some(selection);
        let font = test_font();
        chat.messages
            .push(test_message(Speaker::Agent, "**cached** transcript"));
        let _ = test_layout_transcript(&font, &chat, 900, 700);
        assert!(chat.markdown_cache.borrow().retained_bytes > 0);
        let draft = chat.input.text().to_owned();

        let released = chat.release_inactive_projection();
        assert!(
            released.released_undo
                && released.released_selection
                && released.released_cache_bytes > 0
        );
        assert_eq!(released.released_rich_items, 1);
        assert_eq!(chat.input.text(), draft);
        assert_eq!(chat.pictures.len(), 1);
        assert_eq!(chat.pictures[0].mark, mark);
        assert!(chat.input_history.undo.is_empty() && chat.input_history.redo.is_empty());
    }

    // Refused draft mutation restores dispatch claim alongside its projection.
    {
        let mut chat = Chat::new(ChatAgent::chosen(AgentModel::CodexSol));
        chat.input = Editor::with_text("/dispatch inspect".into());
        let claim = uuid::Uuid::new_v4();
        chat.dispatch_draft_claim = Some(claim);
        let before = chat.begin_draft_mutation().unwrap();
        assert!(chat.dispatch_draft_claim.is_none());
        chat.restore_draft_projection(before);
        assert_eq!(chat.dispatch_draft_claim, Some(claim));
        let _before = chat.begin_draft_mutation().unwrap();
        chat.input_history
            .try_paste(&mut chat.input, " edit")
            .unwrap();
        chat.input_history.try_undo(&mut chat.input).unwrap();
        chat.finish_dispatch_draft(&claim.to_string(), true);
        assert_eq!(chat.input.text(), "/dispatch inspect");
        assert!(!chat.input_history.redo.is_empty());
    }
}

#[test]
fn code_block_copy_controls_layout_and_painting() {
    let hit_at = |layout: &TranscriptLayout, chat: &Chat, width: i32, x: f64, y: f64| {
        placed_code_block_at(
            layout,
            DEFAULT_SIDEBAR_WIDTH,
            width,
            layout.offset_from_end(chat.scroll),
            x,
            y,
        )
    };

    {
        let (font, chat) = code_block_conversation(
            "Here it is:\n```rust\nfn main() {\n\tprintln!(\"hi\");\n}\n```\nand that is all",
        );
        let (width, height) = (980, 720);
        let layout = test_layout_transcript(&font, &chat, width, height);
        let panels = code_block_panels(&layout, width);
        assert_eq!(panels.len(), 1);
        let panel = panels[0].panel;
        let bar = panels[0].bar.expect("a conversation stands a bar");
        let area = code_copy_area(bar, &panels[0].fence).expect("room for control");
        for label in [false, true].map(code_copy_label) {
            assert_eq!(
                fit_text_prefix(
                    &font,
                    label,
                    area.width - CODE_COPY_TEXT_INSET * 2,
                    code_copy_text_size()
                ),
                label
            );
        }
        assert_eq!(area.x + area.width, panel.x + panel.width - CODE_COPY_INSET);
        assert_eq!(area.y, panel.y + CODE_COPY_INSET);
        assert_eq!((bar.x, bar.y, bar.width), (panel.x, panel.y, panel.width));
        assert_eq!(panels[0].fence.language.as_deref(), Some("rust"));
        // The code's first line is drawn under the whole bar.
        let block = &layout.blocks[0];
        let first = &block.lines[1];
        assert_eq!(first.text, "fn main() {");
        let ascent = font.code().metrics('f', first.size);
        assert!(
            panel.y + first.baseline - ascent.ymin - ascent.height as i32 >= bar.y + bar.height,
            "the first line is drawn under the bar"
        );

        let (x, y) = middle(area);
        let hit = hit_at(&layout, &chat, width, x, y).expect("on control");
        assert!(hit.control && ClickTarget::TranscriptCode(hit).is_button());
        assert_eq!(
            laid_out_code(&layout, hit.block),
            Some("fn main() {\n\tprintln!(\"hi\");\n}")
        );

        let below = hit_at(
            &layout,
            &chat,
            width,
            f64::from(panel.x + 4),
            f64::from(panel.y + panel.height - 2),
        )
        .expect("on block");
        assert_eq!(below.block, hit.block);
        assert!(hit.bar && !below.bar);
        assert!(!below.control && !ClickTarget::TranscriptCode(below).is_button());
    }

    {
        let (font, chat) = code_block_conversation("```\nfirst\n```\nbetween\n```\nsecond\n```");
        let (width, height) = (980, 720);
        let layout = test_layout_transcript(&font, &chat, width, height);
        let panels = code_block_panels(&layout, width);
        assert_eq!(panels.len(), 2);
        let hits: Vec<_> = panels
            .iter()
            .map(|p| {
                hit_at(
                    &layout,
                    &chat,
                    width,
                    f64::from(p.panel.x + 2),
                    f64::from(p.panel.y + 2),
                )
                .unwrap()
            })
            .collect();
        assert_ne!(hits[0].block, hits[1].block);
        assert_eq!(laid_out_code(&layout, hits[0].block), Some("first"));
        assert_eq!(laid_out_code(&layout, hits[1].block), Some("second"));
        let between = f64::from(panels[0].panel.y + panels[0].panel.height + 2);
        assert!(between < f64::from(panels[1].panel.y));
        assert_eq!(
            hit_at(
                &layout,
                &chat,
                width,
                f64::from(panels[0].panel.x + 2),
                between
            ),
            None
        );
    }

    // Wrapped single line copies verbatim without wrap breaks.
    {
        let written = "one two three four five six seven eight nine ten eleven twelve";
        let (font, chat) = code_block_conversation(&format!("```\n{written}\n```"));
        let (width, height) = (420, 720);
        let layout = test_layout_transcript(&font, &chat, width, height);
        assert!(layout.blocks[0].lines.len() > 1);
        let panels = code_block_panels(&layout, width);
        let hit = hit_at(
            &layout,
            &chat,
            width,
            f64::from(panels[0].panel.x + 2),
            f64::from(panels[0].panel.y + 2),
        )
        .unwrap();
        assert_eq!(laid_out_code(&layout, hit.block), Some(written));
    }

    // Tall code block clipped by viewport keeps its copy control inside the visible band.
    {
        let (font, chat) = code_block_conversation(&format!(
            "```\n{}```",
            "let value = compute(index);\n".repeat(60)
        ));
        let (width, height) = (980, 720);
        let layout = test_layout_transcript(&font, &chat, width, height);
        let panels = code_block_panels(&layout, width);
        assert_eq!(panels.len(), 1);
        let panel = panels[0].panel;
        assert!(panel.y >= layout.band_top && panel.y + panel.height <= layout.band_bottom);
        // The end of the block is shown, its first line is not: the bar stands
        // at the top of the band over what is left of it.
        let bar = panels[0].bar.unwrap();
        assert_eq!(bar.y, layout.band_top);
        assert!(code_copy_area(bar, &panels[0].fence).unwrap().y >= layout.band_top);
    }

    // Control stands without a pointer, lights on control hover, and shows held state only for matching clipboard text.
    {
        let code = "fn main() {\n    println!(\"hi\");\n}";
        let (font, chat) = code_block_conversation(&format!("Here:\n```rust\n{code}\n```"));
        let (width, height) = (980, 720);
        let layout = test_layout_transcript(&font, &chat, width, height);
        let panel = code_block_panels(&layout, width).pop().unwrap();
        let hit = hit_at(
            &layout,
            &chat,
            width,
            f64::from(panel.panel.x + 2),
            f64::from(panel.panel.y + 2),
        )
        .unwrap();
        let area = code_copy_area(panel.bar.unwrap(), &panel.fence).unwrap();
        drop(layout);

        let painted = |code_copy: CodeCopyView<'_>| {
            let mut pixels = vec![0u8; (width * height * 4) as usize];
            let mut canvas = Canvas::over(&mut pixels, width, height, 1.0);
            fill(&mut canvas, window_background_color());
            render_conversation(
                &mut canvas,
                DEFAULT_SIDEBAR_WIDTH,
                width,
                height,
                &font,
                &chat,
                None,
                1,
                None,
                &[],
                "Message Claude…",
                content_top(),
                false,
                false,
                None,
                None,
                false,
                &handover_models(
                    &BTreeSet::from(Backend::ALL),
                    crate::SecurityOffer::default(),
                    None,
                ),
                None,
                None,
                None,
                code_copy,
                None,
                &[],
                None,
            );
            let (mut resting, mut lit, mut written) = (0_usize, 0_usize, 0_usize);
            for row in area.y..area.y + area.height {
                for col in area.x..area.x + area.width {
                    let at = ((row * width + col) * 4) as usize;
                    let px = [pixels[at + 2], pixels[at + 1], pixels[at]];
                    let is = |c: Color| px == [c.0, c.1, c.2];
                    if is(code_copy_color()) {
                        resting += 1;
                    } else if is(code_copy_hover_color()) {
                        lit += 1;
                    } else if !is(code_copy_edge_color()) {
                        written += 1;
                    }
                }
            }
            (resting, lit, written)
        };

        let (resting, lit, writing) = painted(CodeCopyView::default());
        assert!(
            resting > 0 && lit == 0 && writing > 0,
            "the control stands with no pointer near it"
        );
        let hovered = CodeCopyView {
            hovered: Some(CodeHit {
                control: false,
                ..hit
            }),
            clipboard: None,
        };
        let (resting, lit, writing) = painted(hovered);
        assert!(resting > 0 && lit == 0 && writing > 0);
        let (resting_on_ctrl, lit_on_ctrl, _) = painted(CodeCopyView {
            hovered: Some(CodeHit {
                control: true,
                ..hit
            }),
            ..hovered
        });
        assert!(lit_on_ctrl > 0 && resting_on_ctrl == 0);
        assert!(
            painted(CodeCopyView {
                clipboard: Some(code),
                ..hovered
            })
            .2 > writing
        );
        assert_eq!(
            painted(CodeCopyView {
                clipboard: Some("something else entirely"),
                ..hovered
            })
            .2,
            writing
        );
    }
}

#[test]
fn review_link_targets_notepad_items_and_auxiliary_admission() {
    use crate::frontend::auxiliary::{
        admit_auxiliary_window, auxiliary_window_command, notepad_item,
    };

    let worktree = [PathBuf::from("/tmp/worktree")];
    assert_eq!(
        parse_file_review_target("/tmp/name:with:colons.rs:42", &worktree).unwrap(),
        FileReviewRequest {
            path: PathBuf::from("/tmp/name:with:colons.rs"),
            line: Some(42)
        }
    );
    assert_eq!(
        parse_file_review_target("/tmp/worktree/apps/README.md", &worktree).unwrap(),
        FileReviewRequest {
            path: PathBuf::from("/tmp/worktree/apps/README.md"),
            line: None
        }
    );
    for target in ["src/main.rs:2", "/tmp/main.rs:0", "/tmp/main.rs:nope"] {
        assert!(
            parse_file_review_target(target, &worktree).is_err(),
            "{target:?}"
        );
    }
    for (dest, image) in [
        ("/tmp/screenshot.png", true),
        ("/tmp/photo.JPEG", true),
        ("/tmp/animation.gif", true),
        ("/tmp/screenshot.png:1", false),
        ("/tmp/screenshot.png#L1", false),
        ("/tmp/source.rs", false),
    ] {
        let req = parse_file_review_target(dest, &worktree).unwrap();
        assert_eq!(auxiliary::is_picture_file_link(&req), image, "{dest}");
    }

    // Relative links resolve worktree-first, then workspace, and forbid traversal.
    {
        let (_ws, places) = chat_places(&[
            "AGENTS.md",
            "SeedDesk/AGENTS.md",
            "SeedDesk/docs/TESTING.md",
            "audit/DEPENDENCY_REVIEW.md",
        ]);
        let [wt, ws] = &places;
        for (target, expected_path, line) in [
            ("AGENTS.md#L1", wt.join("AGENTS.md"), Some(1)),
            (
                "./docs/TESTING.md#L12",
                wt.join("./docs/TESTING.md"),
                Some(12),
            ),
            (
                "audit/DEPENDENCY_REVIEW.md",
                ws.join("audit/DEPENDENCY_REVIEW.md"),
                None,
            ),
            ("AGENTS.md", wt.join("AGENTS.md"), None),
        ] {
            assert_eq!(
                parse_file_review_target(target, &places).unwrap(),
                FileReviewRequest {
                    path: expected_path,
                    line
                },
                "{target}"
            );
        }
        for bad in ["../AGENTS.md#L1", "docs/../../AGENTS.md#L1", "../AGENTS.md"] {
            assert!(parse_file_review_target(bad, &places).is_err(), "{bad:?}");
        }
        let missing = format!(
            "{:#}",
            parse_file_review_target("audit/MISSING.md", &places).unwrap_err()
        );
        assert!(
            missing.contains("audit/MISSING.md")
                && missing.contains(&wt.display().to_string())
                && missing.contains(&ws.display().to_string()),
            "{missing}"
        );
    }

    {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("example.rs");
        seeddesk_atomic_file::write(&path, "fn main() {}\n\tlet x = 1;\n").unwrap();
        assert_eq!(
            notepad_item(NotepadReviewRequest::File(FileReviewRequest {
                path: path.clone(),
                line: Some(2)
            }))
            .unwrap(),
            serde_json::json!({ "name": "example.rs", "subtitle": path.display().to_string(), "text": "fn main() {}\n\tlet x = 1;\n", "line": 2 })
        );
        assert_eq!(
            notepad_item(NotepadReviewRequest::File(FileReviewRequest {
                path: path.clone(),
                line: None
            }))
            .unwrap()["line"],
            serde_json::Value::Null
        );
        seeddesk_atomic_file::write(&path, b"\xff\xfe").unwrap();
        assert!(format!(
            "{:#}",
            notepad_item(NotepadReviewRequest::File(FileReviewRequest {
                path: path.clone(),
                line: None
            }))
            .unwrap_err()
        )
        .contains("is not text Notepad can show"));
        for (p, line) in [
            (PathBuf::from("relative.rs"), None),
            (path.clone(), Some(0)),
            (dir.path().to_path_buf(), None),
        ] {
            assert!(notepad_item(NotepadReviewRequest::File(FileReviewRequest {
                path: p,
                line
            }))
            .is_err());
        }
        let fifo = dir.path().join("pipe");
        let name = std::ffi::CString::new(fifo.as_os_str().as_encoded_bytes()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0);
        assert!(format!(
            "{:#}",
            notepad_item(NotepadReviewRequest::File(FileReviewRequest {
                path: fifo,
                line: None
            }))
            .unwrap_err()
        )
        .contains("is not a regular file"));

        assert_eq!(
            notepad_item(NotepadReviewRequest::Message(MessageReviewRequest {
                label: "Assistant message".to_owned(),
                content: "# Heading\n\nBody".to_owned()
            }))
            .unwrap(),
            serde_json::json!({ "name": "Assistant message.md", "subtitle": "Read only", "text": "# Heading\n\nBody" })
        );
        assert_eq!(
            notepad_item(NotepadReviewRequest::Diagnostic(DiagnosticReviewRequest {
                label: "Frozen diagnostics 0123456789ab".to_owned(),
                content: "line\n".to_owned()
            }))
            .unwrap(),
            serde_json::json!({ "name": "Frozen diagnostics 0123456789ab", "subtitle": "Read only", "text": "line\n" })
        );
        assert_eq!(
            notepad_item(NotepadReviewRequest::Diff(DiffReviewRequest {
                path: "src/main.rs".to_owned(),
                against: "Against main".to_owned(),
                diff: "@@ -1 +1 @@\n-old\n+new\n".to_owned(),
            }))
            .unwrap(),
            serde_json::json!({ "path": "src/main.rs", "against": "Against main", "diff": "@@ -1 +1 @@\n-old\n+new\n" })
        );
    }

    // Auxiliary window activation token filtering and 8-child admission cap with reaping.
    {
        let token_of = |cmd: &Command| {
            cmd.get_envs()
                .find(|(k, _)| *k == std::ffi::OsStr::new(crate::XDG_ACTIVATION_TOKEN_ENVIRONMENT))
                .map(|(_, v)| v.map(|v| v.to_string_lossy().into_owned()))
        };
        let carried =
            auxiliary_window_command(NOTEPAD_REVIEW_ARGUMENT, Some("desk-activation-1")).unwrap();
        assert_eq!(
            token_of(&carried),
            Some(Some("desk-activation-1".to_owned()))
        );
        assert_eq!(
            carried.get_args().collect::<Vec<_>>(),
            [std::ffi::OsStr::new(NOTEPAD_REVIEW_ARGUMENT)]
        );
        for token in [None, Some(""), Some("two\nlines")] {
            assert_eq!(
                token_of(&auxiliary_window_command(NOTEPAD_REVIEW_ARGUMENT, token).unwrap()),
                Some(None),
                "{token:?}"
            );
        }

        struct Children(Vec<Child>);
        impl Drop for Children {
            fn drop(&mut self) {
                for c in &mut self.0 {
                    let _ = c.kill();
                    let _ = c.wait();
                }
            }
        }
        let mut children = Children(Vec::new());
        let spawn_sleeper = || -> Result<Child> {
            Command::new("/bin/sleep")
                .arg("infinity")
                .process_group(0)
                .spawn()
                .context("spawn sleeper")
        };
        children.0.push(Command::new("/bin/true").spawn().unwrap());
        children.0[0].wait().unwrap();
        assert!(reap_auxiliary_children(&mut children.0).is_empty());
        for _ in 0..MAX_AUXILIARY_WINDOWS {
            children.0.push(spawn_sleeper().unwrap());
        }
        let spawned = AtomicBool::new(false);
        assert!(admit_auxiliary_window(&mut children.0, || {
            spawned.store(true, Ordering::Relaxed);
            spawn_sleeper()
        })
        .is_err());
        assert!(!spawned.load(Ordering::Relaxed));
        assert_eq!(children.0.len(), MAX_AUXILIARY_WINDOWS);

        children.0[0].kill().unwrap();
        children.0[0].wait().unwrap();
        assert_eq!(reap_auxiliary_children(&mut children.0).len(), 1);
        admit_auxiliary_window(&mut children.0, spawn_sleeper).unwrap();
        assert_eq!(children.0.len(), MAX_AUXILIARY_WINDOWS);
    }
}

#[test]
fn changed_files_card_vm_screen_viewer_and_input_bounds() {
    let font = test_font();

    {
        let layout = changed_files_layout(DEFAULT_SIDEBAR_WIDTH, INITIAL_WIDTH, INITIAL_HEIGHT);
        assert!(layout.visible_rows() > 1);
        let (first, second) = (layout.row_area(0), layout.row_area(1));
        assert_eq!(
            layout.file_at((f64::from(first.x) + 4.0, f64::from(first.y) + 2.0), 3, 40),
            Some(3)
        );
        assert_eq!(
            layout.file_at(
                (f64::from(second.x) + 4.0, f64::from(second.y) + 2.0),
                3,
                40
            ),
            Some(4)
        );
        assert_eq!(
            layout.file_at((f64::from(second.x) + 4.0, f64::from(second.y) + 2.0), 0, 1),
            None
        );
        assert_eq!(
            layout.file_at((f64::from(first.x) - 4.0, f64::from(first.y) + 2.0), 0, 40),
            None
        );
        assert!(layout.card.contains(f64::from(first.x), f64::from(first.y)));

        let panel = test_changed_files_panel();
        assert_eq!(panel.text_lines(), 5);
        assert_eq!(
            changed_files_line_text(&panel, 0).unwrap(),
            "3 changed files  +1058  -22",
            "the heading adds up what every file with lines adds and removes"
        );
        assert!(changed_files_line_text(&panel, 1).unwrap().starts_with(
            "What this chat did since 3aa5513b63: 2 commits and uncommitted changes · "
        ));
        assert_eq!(
            changed_files_line_text(&panel, 2).unwrap(),
            "Changed  crates/seeddesk-mutator/src/main.rs  +1055  -22"
        );
        assert_eq!(
            changed_files_line_text(&panel, 4).unwrap(),
            "Untracked  assets/icon.png  Binary"
        );
        assert_eq!(changed_files_line_text(&panel, 5), None);
        for line in changed_files_drawn_lines(&font, layout, &panel) {
            assert_eq!(
                line.text,
                changed_files_line_text(&panel, line.index).unwrap()
            );
            for cell in &line.cells {
                let col = line.text.get(cell.range.clone()).expect("column");
                assert!(
                    col == cell.drawn || cell.drawn.starts_with('…') || cell.drawn.ends_with('…'),
                    "{col:?} vs {:?}",
                    cell.drawn
                );
            }
        }

        // Narrow window shortens path visually, yet sweeping copies the full path.
        let mut narrow_panel = test_changed_files_panel();
        let narrow = changed_files_layout(DEFAULT_SIDEBAR_WIDTH, 700, 700);
        let drawn = changed_files_drawn_lines(&font, narrow, &narrow_panel);
        let row = drawn
            .iter()
            .find(|l| l.index == CHANGED_FILES_FIRST_ROW_LINE)
            .unwrap();
        let path = &row.cells[1];
        assert!(path.drawn.starts_with('…') && path.drawn != "crates/seeddesk-mutator/src/main.rs");
        let end = f64::from(path.x) + f64::from(text_width(&font, &path.drawn, path.size)) - 0.5;
        let at = changed_files_position_at(
            &font,
            narrow,
            &narrow_panel,
            (end, f64::from(row.band.y + 5)),
            false,
        )
        .unwrap();
        assert_eq!((at.line, at.byte), (row.index, path.range.end));
        assert_eq!(
            changed_files_position_at(
                &font,
                narrow,
                &narrow_panel,
                (f64::from(row.band.x), f64::from(row.band.y + 5)),
                false
            )
            .unwrap()
            .byte,
            0
        );
        let mut sel = LineSelection::begin(TextPosition {
            line: row.index,
            byte: path.range.start,
        });
        sel.drag_to(at);
        narrow_panel.selection = Some(sel);
        assert_eq!(
            try_selected_changed_files_text(&narrow_panel, usize::MAX).unwrap(),
            "crates/seeddesk-mutator/src/main.rs"
        );
        narrow_panel.selection = Some(LineSelection::begin(at));
        assert!(try_selected_changed_files_text(&narrow_panel, usize::MAX)
            .unwrap()
            .is_empty());

        let mut full_panel = test_changed_files_panel();
        let last = full_panel.text_lines() - 1;
        let mut sel = LineSelection::begin(TextPosition { line: 0, byte: 0 });
        sel.drag_to(TextPosition {
            line: last,
            byte: changed_files_line_text(&full_panel, last).unwrap().len(),
        });
        full_panel.selection = Some(sel);
        let all: Vec<_> = (0..full_panel.text_lines())
            .map(|i| changed_files_line_text(&full_panel, i).unwrap())
            .collect();
        assert_eq!(
            try_selected_changed_files_text(&full_panel, usize::MAX).unwrap(),
            all.join("\n")
        );

        // Swept path paints selection colour only under its own column.
        let mut paint_panel = test_changed_files_panel();
        let wide = changed_files_layout(DEFAULT_SIDEBAR_WIDTH, 1400, 900);
        let drawn = changed_files_drawn_lines(&font, wide, &paint_panel);
        let row = drawn
            .iter()
            .find(|l| l.index == CHANGED_FILES_FIRST_ROW_LINE + 1)
            .unwrap();
        let path = row.cells[1].clone();
        let mut sel = LineSelection::begin(TextPosition {
            line: row.index,
            byte: path.range.start,
        });
        sel.drag_to(TextPosition {
            line: row.index,
            byte: path.range.end,
        });
        paint_panel.selection = Some(sel);
        let pixels = drawn_changed_files(&paint_panel, 1400, 900);
        let sel_rgb = (
            selection_color().0,
            selection_color().1,
            selection_color().2,
        );
        let sample = (row.band.y + 3) as usize;
        assert_eq!(pixels[sample][(path.x + 1) as usize], sel_rgb);
        assert_ne!(pixels[sample][(row.band.x + 12) as usize], sel_rgb);
        assert_ne!(
            pixels[sample][(row.band.x + row.band.width - 12) as usize],
            sel_rgb
        );

        assert!(
            !ClickTarget::ChangedFile(0).is_button() && !ClickTarget::ChangedFilesText.is_button()
        );
        assert_eq!(
            press_outcome(Some(ClickTarget::ChangedFile(0)), false),
            PressOutcome::Click
        );
        assert_eq!(
            press_outcome(Some(ClickTarget::ChangedFilesText), true),
            PressOutcome::Click
        );

        // Highlight reveal bounds scroll without blank rows.
        let mut scroll_panel = ChangedFilesPanel {
            chat: "chat".to_owned(),
            floor: "abc".to_owned(),
            commits: 1,
            against: describe_chat_work("abc", 1, false),
            files: (0..10)
                .map(|i| ChangedFile {
                    path: format!("src/{i}.rs"),
                    repository: None,
                    status: FileChange::Modified,
                    lines: lines_of(1, 1),
                    review: ChangeReview::Net,
                })
                .collect(),
            repositories: Vec::new(),
            source: None,
            authors: None,
            pending_authors: None,
            scroll: 0,
            highlighted: 7,
            loading: false,
            selection: None,
        };
        for (highlighted, expected_scroll) in [(7, 4), (1, 1), (9, 6)] {
            scroll_panel.highlighted = highlighted;
            scroll_panel.reveal_highlighted(4);
            assert_eq!(scroll_panel.scroll, expected_scroll);
        }

        let half = (changed_files_counts_width() / 2) as f32;
        assert!(text_width(&font, "+999999", seeddesk_ui::appearance::text_pixels(12.0)) <= half);
        assert!(text_width(&font, "-999999", seeddesk_ui::appearance::text_pixels(12.0)) <= half);
        assert!(
            text_width(&font, "Binary", seeddesk_ui::appearance::text_pixels(12.0))
                <= changed_files_counts_width() as f32
        );
        let path_room = layout.list.width
            - (changed_files_status_width() + scrollbar_width() + 8 + changed_files_counts_width());
        assert!(
            text_width(
                &font,
                "crates/seeddesk-mutator/src/main.rs",
                seeddesk_ui::appearance::text_pixels(13.0)
            ) <= path_room as f32
        );
    }

    {
        let (w, h) = (
            i32::try_from(INITIAL_WIDTH).unwrap(),
            i32::try_from(INITIAL_HEIGHT).unwrap(),
        );
        let layout = vm_screen_layout(INITIAL_WIDTH, INITIAL_HEIGHT);
        let image = Thumbnail::new(2, 1, vec![200, 40, 40, 40, 60, 200]);
        let mut panel = VmScreenPanel::opened(
            "0123456789abcdef0123456789abcdef".to_owned(),
            "Fix the dock".to_owned(),
        );
        let arrived = seeddesk_core::clock::behaviour();
        panel.picture = Some((image.clone(), arrived));
        panel.status = panel.derived_status(arrived);

        let pixels = drawn_vm_screen(&panel, w, h);
        let drawn = layout.fitted_picture(&image).unwrap();
        let row = usize::try_from(drawn.y + drawn.height / 2).unwrap();
        assert_eq!(
            pixels[row][usize::try_from(drawn.x + drawn.width / 4).unwrap()],
            (200, 40, 40)
        );
        assert_eq!(
            pixels[row][usize::try_from(drawn.x + drawn.width * 3 / 4).unwrap()],
            (40, 60, 200)
        );
        assert!(vm_screen_row_has_ink(
            &pixels,
            layout.window,
            vm_screen_heading_baseline(),
            themed(|p| p.overlays.vm_screen_band)
        ));
        let mut untitled =
            VmScreenPanel::opened("0123456789abcdef0123456789abcdef".to_owned(), String::new());
        untitled.picture = panel.picture.clone();
        untitled.status = untitled.derived_status(arrived);
        let untitled_px = drawn_vm_screen(&untitled, w, h);
        let band = usize::try_from(vm_screen_header_height()).unwrap();
        assert!(pixels[..band] != untitled_px[..band] && pixels[band..] == untitled_px[band..]);
        assert!(!vm_screen_row_has_ink(
            &pixels,
            layout.window,
            vm_screen_picture_top() - 2,
            window_background_color()
        ));
        assert_eq!(panel.status, None);
        assert!(!vm_screen_notice_drawn(&pixels, &layout));

        panel.status = panel.derived_status(arrived + VM_SCREEN_STALE_AFTER);
        let stale = drawn_vm_screen(&panel, w, h);
        assert!(vm_screen_notice_drawn(&stale, &layout));
        assert_eq!(
            stale[row][usize::try_from(drawn.x + drawn.width / 4).unwrap()],
            (200, 40, 40)
        );

        let empty = VmScreenPanel::opened(
            "0123456789abcdef0123456789abcdef".to_owned(),
            "Fix the dock".to_owned(),
        );
        let empty_px = drawn_vm_screen(&empty, w, h);
        let mid = (
            usize::try_from(layout.picture.y + layout.picture.height / 2).unwrap(),
            usize::try_from(layout.picture.x + layout.picture.width / 2).unwrap(),
        );
        let bg = vm_screen_backing_color();
        assert_eq!(empty_px[mid.0][mid.1], (bg.0, bg.1, bg.2));
        assert!(empty
            .status
            .as_deref()
            .is_some_and(|s| s.contains("Waiting for the first picture")));
        assert!(vm_screen_notice_drawn(&empty_px, &layout));
    }

    {
        let oversized = "ä".repeat(MAX_AGENT_READ_ONLY_MOUNT_BYTES);
        assert!(bounded_settings_path_text(&oversized, true).is_err());
        assert_eq!(
            bounded_settings_path_text(" /tmp/a\n", true).unwrap(),
            " /tmp/a "
        );
        let mut rename = Editor::with_text("kept".to_owned());
        rename.select_all();
        assert_eq!(editor_bytes_after_replacement(&rename, 17), 17);
        assert!(
            editor_bytes_after_replacement(&rename, MAX_CHAT_RENAME_BYTES + 1)
                > MAX_CHAT_RENAME_BYTES
        );
        assert_eq!(rename.text(), "kept");
        assert_eq!(rename.selected_text(), Some("kept"));
    }
}

#[test]
fn draft_history_arrow_recall_and_editing_transitions() {
    // Walk user messages backward/forward and ignore system/failure/instruction entries.
    {
        let mut chat = chat_that_was_written_in(&["first", "second", "third"]);
        spoke(&mut chat, Speaker::System, "a notice");
        spoke(&mut chat, Speaker::Failure, "a refusal");
        spoke(
            &mut chat,
            Speaker::Instruction,
            "what only the agent can finish",
        );
        assert_eq!(chat.recallable_drafts(), ["first", "second", "third"]);
        assert_eq!(chat.recall_stance(), DraftRecallStance::Empty);
        assert!(arrow(&mut chat, true));
        assert_eq!(
            (
                chat.input.text(),
                chat.input.caret(),
                chat.input.selection(),
                chat.recall_stance()
            ),
            ("third", 5, None, DraftRecallStance::Walked(0))
        );
        assert!(arrow(&mut chat, true));
        assert_eq!(chat.input.text(), "second");
        assert!(arrow(&mut chat, true));
        assert_eq!(
            (chat.input.text(), chat.recall_stance()),
            ("first", DraftRecallStance::Walked(2))
        );
        assert_eq!(chat.recall_step(true), None);
        assert!(!arrow(&mut chat, true));
        assert_eq!(chat.input.text(), "first");
        assert!(arrow(&mut chat, false));
        assert_eq!(chat.input.text(), "second");
        assert!(arrow(&mut chat, false));
        assert_eq!(chat.input.text(), "third");
        assert!(arrow(&mut chat, false));
        assert_eq!(
            (
                chat.input.text(),
                chat.recall_stance(),
                chat.recall_step(false)
            ),
            ("", DraftRecallStance::Empty, None)
        );
    }

    // Empty chat with only system notices leaves arrows to the caret.
    {
        let mut chat = Chat::new(ChatAgent::chosen(AgentModel::CodexSol));
        spoke(&mut chat, Speaker::System, "a notice");
        assert_eq!(
            (chat.recall_step(true), chat.recall_step(false)),
            (None, None)
        );
        assert!(!arrow(&mut chat, true));
        assert_eq!(chat.input.text(), "");
    }

    {
        let mut chat = chat_that_was_written_in(&["first", "second"]);
        assert!(arrow(&mut chat, true));
        edit(&mut chat, |c| {
            assert!(c.input_history.try_insert(&mut c.input, '!').unwrap())
        });
        assert_eq!(chat.recall_stance(), DraftRecallStance::Written);
        assert!(!arrow(&mut chat, true) && !arrow(&mut chat, false));
        assert_eq!(chat.input.text(), "second!");
        edit(&mut chat, |c| {
            assert!(c.input_history.try_backspace(&mut c.input).unwrap())
        });
        assert_eq!(
            (chat.input.text(), chat.recall_stance()),
            ("second", DraftRecallStance::Written)
        );
        assert!(!arrow(&mut chat, true));
        edit(&mut chat, |c| {
            c.input.select_all();
            assert!(c.input_history.try_take_selection(&mut c.input).unwrap());
        });
        assert_eq!(chat.recall_stance(), DraftRecallStance::Empty);
        assert!(arrow(&mut chat, true));
        assert_eq!(chat.input.text(), "second");
    }

    // Paste, word-delete, and selection-cut each lock arrows off history.
    let mutations: [fn(&mut Chat); 3] = [
        |c| {
            assert!(c
                .input_history
                .try_paste(&mut c.input, " and more")
                .unwrap())
        },
        |c| {
            assert!(c
                .input_history
                .try_apply(
                    &mut c.input,
                    TextFieldEdit::Delete {
                        direction: seeddesk_ui::text_edit::TextDirection::Backward,
                        word: true,
                    },
                )
                .unwrap());
        },
        |c| {
            c.input.move_to_start(false);
            c.input.move_word_right(true);
            assert!(c.input_history.try_take_selection(&mut c.input).unwrap());
        },
    ];
    for mutate in mutations {
        let mut chat = chat_that_was_written_in(&["first message", "second message"]);
        assert!(arrow(&mut chat, true));
        assert_eq!(
            (chat.input.text(), chat.recall_stance()),
            ("second message", DraftRecallStance::Walked(0))
        );
        edit(&mut chat, mutate);
        assert!(!chat.input.text().is_empty());
        assert_eq!(chat.recall_stance(), DraftRecallStance::Written);
        assert!(!arrow(&mut chat, true));
    }

    // Sending queues into outbox and starts walk there; prepared openings are recallable; truncated transcript entries are excluded.
    {
        let mut chat = chat_that_was_written_in(&["first"]);
        edit(&mut chat, |c| {
            type_into(&mut c.input_history, &mut c.input, "second")
        });
        assert_eq!(chat.recall_stance(), DraftRecallStance::Written);
        let sent = chat.draft_message();
        chat.clear_draft();
        chat.queued.push(QueuedMessage {
            item: "outbox".to_owned(),
            text: sent,
        });
        assert_eq!(chat.recall_stance(), DraftRecallStance::Empty);
        assert!(arrow(&mut chat, true));
        assert_eq!(chat.input.text(), "second");
        assert!(arrow(&mut chat, true));
        assert_eq!(chat.input.text(), "first");

        let mut prep = Chat::new(ChatAgent::chosen(AgentModel::CodexSol));
        prep.prepared = vec!["what it is for".to_owned(), "and how".to_owned()];
        assert!(arrow(&mut prep, true) && prep.input.text() == "and how");
        assert!(arrow(&mut prep, true) && prep.input.text() == "what it is for");

        let mut trunc = chat_that_was_written_in(&["whole", "shortened for drawing"]);
        trunc.truncated_transcript_ordinals.insert(2);
        assert_eq!(trunc.recallable_drafts(), ["whole"]);
        let large = "x".repeat(2 * 1024 * 1024 + 1);
        trunc.queued.push(QueuedMessage {
            item: "outbox-large".to_owned(),
            text: large.clone(),
        });
        trunc.queued.push(QueuedMessage {
            item: "outbox-whole".to_owned(),
            text: "on its way".to_owned(),
        });
        assert_eq!(
            trunc.recallable_drafts(),
            ["whole", large.as_str(), "on its way"]
        );
    }

    // Walking is one undo step; rollback restores stance; only bare arrows walk history.
    {
        let mut chat = chat_that_was_written_in(&["first", "second"]);
        assert!(arrow(&mut chat, true) && arrow(&mut chat, true) && chat.input.text() == "first");
        edit(&mut chat, |c| {
            assert!(c.input_history.try_undo(&mut c.input).unwrap())
        });
        assert_eq!(chat.input.text(), "second");
        edit(&mut chat, |c| {
            assert!(c.input_history.try_undo(&mut c.input).unwrap())
        });
        assert_eq!(
            (chat.input.text(), chat.recall_stance()),
            ("", DraftRecallStance::Empty)
        );

        let mut rb = chat_that_was_written_in(&["first", "second"]);
        assert!(arrow(&mut rb, true));
        let standing = rb.recall_stance();
        let before = rb.begin_draft_mutation().unwrap();
        assert!(rb
            .input_history
            .try_paste(&mut rb.input, &"x".repeat(512 * 1024))
            .unwrap());
        rb.restore_draft_projection(before);
        assert_eq!((rb.input.text(), rb.recall_stance()), ("second", standing));

        let bare = Modifiers::default();
        assert!(arrows_walk_the_message_history(bare));
        for held in [
            Modifiers {
                shift: true,
                ..bare
            },
            Modifiers { ctrl: true, ..bare },
            Modifiers { alt: true, ..bare },
            Modifiers { logo: true, ..bare },
        ] {
            assert!(!arrows_walk_the_message_history(held));
        }
    }
}

#[test]
fn git_diff_parsers_untracked_counting_and_worker() {
    {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let counted = |name: &str| untracked_lines(&root.join(name));
        let mut late = vec![b'a'; BINARY_SNIFF_BYTES];
        late.push(0);
        for (name, bytes, expected) in [
            ("whole.txt", b"one\ntwo\n".as_slice(), lines_of(2, 0)),
            ("partial.txt", b"one\ntwo".as_slice(), lines_of(2, 0)),
            ("empty.txt", b"".as_slice(), Some(ChangedLines::default())),
            ("near.bin", b"text\x00more\n".as_slice(), None),
            ("late.bin", late.as_slice(), lines_of(1, 0)),
        ] {
            seeddesk_atomic_file::write(root.join(name), bytes).unwrap();
            assert_eq!(counted(name), expected, "{name}");
        }
        assert_eq!(counted("absent.txt"), None);
        std::os::unix::fs::symlink(root.join("whole.txt"), root.join("link.txt")).unwrap();
        assert_eq!(counted("link.txt"), None);
        let fifo = CString::new(root.join("waiting.pipe").as_os_str().as_bytes()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(fifo.as_ptr(), 0o600) }, 0);
        assert_eq!(counted("waiting.pipe"), None);
    }

    {
        let counted = numstat_lines(
            &[
                "3\t1\tsrc/one.rs",
                "-\t-\tsrc/icon.bin",
                "0\t0\tsrc/mode.rs",
                "",
            ]
            .join("\0"),
        );
        assert_eq!(counted.get("src/one.rs"), Some(&lines_of(3, 1)));
        assert_eq!(counted.get("src/icon.bin"), Some(&None));
        assert_eq!(
            counted.get("src/mode.rs"),
            Some(&Some(ChangedLines::default()))
        );
        assert_eq!(counted.len(), 3);
        assert!(numstat_lines("").is_empty());

        let (a, b, c, d, e, zero) = (
            "a".repeat(40),
            "b".repeat(40),
            "c".repeat(40),
            "d".repeat(40),
            "e".repeat(40),
            "0".repeat(40),
        );
        let text = format!(
            "{zero} {a} U <u@x> 1 +0000\tbranch: Created from {a}\n\
             {a} {b} U <u@x> 2 +0000\tcommit: chat one\n\
             {b} {c} U <u@x> 3 +0000\tmerge {c}: Fast-forward (no commit created; -m option ignored)\n\
             {c} {d} U <u@x> 4 +0000\tmerge {d}: Merge made by the 'ort' strategy.\n\
             {d} {e} U <u@x> 5 +0000\trebase (finish): refs/heads/x onto {c}\n\
             not a reflog line\n"
        );
        assert_eq!(
            parse_branch_reflog(&text),
            BranchHistoryFacts {
                created_from: Some(a.clone()),
                fast_forwards: BTreeMap::from([(c.clone(), b.clone())]),
                rebases: vec![RebaseRecord {
                    before: d,
                    after: e,
                    onto: c.clone()
                }],
            }
        );
        assert_eq!(parse_branch_reflog(&format!("{a} {b} U <u@x> 2 +0000\tcommit: x\n{zero} {a} U <u@x> 1 +0000\tbranch: Created from {a}\n")).created_from, None);
        assert_eq!(
            parse_branch_reflog(&format!(
                "{zero} {a} U <u@x> 1 +0000\tbranch: Created from main\n"
            ))
            .created_from,
            None
        );
        assert_eq!(parse_branch_reflog(""), BranchHistoryFacts::default());

        assert_eq!(
            own_commit_statuses(&format!(
                "{a}\0\nM\0src/one.rs\0A\0src/two.rs\0{b}\0{c}\0\nD\0gone.rs\0"
            )),
            BTreeMap::from([
                (
                    a.clone(),
                    vec![
                        ("src/one.rs".to_owned(), FileChange::Modified),
                        ("src/two.rs".to_owned(), FileChange::Added)
                    ]
                ),
                (b.clone(), vec![]),
                (c, vec![("gone.rs".to_owned(), FileChange::Deleted)]),
            ])
        );
        assert_eq!(
            own_commit_counts(&format!("{a}\0\n3\t1\tsrc/one.rs\0-\t-\ticon.bin\0{b}\0")),
            BTreeMap::from([
                (
                    a,
                    BTreeMap::from([
                        ("src/one.rs".to_owned(), lines_of(3, 1)),
                        ("icon.bin".to_owned(), None)
                    ])
                ),
                (b, BTreeMap::new()),
            ])
        );
    }

    // Bounded changed-files worker finishes on a dangling symlink and records phase observations.
    {
        let (_temp, canonical, repo) = linked_test_repository();
        let recorded_base = head_of(&repo);
        std::os::unix::fs::symlink("/does/not/exist", repo.join("waiting.link")).unwrap();
        let (requests, request_rx) = mpsc::sync_channel(1);
        let (results, result_rx) = mpsc::sync_channel(1);
        spawn_changed_files_operation_worker(request_rx, results).unwrap();
        requests
            .send(ChangedFilesOperationRequest {
                serial: 7,
                chat: "chat".to_owned(),
                operation: ChangedFilesOperation::List {
                    worktree: Some(repo),
                    recorded_base,
                    base_branch: "main".to_owned(),
                    app_worktrees: Vec::new(),
                    chat_store: None,
                    canonical_root: canonical,
                },
                requested_at: super::super::operation_performance::BackgroundQueue::start(),
            })
            .unwrap();
        let result = result_rx
            .recv_timeout(test_budget(TEST_LOADED_PROCESS_DEADLINE))
            .expect("worker finishes");
        assert_eq!((result.serial, result.chat.as_str()), (7, "chat"));
        let obs = result.observations.report();
        for phase in [
            "changed_files_queue",
            "changed_files_range",
            "changed_files_files",
        ] {
            assert_eq!(obs[phase].as_ref().unwrap().count, 1);
        }
        assert_eq!(obs["changed_files_queue"].as_ref().unwrap().cpu_count, 0);
        assert!(obs["changed_files_authors"].is_none());
        let ChangedFilesOperationOutput::List(panel) = result.outcome.unwrap() else {
            panic!("expected List");
        };
        assert_eq!(panel.files.len(), 1);
        assert_eq!(
            (
                panel.files[0].path.as_str(),
                panel.files[0].lines,
                panel.loading
            ),
            ("waiting.link", None, false)
        );
    }
}

/// The whole-file capture the comparison window reads more of the file from
/// holds the same sections as the shown one, in the same order, each one a
/// single hunk carrying the complete versions it compares.
#[test]
fn whole_file_capture_pairs_each_shown_section_with_both_complete_versions() {
    let (_temp, _main, repo) = linked_test_repository();
    let numbered = |changed: &[(usize, &str)]| {
        (1..=40)
            .map(|line| {
                changed
                    .iter()
                    .find(|(at, _)| *at == line)
                    .map_or(format!("line {line}\n"), |(_, text)| format!("{text}\n"))
            })
            .collect::<String>()
    };
    seeddesk_atomic_file::write(repo.join("long.txt"), numbered(&[])).unwrap();
    run_git(&repo, &["add", "long.txt"]);
    run_git(&repo, &["commit", "-q", "-m", "long file"]);
    // The chat's work starts from the file as it stood, so every section
    // compares two versions of it rather than adding it.
    let base = head_of(&repo);
    seeddesk_atomic_file::write(repo.join("long.txt"), numbered(&[(20, "twenty")])).unwrap();
    run_git(&repo, &["commit", "-q", "-am", "change twenty"]);
    let latest = numbered(&[(20, "twenty"), (5, "five")]);
    seeddesk_atomic_file::write(repo.join("long.txt"), &latest).unwrap();

    let work = chat_work(&repo, &base, "main").unwrap();
    let file = listed(&work, "long.txt");
    let sequence = ChangedFile {
        review: ChangeReview::Sequence {
            commits: work.commits.clone(),
            worktree: WorktreeChange::Tracked,
        },
        ..file.clone()
    };
    for reviewed in [file, &sequence] {
        let shown = changed_file_diff(&repo, &base, reviewed).unwrap();
        let whole = changed_file_diff_with(&repo, &base, reviewed, DiffContext::WholeFile).unwrap();
        let sections = |text: &str| {
            text.lines()
                .filter(|l| l.starts_with("diff --git "))
                .count()
        };
        let headers = |text: &str| text.lines().filter(|l| l.starts_with("@@ ")).count();
        assert_eq!(sections(&shown), sections(&whole), "{shown}\n{whole}");
        assert_eq!(
            headers(&whole),
            sections(&whole),
            "one hunk a section: {whole}"
        );
        // Line 40 stands far from every change: only the whole file holds it.
        assert!(!shown.contains(" line 40\n") && whole.contains(" line 40\n"));
        let last = whole.rsplit("\ndiff --git ").next().unwrap();
        let after: String = last
            .lines()
            .skip_while(|line| !line.starts_with("@@ "))
            .skip(1)
            .filter_map(|line| line.strip_prefix(' ').or_else(|| line.strip_prefix('+')))
            .map(|line| format!("{line}\n"))
            .collect();
        assert_eq!(after, latest);
    }
}

#[test]
fn chat_work_basic_large_and_unborn_repositories() {
    {
        let (_temp, _main, repo) = linked_test_repository();
        let base = head_of(&repo);
        seeddesk_atomic_file::write(repo.join("src/notepad.rs"), "// changed\n").unwrap();
        seeddesk_atomic_file::write(repo.join("src/added.rs"), "// added\n").unwrap();
        fs::remove_file(repo.join("build.rs")).unwrap();
        seeddesk_atomic_file::write(repo.join("src/icon.bin"), b"\x00\x01\x02\n").unwrap();
        run_git(&repo, &["add", "-A"]);
        run_git(&repo, &["commit", "-q", "-m", "work"]);
        seeddesk_atomic_file::write(repo.join("src/untracked.rs"), "// untracked\nno newline")
            .unwrap();

        let work = chat_work(&repo, &base, "main").unwrap();
        assert_eq!(
            (work.floor.as_str(), work.uncommitted),
            (base.as_str(), true)
        );
        assert_eq!(subjects(&work), ["work"]);
        assert!(work.files.iter().all(|f| f.review == ChangeReview::Net));
        let listed: Vec<_> = work
            .files
            .iter()
            .map(|f| (f.path.as_str(), f.status, f.lines))
            .collect();
        assert_eq!(
            listed,
            vec![
                ("build.rs", FileChange::Deleted, lines_of(0, 1)),
                ("src/added.rs", FileChange::Added, lines_of(1, 0)),
                ("src/icon.bin", FileChange::Added, None),
                ("src/notepad.rs", FileChange::Modified, lines_of(1, 1)),
                ("src/untracked.rs", FileChange::Untracked, lines_of(2, 0)),
            ]
        );
        let modified = changed_file_diff(&repo, &base, &work.files[3]).unwrap();
        assert!(
            modified.contains("-// application") && modified.contains("+// changed"),
            "{modified}"
        );
        assert!(changed_file_diff(&repo, &base, &work.files[4])
            .unwrap()
            .contains("+// untracked"));
        assert!(changed_file_diff(&repo, &base, &work.files[0])
            .unwrap()
            .contains("-fn main() {}"));
    }

    // Large (>16 MiB) file preserves complete content in net, commit-sequence, and Notepad views.
    {
        let (_temp, _main, repo) = linked_test_repository();
        let base = head_of(&repo);
        let content = format!("{}final bytes\n", "x".repeat(16 * 1024 * 1024 + 1));
        seeddesk_atomic_file::write(repo.join("large.txt"), &content).unwrap();
        run_git(&repo, &["add", "large.txt"]);
        run_git(&repo, &["commit", "-q", "-m", "large addition"]);
        let work = chat_work(&repo, &base, "main").unwrap();
        let file = listed(&work, "large.txt");
        assert!(changed_file_diff(&repo, &base, file)
            .unwrap()
            .ends_with(&content));
        let seq = ChangedFile {
            review: ChangeReview::Sequence {
                commits: work.commits.clone(),
                worktree: WorktreeChange::None,
            },
            ..file.clone()
        };
        let diff = changed_file_diff(&repo, &base, &seq).unwrap();
        assert!(
            diff.ends_with(&content) && diff.contains("Commit ") && diff.ends_with("final bytes\n")
        );
        let source = crate::frontend::auxiliary::notepad_item(NotepadReviewRequest::File(
            FileReviewRequest {
                path: repo.join("large.txt"),
                line: Some(1),
            },
        ))
        .unwrap();
        assert_eq!(source["text"], content);
    }

    // Unborn branch with staged and untracked files counts against the empty tree.
    {
        let temp = tempfile::tempdir().unwrap();
        let repo = temp.path().join("blank-apps");
        run_git(temp.path(), &["init", "-q", "-b", "main", "clone"]);
        run_git(
            &temp.path().join("clone"),
            &[
                "worktree",
                "add",
                "-q",
                "--orphan",
                "-b",
                "mutator/test/chat-1",
                repo.to_str().unwrap(),
            ],
        );
        seeddesk_atomic_file::write(repo.join("staged.txt"), "one\ntwo\n").unwrap();
        run_git(&repo, &["add", "staged.txt"]);
        seeddesk_atomic_file::write(repo.join("untracked.txt"), "three\n").unwrap();
        let empty = test_git_stdout(&repo, &["hash-object", "-t", "tree", "/dev/null"])
            .unwrap()
            .trim()
            .to_owned();
        let work = chat_work(&repo, &"0".repeat(40), "main").unwrap();
        assert_eq!(work.floor, empty);
        assert!(work.commits.is_empty() && work.uncommitted);
        let items: Vec<_> = work
            .files
            .iter()
            .map(|f| (f.path.as_str(), f.status, f.lines))
            .collect();
        assert_eq!(
            items,
            vec![
                ("staged.txt", FileChange::Added, lines_of(2, 0)),
                ("untracked.txt", FileChange::Untracked, lines_of(1, 0))
            ]
        );
        assert!(changed_file_diff(&repo, &work.floor, &work.files[0])
            .unwrap()
            .contains("+two"));
        assert!(changed_file_diff(&repo, &work.floor, &work.files[1])
            .unwrap()
            .contains("+three"));
    }
}

#[test]
fn chat_work_merges_landings_rebases_forks_and_children() {
    // Merge canonical in: only chat's commits/files appear; shared file uses per-commit sequence diff.
    {
        let (_t, repo, ws) = repository_with_a_shared_file(80);
        commit_file(
            &ws.path,
            "notes/shared.txt",
            "a\nb\nc\nd\ne\nf\ng\nH\n",
            "chat shared",
        );
        commit_file(
            &ws.path,
            "crates/seeddesk-desktop/src/main.rs",
            "fn main() { chat() }\n",
            "chat main",
        );
        commit_file(
            &repo,
            "notes/shared.txt",
            "A\nb\nc\nd\ne\nf\ng\nh\n",
            "canonical shared",
        );
        commit_file(
            &repo,
            "CANONICAL.md",
            "canonical moved on\n",
            "canonical work",
        );
        assert!(matches!(
            merge_canonical_into(&ws),
            crate::IncomingMerge::Merged { .. }
        ));

        let work = work_of(&ws);
        assert_eq!(work.floor, ws.base_oid);
        assert_eq!(subjects(&work).len(), 3);
        assert_eq!(&subjects(&work)[..2], ["chat shared", "chat main"]);
        assert!(subjects(&work)[2].starts_with("Merge ") && !work.uncommitted);
        assert_eq!(
            file_paths(&work),
            ["crates/seeddesk-desktop/src/main.rs", "notes/shared.txt"]
        );
        let main = listed(&work, "crates/seeddesk-desktop/src/main.rs");
        assert_eq!(
            (main.status, &main.review, main.lines),
            (FileChange::Modified, &ChangeReview::Net, lines_of(1, 1))
        );
        let shared = listed(&work, "notes/shared.txt");
        assert_eq!(
            (shared.status, shared.lines),
            (FileChange::Modified, lines_of(1, 1))
        );
        let ChangeReview::Sequence { commits, worktree } = &shared.review else {
            panic!("{shared:?}")
        };
        assert_eq!(*worktree, WorktreeChange::None);
        assert_eq!(
            commits
                .iter()
                .map(|c| c.subject.as_str())
                .collect::<Vec<_>>(),
            ["chat shared"]
        );
        let shared_diff = changed_file_diff(&ws.path, &work.floor, shared).unwrap();
        assert!(
            shared_diff.starts_with("Commit ")
                && shared_diff.contains(": chat shared\n")
                && shared_diff.contains("\n+H\n")
                && !shared_diff.contains("\n+A\n")
        );
        assert!(describe_file_review(&work.floor, shared)
            .starts_with("Each of this chat's own commits"));
        assert!(changed_file_diff(&ws.path, &work.floor, main)
            .unwrap()
            .contains("+fn main() { chat() }"));
        assert!(describe_file_review(&work.floor, main).contains("as one comparison"));
        assert_eq!(
            describe_chat_work(&work.floor, work.commits.len(), work.uncommitted),
            format!(
                "What this chat did since {}: 3 commits",
                short_oid(&work.floor)
            )
        );
    }

    {
        let (_t, repo, ws) = repository_with_a_shared_file(81);
        commit_file(
            &ws.path,
            "crates/seeddesk-desktop/src/main.rs",
            "fn main() { chat() }\n",
            "chat main",
        );
        fs::create_dir_all(ws.path.join("docs")).unwrap();
        commit_file(&ws.path, "docs/CHAT.md", "chat notes\n", "chat notes");
        let chat_tip = head_of(&ws.path);
        commit_file(
            &repo,
            "CANONICAL.md",
            "canonical moved on\n",
            "canonical work",
        );
        run_git(
            &repo,
            &[
                "merge",
                "-q",
                "--no-ff",
                "-m",
                "Merge proposal: chat",
                &ws.branch,
            ],
        );
        commit_file(
            &repo,
            "docs/CHAT.md",
            "chat notes\nand canonical's\n",
            "after landing",
        );

        let landed = work_of(&ws);
        assert_eq!(
            (subjects(&landed), landed.files.len()),
            (vec!["chat main", "chat notes"], 2)
        );
        assert!(matches!(
            merge_canonical_into(&ws),
            crate::IncomingMerge::Merged { .. }
        ));
        assert_eq!(head_of(&ws.path), head_of(&repo));
        assert_ne!(head_of(&ws.path), chat_tip);

        let work = work_of(&ws);
        assert_eq!(subjects(&work), ["chat main", "chat notes"]);
        assert_eq!(
            file_paths(&work),
            ["crates/seeddesk-desktop/src/main.rs", "docs/CHAT.md"]
        );
        assert_eq!(
            listed(&work, "crates/seeddesk-desktop/src/main.rs").review,
            ChangeReview::Net
        );
        let notes = listed(&work, "docs/CHAT.md");
        assert_eq!(
            (notes.status, notes.lines),
            (FileChange::Added, lines_of(1, 0))
        );
        let ChangeReview::Sequence { commits, .. } = &notes.review else {
            panic!("{notes:?}")
        };
        assert_eq!(commits.len(), 1);
        let diff = changed_file_diff(&ws.path, &work.floor, notes).unwrap();
        assert!(diff.contains("+chat notes\n") && !diff.contains("and canonical's"));
    }

    {
        let (_t, repo, ws) = repository_with_a_shared_file(83);
        fs::create_dir_all(ws.path.join("docs")).unwrap();
        commit_file(&ws.path, "docs/CHAT.md", "chat notes\n", "chat notes");
        commit_file(
            &repo,
            "CANONICAL.md",
            "canonical moved on\n",
            "canonical work",
        );
        run_git(
            &repo,
            &[
                "merge",
                "-q",
                "--no-ff",
                "-m",
                "Merge proposal: chat",
                &ws.branch,
            ],
        );
        commit_file(
            &repo,
            "crates/seeddesk-desktop/src/main.rs",
            "fn main() { another_chat() }\n",
            "another chat's work",
        );
        commit_file(
            &ws.path,
            "docs/MORE.md",
            "more of the chat\n",
            "more chat work",
        );
        assert!(matches!(
            merge_canonical_into(&ws),
            crate::IncomingMerge::Merged { .. }
        ));
        assert_eq!(
            test_git_stdout(&ws.path, &["rev-parse", "HEAD^2"])
                .unwrap()
                .trim(),
            head_of(&repo)
        );
        let work = work_of(&ws);
        assert_eq!(work.floor, ws.base_oid);
        assert_eq!(subjects(&work).len(), 3);
        assert_eq!(&subjects(&work)[..2], ["chat notes", "more chat work"]);
        assert!(subjects(&work)[2].starts_with("Merge "));
        assert_eq!(file_paths(&work), ["docs/CHAT.md", "docs/MORE.md"]);
    }

    {
        let (_t, repo) = test_repository();
        let ws = ChatWorkspace::create(&repo, 82).unwrap();
        commit_file(
            &ws.path,
            "crates/seeddesk-desktop/src/main.rs",
            "fn main() { chat() }\n",
            "chat main",
        );
        fs::create_dir_all(ws.path.join("docs")).unwrap();
        commit_file(&ws.path, "docs/CHAT.md", "chat notes\n", "chat notes");
        run_git(&repo, &["merge", "-q", "--ff-only", &ws.branch]);
        commit_file(
            &repo,
            "CANONICAL.md",
            "canonical moved on\n",
            "canonical work",
        );
        assert!(matches!(
            merge_canonical_into(&ws),
            crate::IncomingMerge::Merged { .. }
        ));
        let work = work_of(&ws);
        assert_eq!(subjects(&work), ["chat main", "chat notes"]);
        assert_eq!(
            file_paths(&work),
            ["crates/seeddesk-desktop/src/main.rs", "docs/CHAT.md"]
        );
        assert!(work.files.iter().all(|f| f.review == ChangeReview::Net));
    }

    // Fresh chat fast-forwarded onto canonical reports nothing until it commits or writes.
    {
        let (_t, repo) = test_repository();
        let ws = ChatWorkspace::create(&repo, 83).unwrap();
        commit_file(
            &repo,
            "CANONICAL.md",
            "canonical moved on\n",
            "canonical work",
        );
        commit_file(
            &repo,
            "crates/seeddesk-desktop/src/main.rs",
            "fn main() { canonical() }\n",
            "canonical main",
        );
        assert!(matches!(
            merge_canonical_into(&ws),
            crate::IncomingMerge::Merged { .. }
        ));
        assert_eq!(head_of(&ws.path), head_of(&repo));
        let nothing = work_of(&ws);
        assert_eq!(nothing.floor, ws.base_oid);
        assert!(nothing.commits.is_empty() && nothing.files.is_empty() && !nothing.uncommitted);
        assert_eq!(
            describe_chat_work(&nothing.floor, 0, false),
            format!(
                "What this chat did since {}: nothing yet",
                short_oid(&nothing.floor)
            )
        );

        fs::create_dir_all(ws.path.join("docs")).unwrap();
        commit_file(&ws.path, "docs/CHAT.md", "chat notes\n", "chat notes");
        seeddesk_atomic_file::write(ws.path.join("docs/DRAFT.md"), "not committed\n").unwrap();
        let work = work_of(&ws);
        assert_eq!(
            (subjects(&work), work.uncommitted),
            (vec!["chat notes"], true)
        );
        let items: Vec<_> = work
            .files
            .iter()
            .map(|f| (f.path.as_str(), f.status, &f.review))
            .collect();
        assert_eq!(
            items,
            [
                ("docs/CHAT.md", FileChange::Added, &ChangeReview::Net),
                ("docs/DRAFT.md", FileChange::Untracked, &ChangeReview::Net)
            ]
        );
        assert_eq!(
            describe_chat_work(&work.floor, 1, true),
            format!(
                "What this chat did since {}: 1 commit and uncommitted changes",
                short_oid(&work.floor)
            )
        );
    }

    // Rebased chat lists only its replayed commit.
    {
        let (_t, repo) = test_repository();
        let ws = ChatWorkspace::create(&repo, 84).unwrap();
        commit_file(
            &ws.path,
            "crates/seeddesk-desktop/src/main.rs",
            "fn main() { chat() }\n",
            "chat main",
        );
        commit_file(
            &repo,
            "CANONICAL.md",
            "canonical moved on\n",
            "canonical work",
        );
        run_git(&ws.path, &["rebase", "-q", "main"]);
        assert!(
            test_git_status(&ws.path, &["merge-base", "--is-ancestor", "main", "HEAD"]).unwrap()
        );
        let work = work_of(&ws);
        assert_eq!(subjects(&work), ["chat main"]);
        assert_eq!(file_paths(&work), ["crates/seeddesk-desktop/src/main.rs"]);
        assert_eq!(work.files[0].review, ChangeReview::Net);
    }

    // File added then deleted reads as both commits in sequence diff.
    {
        let (_t, repo) = test_repository();
        let ws = ChatWorkspace::create(&repo, 85).unwrap();
        commit_file(&ws.path, "scratch.txt", "one\ntwo\n", "add scratch");
        fs::remove_file(ws.path.join("scratch.txt")).unwrap();
        run_git(&ws.path, &["add", "-A"]);
        run_git(&ws.path, &["commit", "-q", "-m", "drop scratch"]);
        let work = work_of(&ws);
        assert_eq!(subjects(&work), ["add scratch", "drop scratch"]);
        let scratch = listed(&work, "scratch.txt");
        assert_eq!(
            (scratch.status, scratch.lines),
            (FileChange::Deleted, lines_of(2, 2))
        );
        let ChangeReview::Sequence { commits, worktree } = &scratch.review else {
            panic!("{scratch:?}")
        };
        assert_eq!((commits.len(), *worktree), (2, WorktreeChange::None));
        let diff = changed_file_diff(&ws.path, &work.floor, scratch).unwrap();
        assert_eq!(
            diff.matches("\nCommit ").count() + usize::from(diff.starts_with("Commit ")),
            2
        );
        assert!(diff.contains("\n+one\n") && diff.contains("\n-one\n"));
    }

    // Conflict resolution attributes the resolved merge to the chat without canonical's side.
    {
        let (_t, repo) = test_repository();
        let ws = ChatWorkspace::create(&repo, 86).unwrap();
        commit_file(
            &repo,
            "crates/seeddesk-desktop/src/main.rs",
            "fn main() { canonical() }\n",
            "canonical main",
        );
        commit_file(
            &ws.path,
            "crates/seeddesk-desktop/src/main.rs",
            "fn main() { chat() }\n",
            "chat main",
        );
        assert!(matches!(
            merge_canonical_into(&ws),
            crate::IncomingMerge::Conflicted { .. }
        ));
        seeddesk_atomic_file::write(
            ws.path.join("crates/seeddesk-desktop/src/main.rs"),
            "fn main() { resolved() }\n",
        )
        .unwrap();
        run_git(&ws.path, &["add", "crates/seeddesk-desktop/src/main.rs"]);
        run_git(&ws.path, &["commit", "-q", "-m", "merge resolved"]);
        let work = work_of(&ws);
        assert_eq!(subjects(&work), ["chat main", "merge resolved"]);
        let main = listed(&work, "crates/seeddesk-desktop/src/main.rs");
        let ChangeReview::Sequence { commits, .. } = &main.review else {
            panic!("{main:?}")
        };
        assert_eq!(
            commits
                .iter()
                .map(|c| c.subject.as_str())
                .collect::<Vec<_>>(),
            ["chat main", "merge resolved"]
        );
        let diff = changed_file_diff(&ws.path, &work.floor, main).unwrap();
        assert!(
            diff.contains(": merge resolved\n")
                && diff.contains("+fn main() { resolved() }")
                && !diff.contains("+fn main() { canonical() }")
        );
    }

    // Forked chat lists only its own commits; child merging canonical stays isolated from canonical work.
    {
        let (_t, repo) = test_repository();
        let origin = ChatWorkspace::create(&repo, 87).unwrap();
        commit_file(
            &origin.path,
            "crates/seeddesk-desktop/src/main.rs",
            "fn main() { origin() }\n",
            "origin main",
        );
        let origin_tip = head_of(&origin.path);
        let fork = ChatWorkspace::create_forked(
            &repo,
            88,
            Some(&origin_tip),
            "main",
            &origin.base_oid,
            &[],
        )
        .unwrap();
        fs::create_dir_all(fork.path.join("docs")).unwrap();
        commit_file(&fork.path, "docs/FORK.md", "fork notes\n", "fork notes");
        let work = work_of(&fork);
        assert_eq!(
            (work.floor.as_str(), subjects(&work), file_paths(&work)),
            (
                origin_tip.as_str(),
                vec!["fork notes"],
                vec!["docs/FORK.md"]
            )
        );
        assert_eq!(subjects(&work_of(&origin)), ["origin main"]);

        let parent = ChatWorkspace::create(&repo, 181).unwrap();
        commit_file(&parent.path, "parent.md", "parent\n", "Parent work");
        let parent_tip = head_of(&parent.path);
        let child = ChatWorkspace::create_forked(
            &repo,
            182,
            Some(&parent_tip),
            &parent.branch,
            &parent_tip,
            &[],
        )
        .unwrap();
        commit_file(&child.path, "child.md", "child\n", "Child work");
        let before = work_of(&child);
        assert_eq!(file_paths(&before), ["child.md"]);
        commit_file(&repo, "canonical.md", "canonical\n", "Canonical work");
        let unmoved = work_of(&child);
        assert_eq!(
            (&unmoved.files, &unmoved.commits),
            (&before.files, &before.commits)
        );
        run_git(&child.path, &["merge", "-q", "main-worktree/HEAD"]);
        let merged = work_of(&child);
        assert_eq!(file_paths(&merged), ["child.md"]);
        assert!(!merged.commits.iter().any(|c| c.subject == "Canonical work"));
        let tip = head_of(&child.path);
        run_git(&parent.path, &["merge", "-q", &tip]);
        assert_eq!(file_paths(&work_of(&parent)), ["child.md", "parent.md"]);
    }
}

#[test]
fn chat_work_literal_pathspecs_bounded_listing_and_lazy_merged_history() {
    // Special pathspec characters stay literal in Net, dirty Net, Sequence (foreign overlap +
    // dirty tracked change), and add-then-delete Sequence entries.
    {
        let (_t, repo, ws) = repository_with_a_shared_file(89);
        let special_net = [
            "a*b.txt",
            "c[1].txt",
            "d?e.txt",
            ":colon.txt",
            "-dash.txt",
            ":(exclude)tricky.txt",
            "dir/space name.txt",
        ];
        fs::create_dir_all(ws.path.join("dir")).unwrap();
        for path in special_net {
            seeddesk_atomic_file::write(ws.path.join(path), "one\ntwo\n").unwrap();
        }
        seeddesk_atomic_file::write(ws.path.join("f[seq].txt"), "base\nmid\nchat\n").unwrap();
        seeddesk_atomic_file::write(ws.path.join("drop*me.txt"), "gone1\ngone2\n").unwrap();
        run_git(&ws.path, &["add", "-A"]);
        run_git(&ws.path, &["commit", "-q", "-m", "special files"]);
        fs::remove_file(ws.path.join("drop*me.txt")).unwrap();
        run_git(&ws.path, &["add", "-A"]);
        run_git(&ws.path, &["commit", "-q", "-m", "drop special"]);

        let clean = work_of(&ws);
        for path in special_net {
            let entry = listed(&clean, path);
            assert_eq!(
                (entry.status, entry.lines, &entry.review),
                (FileChange::Added, lines_of(2, 0), &ChangeReview::Net),
                "{path}"
            );
        }
        let dropped = listed(&clean, "drop*me.txt");
        assert_eq!(
            (dropped.status, dropped.lines),
            (FileChange::Deleted, lines_of(2, 2))
        );
        assert!(matches!(dropped.review, ChangeReview::Sequence { .. }));

        commit_file(
            &repo,
            "f[seq].txt",
            "canonical\n",
            "canonical touches bracket path",
        );
        assert!(matches!(
            merge_canonical_into(&ws),
            crate::IncomingMerge::Conflicted { .. }
        ));
        seeddesk_atomic_file::write(ws.path.join("f[seq].txt"), "resolved\nline2\n").unwrap();
        run_git(&ws.path, &["add", "f[seq].txt"]);
        run_git(&ws.path, &["commit", "-q", "-m", "resolve bracket path"]);
        seeddesk_atomic_file::write(ws.path.join("a*b.txt"), "one\ntwo\nthree\n").unwrap();
        seeddesk_atomic_file::write(ws.path.join("f[seq].txt"), "resolved\nline2\ndirty\n")
            .unwrap();

        let dirty = work_of(&ws);
        assert!(dirty.uncommitted);
        let glob_net = listed(&dirty, "a*b.txt");
        assert_eq!(
            (glob_net.status, glob_net.lines, &glob_net.review),
            (FileChange::Added, lines_of(3, 0), &ChangeReview::Net)
        );
        let seq = listed(&dirty, "f[seq].txt");
        assert!(matches!(
            seq.review,
            ChangeReview::Sequence {
                worktree: WorktreeChange::Tracked,
                ..
            }
        ));
        assert!(seq.lines.is_some_and(|l| l.added >= 4));
    }

    // Over 500 changed files with nested canonical merges and a conflict resolution:
    // the card lists every changed file without truncation, keeps exact Net and remerge
    // Sequence counts, and does not walk nested canonical merges when no own merge
    // imported outside work.
    {
        let (_t, repo, ws) = repository_with_a_shared_file(90);
        fs::create_dir_all(ws.path.join("bulk")).unwrap();
        for i in 0..520 {
            seeddesk_atomic_file::write(
                ws.path.join(format!("bulk/file_{i:04}.txt")),
                format!("line 1 of {i}\nline 2 of {i}\n"),
            )
            .unwrap();
        }
        seeddesk_atomic_file::write(
            ws.path.join("bulk/file_0005.txt"),
            "chat line 1\nchat line 2\n",
        )
        .unwrap();
        run_git(&ws.path, &["add", "-A"]);
        run_git(&ws.path, &["commit", "-q", "-m", "bulk edit"]);

        // Create 6 nested merges on canonical so walking all merges in floor..HEAD would
        // explode range-rule queries if `merged_in_commits` ran eagerly.
        for round in 0..6 {
            let side = format!("canon-side-{round}");
            run_git(&repo, &["checkout", "-q", "-b", &side]);
            commit_file(
                &repo,
                &format!("canon_{round}.txt"),
                &format!("side {round}\n"),
                &format!("canonical side {round}"),
            );
            run_git(&repo, &["checkout", "-q", "main"]);
            commit_file(
                &repo,
                &format!("canon_main_{round}.txt"),
                &format!("main {round}\n"),
                &format!("canonical main {round}"),
            );
            run_git(
                &repo,
                &[
                    "merge",
                    "-q",
                    "--no-ff",
                    "-m",
                    &format!("canonical merge {round}"),
                    &side,
                ],
            );
        }
        // Also touch one file inside the bulk set so it conflicts and becomes a Sequence entry.
        fs::create_dir_all(repo.join("bulk")).unwrap();
        commit_file(
            &repo,
            "bulk/file_0005.txt",
            "canonical line 1\n",
            "canonical conflict on 0005",
        );

        assert!(matches!(
            merge_canonical_into(&ws),
            crate::IncomingMerge::Conflicted { .. }
        ));
        seeddesk_atomic_file::write(
            ws.path.join("bulk/file_0005.txt"),
            "resolved line 1\nresolved line 2\nresolved line 3\n",
        )
        .unwrap();
        run_git(&ws.path, &["add", "bulk/file_0005.txt"]);
        run_git(&ws.path, &["commit", "-q", "-m", "merge canonical"]);

        let card = crate::frontend::changed_files::CardGit::for_test(&ws.path);
        let work =
            crate::frontend::changed_files::chat_work_with(&card, &ws.base_oid, &ws.base_branch)
                .unwrap();
        assert_eq!(work.files.len(), 520);
        assert!(!work.uncommitted);
        let plain = listed(&work, "bulk/file_0000.txt");
        assert_eq!(
            (plain.status, plain.lines, &plain.review),
            (FileChange::Added, lines_of(2, 0), &ChangeReview::Net)
        );
        let tail = listed(&work, "bulk/file_0519.txt");
        assert_eq!(
            (tail.status, tail.lines, &tail.review),
            (FileChange::Added, lines_of(2, 0), &ChangeReview::Net)
        );
        let conflicted = listed(&work, "bulk/file_0005.txt");
        assert!(matches!(
            &conflicted.review,
            ChangeReview::Sequence { commits, worktree: WorktreeChange::None }
                if commits.len() == 2
        ));
        assert!(conflicted.lines.is_some());
        // With 6 nested merges on canonical, eager `merged_in_commits` would ask 20+ range
        // questions; lazy evaluation checks only the chat's own merge.
        let (asked, remembered) = card.questions();
        let uncached = asked - remembered;
        assert!(
            uncached <= 4,
            "expected lazy range check without walking canonical merges, got {asked} asked ({remembered} cached, {uncached} uncached)"
        );
    }

    // More than 64 fast-forward jumps in a branch's reflog are walked cleanly
    // without tripping an arbitrary move limit.
    {
        let (_t, repo, ws) = repository_with_a_shared_file(91);
        let mut main_tip = head_of(&repo);
        let tree = checkout_git_stdout(&repo, &["rev-parse", "HEAD^{tree}"], "read tree")
            .unwrap()
            .trim()
            .to_owned();
        let ref_name = format!("refs/heads/{}", ws.branch);
        for step in 0..70 {
            let next = checkout_git_stdout(
                &repo,
                &[
                    "commit-tree",
                    &tree,
                    "-p",
                    &main_tip,
                    "-m",
                    &format!("canon step {step}"),
                ],
                "create canonical step",
            )
            .unwrap()
            .trim()
            .to_owned();
            run_git(&repo, &["update-ref", "refs/heads/main", &next]);
            run_git(
                &repo,
                &[
                    "update-ref",
                    "-m",
                    "merge main: Fast-forward",
                    &ref_name,
                    &next,
                ],
            );
            main_tip = next;
        }
        run_git(&ws.path, &["reset", "-q", "--hard", "HEAD"]);
        commit_file(&ws.path, "after-jumps.txt", "own line\n", "own commit");

        let work = chat_work(&ws.path, &ws.base_oid, &ws.base_branch).unwrap();
        assert_eq!(subjects(&work), ["own commit"]);
        let listed_paths: Vec<&str> = work.files.iter().map(|f| f.path.as_str()).collect();
        assert_eq!(listed_paths, ["after-jumps.txt"]);
    }
}

/// Exact-state range accounting on the Changes card: dropped sides, older
/// files restored through importing or multi-parent merges, octopus merges of
/// published states, hand-made canonical commits, and landed child merges.
#[test]
fn chat_work_exact_state_accounting_and_multi_parent_merges() {
    let work_of = |ws: &ChatWorkspace| chat_work(&ws.path, &ws.base_oid, &ws.base_branch).unwrap();
    fn file_paths(work: &ChatWork) -> Vec<&str> {
        work.files.iter().map(|f| f.path.as_str()).collect()
    }
    fn listed<'a>(work: &'a ChatWork, path: &str) -> &'a ChangedFile {
        work.files
            .iter()
            .find(|f| f.path == path)
            .unwrap_or_else(|| panic!("expected {path} in {:?}", file_paths(work)))
    }
    let tree_of = |repo: &Path, rev: &str| {
        checkout_git_stdout(
            repo,
            &["rev-parse", &format!("{rev}^{{tree}}")],
            "read tree",
        )
        .unwrap()
        .trim()
        .to_owned()
    };
    let commit_tree = |repo: &Path, tree: &str, parents: &[&str], msg: &str| {
        let mut args = vec!["commit-tree", tree];
        for p in parents {
            args.push("-p");
            args.push(p);
        }
        args.push("-m");
        args.push(msg);
        checkout_git_stdout(repo, &args, msg)
            .unwrap()
            .trim()
            .to_owned()
    };
    let commit_oid = |dir: &Path, path: &str, body: &str, msg: &str| -> String {
        commit_file(dir, path, body, msg);
        head_of(dir)
    };
    let publish = |repo: &Path, oid: &str| {
        run_git(
            repo,
            &[
                "update-ref",
                &seeddesk_workflow::chat_range::accounted_reference(oid).unwrap(),
                oid,
            ],
        );
    };

    // 1. M2' (3-parent remerge of a side dropped by published M1) lists X's files.
    {
        let (_t, repo, ws) = repository_with_a_shared_file(201);
        let base = ws.base_oid.clone();
        fs::create_dir_all(ws.path.join("docs")).unwrap();
        let a1 = commit_oid(&ws.path, "docs/note.md", "a1\n", "A1");
        let a1_tree = tree_of(&repo, &a1);

        run_git(&repo, &["checkout", "-q", "-b", "side-x", &base]);
        fs::create_dir_all(repo.join("crates/app/src")).unwrap();
        fs::create_dir_all(repo.join("root")).unwrap();
        commit_file(&repo, "crates/app/src/lib.rs", "pub fn x() {}\n", "X code");
        let side_x = commit_oid(&repo, "root/setup.sh", "#!/bin/sh\necho x\n", "X root");
        let x_tree = tree_of(&repo, &side_x);
        run_git(&repo, &["checkout", "-q", "main"]);

        let m1 = commit_tree(&repo, &a1_tree, &[&a1, &side_x], "M1");
        let i1 = commit_tree(&repo, &a1_tree, &[&m1], "I1");
        publish(&repo, &i1);
        run_git(
            &repo,
            &[
                "update-ref",
                seeddesk_workflow::chat_range::INTEGRATION_REFERENCE,
                &i1,
            ],
        );

        run_git(&ws.path, &["reset", "-q", "--hard", &side_x]);
        fs::create_dir_all(ws.path.join("docs")).unwrap();
        let m2_contents = commit_oid(&ws.path, "docs/note.md", "m2\n", "M2 contents");
        let m2_tree = tree_of(&repo, &m2_contents);
        let side_y = commit_tree(&repo, &x_tree, &[&base], "Y");
        let m2_prime = commit_tree(&repo, &m2_tree, &[&m1, &side_x, &side_y], "M2'");
        run_git(&ws.path, &["reset", "-q", "--hard", &m2_prime]);

        let work = work_of(&ws);
        let paths = file_paths(&work);
        assert!(paths.contains(&"crates/app/src/lib.rs"), "{paths:?}");
        assert!(paths.contains(&"root/setup.sh"), "{paths:?}");
    }

    // 2. An importing merge that puts back an older file an accounted side never
    // changed lists that file.
    {
        let (_t, repo, ws) = repository_with_a_shared_file(202);
        let earlier = commit_oid(&repo, "old.txt", "older\n", "older");
        publish(&repo, &earlier);
        let current = commit_oid(&repo, "old.txt", "current\n", "current");
        let ws2 = ChatWorkspace::create(&repo, 203).unwrap();
        assert_eq!(ws2.base_oid, current);

        run_git(&repo, &["checkout", "-q", "-b", "unaccounted", &current]);
        let unaccounted = commit_oid(&repo, "imported.txt", "imported\n", "unaccounted");
        run_git(&repo, &["checkout", "-q", "main"]);

        run_git(&ws2.path, &["reset", "-q", "--hard", &unaccounted]);
        seeddesk_atomic_file::write(ws2.path.join("old.txt"), "older\n").unwrap();
        run_git(&ws2.path, &["add", "--all"]);
        let merged_tree = test_git_stdout(&ws2.path, &["write-tree"])
            .unwrap()
            .trim()
            .to_owned();
        let merge = commit_tree(
            &repo,
            &merged_tree,
            &[&current, &unaccounted, &earlier],
            "restore old",
        );
        run_git(&ws2.path, &["reset", "-q", "--hard", &merge]);
        let _ = ws;

        let work = work_of(&ws2);
        let paths = file_paths(&work);
        assert!(paths.contains(&"old.txt"), "{paths:?}");
        assert!(paths.contains(&"imported.txt"), "{paths:?}");
    }

    // 3. A merge whose third parent is a published state newer than the chat's
    // origin, putting one of that state's files back over a newer version,
    // lists that file.
    {
        let (_t, repo, ws) = repository_with_a_shared_file(204);
        let origin = ws.base_oid.clone();
        let s1 = commit_oid(&repo, "shared.txt", "v1\n", "S1");
        publish(&repo, &s1);
        let s2 = commit_oid(&repo, "shared.txt", "v2\n", "S2");
        publish(&repo, &s2);

        run_git(&ws.path, &["merge", "-q", "--no-ff", "-m", "take S2", &s2]);
        let first_parent = head_of(&ws.path);

        run_git(&repo, &["checkout", "-q", "-b", "extra-u", &origin]);
        let u = commit_oid(&repo, "u.txt", "u\n", "U");
        run_git(&repo, &["checkout", "-q", "main"]);

        run_git(&ws.path, &["reset", "-q", "--hard", &s1]);
        seeddesk_atomic_file::write(ws.path.join("u.txt"), "u\n").unwrap();
        run_git(&ws.path, &["add", "--all"]);
        let merge_tree = test_git_stdout(&ws.path, &["write-tree"])
            .unwrap()
            .trim()
            .to_owned();
        let merge = commit_tree(
            &repo,
            &merge_tree,
            &[&first_parent, &u, &s1],
            "3-parent putback",
        );
        run_git(&ws.path, &["reset", "-q", "--hard", &merge]);

        let work = work_of(&ws);
        let paths = file_paths(&work);
        assert!(paths.contains(&"shared.txt"), "{paths:?}");
        assert!(paths.contains(&"u.txt"), "{paths:?}");
    }

    // 4. A merge of two published states into the chat with one more file
    // changed in the merge itself lists that file, and opening it shows the
    // change.
    {
        let (_t, repo, ws) = repository_with_a_shared_file(205);
        let origin = ws.base_oid.clone();
        let p1 = commit_oid(&ws.path, "own.txt", "own\n", "own commit");

        run_git(&repo, &["checkout", "-q", "-b", "pub-1", &origin]);
        let pub1 = commit_oid(&repo, "pub1.txt", "pub1\n", "pub1");
        publish(&repo, &pub1);
        run_git(&repo, &["checkout", "-q", "-b", "pub-2", &origin]);
        let pub2 = commit_oid(&repo, "pub2.txt", "pub2\n", "pub2");
        publish(&repo, &pub2);
        run_git(&repo, &["checkout", "-q", "main"]);

        seeddesk_atomic_file::write(ws.path.join("pub1.txt"), "pub1\n").unwrap();
        seeddesk_atomic_file::write(ws.path.join("pub2.txt"), "pub2\n").unwrap();
        seeddesk_atomic_file::write(ws.path.join("extra.txt"), "changed in merge\n").unwrap();
        run_git(&ws.path, &["add", "--all"]);
        let octopus_tree = test_git_stdout(&ws.path, &["write-tree"])
            .unwrap()
            .trim()
            .to_owned();
        let octopus = commit_tree(
            &repo,
            &octopus_tree,
            &[&p1, &pub1, &pub2],
            "octopus published",
        );
        run_git(&ws.path, &["reset", "-q", "--hard", &octopus]);

        let work = work_of(&ws);
        assert_eq!(file_paths(&work), ["extra.txt", "own.txt"]);
        let extra = listed(&work, "extra.txt");
        let diff = changed_file_diff(&ws.path, &work.floor, extra).unwrap();
        assert!(diff.contains("+changed in merge"), "{diff}");
    }

    // 5. Restoring `b` through a side X that main dropped: 2-parent merge,
    // 3-parent merge, and fast-forward onto X all list `b`.
    for mode in ["two-parent", "three-parent", "fast-forward"] {
        let (_t, repo, ws) = repository_with_a_shared_file(206);
        let base = ws.base_oid.clone();
        let n = commit_oid(&repo, "shared.txt", "new on main\n", "N");

        run_git(&repo, &["checkout", "-q", "-b", "side-x", &n]);
        let side_x = commit_oid(&repo, "shared.txt", "initial\n", "X restores b");
        run_git(&repo, &["checkout", "-q", "main"]);
        let n_tree = tree_of(&repo, &n);
        let main_drop = commit_tree(&repo, &n_tree, &[&n, &side_x], "main drops X");
        run_git(&repo, &["reset", "-q", "--hard", &main_drop]);

        if mode == "fast-forward" {
            run_git(&ws.path, &["merge", "-q", "--ff-only", &n]);
            run_git(&ws.path, &["merge", "-q", "--ff-only", &side_x]);
        } else {
            run_git(&ws.path, &["merge", "-q", "--no-ff", "-m", "merge N", &n]);
            let p1 = head_of(&ws.path);
            if mode == "two-parent" {
                run_git(
                    &ws.path,
                    &["merge", "-q", "--no-ff", "-m", "merge X", &side_x],
                );
            } else {
                run_git(&repo, &["checkout", "-q", "-b", "side-z", &base]);
                let side_z = commit_oid(&repo, "z.txt", "z\n", "Z");
                run_git(&repo, &["checkout", "-q", "main"]);
                run_git(&ws.path, &["reset", "-q", "--hard", &side_x]);
                seeddesk_atomic_file::write(ws.path.join("z.txt"), "z\n").unwrap();
                run_git(&ws.path, &["add", "--all"]);
                let merge_tree = test_git_stdout(&ws.path, &["write-tree"])
                    .unwrap()
                    .trim()
                    .to_owned();
                let merge = commit_tree(&repo, &merge_tree, &[&p1, &side_x, &side_z], "3-parent X");
                run_git(&ws.path, &["reset", "-q", "--hard", &merge]);
            }
        }
        let work = work_of(&ws);
        assert!(
            file_paths(&work).contains(&"shared.txt"),
            "mode={mode}: {:?}",
            file_paths(&work)
        );
    }

    // 6. A chat that merged, and one fast-forwarded onto, a hand-made canonical
    // commit lists only its own file, also after main changes one of that
    // commit's files.
    for fast_forward in [false, true] {
        let (_t, repo, ws) = repository_with_a_shared_file(207);
        if !fast_forward {
            commit_file(&ws.path, "own.txt", "own\n", "own commit");
        }
        seeddesk_atomic_file::write(repo.join("canon-a.txt"), "from C a\n").unwrap();
        seeddesk_atomic_file::write(repo.join("canon-b.txt"), "from C b\n").unwrap();
        run_git(&repo, &["add", "--all"]);
        run_git(&repo, &["commit", "-q", "-m", "hand-made C"]);
        let c = head_of(&repo);

        if fast_forward {
            run_git(&ws.path, &["merge", "-q", "--ff-only", &c]);
            commit_file(&ws.path, "own.txt", "own\n", "own commit");
        } else {
            run_git(&ws.path, &["merge", "-q", "--no-ff", "-m", "merge C", &c]);
        }
        commit_file(&repo, "canon-a.txt", "edited later on main\n", "main edit");

        let work = work_of(&ws);
        assert_eq!(
            file_paths(&work),
            ["own.txt"],
            "fast_forward={fast_forward}: {:?}",
            file_paths(&work)
        );
    }

    // 7. A parent chat that merged a child's branch still lists the child's
    // file after both landed on main.
    {
        let (_t, repo, parent) = repository_with_a_shared_file(208);
        commit_file(&parent.path, "parent.md", "parent\n", "Parent work");
        let parent_tip = head_of(&parent.path);
        let child = ChatWorkspace::create_forked(
            &repo,
            209,
            Some(&parent_tip),
            &parent.branch,
            &parent_tip,
            &[],
        )
        .unwrap();
        commit_file(&child.path, "child.md", "child\n", "Child work");
        let child_tip = head_of(&child.path);
        run_git(
            &parent.path,
            &["merge", "-q", "--no-ff", "-m", "take child", &child_tip],
        );
        let parent_merged = head_of(&parent.path);
        run_git(
            &repo,
            &[
                "merge",
                "-q",
                "--no-ff",
                "-m",
                "land parent and child",
                &parent_merged,
            ],
        );
        assert_eq!(file_paths(&work_of(&parent)), ["child.md", "parent.md"]);
    }
}

/// Sealed headless checks for inactive-projection sweeping under memory
/// pressure, local image link viewer/errors/Escape cancellation, and failed
/// review child reaping.
#[test]
fn headless_projection_pressure_local_images_and_review_children() {
    seeddesk_test_seal::seal_test!();

    // Typing sweeps inactive projections only when aggregate memory exceeds budget.
    {
        let mut w = HeadlessMutator::open();
        let inactive = w.store_chat("00000000000000000000000000006601");
        let active = w.store_chat("00000000000000000000000000006602");
        w.mutator.select_chat(active);
        w.focus();
        let gen_of = |w: &HeadlessMutator| {
            w.mutator.chats[inactive]
                .chat
                .picture_cache
                .borrow()
                .generation
        };
        let gen = gen_of(&w);
        w.type_text("draft");
        assert_eq!(w.mutator.chats[active].chat.input.text(), "draft");
        assert_eq!(gen_of(&w), gen);

        let mut draft = String::with_capacity(MAX_MUTATOR_UI_PROJECTION_BYTES + 1);
        draft.push_str("inactive unsent draft");
        w.mutator.chats[inactive].chat.input = Editor::with_text(draft);
        assert!(w.mutator.retained_ui_projection_bytes() > MAX_MUTATOR_UI_PROJECTION_BYTES);
        w.type_text("!");
        assert_eq!(w.mutator.chats[active].chat.input.text(), "draft!");
        assert_eq!(
            w.mutator.chats[inactive].chat.input.text(),
            "inactive unsent draft"
        );
        assert!(w.mutator.retained_ui_projection_bytes() <= MAX_MUTATOR_UI_PROJECTION_BYTES);
        assert_ne!(gen_of(&w), gen);
    }

    // Clicked local image symlink opens viewer, copies actual PNG bytes, and closes on Escape.
    {
        let mut w = HeadlessMutator::open();
        let idx = w.store_chat("00000000000000000000000000006621");
        w.mutator.select_chat(idx);
        w.focus();
        let dir = tempfile::tempdir().unwrap();
        let pic = attached_picture(dir.path(), "screenshot.png");
        let png = fs::read(&pic).unwrap();
        let link = dir.path().join("Screenshot.JPEG");
        std::os::unix::fs::symlink(&pic, &link).unwrap();
        click_local_image_link(&mut w, &link);
        assert!(w.mutator.auxiliary_children.is_empty());
        w.settle_filesystem();
        let viewer = w.mutator.active_picture_viewer().expect("picture viewer");
        assert_eq!(viewer.picture, link);
        assert!(viewer.linked && viewer.image.width > 0 && viewer.image.height > 0);
        w.mutator.open_picture_menu(None, (400.0, 200.0));
        w.mutator.act_on_picture_menu(PictureMenuItem::Copy);
        w.settle_filesystem();
        assert_eq!(w.paste_window_selection("image/png"), Some(png));
        w.press_key(Keysym::Escape, None);
        assert!(!w.mutator.picture_viewer_open());
    }

    // Broken local image surfaces error; Escape cancels a late-arriving valid image cleanly.
    for cancel in [false, true] {
        let mut w = HeadlessMutator::open();
        let idx = w.store_chat("00000000000000000000000000006622");
        w.mutator.select_chat(idx);
        w.focus();
        w.settle_filesystem();
        let dir = tempfile::tempdir().unwrap();
        let pic = if cancel {
            attached_picture(dir.path(), "screenshot.png")
        } else {
            let p = dir.path().join("broken.png");
            seeddesk_atomic_file::write(&p, b"not an image").unwrap();
            p
        };
        w.settle_filesystem();
        click_local_image_link(&mut w, &pic);
        assert!(w.mutator.picture_viewer.is_none());
        if cancel {
            w.press_key(Keysym::Escape, None);
        }
        step_filesystem(&mut w);
        assert!(w.mutator.picture_viewer.is_none());
        if cancel {
            assert!(w.mutator.notice.is_none());
        } else {
            assert!(w
                .mutator
                .notice
                .as_deref()
                .is_some_and(|n| n.contains("Could not open the picture")));
        }
    }

    // Reaping auxiliary children reports only non-zero exits.
    {
        let mut w = HeadlessMutator::open();
        for (cmd, failure) in [("/bin/true", false), ("/bin/false", true)] {
            let mut child = Command::new(cmd).spawn().unwrap();
            child.wait().unwrap();
            w.mutator.auxiliary_children.push(child);
            w.mutator.reap_auxiliary_windows();
            assert!(w.mutator.auxiliary_children.is_empty());
            assert_eq!(w.mutator.notice.is_some(), failure);
        }
    }
}

#[test]
fn dispatch_draft_claims_acceptance_retry_and_isolation() {
    seeddesk_test_seal::seal_test!();

    // Acceptance keeps newer text, undo/redo history, and pictures.
    {
        let (mut w, idx) = dispatch_window();
        w.type_text("/dispatch inspect");
        w.press_key(Keysym::Return, None);
        let req = dispatch_request(&mut w);
        assert!(w.mutator.chats[idx].chat.dispatch_draft_claim.is_some());
        w.type_text(" newer text");
        let mark = char::from_u32(PICTURE_MARK_FIRST).unwrap();
        {
            let chat = &mut w.mutator.chats[idx].chat;
            let _before = chat.begin_draft_mutation().unwrap();
            chat.input_history
                .try_paste(&mut chat.input, &mark.to_string())
                .unwrap();
            chat.pictures.push(picture(mark, "/state/kept.png", 10, 10));
            chat.input_history.try_undo(&mut chat.input).unwrap();
        }
        let before = w.mutator.chats[idx]
            .chat
            .draft_projection_snapshot()
            .unwrap();
        accept_host_command_and_poll(&mut w, req, "inspected");
        assert_eq!(
            w.mutator.chats[idx]
                .chat
                .draft_projection_snapshot()
                .unwrap(),
            before
        );
        assert_eq!(w.mutator.chats[idx].chat.pictures.len(), 1);
        let chat = &mut w.mutator.chats[idx].chat;
        assert!(
            chat.input_history.try_redo(&mut chat.input).unwrap()
                && chat.input.text().ends_with(mark)
        );
        assert!(
            chat.input_history.try_undo(&mut chat.input).unwrap()
                && chat.input.text().ends_with(" newer text")
        );
    }

    // Unchanged draft clears only on its own acceptance, ignoring stale and duplicate replies.
    {
        let (mut w, idx) = dispatch_window();
        w.type_text("/dispatch inspect");
        w.press_key(Keysym::Return, None);
        let req = dispatch_request(&mut w);
        let mut stale = req.clone();
        stale.request_id = uuid::Uuid::new_v4().to_string();
        accept_host_command_and_poll(&mut w, stale, "stale");
        assert_eq!(w.mutator.chats[idx].chat.input.text(), "/dispatch inspect");
        let dup = req.clone();
        let reply = crate::frontend::headless::accepted_host_command(&req, "inspected");
        answer_host_and_poll(&mut w, req, reply.clone());
        assert!(w.mutator.chats[idx].chat.input.text().is_empty());
        w.type_text("next task");
        answer_host_and_poll(&mut w, dup, reply);
        assert_eq!(w.mutator.chats[idx].chat.input.text(), "next task");
    }

    // Edit-then-undo + retryable error + retry never reclaims the editor.
    {
        let (mut w, idx) = dispatch_window();
        w.type_text("/dispatch inspect");
        w.press_key(Keysym::Return, None);
        let req = dispatch_request(&mut w);
        assert!(w.mutator.set_clipboard("x".to_owned()));
        w.mutator.paste_clipboard();
        w.ctrl_key(Keysym::z);
        assert_eq!(w.mutator.chats[idx].chat.input.text(), "/dispatch inspect");
        let mut resp = chat_host_error_response(
            Some(req.request_id.clone()),
            &req.host.guardian_epoch,
            1,
            "unconfirmed",
        );
        resp.retryable = true;
        answer_host_and_poll(&mut w, req.clone(), resp);
        w.press_key(Keysym::Return, None);
        let retry = dispatch_request(&mut w);
        assert_eq!(retry.request_id, req.request_id);
        assert!(w.mutator.chats[idx].chat.dispatch_draft_claim.is_none());
        let before = w.mutator.chats[idx]
            .chat
            .draft_projection_snapshot()
            .unwrap();
        accept_host_command_and_poll(&mut w, retry, "inspected");
        assert_eq!(
            w.mutator.chats[idx]
                .chat
                .draft_projection_snapshot()
                .unwrap(),
            before
        );
    }

    // Refused dispatch keeps draft and releases claim; programmatic dispatch never consumes unrelated draft.
    {
        let (mut w, idx) = dispatch_window();
        w.type_text("/dispatch inspect");
        w.press_key(Keysym::Return, None);
        let req = dispatch_request(&mut w);
        let resp = chat_host_error_response(
            Some(req.request_id.clone()),
            &req.host.guardian_epoch,
            1,
            "no unresolved dispatch",
        );
        answer_host_and_poll(&mut w, req, resp);
        assert_eq!(w.mutator.chats[idx].chat.input.text(), "/dispatch inspect");
        assert!(w.mutator.chats[idx].chat.dispatch_draft_claim.is_none());

        let (mut w, idx) = dispatch_window();
        w.type_text("unrelated draft");
        assert!(w.mutator.send_message(idx, "/dispatch inspect".to_owned()));
        let req = dispatch_request(&mut w);
        let before = w.mutator.chats[idx]
            .chat
            .draft_projection_snapshot()
            .unwrap();
        accept_host_command_and_poll(&mut w, req, "inspected");
        assert_eq!(
            w.mutator.chats[idx]
                .chat
                .draft_projection_snapshot()
                .unwrap(),
            before
        );
    }
}
