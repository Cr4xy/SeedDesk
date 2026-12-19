use super::*;

pub(super) fn test_activity_stream(
    stream_id: &str,
) -> (Arc<Mutex<RuntimeState>>, ActivityPublisher) {
    let state = Arc::new(Mutex::new(RuntimeState {
        persistent: test_persistent(
            Path::new("/nonexistent"),
            PathBuf::from("/nonexistent/scratch"),
            "main".to_owned(),
            &"a".repeat(40),
            ManagerPhase::Idle,
        ),
        events: EventHistory::default(),
        reconcile_generation: 0,
        next_reconcile_unix_ms: 0,
        shutdown: false,
        cancel_validation: None,
        dependency_approval: None,
        pending_dependency_decline: None,
        dependency_verified_repositories: HashSet::new(),
        activity: Some(ActivityStream {
            stream_id: stream_id.to_owned(),
            source: ActivitySource::Validation {
                oid: "a".repeat(40),
                attempt: 1,
                stage: "validation gate".to_owned(),
            },
            output_path: PathBuf::from("/logs/validation.log"),
            started_unix_ms: 1,
            finished: false,
            lines: Vec::new(),
        }),
    }));
    let publisher = ActivityPublisher {
        state: Arc::clone(&state),
        changed: Arc::new(Condvar::new()),
        stream_id: stream_id.to_owned(),
    };
    (state, publisher)
}

fn published_lines(state: &Arc<Mutex<RuntimeState>>) -> Vec<String> {
    state
        .lock()
        .unwrap()
        .activity
        .as_ref()
        .expect("an activity was opened")
        .lines
        .iter()
        .map(|line| line.text.clone())
        .collect()
}

#[test]
fn bounded_output_marks_truncation() {
    let bytes = vec![b'x'; MAX_DIAGNOSTIC_BYTES + 1];
    let output = bounded_output(&bytes);
    assert!(output.ends_with("… output truncated …"));
}

#[test]
fn a_running_child_is_watched_line_by_line_without_growing_without_bound() {
    let (state, publisher) = test_activity_stream("stream-1");
    let mut reader = ActivityLineReader::new(publisher);
    reader.push(b"first line\nsecond ");
    assert_eq!(
        published_lines(&state),
        vec!["first line".to_owned()],
        "a line is published as soon as it ends, not when the child does"
    );
    reader.push(b"line\rredrawn progress\r");
    assert_eq!(
        published_lines(&state),
        vec![
            "first line".to_owned(),
            "second line".to_owned(),
            "redrawn progress".to_owned(),
        ],
        "a child which redraws one progress line is followed as it redraws it"
    );
    reader.push(&vec![b'x'; MAX_ACTIVITY_LINE_BYTES + 4]);
    assert_eq!(
        published_lines(&state).len(),
        4,
        "an unterminated line is published once it grows past the bound"
    );
    reader.flush();
    let lines = published_lines(&state);
    assert_eq!(
        lines.len(),
        5,
        "what the child left unterminated is published too"
    );
    assert!(
        lines[3].chars().count() <= MAX_ACTIVITY_LINE_CHARS + 1,
        "no published line exceeds the protocol's bound"
    );

    let window = state.lock().unwrap().activity.clone().unwrap();
    assert_eq!(
        window
            .lines
            .iter()
            .map(|line| line.sequence)
            .collect::<Vec<_>>(),
        vec![1, 2, 3, 4, 5],
        "lines are numbered from one so a reader can tell what it missed"
    );
}

#[test]
fn a_long_run_keeps_only_its_most_recent_lines_and_ends_exactly_once() {
    let (state, publisher) = test_activity_stream("stream-1");
    let flood = (0..MAX_RETAINED_ACTIVITY_LINES * 2 + 5)
        .map(|index| format!("line {index}"))
        .collect::<Vec<_>>();
    publisher.publish(&flood);
    let window = state.lock().unwrap().activity.clone().unwrap();
    assert_eq!(window.lines.len(), MAX_RETAINED_ACTIVITY_LINES);
    assert_eq!(
        window.lines.first().map(|line| line.sequence),
        Some(u64::try_from(flood.len() - MAX_RETAINED_ACTIVITY_LINES + 1).unwrap()),
        "the window drops the oldest lines and keeps numbering the rest"
    );
    assert_eq!(
        window.lines.last().map(|line| line.text.clone()),
        Some(format!("line {}", flood.len() - 1))
    );
    assert!(!window.finished);

    publisher.finish();
    assert!(state.lock().unwrap().activity.as_ref().unwrap().finished);

    // A reader thread which outlives its own run must never write into the
    // child that replaced it.
    {
        let mut held = state.lock().unwrap();
        let stream = held.activity.as_mut().unwrap();
        stream.stream_id = "stream-2".to_owned();
        stream.lines.clear();
        stream.finished = false;
    }
    publisher.publish(&["late".to_owned()]);
    publisher.finish();
    let replaced = state.lock().unwrap().activity.clone().unwrap();
    assert!(replaced.lines.is_empty());
    assert!(!replaced.finished);
}
