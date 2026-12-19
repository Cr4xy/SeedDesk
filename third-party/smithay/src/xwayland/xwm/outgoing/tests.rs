use super::*;
#[test]
fn scripted_reads_respect_acknowledgements_capacity_and_eof() {
    for len in [7, INCR_CHUNK_SIZE, INCR_CHUNK_SIZE + 1, INCR_CHUNK_SIZE * 4 + 13] {
        let mut state = OutgoingStream::default();
        assert_eq!(state.acknowledge(), Step::Read);
        let source: Vec<_> = (0..len).map(|i| (i % 251) as u8).collect();
        let mut offset = 0;
        let mut received = Vec::new();
        let mut finished = false;
        loop {
            let step = state
                .read(|buf| {
                    let n = buf.len().min(source.len() - offset).min(8191);
                    buf[..n].copy_from_slice(&source[offset..offset + n]);
                    offset += n;
                    Ok(n)
                })
                .unwrap();
            assert!(state.data.len() <= INCR_CHUNK_SIZE);
            if matches!(step, Step::Announce | Step::Publish) {
                assert_eq!(
                    state.read(|_| panic!("read with outstanding property")).unwrap(),
                    Step::Wait
                );
                if step == Step::Announce {
                    assert_eq!(state.acknowledge(), Step::Publish);
                }
                let payload = std::mem::take(&mut state.data);
                if payload.is_empty() {
                    assert!(state.eof);
                    finished = true;
                }
                received.extend(payload);
                let next = state.acknowledge();
                if next == Step::Done || !state.incr {
                    break;
                }
            }
        }
        assert_eq!(received, source);
        assert_eq!(finished, len >= INCR_CHUNK_SIZE);
    }
}
#[test]
fn eagain_and_interruption_keep_partial_bytes_and_readiness() {
    let mut state = OutgoingStream::default();
    assert_eq!(
        state
            .read(|b| {
                b[..3].copy_from_slice(b"abc");
                Ok(3)
            })
            .unwrap(),
        Step::Read
    );
    for kind in [io::ErrorKind::WouldBlock, io::ErrorKind::Interrupted] {
        assert_eq!(state.read(|_| Err(kind.into())).unwrap(), Step::Read);
        assert_eq!(state.data, b"abc");
    }
    assert_eq!(state.read(|_| Ok(0)).unwrap(), Step::Publish);
}
