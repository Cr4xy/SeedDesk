//! Content-free observations from an authenticated app-call transport; carries no identity, token,
//! URI, or file lease and cannot authorize a launch or second delivery (broker supplies context
//! independently).
use anyhow::{ensure, Result};
use serde::{Deserialize, Serialize};

pub const SERVICE: &str = "application_handoff";
const VERSION: u32 = 1;
const MAX_BYTES: usize = 256;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    /// An empty, descriptor-free method return from the captured unique owner.
    /// This acknowledges the call, never message delivery or attachment reads.
    Acknowledged,
    /// The exec-error channel accepted literal argv and the same native image
    /// remains alive. This does not acknowledge composer initialization.
    ExecAccepted,
    Unconfirmed,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Observation {
    service: String,
    version: u32,
    outcome: Outcome,
}

fn envelope(bytes: &[u8], descriptor: bool) -> Result<()> {
    ensure!(
        !descriptor && !bytes.is_empty() && bytes.len() <= MAX_BYTES,
        "invalid application handoff envelope"
    );
    Ok(())
}

pub fn encode(outcome: Outcome) -> Result<Vec<u8>> {
    let bytes = serde_json::to_vec(&Observation {
        service: SERVICE.into(),
        version: VERSION,
        outcome,
    })?;
    envelope(&bytes, false)?;
    Ok(bytes)
}

pub fn decode(bytes: &[u8], descriptor: bool) -> Result<Outcome> {
    envelope(bytes, descriptor)?;
    let observation: Observation = serde_json::from_slice(bytes)
        .map_err(|_| anyhow::anyhow!("invalid application handoff observation"))?;
    ensure!(
        observation.service == SERVICE && observation.version == VERSION,
        "unsupported application handoff observation"
    );
    Ok(observation.outcome)
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Reply {
    version: u32,
    recorded: bool,
}

pub fn encode_reply(recorded: bool) -> Result<Vec<u8>> {
    Ok(serde_json::to_vec(&Reply {
        version: VERSION,
        recorded,
    })?)
}

pub fn decode_reply(bytes: &[u8], descriptor: bool) -> Result<bool> {
    envelope(bytes, descriptor)?;
    let reply: Reply = serde_json::from_slice(bytes)
        .map_err(|_| anyhow::anyhow!("invalid application handoff receipt"))?;
    ensure!(
        reply.version == VERSION,
        "unsupported application handoff receipt"
    );
    Ok(reply.recorded)
}
