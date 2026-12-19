use super::*;
use crate::sound::test_microphone::FakeMicrophone;
use std::sync::mpsc;

const CLIENT: Client = Client {
    name: "Dictation Test",
    id: "org.seeddesk.DictationTest",
    icon: None,
};

/// `bytes` bytes of samples, no two blocks alike.
fn samples(bytes: usize) -> Vec<u8> {
    (0..bytes).map(|index| (index % 251) as u8).collect()
}

#[test]
fn recording_stops_closes_stream_and_notifies_when_byte_cap_is_reached() {
    let mut microphone = FakeMicrophone::start();
    let most_bytes = 256;
    let expected = samples(384);
    let (limit_tx, limit_rx) = mpsc::channel();
    let mic = Microphone::record_with_limit(
        microphone.socket().to_owned(),
        CLIENT,
        "Dictation",
        most_bytes,
        move || {
            let _ = limit_tx.send(());
        },
    );
    microphone.wait_until_recorded();
    for chunk in expected[..288].chunks(96) {
        microphone.say(chunk);
    }
    limit_rx
        .recv()
        .expect("cap callback must fire when byte ceiling is reached");
    // Before `finish` runs.
    microphone.wait_until_closed();
    let captured = mic
        .finish_captured()
        .expect("capped recording returns captured PCM");
    assert!(captured.limit_reached);
    assert_eq!(captured.bytes, expected[..most_bytes]);
}

#[test]
fn stopping_before_the_byte_cap_returns_audio_without_limit_notice() {
    let mut microphone = FakeMicrophone::start();
    let limit_called = Arc::new(AtomicBool::new(false));
    let limit_flag = limit_called.clone();
    let mic = Microphone::record_with_limit(
        microphone.socket().to_owned(),
        CLIENT,
        "Dictation",
        4096,
        move || {
            limit_flag.store(true, Ordering::Release);
        },
    );
    microphone.wait_until_recorded();
    microphone.say(&[42u8; 64]);
    let captured = mic.finish_captured().expect("early stop returns cleanly");
    microphone.wait_until_closed();
    assert!(!captured.limit_reached);
    assert!(!limit_called.load(Ordering::Acquire));
    assert!(captured.bytes.len() <= 64);
}

fn stream(
    microphone: &FakeMicrophone,
    mut take: impl FnMut(&[u8]) -> Taken + Send + 'static,
) -> (Stream, mpsc::Receiver<Vec<u8>>, mpsc::Receiver<End>) {
    let (send_block, blocks) = mpsc::channel();
    let (send_end, ends) = mpsc::channel();
    let stream = Stream::record(
        microphone.socket().to_owned(),
        CLIENT,
        "Voice",
        move |samples| {
            let taken = take(samples);
            let _ = send_block.send(samples.to_vec());
            taken
        },
        move |end| {
            let _ = send_end.send(end);
        },
    )
    .expect("the worker starts");
    (stream, blocks, ends)
}

#[test]
fn a_stream_hands_each_block_on_and_ends_when_it_is_stopped() {
    let mut microphone = FakeMicrophone::start();
    let (stream, blocks, ends) = stream(&microphone, |_| Taken::More);
    microphone.wait_until_recorded();
    let said = samples(400);
    for block in said.chunks(100) {
        microphone.say(block);
        assert_eq!(blocks.recv().expect("the block"), block);
    }
    stream.stop();
    assert!(matches!(ends.recv().expect("its end"), End::Stopped));
    microphone.wait_until_closed();
    assert!(blocks.recv().is_err(), "nothing comes after the end");
}

#[test]
fn what_arrived_before_a_stop_is_handed_on_before_the_end() {
    let mut microphone = FakeMicrophone::start();
    let (hold, held) = mpsc::channel::<()>();
    let (stream, blocks, ends) = stream(&microphone, move |_| {
        // Taken slowly, as by a disk that is.
        let _ = held.recv();
        Taken::More
    });
    microphone.wait_until_recorded();
    let said = samples(4_000);
    for block in said.chunks(400) {
        microphone.say(block);
    }
    stream.stop();
    drop(hold);
    assert!(matches!(ends.recv().expect("its end"), End::Stopped));
    assert_eq!(blocks.iter().flatten().collect::<Vec<_>>(), said);
    microphone.wait_until_closed();
}

#[test]
fn a_stream_dropped_while_the_server_says_nothing_ends_at_once() {
    let mut microphone = FakeMicrophone::start();
    let (stream, _blocks, ends) = stream(&microphone, |_| Taken::More);
    microphone.wait_until_recorded();
    drop(stream);
    assert!(matches!(ends.recv().expect("its end"), End::Stopped));
}

#[test]
fn a_stream_closes_the_microphone_when_nothing_more_is_wanted() {
    let mut microphone = FakeMicrophone::start();
    let mut left = 2;
    let (_stream, blocks, ends) = stream(&microphone, move |_| {
        left -= 1;
        if left == 0 {
            Taken::Enough
        } else {
            Taken::More
        }
    });
    microphone.wait_until_recorded();
    microphone.say(&samples(40));
    microphone.say(&samples(80));
    microphone.wait_until_closed();
    assert!(matches!(ends.recv().expect("its end"), End::Enough));
    assert_eq!(blocks.iter().map(|block| block.len()).sum::<usize>(), 120);
}

#[test]
fn a_stream_whose_microphone_goes_away_says_so_after_what_it_handed_on() {
    let mut microphone = FakeMicrophone::start();
    let (_stream, blocks, ends) = stream(&microphone, |_| Taken::More);
    microphone.wait_until_recorded();
    microphone.say(&samples(40));
    assert_eq!(blocks.recv().expect("the block").len(), 40);
    microphone.go_away();
    assert!(matches!(
        ends.recv().expect("its end"),
        End::Refused(Refusal::Failed(_))
    ));
}

#[test]
fn a_stream_never_records_what_a_speaker_plays_nor_a_server_without_a_microphone() {
    for mut microphone in [
        FakeMicrophone::without_one(),
        FakeMicrophone::only_a_monitor(),
    ] {
        let (_stream, _blocks, ends) = stream(&microphone, |_| Taken::More);
        microphone.wait_until_refused();
        assert!(matches!(
            ends.recv().expect("its end"),
            End::Refused(Refusal::NoMicrophone)
        ));
        assert!(!microphone.is_recorded());
    }
}

#[test]
fn a_stream_that_reaches_no_server_is_refused() {
    let nowhere = std::env::temp_dir().join("sd-no-such-sound-server/s");
    let (send, ends) = mpsc::channel();
    let _stream = Stream::record(
        nowhere,
        CLIENT,
        "Voice",
        |_| Taken::More,
        move |end| {
            let _ = send.send(end);
        },
    )
    .expect("the worker starts");
    assert!(matches!(
        ends.recv().expect("its end"),
        End::Refused(Refusal::Failed(_))
    ));
}

#[test]
fn a_question_cut_short_by_a_stop_is_no_refusal() {
    let shared = Shared::default();
    shared.stop();
    let nowhere = std::env::temp_dir().join("sd-no-such-sound-server/s");
    let end = read_blocks(&shared, &nowhere, &CLIENT, "Voice", &mut |_| Taken::More);
    assert!(matches!(end, End::Stopped));
}
