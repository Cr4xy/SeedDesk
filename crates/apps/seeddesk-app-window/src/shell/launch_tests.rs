use super::*;

#[test]
fn a_declined_launch_notifies_and_exits_successfully() {
    let mut posted = Vec::new();
    let code = finish_status(
        "fixture",
        Err(Declined::new("Fixture", "Already open.").into()),
        |app, note| {
            posted.push((app.to_owned(), note));
            Ok(())
        },
    );
    assert_eq!(code, 0);
    assert_eq!(
        posted,
        [(
            "Fixture".into(),
            crate::notifications::Notification::new("Fixture", "Already open.")
        )]
    );
}

#[test]
fn notification_failure_does_not_turn_a_declined_launch_into_a_crash() {
    assert_eq!(
        finish_status(
            "fixture",
            Err(Declined::new("Fixture", "Already open.").into()),
            |_, _| Err("unavailable".into())
        ),
        0
    );
    assert_eq!(
        finish_status("fixture", Err("unexpected failure".into()), |_, _| panic!(
            "unexpected errors must not use a refusal notification"
        )),
        1
    );
}
