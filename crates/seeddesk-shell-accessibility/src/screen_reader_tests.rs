use super::{key_message, RelayCall, ReportedKey, RELAY_VERSION};
use crate::dbus::Value;

/// The nudge says only that something waits: the operations themselves
/// never cross the relay.
#[test]
fn the_nudge_carries_nothing_but_its_version() {
    let body = serde_json::to_value(RelayCall::ScreenReaderTurn {
        version: RELAY_VERSION,
    })
    .unwrap();
    assert_eq!(
        body,
        serde_json::json!({"screen_reader_turn": {"version": RELAY_VERSION}})
    );
    assert!(serde_json::from_value::<RelayCall>(
        serde_json::json!({"screen_reader_turn": {"version": 1, "extra": true}})
    )
    .is_err());
}

/// at-spi2-core's registry refuses an event in any other shape.
#[test]
fn the_key_goes_out_in_the_format_the_registry_reads() {
    let message = key_message(&ReportedKey {
        pressed: true,
        keysym: 0x41,
        keycode: 38,
        modifiers: 1,
        timestamp_millis: 1234,
        text: "A".to_owned(),
        is_text: true,
    });
    let [Value::Struct(members)] = message.body.as_slice() else {
        panic!("the event is the call's one argument: {message:?}");
    };
    let signature = members.iter().map(Value::signature).collect::<String>();
    assert_eq!(format!("({signature})"), "(uiiiisb)");
    assert_eq!(
        members,
        &[
            Value::Uint32(0),
            Value::Int32(0x41),
            Value::Int32(38),
            Value::Int32(1),
            Value::Int32(1234),
            Value::Str("A".to_owned()),
            Value::Bool(true),
        ]
    );
}
