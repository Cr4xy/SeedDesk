use super::*;

fn reply(level: u16, maximum: u16) -> [u8; 11] {
    let [mh, ml] = maximum.to_be_bytes();
    let [lh, ll] = level.to_be_bytes();
    let mut bytes = [0x6e, 0x88, 2, 0, 0x10, 0, mh, ml, lh, ll, 0];
    bytes[10] = bytes[..10].iter().fold(0x50, |sum, byte| sum ^ byte);
    bytes
}

#[test]
fn brightness_codec_checks_checksum_opcode_status_type_length_and_range() {
    assert_eq!(codec::get_brightness(), [0x51, 0x82, 1, 0x10, 0xac]);
    assert_eq!(
        codec::set_brightness(50, 100).unwrap(),
        [0x51, 0x84, 3, 0x10, 0, 50, 0x9a]
    );
    assert!(codec::set_brightness(101, 100).is_err());
    assert!(codec::set_brightness(0, 0).is_err());
    assert_eq!(
        codec::brightness_reply(&reply(0, 65535)).unwrap(),
        Reading {
            level: 0,
            maximum: 65535
        }
    );
    for index in 0..11 {
        let mut bad = reply(50, 100);
        bad[index] ^= 1;
        assert!(codec::brightness_reply(&bad).is_err());
    }
    for (index, value) in [(0, 0x50), (1, 0x80), (2, 3), (3, 1), (4, 0x12), (5, 1)] {
        let mut bad = reply(50, 100);
        bad[index] = value;
        bad[10] = bad[..10].iter().fold(0x50, |sum, byte| sum ^ byte);
        assert!(codec::brightness_reply(&bad).is_err());
    }
    assert!(codec::brightness_reply(&reply(101, 100)).is_err());
    assert!(codec::brightness_reply(&reply(0, 0)).is_err());
    assert!(codec::brightness_reply(&reply(50, 100)[..10]).is_err());
    let mut long = reply(50, 100).to_vec();
    long.push(0);
    assert!(codec::brightness_reply(&long).is_err());
}

struct FakeWire {
    edid: Vec<u8>,
    brightness: u16,
    maximum: u16,
    calls: Vec<(u16, Vec<u8>, usize)>,
    clock: Duration,
    fail_readback: bool,
    malformed: bool,
    segment: usize,
}
impl FakeWire {
    fn new() -> Self {
        Self {
            edid: vec![7; 128],
            brightness: 40,
            maximum: 100,
            calls: Vec::new(),
            clock: Duration::ZERO,
            fail_readback: false,
            malformed: false,
            segment: 0,
        }
    }
}
impl Wire for FakeWire {
    fn exchange(&mut self, address: u16, write: &[u8], read: &mut [u8]) -> Result<(), Failure> {
        self.calls.push((address, write.to_vec(), read.len()));
        if address == 0x30 {
            self.segment = usize::from(write[0]);
        } else if address == 0x50 {
            let offset = self.segment * 256 + usize::from(write[0]);
            read.copy_from_slice(&self.edid[offset..offset + 128]);
        } else if !read.is_empty() {
            if self.fail_readback && self.brightness == 60 {
                return Err(Failure::Io);
            }
            read.copy_from_slice(&reply(self.brightness, self.maximum));
            if self.malformed {
                read[10] ^= 1;
            }
        } else if write.get(2) == Some(&3) {
            self.brightness = u16::from_be_bytes([write[4], write[5]]);
        }
        Ok(())
    }
    fn settle(&mut self, milliseconds: u64) -> Result<(), Failure> {
        self.clock += Duration::from_millis(milliseconds);
        Ok(())
    }
}

#[test]
fn original_wire_sets_only_brightness_after_identity_and_range_checks() {
    let mut wire = FakeWire::new();
    let edid = wire.edid.clone();
    assert_eq!(
        codec::brightness_reply(&execute(&mut wire, &edid, Some((60, 100)), || Ok(())).unwrap())
            .unwrap()
            .level,
        60
    );
    assert_eq!(wire.clock, Duration::from_millis(130));
    let sets: Vec<_> = wire
        .calls
        .iter()
        .filter(|(address, bytes, _)| *address == 0x37 && bytes.get(2) == Some(&3))
        .collect();
    assert_eq!(sets.len(), 1);
    assert_eq!(sets[0].1, codec::set_brightness(60, 100).unwrap());
    assert!(wire
        .calls
        .iter()
        .all(|(address, _, _)| [0x37, 0x50].contains(address)));
}

#[test]
fn errors_malformed_responses_and_swapped_identity_never_acknowledge_a_write() {
    for mode in 0..4 {
        let mut wire = FakeWire::new();
        let mut edid = wire.edid.clone();
        if mode == 0 {
            wire.fail_readback = true;
        }
        if mode == 1 {
            wire.malformed = true;
        }
        if mode == 2 {
            edid[0] = 8;
        }
        let mut checks = 0;
        let result = execute(&mut wire, &edid, Some((60, 100)), || {
            checks += 1;
            if mode == 3 && checks == 3 {
                Err(Failure::Changed)
            } else {
                Ok(())
            }
        });
        assert!(result.is_err());
        if mode == 1 || mode == 2 {
            assert_eq!(wire.brightness, 40);
        }
    }
    let mut wire = FakeWire::new();
    let edid = wire.edid.clone();
    assert_eq!(
        execute(&mut wire, &edid, Some((60, 99)), || Ok(())),
        Err(Failure::Changed)
    );
    assert_eq!(wire.brightness, 40);
}

#[test]
fn extended_edid_reads_use_bounded_segments_and_restore_the_base_pointer() {
    let mut wire = FakeWire::new();
    wire.edid = vec![7; 512];
    let edid = wire.edid.clone();
    execute(&mut wire, &edid, None, || Ok(())).unwrap();
    assert_eq!(wire.segment, 0);
    assert_eq!(
        wire.calls
            .iter()
            .filter(|(address, _, _)| *address == 0x50)
            .count(),
        8
    );
    assert!(wire.calls.len() < 20);
}

#[test]
fn helper_json_is_closed_and_never_accepts_paths_or_arbitrary_vcp() {
    for body in [
        r#"{"path":"/dev/i2c-2"}"#,
        r#"{"vcp":18}"#,
        r#"{"target":null,"write":[50,100]}"#,
    ] {
        assert!(serde_json::from_str::<HelperRequest>(body).is_err());
    }
}

#[test]
fn helper_reads_one_bounded_request_while_an_inherited_writer_remains_open() {
    use std::{io::BufReader, os::unix::net::UnixStream};
    let request = HelperRequest {
        target: crate::desktop_protocol::PhysicalOutputTarget {
            name: "card0-DP-1".into(),
            incarnation: 1,
            capability_revision: 1,
            monitor_fingerprint: None,
        },
        bus: 2,
        connector_inode: (1, 2),
        adapter_inode: (1, 3),
        write: None,
    };
    let mut packet = serde_json::to_vec(&request).unwrap();
    let without_delimiter = packet.clone();
    packet.push(b'\n');
    let (reader, mut writer) = UnixStream::pair().unwrap();
    reader.set_nonblocking(true).unwrap();
    writer.write_all(&packet).unwrap();
    let inherited = writer.try_clone().unwrap();
    drop(writer);
    let observed = read_request(&mut BufReader::new(reader)).unwrap();
    assert_eq!(observed.target, request.target);
    assert_eq!(observed.bus, 2);
    assert!(read_request(&mut std::io::Cursor::new(without_delimiter)).is_err());
    assert!(read_request(&mut std::io::Cursor::new(vec![
        b'x';
        MAX_PACKET as usize + 1
    ]))
    .is_err());
    drop(inherited);
}

#[test]
fn parent_reads_one_atomic_reply_without_waiting_for_an_inherited_writer_to_close() {
    struct InheritedWriter {
        reads: usize,
    }
    impl Read for InheritedWriter {
        fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
            self.reads += 1;
            assert_eq!(
                self.reads, 1,
                "a second read would wait for an unrelated inherited writer"
            );
            buffer[..11].copy_from_slice(&reply(60, 100));
            Ok(11)
        }
    }
    let mut reader = InheritedWriter { reads: 0 };
    assert_eq!(
        read_reply(&mut reader).unwrap(),
        Reading {
            level: 60,
            maximum: 100
        }
    );
    assert_eq!(reader.reads, 1);
}
