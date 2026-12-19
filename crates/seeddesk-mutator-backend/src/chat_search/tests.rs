use super::*;
use crate::tests_prelude::*;
use std::io::Write;

/// Six o'clock on `2026-09-30`, UTC: the hour the fixtures' messages are
/// written in unless a test says otherwise.
const SEPTEMBER_30: u64 = 1_790_748_000_000;
const HOUR: u64 = 3_600_000;

fn identity(number: u8) -> String {
    format!("{number:032x}")
}

fn user(item: &str, text: &str, at: u64) -> TranscriptRecord {
    TranscriptRecord::User {
        item: Some(item.to_owned()),
        text: text.to_owned(),
        at_unix_ms: Some(at),
    }
}

fn delta(item: &str, text: &str, at: Option<u64>) -> TranscriptRecord {
    TranscriptRecord::Delta {
        item: item.to_owned(),
        text: text.to_owned(),
        model: None,
        at_unix_ms: at,
    }
}

fn final_record(item: &str, text: &str, at: Option<u64>) -> TranscriptRecord {
    TranscriptRecord::Final {
        item: item.to_owned(),
        text: text.to_owned(),
        model: None,
        at_unix_ms: at,
    }
}

fn system(text: &str, at: Option<u64>) -> TranscriptRecord {
    TranscriptRecord::System {
        text: text.to_owned(),
        at_unix_ms: at,
    }
}

fn failure(text: impl Into<String>, at: Option<u64>) -> TranscriptRecord {
    TranscriptRecord::Failure {
        text: text.into(),
        at_unix_ms: at,
    }
}

fn notice(item: &str, text: &str, at: Option<u64>) -> TranscriptRecord {
    TranscriptRecord::Notice {
        item: item.to_owned(),
        text: text.to_owned(),
        at_unix_ms: at,
    }
}

fn source_for(store: &ChatStore, number: u8) -> ChatSearchSource {
    let identity = identity(number);
    ChatSearchSource {
        path: store.log_path(&identity),
        activity_path: store.activity_path(&identity),
        identity,
    }
}

fn record_chat(store: &ChatStore, number: u8, records: &[TranscriptRecord]) -> ChatSearchSource {
    let source = source_for(store, number);
    let mut recorder = store
        .create_recorder(&test_created_record(&source.identity, SEPTEMBER_30))
        .expect("record the chat");
    for record in records {
        recorder.record(record).expect("record a message");
    }
    source
}

fn append_bytes(path: &Path, bytes: &[u8]) {
    fs::OpenOptions::new()
        .append(true)
        .open(path)
        .unwrap()
        .write_all(bytes)
        .unwrap();
}

fn request(
    generation: u64,
    query: &str,
    window: Option<Range<u64>>,
    sources: &[ChatSearchSource],
) -> ChatSearchRequest {
    ChatSearchRequest {
        generation,
        query: query.to_owned(),
        window,
        sources: sources.to_vec().into(),
    }
}

#[track_caller]
fn hits_of(events: Vec<ChatSearchEvent>) -> (BTreeMap<String, ChatSearchHit>, (usize, usize)) {
    let mut hits = BTreeMap::new();
    let mut finished = None;
    for event in events {
        match event {
            ChatSearchEvent::Found { hits: found, .. } => {
                for hit in found {
                    hits.insert(hit.identity.clone(), hit);
                }
            }
            ChatSearchEvent::Finished {
                unreadable,
                left_out,
                ..
            } => finished = Some((unreadable, left_out)),
            ChatSearchEvent::Stopped { reason } => panic!("the search stopped: {reason}"),
        }
    }
    (hits, finished.expect("the search finished"))
}

#[track_caller]
fn search_in(
    corpus: &mut ChatSearchCorpus,
    generation: u64,
    query: &str,
    window: Option<Range<u64>>,
    sources: &[ChatSearchSource],
) -> (BTreeMap<String, ChatSearchHit>, (usize, usize)) {
    hits_of(search_to_end(
        corpus,
        request(generation, query, window, sources),
    ))
}

#[track_caller]
fn search_one(
    corpus: &mut ChatSearchCorpus,
    generation: u64,
    query: &str,
    source: &ChatSearchSource,
) -> (BTreeMap<String, ChatSearchHit>, (usize, usize)) {
    search_in(
        corpus,
        generation,
        query,
        None,
        std::slice::from_ref(source),
    )
}

fn all_folded_matches(text: &str, needle: &[char]) -> Vec<Range<usize>> {
    let mut found = Vec::new();
    let mut from = 0;
    while let Some(range) = find_folded(text, from, needle) {
        from = range.end;
        found.push(range);
    }
    found
}

#[track_caller]
fn scan_in_chunks(matcher: &Matcher, text: &str, width: usize) -> (usize, Option<Range<usize>>) {
    let mut scan = matcher.scan();
    for part in text.as_bytes().chunks(width) {
        scan.feed(part).unwrap();
    }
    scan.finish().unwrap()
}

fn replay_records(records: &[TranscriptRecord]) -> Vec<ChatMessage> {
    let mut full = Vec::new();
    for record in records {
        crate::apply_transcript_record(&mut full, record);
    }
    full
}

#[test]
fn a_search_names_every_chat_holding_the_words_in_any_case() {
    let (_temporary, store) = test_chat_store();
    let sources = [
        record_chat(
            &store,
            1,
            &[
                user("u1", "The workshop leaks.", SEPTEMBER_30),
                delta("a1", "Sealing the Work", Some(SEPTEMBER_30 + 1)),
                delta("a1", "shop now; WORKSHOP sealed.", None),
            ],
        ),
        record_chat(
            &store,
            2,
            &[user("u1", "Nothing to see here.", SEPTEMBER_30)],
        ),
        record_chat(
            &store,
            3,
            &[notice("n1", "workshop gate passed", Some(SEPTEMBER_30))],
        ),
    ];
    let mut corpus = ChatSearchCorpus::default();
    let (hits, finished) = search_in(&mut corpus, 1, "workSHOP", None, &sources);
    assert_eq!(finished, (0, 0));
    assert_eq!(
        hits.keys().cloned().collect::<Vec<_>>(),
        [identity(1), identity(3)],
        "only the chats that said it are named"
    );
    let first = &hits[&identity(1)];
    assert_eq!(first.messages, 2);
    assert_eq!(
        (first.matches, first.matched_messages),
        (3, 2),
        "the streamed answer is searched whole, across the deltas it arrived in"
    );
    assert_eq!(
        first
            .snippets
            .iter()
            .map(|snippet| (snippet.ordinal, snippet.speaker, snippet.matches))
            .collect::<Vec<_>>(),
        [(0, Speaker::User, 1), (1, Speaker::Agent, 2)]
    );
    let answer = &first.snippets[1];
    assert_eq!(answer.text, "Sealing the Workshop now; WORKSHOP sealed.");
    assert_eq!(
        answer
            .marks
            .iter()
            .map(|mark| &answer.text[mark.clone()])
            .collect::<Vec<_>>(),
        ["Workshop", "WORKSHOP"]
    );
    assert_eq!(
        answer.at_unix_ms,
        SEPTEMBER_30 + 1,
        "a message keeps the time it began at"
    );
}

/// The quick path an ASCII query takes finds exactly what the find bar's
/// fold finds — every range, in every case, beside text outside ASCII, and
/// in a message holding the Kelvin sign, which folds into ASCII.
#[test]
fn the_ascii_quick_path_finds_what_the_fold_finds() {
    let texts = [
        "Flake FLAKE flAke",
        "ünïcödé flake — Flake, ﬂake and Ƒlake",
        "a \u{212A}elvin and a kelvin and a KELVIN",
        "aaaa",
        "",
    ];
    for query in ["flake", "kelvin", "aa", "a", "ünï", "\u{212A}e"] {
        let needle = chat_search_needle(query).unwrap();
        for text in texts {
            let folded = all_folded_matches(text, &needle);
            let mut matcher = Matcher::new(&needle);
            let (count, first) = matcher.matches(text);
            assert_eq!(
                (count, first),
                (folded.len(), folded.first().cloned()),
                "{query:?} in {text:?}"
            );
        }
    }
}

#[test]
fn a_quote_starts_at_a_word_before_its_match_and_reads_as_one_line() {
    let text = format!(
        "{} lead-in words\n\nbefore the  needle and\tthen{}",
        "x".repeat(400),
        " more".repeat(80)
    );
    let needle = chat_search_needle("NEEDLE").unwrap();
    let first = find_folded(&text, 0, &needle).unwrap();
    let (line, marks) = excerpt(&text, first, &needle);
    assert!(
        line.starts_with("…"),
        "a quote that starts inside the message says so: {line:?}"
    );
    assert!(
        line.ends_with("…"),
        "a quote that stops inside the message says so: {line:?}"
    );
    assert!(
        line.contains("lead-in words before the needle and then more"),
        "the match is read with the words that led up to it, on one line: {line:?}"
    );
    assert!(
        !line.contains('x'),
        "a quote never starts in the middle of a word: {line:?}"
    );
    assert_eq!(
        marks
            .iter()
            .map(|mark| &line[mark.clone()])
            .collect::<Vec<_>>(),
        ["needle"]
    );

    let short = "the needle";
    let first = find_folded(short, 0, &needle).unwrap();
    assert_eq!(
        excerpt(short, first, &needle),
        (
            "the needle".to_owned(),
            vec![Range {
                start: 4usize,
                end: 10
            }]
        ),
        "a message short enough to quote whole is quoted whole"
    );
}

#[test]
fn the_strip_places_each_match_where_the_conversation_holds_it() {
    let mut messages = (0..100)
        .map(|ordinal| ChatMessage {
            speaker: Speaker::User,
            text: format!("message {ordinal}"),
            item_id: None,
            model: None,
            at_unix_ms: Some(SEPTEMBER_30),
        })
        .collect::<Vec<_>>();
    for ordinal in [0, 50, 51, 99] {
        messages[ordinal].text.push_str(" with the term");
    }
    let needle = chat_search_needle("term").unwrap();
    let hit = search_messages(&identity(1), &messages, 0, &needle, None).unwrap();
    assert_eq!(hit.strip.len(), CHAT_SEARCH_STRIP_BINS);
    let placed = hit
        .strip
        .iter()
        .enumerate()
        .filter(|(_, bin)| bin.matches > 0)
        .map(|(index, bin)| (index, bin.matches, bin.first))
        .collect::<Vec<_>>();
    assert_eq!(
        placed,
        [
            (0, 1, Some(0)),
            (strip_bin(50, 100), 2, Some(50)),
            (CHAT_SEARCH_STRIP_BINS - 1, 1, Some(99)),
        ]
    );
    assert_eq!(
        hit.snippets.len(),
        CHAT_SEARCH_SNIPPETS,
        "a chat quotes only its first few matching messages"
    );
}

/// Window restricts counts, snippets, and strip to in-window messages while `hours` still records
/// every match; a message without a timestamp inherits the previous message's time.
#[test]
fn a_window_narrows_what_a_result_counts_but_never_its_hours() {
    let (_temporary, store) = test_chat_store();
    let sources = [record_chat(
        &store,
        1,
        &[
            user("u1", "alpha early", SEPTEMBER_30),
            user("u2", "alpha later", SEPTEMBER_30 + 26 * HOUR),
            system("alpha undated", None),
        ],
    )];
    let mut corpus = ChatSearchCorpus::default();
    let day = SEPTEMBER_30 + 24 * HOUR..SEPTEMBER_30 + 48 * HOUR;
    let (hits, _) = search_in(&mut corpus, 1, "alpha", Some(day), &sources);
    let hit = &hits[&identity(1)];
    assert_eq!((hit.matches, hit.matched_messages), (2, 2));
    assert_eq!(
        hit.snippets
            .iter()
            .map(|snippet| snippet.ordinal)
            .collect::<Vec<_>>(),
        [1, 2]
    );
    assert_eq!(hit.latest_unix_ms, SEPTEMBER_30 + 26 * HOUR);
    let first_hour = u32::try_from(SEPTEMBER_30 / HOUR).unwrap();
    assert_eq!(hit.hours, [(first_hour, 1), (first_hour + 26, 2)]);

    let elsewhere = SEPTEMBER_30 + 72 * HOUR..SEPTEMBER_30 + 96 * HOUR;
    let (hits, _) = search_in(&mut corpus, 2, "alpha", Some(elsewhere), &sources);
    let hit = &hits[&identity(1)];
    assert_eq!(
        (hit.matches, hit.snippets.len(), hit.strip.len()),
        (0, 0, 0),
        "a chat with nothing inside the window counts nothing there"
    );
    assert_eq!(hit.hours.len(), 2, "but still says when it holds the words");
}

/// Corpus tails growing logs from its last offset, replays replaced files from the start, and
/// forgets chats once unlisted.
#[test]
fn the_corpus_follows_a_growing_log_and_reads_a_replaced_one_again() {
    let (_temporary, store) = test_chat_store();
    let source = record_chat(&store, 1, &[user("u1", "first words", SEPTEMBER_30)]);
    let mut corpus = ChatSearchCorpus::default();
    let (hits, _) = search_one(&mut corpus, 1, "second", &source);
    assert!(hits.is_empty());

    let mut recorder = store.open_recorder(&source.identity).unwrap();
    recorder
        .record(&user("u2", "second words", SEPTEMBER_30 + 1))
        .unwrap();
    drop(recorder);
    let (hits, _) = search_one(&mut corpus, 2, "words", &source);
    let hit = &hits[&source.identity];
    assert_eq!(
        (hit.messages, hit.matches),
        (2, 2),
        "the appended message is found"
    );

    // Hard-link old file so unlinking cannot reuse its inode for the replacement.
    let replacement = source.path.with_extension("replaced");
    fs::hard_link(&source.path, &replacement).unwrap();
    fs::remove_file(&source.path).unwrap();
    let other = record_chat(&store, 1, &[user("u9", "only this", SEPTEMBER_30)]);
    assert_eq!(other, source);
    let (hits, _) = search_one(&mut corpus, 3, "words", &source);
    assert!(
        hits.is_empty(),
        "nothing of the replaced conversation is kept: {hits:?}"
    );
    let (hits, _) = search_one(&mut corpus, 4, "only this", &source);
    assert_eq!(hits[&source.identity].messages, 1);

    search_in(&mut corpus, 5, "words", None, &[]);
    assert_eq!(corpus.held_chats(), 0, "an unlisted chat is forgotten");
}

/// Result ordinals match the window's replay through collapsed repeated failures and duplicate
/// records so opening a result lands on the quoted message.
#[test]
fn a_result_names_each_message_by_the_place_the_window_gives_it() {
    let (_temporary, store) = test_chat_store();
    let repeated_failure = failure("slot taken", Some(SEPTEMBER_30));
    let source = record_chat(
        &store,
        1,
        &[
            user("u1", "start", SEPTEMBER_30),
            repeated_failure.clone(),
            repeated_failure.clone(),
            repeated_failure,
            user("u1", "start", SEPTEMBER_30),
            delta("a1", "an answer", Some(SEPTEMBER_30)),
            final_record("a1", "the final answer with the target", None),
            user("u2", "and the target again", SEPTEMBER_30),
        ],
    );
    let loaded = open_chat_log(&source.path).unwrap().unwrap();
    let mut corpus = ChatSearchCorpus::default();
    let (hits, _) = search_one(&mut corpus, 1, "target", &source);
    let hit = &hits[&source.identity];
    assert_eq!(hit.messages, loaded.messages.len());
    for snippet in &hit.snippets {
        assert!(
            loaded.messages[snippet.ordinal].text.contains("target"),
            "message {} of the window's replay is not the one quoted",
            snippet.ordinal
        );
    }
    assert_eq!(
        hit.snippets
            .iter()
            .map(|snippet| snippet.ordinal)
            .collect::<Vec<_>>(),
        [2, 3]
    );
}

#[test]
fn a_spent_allowance_searches_every_chat_from_disk() {
    let (_temporary, store) = test_chat_store();
    let sources = (1..=3)
        .map(|number| record_chat(&store, number, &[user("u1", "common words", SEPTEMBER_30)]))
        .collect::<Vec<_>>();
    let mut corpus = ChatSearchCorpus::with_limit(1);
    let (hits, (unreadable, left_out)) = search_in(&mut corpus, 1, "common", None, &sources);
    assert_eq!((hits.len(), unreadable, left_out), (3, 0, 0));
    assert!(corpus.bytes <= 1);
}

#[test]
fn an_unreadable_log_is_counted_and_the_rest_are_searched() {
    let (_temporary, store) = test_chat_store();
    let present = record_chat(&store, 1, &[user("u1", "present words", SEPTEMBER_30)]);
    let missing = source_for(&store, 2);
    let mut corpus = ChatSearchCorpus::default();
    let (hits, (unreadable, left_out)) =
        search_in(&mut corpus, 1, "words", None, &[missing, present.clone()]);
    assert_eq!((unreadable, left_out), (1, 0));
    assert!(hits.contains_key(&present.identity));
}

#[test]
fn an_empty_query_reads_the_logs_and_finds_nothing() {
    let (_temporary, store) = test_chat_store();
    let sources = [record_chat(&store, 1, &[user("u1", "words", SEPTEMBER_30)])];
    let mut corpus = ChatSearchCorpus::default();
    let (hits, finished) = search_in(&mut corpus, 1, "", None, &sources);
    assert!(hits.is_empty());
    assert_eq!(finished, (0, 0));
    assert_eq!(
        corpus.held_chats(),
        1,
        "reading started before anything was typed"
    );
    assert!(chat_search_needle(&"x".repeat(MAX_TRANSCRIPT_FIND_BYTES + 1)).is_none());
}

#[test]
fn tool_search_follows_updates_and_keeps_the_surrounding_message_anchor() {
    let (_temporary, store) = test_chat_store();
    let source = record_chat(
        &store,
        1,
        &[
            user("u1", "Check the file.", SEPTEMBER_30),
            delta("a1", "Finished checking.", Some(SEPTEMBER_30 + 10)),
        ],
    );
    let (mut recorder, _) = store
        .open_or_create_activity_recorder(&source.identity)
        .unwrap();
    let mut event = ActivityEvent {
        model: AgentModel::CodexSol,
        backend: RecordedBackend::Codex,
        turn: 1,
        call: "a".repeat(32),
        status: ActivityStatus::Started,
        category: Some(ActivityCategory::Shell),
        tool: Some("shell".to_owned()),
        summary: Some("Running a shell command".to_owned()),
        command: Some("printf 'Ärger toolneedle'".to_owned()),
        command_truncated: false,
        commentary: None,
        target: None,
        result_bytes: None,
        after_transcript_ordinal: Some(1),
        at_unix_ms: SEPTEMBER_30 + 5,
    };
    recorder.record(&event).unwrap();
    let mut corpus = ChatSearchCorpus::default();
    let (hits, finished) = search_one(&mut corpus, 1, "ärger", &source);
    assert_eq!(finished, (0, 0));
    let hit = &hits[&source.identity];
    assert_eq!(hit.matches, 1);
    assert_eq!(hit.snippets[0].ordinal, 0);
    assert_eq!(hit.snippets[0].at_unix_ms, SEPTEMBER_30 + 5);
    assert!(hit.snippets[0].text.contains("Ärger"));
    event.status = ActivityStatus::Completed;
    event.at_unix_ms += 1;
    recorder.record(&event).unwrap();
    let (hits, _) = search_one(&mut corpus, 2, "done", &source);
    assert_eq!(
        hits[&source.identity].matches, 1,
        "the terminal update replaces the running status"
    );
    let (hits, _) = search_one(&mut corpus, 3, "command · running", &source);
    assert!(hits.is_empty());
    assert!(corpus.bytes <= MAX_CHAT_SEARCH_CORPUS_BYTES);
}

#[test]
fn damaged_activity_does_not_hide_searchable_conversation_text() {
    let (_temporary, store) = test_chat_store();
    let source = record_chat(&store, 1, &[user("u1", "retained words", SEPTEMBER_30)]);
    seeddesk_atomic_file::write(&source.activity_path, b"damaged\n").unwrap();
    let mut corpus = ChatSearchCorpus::default();
    for generation in 1..=2 {
        let (hits, finished) = search_one(&mut corpus, generation, "words", &source);
        assert_eq!(finished, (1, 0), "the partial history remains explicit");
        assert_eq!(hits[&source.identity].matches, 1);
    }
    fs::remove_file(&source.activity_path).unwrap();
    let (_recorder, _) = store
        .open_or_create_activity_recorder(&source.identity)
        .unwrap();
    let (_, finished) = search_one(&mut corpus, 3, "words", &source);
    assert_eq!(finished, (0, 0), "a replaced readable journal recovers");
}

#[test]
fn a_repaired_activity_journal_recovers_without_a_new_inode() {
    let (_temporary, store) = test_chat_store();
    let source = record_chat(&store, 1, &[user("u1", "retained words", SEPTEMBER_30)]);
    seeddesk_atomic_file::write(&source.activity_path, b"damaged\n").unwrap();
    let mut corpus = ChatSearchCorpus::default();
    let (_, coverage) = search_one(&mut corpus, 1, "words", &source);
    assert_eq!(coverage, (1, 0));

    let mut journal = fs::OpenOptions::new()
        .append(true)
        .open(&source.activity_path)
        .unwrap();
    let inode = journal.metadata().unwrap().ino();
    journal.write_all(b"still damaged\n").unwrap();
    let (hits, coverage) = search_one(&mut corpus, 2, "words", &source);
    assert_eq!(
        coverage,
        (1, 0),
        "changed corrupt bytes still report partial coverage"
    );
    assert_eq!(hits[&source.identity].matches, 1);

    // Keep the inode while replacing the bad header, deterministically
    // exercising the same identity that a removed/recreated file may reuse.
    journal.set_len(0).unwrap();
    drop(journal);
    let (_recorder, _) = store
        .open_or_create_activity_recorder(&source.identity)
        .unwrap();
    assert_eq!(fs::metadata(&source.activity_path).unwrap().ino(), inode);
    let (hits, coverage) = search_one(&mut corpus, 3, "words", &source);
    assert_eq!(
        coverage,
        (0, 0),
        "the repaired journal is read from its new header"
    );
    assert_eq!(hits[&source.identity].matches, 1);
}

#[test]
fn the_worker_finishes_with_the_newest_search() {
    let (_temporary, store) = test_chat_store();
    let sources = [
        record_chat(&store, 1, &[user("u1", "apples", SEPTEMBER_30)]),
        record_chat(&store, 2, &[user("u1", "pears", SEPTEMBER_30)]),
    ];
    let worker = ChatSearchWorker::start().expect("start the worker");
    assert!(worker.ask(request(1, "apples", None, &sources)));
    assert!(worker.ask(request(2, "pears", None, &sources)));
    let mut found = BTreeMap::new();
    loop {
        match worker.wait() {
            ChatSearchPoll::Event(ChatSearchEvent::Found {
                generation: 2,
                hits,
                ..
            }) => found.extend(hits.into_iter().map(|hit| (hit.identity.clone(), hit))),
            ChatSearchPoll::Event(ChatSearchEvent::Finished { generation: 2, .. }) => break,
            ChatSearchPoll::Event(ChatSearchEvent::Stopped { reason }) => {
                panic!("the worker stopped: {reason}")
            }
            ChatSearchPoll::Event(_) => {}
            ChatSearchPoll::Gone | ChatSearchPoll::Empty => panic!("the worker went away"),
        }
    }
    assert_eq!(found.keys().cloned().collect::<Vec<_>>(), [identity(2)]);
}

#[test]
fn corrupt_transcript_prefix_remains_searchable_and_partial_until_replacement() {
    let (_temporary, store) = test_chat_store();
    let source = record_chat(&store, 1, &[user("u1", "readable prefix", SEPTEMBER_30)]);
    let mut later = serde_json::to_vec(&user("u2", "untrusted suffix", SEPTEMBER_30 + 1)).unwrap();
    later.push(b'\n');
    let mut suffix = b"{damaged}\n".to_vec();
    suffix.extend_from_slice(&later);
    append_bytes(&source.path, &suffix);
    let clean = record_chat(
        &store,
        2,
        &[user(
            "clean",
            "readable prefix in another chat",
            SEPTEMBER_30,
        )],
    );
    let mut corpus = ChatSearchCorpus::default();
    let (both, coverage) = search_in(
        &mut corpus,
        0,
        "prefix",
        None,
        &[source.clone(), clean.clone()],
    );
    assert_eq!(coverage, (1, 0));
    assert_eq!(both.len(), 2);
    assert_eq!(both[&clean.identity].snippets[0].ordinal, 0);
    assert_eq!(both[&source.identity].snippets[0].ordinal, 0);
    for (generation, query, expected) in [(1, "prefix", 1), (2, "suffix", 0), (3, "", 0)] {
        let (hits, coverage) = search_one(&mut corpus, generation, query, &source);
        assert_eq!(coverage, (1, 0));
        if !query.is_empty() {
            assert_eq!(hits.len(), expected);
        }
    }
    seeddesk_atomic_file::write(&source.activity_path, b"damaged\n").unwrap();
    let (_, coverage) = search_one(&mut corpus, 4, "prefix", &source);
    assert_eq!(coverage, (1, 0), "two damaged journals count one chat");
    fs::remove_file(&source.activity_path).unwrap();
    let mut replacement =
        serde_json::to_vec(&test_created_record(&source.identity, SEPTEMBER_30)).unwrap();
    replacement.push(b'\n');
    replacement.extend_from_slice(&later);
    seeddesk_atomic_file::write(&source.path, replacement).unwrap();
    let (hits, coverage) = search_one(&mut corpus, 5, "suffix", &source);
    assert_eq!(coverage, (0, 0));
    assert_eq!(hits.len(), 1);
}

#[test]
fn transient_readiness_errors_and_same_inode_truncation_are_partial() {
    let (_temporary, store) = test_chat_store();
    let source = record_chat(&store, 1, &[user("u1", "kept prefix", SEPTEMBER_30)]);
    let mut corpus = ChatSearchCorpus::default();
    assert!(matches!(corpus.refresh(&source), Refreshed::Ready));
    assert!(matches!(
        corpus.refresh_observed(&source, |_| anyhow::bail!("injected inspection failure")),
        Refreshed::Partial
    ));
    assert!(corpus
        .search(
            &source.identity,
            &chat_search_needle("prefix").unwrap(),
            None
        )
        .is_some());
    assert!(
        matches!(corpus.refresh(&source), Refreshed::Ready),
        "a transient failure is retried"
    );
    fs::OpenOptions::new()
        .write(true)
        .open(&source.path)
        .unwrap()
        .set_len(0)
        .unwrap();
    assert!(matches!(corpus.refresh(&source), Refreshed::Partial));
    assert!(matches!(corpus.refresh(&source), Refreshed::Partial));
    let hit = corpus
        .search(
            &source.identity,
            &chat_search_needle("prefix").unwrap(),
            None,
        )
        .unwrap();
    assert_eq!(hit.messages, 1);
    assert_eq!(hit.matches, 1);
    assert_eq!(hit.snippets[0].ordinal, 0);
    assert_eq!(hit.snippets[0].text, "kept prefix");
    let clean = record_chat(
        &store,
        2,
        &[user("clean", "prefix survives independently", SEPTEMBER_30)],
    );
    let (hits, coverage) = search_in(&mut corpus, 1, "prefix", None, &[source, clean.clone()]);
    assert_eq!(coverage, (1, 0));
    assert_eq!(hits.len(), 2);
    assert_eq!(hits[&clean.identity].matches, 1);
}

#[test]
fn folded_matching_preserves_offsets_across_every_utf8_and_query_boundary() {
    for (text, query) in [
        ("aKELVIN kelvin ÄRGER ärger 😀界 aaa aaaa", "kelvin"),
        ("xä🦀界ä🦀界äz", "ä🦀界ä"),
        ("aaaaaaabaaaaaaaab", "aaaab"),
        ("aaaaa", "aa"),
        ("İi Kk Σσς", "Kk"),
    ] {
        let needle = chat_search_needle(query).unwrap();
        let matcher = Matcher::new(&needle);
        let expected = all_folded_matches(text, &needle);
        for width in 1..=text.len() {
            assert_eq!(
                scan_in_chunks(&matcher, text, width),
                (expected.len(), expected.first().cloned()),
                "width {width}: {query:?} in {text:?}"
            );
        }
    }
}

#[test]
fn oversized_records_and_delta_boundaries_search_completely_with_a_small_cache() {
    let (_temporary, store) = test_chat_store();
    let mut text = "界🦀\\\n\t\0".repeat(90_000);
    text.push_str(" KELVIN marker late in a large message ");
    let source = record_chat(
        &store,
        1,
        &[
            user("u1", &text, SEPTEMBER_30),
            delta("a1", "ä跨", Some(SEPTEMBER_30 + 1)),
            delta("a1", "界🦀", None),
        ],
    );
    let mut corpus = ChatSearchCorpus::with_limit(32 * 1024);
    for (query, ordinal, byte) in [
        ("kelvin", 0, text.find('K').unwrap()),
        ("跨界🦀", 1, "ä".len()),
    ] {
        let (hits, coverage) = search_one(&mut corpus, 1, query, &source);
        assert_eq!(coverage, (0, 0));
        let hit = &hits[&source.identity];
        assert_eq!((hit.messages, hit.matches, hit.matched_messages), (2, 1, 1));
        assert_eq!(
            (hit.snippets[0].ordinal, hit.snippets[0].byte),
            (ordinal, byte)
        );
        assert!(!hit.snippets[0].marks.is_empty());
        assert!(hit.snippets[0].text.len() < 2048);
        assert!(corpus.bytes <= 32 * 1024);
    }
    let source2 = record_chat(
        &store,
        2,
        &[user("u2", "kelvin in a second chat", SEPTEMBER_30)],
    );
    let (hits, coverage) = search_in(&mut corpus, 2, "kelvin", None, &[source, source2]);
    assert_eq!((hits.len(), coverage), (2, (0, 0)));
    assert!(corpus.bytes <= 32 * 1024);
}

#[test]
fn unchanged_oversized_searches_reuse_the_index_and_summary_then_extend_only_the_tail() {
    let (_temporary, store) = test_chat_store();
    let text = format!("{} needle", "padding 界 ".repeat(50_000));
    let source = record_chat(&store, 1, &[delta("a1", &text, Some(SEPTEMBER_30))]);
    let mut corpus = ChatSearchCorpus::with_limit(128 * 1024);
    let first = search_one(&mut corpus, 1, "needle", &source);
    let records = corpus.records_read;
    let messages = corpus.messages_searched;
    assert_eq!(search_one(&mut corpus, 2, "needle", &source), first);
    assert_eq!(
        (corpus.records_read, corpus.messages_searched),
        (records, messages)
    );
    search_one(&mut corpus, 3, "padding", &source);
    assert_eq!(
        corpus.records_read, records,
        "changing the query never replays the log"
    );

    // Replacing the final answer removes obsolete delta matches everywhere,
    // including matches spanning extents; repeated operation IDs stay one row.
    store
        .open_recorder(&source.identity)
        .unwrap()
        .record(&final_record("a1", "replacement needle needle", None))
        .unwrap();
    let (hits, coverage) = search_one(&mut corpus, 4, "needle", &source);
    assert_eq!(
        (
            hits[&source.identity].messages,
            hits[&source.identity].matches,
            coverage
        ),
        (1, 2, (0, 0))
    );
    assert_eq!(corpus.records_read, records + 1);
    assert!(search_one(&mut corpus, 5, "padding", &source).0.is_empty());
    let mut writer = fs::OpenOptions::new()
        .append(true)
        .open(&source.path)
        .unwrap();
    let committed = writer.metadata().unwrap().len();
    writer
        .write_all(br#"{"kind":"system","text":"speculative needle"}"#)
        .unwrap();
    let before = search_one(&mut corpus, 6, "needle", &source);
    assert_eq!(before.0[&source.identity].matches, 2);
    writer.set_len(committed).unwrap();
    writer
        .write_all(b"{\"kind\":\"system\",\"text\":\"committed needle\"}\n")
        .unwrap();
    let after = search_one(&mut corpus, 7, "needle", &source);
    assert_eq!(
        (
            after.0[&source.identity].messages,
            after.0[&source.identity].matches,
            after.1
        ),
        (2, 3, (0, 0))
    );
    assert!(corpus.bytes <= 128 * 1024);
    search_in(&mut corpus, 8, "needle", None, &[]);
    assert_eq!((corpus.held_chats(), corpus.bytes), (0, 0));
}

#[test]
fn cancelling_a_large_record_leaves_a_resumable_committed_projection() {
    let (_temporary, store) = test_chat_store();
    let source = record_chat(
        &store,
        1,
        &[user(
            "large",
            &format!("{} needle", "界🦀".repeat(400_000)),
            SEPTEMBER_30,
        )],
    );
    let mut corpus = ChatSearchCorpus::with_limit(64 * 1024);
    let mut observations = 0;
    let result = corpus.refresh_current(&source, &mut || {
        observations += 1;
        observations < 10
    });
    assert_eq!(result, Refreshed::Partial);
    assert!(
        (10..=12).contains(&observations),
        "cancellation is observed within bounded input work"
    );
    let (hits, coverage) = search_one(&mut corpus, 1, "needle", &source);
    assert_eq!(
        coverage,
        (0, 0),
        "cancellation never marks valid history corrupt"
    );
    assert_eq!(hits[&source.identity].matches, 1);
    assert!(corpus.bytes <= 64 * 1024);
}

#[test]
fn streaming_json_handles_escaped_fields_large_items_unknown_content_and_surrogates() {
    let (_temporary, store) = test_chat_store();
    let source = record_chat(&store, 1, &[]);
    let item = serde_json::to_string(&"operation界".repeat(20_000)).unwrap();
    let lines = format!(
        "{{\"te\\u0078t\":\"before \\ud83e\\udd80 \\u212aELVIN\\n\\t\\u0000 after\",\"item\":{item},\"future\":{{\"payload\":\"{}\"}},\"kind\":\"delta\"}}\n\
         {{\"kind\":\"delta\",\"item\":{item},\"text\":\" end\"}}\n",
        "ignored".repeat(20_000)
    );
    append_bytes(&source.path, lines.as_bytes());
    let mut corpus = ChatSearchCorpus::with_limit(8192);
    let (hits, coverage) = search_one(&mut corpus, 1, "🦀 kelvin", &source);
    assert_eq!(coverage, (0, 0));
    assert_eq!(
        (
            hits[&source.identity].messages,
            hits[&source.identity].matches
        ),
        (1, 1)
    );
    assert_eq!(hits[&source.identity].snippets[0].byte, "before ".len());
    let (hits, _) = search_one(&mut corpus, 2, "after end", &source);
    assert_eq!(
        hits.len(),
        1,
        "hashed oversized items still join their deltas"
    );
    assert!(corpus.bytes <= 8192);
}

#[test]
fn invalid_utf8_surrogates_and_jsonl_stop_at_the_searchable_committed_prefix() {
    for malformed in [
        b"{\"kind\":\"system\",\"text\":\"\xff\"}\n".as_slice(),
        br#"{"kind":"system","text":"\ud800\u0041"}"#,
        b"\n",
        b"{\n\"kind\":\"system\",\"text\":\"multiline\"}",
    ] {
        let (_temporary, store) = test_chat_store();
        let source = record_chat(&store, 1, &[user("u", "prefix needle", SEPTEMBER_30)]);
        let mut suffix = malformed.to_vec();
        suffix.extend_from_slice(b"\n{\"kind\":\"system\",\"text\":\"untrusted needle\"}\n");
        append_bytes(&source.path, &suffix);
        let mut corpus = ChatSearchCorpus::with_limit(4096);
        let (hits, coverage) = search_one(&mut corpus, 1, "needle", &source);
        assert_eq!(coverage, (1, 0));
        assert_eq!(
            (
                hits[&source.identity].messages,
                hits[&source.identity].matches
            ),
            (1, 1)
        );
    }
}

#[test]
fn small_records_use_linear_input_reads_and_closing_releases_all_scratch_files() {
    let (_temporary, store) = test_chat_store();
    let records = (0..2000)
        .map(|index| {
            user(
                &format!("u{index}"),
                "common searchable words",
                SEPTEMBER_30,
            )
        })
        .collect::<Vec<_>>();
    let source = record_chat(&store, 1, &records);
    let before = reader::input_bytes();
    let mut corpus = ChatSearchCorpus::with_limit(1);
    let (hits, coverage) = search_one(&mut corpus, 1, "common", &source);
    assert_eq!(coverage, (0, 0));
    assert_eq!(
        (
            hits[&source.identity].messages,
            hits[&source.identity].matches,
            hits[&source.identity].snippets.len()
        ),
        (2000, 2000, CHAT_SEARCH_SNIPPETS)
    );
    let read = reader::input_bytes() - before;
    assert!(
        read as u64 <= 5 * fs::metadata(&source.path).unwrap().len() + 64 * 1024,
        "{read} input bytes: per-field seeks must reuse the buffered block"
    );
    assert!(corpus.bytes <= 1);
    let files = corpus
        .cache_file_identities()
        .into_iter()
        .collect::<HashSet<_>>();
    assert_eq!(files.len(), 4);
    let descriptors = || {
        fs::read_dir("/proc/self/fd")
            .unwrap()
            .filter_map(Result::ok)
            .filter_map(|entry| fs::metadata(entry.path()).ok())
            .filter(|metadata| files.contains(&(metadata.dev(), metadata.ino())))
            .count()
    };
    assert_eq!(descriptors(), 4);
    drop(corpus);
    assert_eq!(
        descriptors(),
        0,
        "closing the corpus closes every unlinked cache file"
    );
}

#[test]
fn normal_searches_stay_in_memory_and_oversized_searches_spill_without_replaying() {
    let (_temporary, store) = test_chat_store();
    let text = format!("{} needle", "ordinary text 界 ".repeat(40));
    let records = (0..1000)
        .map(|index| user(&format!("u{index}"), &text, SEPTEMBER_30))
        .collect::<Vec<_>>();
    let source = record_chat(&store, 1, &records);
    let source_bytes = fs::metadata(&source.path).unwrap().len();
    for limit in [4 * 1024 * 1024, 64 * 1024] {
        let mut corpus = ChatSearchCorpus::with_limit(limit);
        let reads_before = reader::input_bytes();
        let cold = seeddesk_core::clock::measurement();
        let (_, coverage) = search_one(&mut corpus, 1, "", &source);
        let cold_micros = seeddesk_core::clock::measured_since(cold).as_micros();
        assert_eq!(coverage, (0, 0));
        let input_bytes = reader::input_bytes() - reads_before;
        let query = seeddesk_core::clock::measurement();
        let first = search_one(&mut corpus, 2, "needle", &source);
        let query_micros = seeddesk_core::clock::measured_since(query).as_micros();
        assert_eq!(
            (
                first.0[&source.identity].messages,
                first.0[&source.identity].matches,
                first.1
            ),
            (1000, 1000, (0, 0))
        );
        let io_before = corpus.cache_io_bytes();
        let records_before = corpus.records_read;
        let messages_before = corpus.messages_searched;
        let warm = seeddesk_core::clock::measurement();
        assert_eq!(search_one(&mut corpus, 3, "needle", &source), first);
        let warm_micros = seeddesk_core::clock::measured_since(warm).as_micros();
        assert_eq!(
            corpus.cache_io_bytes(),
            io_before,
            "unchanged query needs no scratch reads or writes"
        );
        assert_eq!(
            (corpus.records_read, corpus.messages_searched),
            (records_before, messages_before)
        );
        assert!(corpus.bytes <= limit);
        if limit == 4 * 1024 * 1024 {
            assert_eq!(
                io_before,
                (0, 0),
                "ordinary panel opening and searches do no scratch I/O"
            );
            assert!(corpus.cache_file_identities().is_empty());
        } else {
            assert!(io_before.1 > 0, "the oversized projection spills");
        }
        // Informational synthetic measurements; wall time never decides the
        // regression verdict, and this is not a quiet-host benchmark.
        println!(
            "SEARCH_MEASUREMENT {}",
            serde_json::json!({
                "source_bytes": source_bytes, "messages": 1000, "allowance_bytes": limit,
                "retained_bytes": corpus.bytes, "parser_input_bytes": input_bytes,
                "scratch_read_bytes": io_before.0, "scratch_written_bytes": io_before.1,
                "scratch_files": corpus.cache_file_identities().len(), "cold_open_micros": cold_micros,
                "first_query_micros": query_micros, "unchanged_query_micros": warm_micros,
            })
        );
    }
}

#[test]
fn streaming_projection_matches_live_replay_through_every_record_kind() {
    use crate::ChatAgent;
    let (_temporary, store) = test_chat_store();
    let records = [
        user("u", "needle opening", SEPTEMBER_30),
        TranscriptRecord::Instruction {
            item: Some("i".into()),
            text: "needle instruction".into(),
            at_unix_ms: None,
            solo_catch_up: true,
        },
        TranscriptRecord::Retargeted {
            item: "retarget".into(),
            from: ChatAgent::Single {
                model: AgentModel::CodexSol,
            },
            to: ChatAgent::Single {
                model: AgentModel::ClaudeOpus,
            },
        },
        delta("a", "needle streamed", None),
        final_record("a", "needle final", None),
        notice("n", "old notice", None),
        TranscriptRecord::NoticeUpdate {
            item: "n".into(),
            text: "needle notice".into(),
        },
        failure("needle failure", None),
        failure("needle failure", None),
        TranscriptRecord::Mixed {
            from: AgentModel::ClaudeOpus,
        },
        TranscriptRecord::Solo {
            model: AgentModel::CodexSol,
            fed: 17,
        },
        system("needle after solo", None),
    ];
    let source = record_chat(&store, 1, &records);
    let mut full = replay_records(&records);
    // A name used by another record kind remains an ignored field, including
    // nested text and a value larger than the identity-header allowance.
    append_bytes(
        &source.path,
        format!(
            "{{\"repair\":{{\"text\":\"{}\"}},\"text\":\"needle ignored metadata\",\"kind\":\"system\"}}\n",
            "x".repeat(100_000)
        )
        .as_bytes(),
    );
    crate::apply_transcript_record(&mut full, &system("needle ignored metadata", None));
    let needle = chat_search_needle("needle").unwrap();
    let expected = search_messages(&source.identity, &full, SEPTEMBER_30, &needle, None).unwrap();
    for limit in [1, 1024 * 1024] {
        let mut corpus = ChatSearchCorpus::with_limit(limit);
        let (hits, coverage) = search_one(&mut corpus, 1, "needle", &source);
        assert_eq!(coverage, (0, 0));
        assert_eq!(hits[&source.identity], expected);
        assert!(corpus.bytes <= limit);
    }
}

#[test]
#[ignore = "manual diagnostic comparing bounded and previous ASCII matching"]
fn matcher_ascii_comparison() {
    // Reference algorithm from the earlier matcher. Its whole-message scratch is used
    // only on these small owned fixtures to compare the former hot path.
    fn previous(
        text: &str,
        needle: &[char],
        ascii: &str,
        scratch: &mut String,
    ) -> (usize, Option<Range<usize>>) {
        let mut count = 0;
        let mut first = None;
        let mut from = 0;
        if !text.contains('\u{212a}') {
            scratch.clear();
            scratch.push_str(text);
            scratch.make_ascii_lowercase();
            while let Some(at) = scratch[from..].find(ascii) {
                let start = from + at;
                from = start + ascii.len();
                count += 1;
                first.get_or_insert(start..from);
            }
        } else {
            while let Some(range) = find_folded(text, from, needle) {
                from = range.end;
                count += 1;
                first.get_or_insert(range);
            }
        }
        (count, first)
    }
    let cases = [
        (
            "activity",
            "Inspecting files · done\nprintf 'Needle in command'\n".repeat(3),
            "needle",
        ),
        (
            "ascii_sparse",
            "ordinary ASCII log words and one Needle per line\n".repeat(1365),
            "needle",
        ),
        (
            "ascii_absent",
            "ordinary ASCII log words without a matching term\n".repeat(1365),
            "needle",
        ),
        (
            "ascii_dense",
            "Needle needle NEEDLE ".repeat(3120),
            "needle",
        ),
        (
            "unicode_sparse",
            "Ärger 界 🦀 ordinary words and one Needle per line\n".repeat(1100),
            "needle",
        ),
        (
            "kelvin",
            "ordinary words and one KELVIN per line\n".repeat(1600),
            "kelvin",
        ),
    ];
    for (case, text, query) in cases {
        let needle = chat_search_needle(query).unwrap();
        let ascii = needle.iter().collect::<String>();
        let mut scratch = String::new();
        let expected = previous(&text, &needle, &ascii, &mut scratch);
        let mut matcher = Matcher::new(&needle);
        assert_eq!(matcher.matches(&text), expected);
        assert_eq!(matcher.matches_scalar(&text), expected);
        let iterations = (2 * 1024 * 1024 / text.len()).max(1);
        let mut old_ns = Vec::new();
        let mut scalar_ns = Vec::new();
        let mut current_ns = Vec::new();
        for sample in 0..5 {
            for mode in if sample % 2 == 0 {
                [0, 1, 2]
            } else {
                [2, 1, 0]
            } {
                let start = seeddesk_core::clock::measurement();
                let mut matched = 0;
                for _ in 0..iterations {
                    let result = match mode {
                        0 => previous(std::hint::black_box(&text), &needle, &ascii, &mut scratch),
                        1 => matcher.matches_scalar(std::hint::black_box(&text)),
                        _ => matcher.matches(std::hint::black_box(&text)),
                    };
                    matched += std::hint::black_box(result).0;
                }
                let ns = seeddesk_core::clock::measured_since(start).as_nanos();
                assert_eq!(matched, expected.0 * iterations);
                match mode {
                    0 => old_ns.push(ns),
                    1 => scalar_ns.push(ns),
                    _ => current_ns.push(ns),
                }
            }
        }
        println!(
            "MATCHER_COMPARISON {}",
            serde_json::json!({
                "fixture": case, "bytes": text.len(), "iterations": iterations,
                "matches_per_iteration": expected.0, "old_ns": old_ns, "scalar_ns": scalar_ns, "current_ns": current_ns,
                "scope": "owned synthetic fixtures, alternating order, descriptive debug-test elapsed time; no quiet-host claim",
            })
        );
    }
}

#[test]
fn repeated_decode_cancellation_reclaims_memory_and_spilled_record_bytes() {
    for limit in [4 * 1024 * 1024, 1] {
        let (_temporary, store) = test_chat_store();
        let source = record_chat(
            &store,
            1,
            &[user("prefix", "committed needle", SEPTEMBER_30)],
        );
        let mut corpus = ChatSearchCorpus::with_limit(limit);
        assert_eq!(corpus.refresh(&source), Refreshed::Ready);
        let committed = corpus.data_bytes_for_test();
        let retained = corpus.arena_bytes_for_test();
        let bytes = corpus.bytes;
        let text = format!("{} needle", "large 界🦀 text ".repeat(120_000));
        store
            .open_recorder(&source.identity)
            .unwrap()
            .record(&TranscriptRecord::System {
                text,
                at_unix_ms: None,
            })
            .unwrap();
        for _ in 0..3 {
            let target = super::storage::written_bytes_for_test() + 128 * 1024;
            assert_eq!(
                corpus.refresh_current(&source, &mut || super::storage::written_bytes_for_test()
                    < target),
                Refreshed::Partial
            );
            assert!(
                super::storage::written_bytes_for_test() >= target,
                "cancellation happened after actual arena writes"
            );
            assert_eq!(
                corpus.data_bytes_for_test(),
                committed,
                "uncommitted text must not accumulate between retries"
            );
            assert_eq!(
                corpus.arena_bytes_for_test(),
                retained,
                "tentative slabs return to the shared allowance"
            );
            assert!(corpus.bytes <= limit);
            let hit = corpus
                .search(
                    &source.identity,
                    &chat_search_needle("needle").unwrap(),
                    None,
                )
                .unwrap();
            assert_eq!(
                (hit.messages, hit.matches, hit.snippets[0].text.as_str()),
                (1, 1, "committed needle")
            );
        }
        let (hits, coverage) = search_one(&mut corpus, 1, "needle", &source);
        assert_eq!(coverage, (0, 0));
        assert_eq!(
            (
                hits[&source.identity].messages,
                hits[&source.identity].matches
            ),
            (2, 2)
        );
        assert!(corpus.data_bytes_for_test() > committed);
        assert!(bytes <= limit && corpus.bytes <= limit);
    }
}

#[test]
fn cancelled_model_stamping_restores_replay_metadata_before_retry() {
    let assert_models =
        |disk: &disk::Disk, rows: &disk::Rows, expected: Option<AgentModel>, msg: &str| {
            let mut at = rows.first;
            while at != 0 {
                let row = disk.row(at).unwrap();
                assert_eq!(row.model, expected, "{msg}");
                at = row.next;
            }
        };
    for limit in [1024 * 1024, 1] {
        let directory = tempfile::tempdir().unwrap();
        let disk = disk::Disk::new(directory.path(), limit).unwrap();
        let mut rows = disk::Rows::default();
        for item in ["a", "b", "c"] {
            let text = disk.store(b"committed needle").unwrap();
            disk.apply(
                "chat",
                &mut rows,
                &delta(item, "committed needle", None),
                text,
                &mut || true,
            )
            .unwrap();
        }
        let before = disk.data.len();
        let mut checks = 0;
        let mixed = TranscriptRecord::Mixed {
            from: AgentModel::ClaudeOpus,
        };
        assert!(disk
            .apply(
                "chat",
                &mut rows,
                &mixed,
                disk::Blob::default(),
                &mut || {
                    checks += 1;
                    checks < 3
                }
            )
            .is_err());
        assert_eq!(
            checks, 3,
            "two standing rows were changed before cancellation"
        );
        assert_eq!(disk.data.len(), before, "undo bytes were reclaimed");
        assert_models(
            &disk,
            &rows,
            None,
            "partial metadata changes must roll back too",
        );
        disk.apply(
            "chat",
            &mut rows,
            &mixed,
            disk::Blob::default(),
            &mut || true,
        )
        .unwrap();
        assert_models(
            &disk,
            &rows,
            Some(AgentModel::ClaudeOpus),
            "retry stamps all standing rows",
        );
        assert_eq!(disk.data.len(), before);
        assert!(disk.retained_bytes() <= limit);
    }
}

#[test]
fn long_and_short_failures_preserve_valid_history_and_stream_repeat_counters() {
    for standing in [
        format!("long failure {}", "x".repeat(150_000)),
        format!("short (repeated {}2 times)", "0".repeat(150_000)),
    ] {
        let (_temporary, store) = test_chat_store();
        let records = [
            failure(standing, Some(SEPTEMBER_30)),
            failure("short", None),
            failure("short", None),
            system("needle after failures", None),
        ];
        let source = record_chat(&store, 1, &records);
        let full = replay_records(&records);
        for limit in [1024 * 1024, 1] {
            let mut corpus = ChatSearchCorpus::with_limit(limit);
            for query in ["short", "needle"] {
                let expected = search_messages(
                    &source.identity,
                    &full,
                    SEPTEMBER_30,
                    &chat_search_needle(query).unwrap(),
                    None,
                )
                .unwrap();
                let (hits, coverage) = search_one(&mut corpus, 1, query, &source);
                assert_eq!(coverage, (0, 0));
                assert_eq!(hits[&source.identity], expected);
            }
        }
    }
}

#[test]
fn bounded_ascii_matching_preserves_chunk_boundaries_and_kelvin_offsets() {
    let prefix = "z".repeat(64 * 1024 - 3);
    let cases = [
        (format!("{prefix}neeDLE needle"), "needle"),
        (format!("{prefix}KELVIN kelvin"), "kelvin"),
        (format!("{prefix}abcabcabcaKabcabc"), "abcabc"),
        (format!("{prefix}aaAaAAaaAA界aaaAaA"), "aaaa"),
        (format!("{prefix}界界界界NEEDLE🦀needle"), "needle"),
        ("aa".repeat(40_000), "aaaaa"),
        ("KkK界".repeat(10_000), "kk"),
        (format!("{}needle", "x".repeat(64 * 1024)), "needle"),
    ];
    for (text, query) in cases {
        let needle = chat_search_needle(query).unwrap();
        let mut matcher = Matcher::new(&needle);
        let expected = matcher.matches_scalar(&text);
        assert_eq!(matcher.matches(&text), expected, "query {query}");
        for width in [1, 2, 3, 4, 5, 11, 65533, 65536, 65539] {
            assert_eq!(
                scan_in_chunks(&matcher, &text, width),
                expected,
                "query {query}, chunk {width}"
            );
        }
    }
    // The query can itself exceed a chunk; scalar matching still crosses
    // chunks without imposing a query or source-coverage limit.
    let query = "a".repeat(65537);
    let needle = query.chars().collect::<Vec<_>>();
    let text = format!("b{query}{query}");
    assert_eq!(Matcher::new(&needle).matches(&text), (2, Some(1..65538)));
}
