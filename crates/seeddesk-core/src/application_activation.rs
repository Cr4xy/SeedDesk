//! An admission query for the exact recipient authenticated by the transport.
//!
//! This wire carries no application identity, launch recipe or activation
//! payload. Its shape grants no authority: generation policy must authenticate
//! the relay and recipient image independently, and absent policy must refuse.

use anyhow::{ensure, Result};
use serde::{Deserialize, Serialize};

pub const SERVICE: &str = "application_activation";
pub const VERSION: u32 = 1;
pub const MAX_MESSAGE_BYTES: usize = 256;
pub const REQUEST: &[u8] = br#"{"service":"application_activation","version":1}"#;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Request {
    service: String,
    version: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    operation: Option<String>,
}

fn envelope(bytes: &[u8], has_descriptor: bool) -> Result<()> {
    ensure!(
        !has_descriptor && !bytes.is_empty() && bytes.len() <= MAX_MESSAGE_BYTES,
        "invalid application activation admission envelope"
    );
    Ok(())
}

pub fn decode_request(bytes: &[u8], has_descriptor: bool) -> Result<()> {
    ensure!(
        decode_bound_request(bytes, has_descriptor)?.is_none(),
        "unexpected activation operation"
    );
    Ok(())
}

/// An opaque correlation value names one server-authorized operation. It is
/// neither caller identity, user intent nor a transferable activation token.
pub fn validate_operation(operation: &str) -> Result<()> {
    ensure!(
        operation.len() == 32
            && operation.bytes().any(|byte| byte != b'0')
            && operation
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte)),
        "invalid activation operation"
    );
    Ok(())
}

pub fn encode_operation_request(operation: &str) -> Result<Vec<u8>> {
    validate_operation(operation)?;
    let bytes = serde_json::to_vec(&Request {
        service: SERVICE.into(),
        version: VERSION,
        operation: Some(operation.into()),
    })?;
    envelope(&bytes, false)?;
    Ok(bytes)
}

pub fn decode_bound_request(bytes: &[u8], has_descriptor: bool) -> Result<Option<String>> {
    envelope(bytes, has_descriptor)?;
    let request: Request = serde_json::from_slice(bytes)
        .map_err(|_| anyhow::anyhow!("invalid application activation admission request"))?;
    ensure!(
        request.service == SERVICE,
        "invalid activation admission service"
    );
    ensure!(
        request.version == VERSION,
        "unsupported activation admission version"
    );
    if let Some(operation) = &request.operation {
        validate_operation(operation)?;
    }
    Ok(request.operation)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Reply {
    pub version: u32,
    pub allowed: bool,
}

impl Reply {
    pub fn new(allowed: bool) -> Self {
        Self {
            version: VERSION,
            allowed,
        }
    }
}

pub fn encode_reply(reply: &Reply) -> Result<Vec<u8>> {
    ensure!(
        reply.version == VERSION,
        "unsupported activation admission version"
    );
    Ok(serde_json::to_vec(reply)?)
}

pub fn decode_reply(bytes: &[u8], has_descriptor: bool) -> Result<Reply> {
    envelope(bytes, has_descriptor)?;
    let reply: Reply = serde_json::from_slice(bytes)
        .map_err(|_| anyhow::anyhow!("invalid application activation admission reply"))?;
    ensure!(
        reply.version == VERSION,
        "unsupported activation admission version"
    );
    Ok(reply)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn admission_wire_is_small_strict_and_carries_no_caller_authority() {
        decode_request(REQUEST, false).unwrap();
        for invalid in [
            br#"{"service":"application_activation","version":2}"#.as_slice(),
            br#"{"service":"other","version":1}"#,
            br#"{"service":{"application_activation":null},"version":1}"#,
            br#"{"service":"application_activation","version":1,"source":"private-content"}"#,
            br#"{"service":"application_activation","version":1,"version":1}"#,
            br#"{"service":"application_activation"}"#,
        ] {
            let error = decode_request(invalid, false).unwrap_err().to_string();
            assert!(!error.contains("private-content"));
        }
        assert!(decode_request(REQUEST, true).is_err());
        let mut padded = REQUEST.to_vec();
        padded.resize(MAX_MESSAGE_BYTES, b' ');
        decode_request(&padded, false).unwrap();
        padded.push(b' ');
        assert!(decode_request(&padded, false).is_err());
    }

    #[test]
    fn only_a_strict_current_positive_reply_admits_a_recipient() {
        for allowed in [false, true] {
            let reply = Reply::new(allowed);
            let bytes = encode_reply(&reply).unwrap();
            assert_eq!(decode_reply(&bytes, false).unwrap(), reply);
            assert!(decode_reply(&bytes, true).is_err());
        }
        for invalid in [
            b"".as_slice(),
            b"not json",
            b"true",
            br#"{"version":1}"#,
            br#"{"version":2,"allowed":true}"#,
            br#"{"version":1,"allowed":true,"allowed":false}"#,
            br#"{"version":1,"allowed":true,"token":"private-content"}"#,
        ] {
            let error = decode_reply(invalid, false).unwrap_err().to_string();
            assert!(!error.contains("private-content"));
        }
        let mut padded = encode_reply(&Reply::new(true)).unwrap();
        padded.resize(MAX_MESSAGE_BYTES + 1, b' ');
        assert!(decode_reply(&padded, false).is_err());
    }
    #[test]
    fn operation_query_is_bounded_strict_and_distinct_from_plain_activation() {
        let operation = "123456789abcdef0123456789abcdef0";
        let bytes = encode_operation_request(operation).unwrap();
        assert_eq!(
            decode_bound_request(&bytes, false).unwrap().as_deref(),
            Some(operation)
        );
        assert!(decode_request(&bytes, false).is_err());
        assert!(decode_bound_request(&bytes, true).is_err());
        assert_eq!(decode_bound_request(REQUEST, false).unwrap(), None);
        for value in [
            "",
            "00000000000000000000000000000000",
            "123456789ABCDEF0123456789ABCDEF0",
            "private target",
        ] {
            assert!(encode_operation_request(value).is_err());
        }
        let mut padded = bytes.clone();
        padded.resize(MAX_MESSAGE_BYTES + 1, b' ');
        assert!(decode_bound_request(&padded, false).is_err());
        let duplicate = format!(
            r#"{{"service":"application_activation","version":1,"operation":"{operation}","operation":"{operation}"}}"#
        );
        assert!(decode_bound_request(duplicate.as_bytes(), false).is_err());
    }
}
