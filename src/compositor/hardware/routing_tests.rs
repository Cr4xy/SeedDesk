use super::*;

fn source(keys: &[u32]) -> VirtualSource {
    VirtualSource {
        lease: KeyInputLease {
            target: KeyInputTarget::Generation,
            epoch: 1,
            keyboard_epoch: 1,
        },
        origin: VirtualKeyOrigin::Local,
        delivery: None,
        keys: keys.iter().map(|code| Keycode::new(*code + 8)).collect(),
    }
}

#[test]
fn a_physical_modifier_remains_held_when_each_synthetic_source_ends() {
    let mut routing = InputRouting::default();
    let shift = Keycode::new(50);
    assert!(routing.physical_transition(shift, KeyState::Pressed));
    routing.sources.insert(1, source(&[42]));
    routing.sources.insert(2, source(&[42]));
    routing.sources.remove(&1);
    assert!(routing.physical.contains(&shift));
    assert!(routing.virtual_holds(shift));
    routing.sources.remove(&2);
    assert!(routing.physical.contains(&shift));
    assert!(!routing.virtual_holds(shift));
    assert!(routing.physical_transition(shift, KeyState::Released));
}

#[test]
fn a_physical_transition_shared_with_a_virtual_hold_is_not_sent_twice() {
    let mut routing = InputRouting::default();
    let shift = Keycode::new(50);
    routing.sources.insert(1, source(&[42]));
    assert!(!routing.physical_transition(shift, KeyState::Pressed));
    assert!(!routing.physical_transition(shift, KeyState::Released));
    assert!(routing.virtual_holds(shift));
    assert!(!routing.physical.contains(&shift));
}
