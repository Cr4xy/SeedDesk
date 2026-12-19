//! The accepted scheduler identity is all the desktop needs. No document,
//! pathname or caller-supplied owner crosses the authenticated relay.
use seeddesk_printing::Error;

/// Run on submission worker, never window thread; failure must not undo acceptance or retry.
pub fn register_accepted_job(destination: &str, id: u32) -> Result<(), String> {
    let body = registration_request(destination, id)?;
    let answer = crate::desktop_service::call(&body)?;
    let reply: serde_json::Value = serde_json::from_slice(&answer)
        .map_err(|_| "The desktop could not confirm print-job attention.".to_owned())?;
    if reply.get("registered").and_then(serde_json::Value::as_bool) == Some(true) {
        Ok(())
    } else {
        Err("The print job was accepted, but the desktop could not follow it. Check Printers in Settings before printing again.".to_owned())
    }
}

fn registration_request(destination: &str, id: u32) -> Result<Vec<u8>, String> {
    if !seeddesk_printing::valid_name(destination) || id == 0 || id > i32::MAX as u32 {
        return Err("The accepted print-job identity is invalid.".to_owned());
    }
    serde_json::to_vec(&serde_json::json!({
        "service": "printing_attention", "version": 1, "operation": "register",
        "destination": destination, "id": id,
    }))
    .map_err(|_| "The desktop print-job request could not be prepared.".to_owned())
}

/// Keep the scheduler result authoritative even if attention registration is
/// unavailable. This function has no submission/retry capability.
pub(super) fn after_acceptance(
    result: Result<u32, Error>,
    register: impl FnOnce(u32) -> Result<(), String>,
) -> Result<u32, Error> {
    if let Ok(id) = result {
        let _ = register(id);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn registration_failure_preserves_acceptance_and_never_replays_submission() {
        let mut calls = Vec::new();
        assert_eq!(
            after_acceptance(Ok(42), |id| {
                calls.push(id);
                Err("desktop unavailable".into())
            }),
            Ok(42)
        );
        assert_eq!(calls, [42]);
        for error in [Error::Uncertain, Error::Refused, Error::Cancelled] {
            assert_eq!(
                after_acceptance(Err(error.clone()), |_| panic!("not accepted")),
                Err(error)
            );
        }
    }

    #[test]
    fn registration_carries_only_the_exact_scheduler_lookup_identity() {
        let value: serde_json::Value =
            serde_json::from_slice(&registration_request("Study", 42).unwrap()).unwrap();
        assert_eq!(
            value,
            serde_json::json!({
                "service":"printing_attention", "version":1, "operation":"register",
                "destination":"Study", "id":42,
            })
        );
        for (destination, id) in [("../Study", 42), ("Study", 0), ("Study", u32::MAX)] {
            assert!(registration_request(destination, id).is_err());
        }
    }
}
