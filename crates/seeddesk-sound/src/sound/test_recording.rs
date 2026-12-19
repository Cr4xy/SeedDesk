//! Deterministic native-protocol recording fixture. Actual framed PCM and
//! latency replies cross a socket; only the source clock is explicitly driven.

use super::{
    protocol::COMMAND_REPLY,
    recording::{Block, Recording, FRAME_BYTES, RATE},
    wire::{header, Payload, SampleSpec},
    Client, Connection,
};
use std::{
    io::{self, Write},
    os::unix::net::UnixStream,
    time::Duration,
};

pub struct Source {
    recording: Recording,
    server: UnixStream,
    offset: Duration,
    position: u64,
    anchored_at: u64,
    next_tag: u32,
}

fn reply(tag: u32, body: &Payload) -> Vec<u8> {
    let mut packet = Payload::new();
    packet.u32(COMMAND_REPLY);
    packet.u32(tag);
    packet.append(body);
    packet.framed()
}

impl Source {
    pub fn new(offset: Duration) -> io::Result<Self> {
        let (stream, mut server) = UnixStream::pair()?;
        let mut version = Payload::new();
        version.u32(35);
        server.write_all(&reply(0, &version))?;
        server.write_all(&reply(1, &Payload::new()))?;
        let connection = Connection::from_stream(
            stream,
            &Client {
                name: "Native recording fixture",
                id: "org.seeddesk.Test",
                icon: None,
            },
            35,
            Duration::from_secs(90),
        )?;
        let mut created = Payload::new();
        created.u32(4);
        created.u32(7);
        created.u32(RATE * 4 * 2);
        created.u32(1920);
        created.sample_spec(SampleSpec {
            format: 3,
            channels: 2,
            rate: RATE,
        });
        created.channel_map(&[1, 2]);
        created.u32(8);
        created.string("fixture");
        created.boolean(false);
        created.usec(10_000);
        created.byte(b'f');
        created.u8(1);
        created.open_property_list();
        created.close_property_list();
        server.write_all(&reply(2, &created))?;
        Ok(Self {
            recording: Recording::create(connection, b"fixture")?,
            server,
            offset,
            position: 0,
            anchored_at: 0,
            next_tag: 3,
        })
    }

    /// Sends a block at a source sample index, with forward seeks represented
    /// by the native frame's relative offset. Civil timestamps deliberately
    /// disagree and have no effect on the returned consent position.
    pub fn block(&mut self, frame: u64, samples: &[u8]) -> io::Result<Block> {
        let position = frame
            .checked_mul(FRAME_BYTES)
            .ok_or_else(|| io::Error::other("fixture overflow"))?;
        let offset = position
            .checked_sub(self.position)
            .ok_or_else(|| io::Error::other("fixture rewind"))?;
        let mut packet = header(samples.len(), 4);
        packet[8..16].copy_from_slice(
            &i64::try_from(offset)
                .map_err(io::Error::other)?
                .to_be_bytes(),
        );
        self.server.write_all(&packet)?;
        self.server.write_all(samples)?;
        self.position = position + samples.len() as u64;
        let frames = self.position / FRAME_BYTES;
        if self.next_tag == 3 || frames - self.anchored_at >= u64::from(RATE) * 2 {
            let mut timing = Payload::new();
            timing.usec(0);
            timing.usec(10_000);
            timing.boolean(true);
            timing.timeval(0, 0);
            timing.timeval(u32::MAX, 999_999);
            timing.s64(i64::try_from(self.position).map_err(io::Error::other)?);
            timing.s64(i64::try_from(self.position).map_err(io::Error::other)?);
            self.server.write_all(&reply(self.next_tag, &timing))?;
            self.next_tag += 1;
            self.anchored_at = frames;
        }
        let moment = self.offset
            + Duration::from_nanos(frames * 1_000_000_000 / u64::from(RATE))
            + Duration::from_millis(10);
        self.recording
            .read(|| moment)?
            .ok_or_else(|| io::Error::other("fixture produced no PCM"))
    }
}
