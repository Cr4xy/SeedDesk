use super::*;
#[test]
fn process_names_with_spaces_and_parentheses_do_not_shift_identity_fields() {
    let text = "7 (a name ) with spaces) T 3 9 2 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 1234";
    assert_eq!(
        facts(text).unwrap(),
        Facts {
            parent: 3,
            group: 9,
            session: 2,
            birth: 1234,
            state: b'T'
        }
    );
    assert!(facts(text.rsplit_once(' ').unwrap().0).is_err());
    assert!(facts("7 broken").is_err());
}

#[test]
fn only_live_direct_children_in_other_groups_of_the_original_session_are_jobs() {
    let shell = Facts {
        parent: 1,
        group: 7,
        session: 7,
        birth: 10,
        state: b'S',
    };
    let mut child = Facts {
        parent: 7,
        group: 9,
        session: 7,
        birth: 11,
        state: b'T',
    };
    assert!(eligible_job(&child, &shell, 7));
    child.state = b'R';
    assert!(eligible_job(&child, &shell, 7));
    child.state = b'Z';
    assert!(!eligible_job(&child, &shell, 7));
    child.state = b'S';
    child.session = 9;
    assert!(!eligible_job(&child, &shell, 7));
    child.session = 7;
    child.parent = 1;
    assert!(!eligible_job(&child, &shell, 7));
    child.parent = 7;
    child.group = 7;
    assert!(!eligible_job(&child, &shell, 7));
}

#[test]
fn job_reconfirmation_treats_only_not_found_as_gone() {
    let shell = Facts {
        parent: 1,
        group: 7,
        session: 7,
        birth: 10,
        state: b'S',
    };
    for kind in [
        io::ErrorKind::NotFound,
        io::ErrorKind::PermissionDenied,
        io::ErrorKind::InvalidData,
    ] {
        for failure_at in [1, 2] {
            let mut reads = 0;
            let result = child_jobs(
                "9",
                &shell,
                7,
                |pid| {
                    assert_eq!(pid, 9);
                    reads += 1;
                    if reads == failure_at {
                        Err(io::Error::new(kind, "controlled process-read failure"))
                    } else {
                        Ok(Facts {
                            parent: 7,
                            group: 9,
                            session: 7,
                            birth: 11,
                            state: b'T',
                        })
                    }
                },
                |_| "stopped job".into(),
            );
            if kind == io::ErrorKind::NotFound {
                assert!(result.unwrap().is_empty());
            } else {
                assert_eq!(result.unwrap_err().kind(), kind);
            }
            assert_eq!(reads, failure_at);
        }
    }
}
