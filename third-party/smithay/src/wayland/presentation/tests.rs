use super::*;
use crate::wayland::test_support::Fixture;
use wayland_server::protocol::wl_subcompositor::WlSubcompositor;

fn feedback(f: &mut Fixture, manager: u32, surface: u32) -> u32 {
    let id = f.new_id();
    f.request(manager, 1, &[surface, id]);
    id
}
fn current(surface: &wl_surface::WlSurface) -> usize {
    with_states(surface, |states| {
        states
            .cached_state
            .get::<PresentationFeedbackCachedState>()
            .current()
            .callbacks
            .len()
    })
}
#[test]
fn a_real_commit_without_feedback_discards_the_superseded_request_once() {
    let mut f = Fixture::new();
    let _global = PresentationState::new::<crate::wayland::test_support::State>(&f.handle(), 1);
    let manager = f
        .bind_global::<wp_presentation::WpPresentation>(2)
        .id()
        .protocol_id();
    let surface = f.surface();
    let sid = surface.id().protocol_id();
    let a = feedback(&mut f, manager, sid);
    f.request(sid, 6, &[]);
    assert_eq!(current(&surface), 1);
    f.request(sid, 6, &[]);
    assert_eq!(current(&surface), 0);
    f.request(sid, 6, &[]);
    assert_eq!(
        f.events()
            .iter()
            .filter(|e| e.object == a && e.opcode == 2)
            .count(),
        1
    );
}
#[test]
fn synchronized_real_commits_supersede_but_parent_commits_preserve_pending_and_cached_feedback() {
    let mut f = Fixture::new();
    let _global = PresentationState::new::<crate::wayland::test_support::State>(&f.handle(), 1);
    let manager = f
        .bind_global::<wp_presentation::WpPresentation>(2)
        .id()
        .protocol_id();
    let sub = f.bind_global::<WlSubcompositor>(1);
    let parent = f.surface();
    let child = f.surface();
    let pid = parent.id().protocol_id();
    let cid = child.id().protocol_id();
    let role = f.new_id();
    f.request(sub.id().protocol_id(), 1, &[role, cid, pid]);
    let a = feedback(&mut f, manager, cid);
    f.request(pid, 6, &[]); // pending requests need the child's own commit
    assert_eq!(current(&child), 0);
    f.request(cid, 6, &[]);
    f.request(pid, 6, &[]);
    assert_eq!(current(&child), 1);
    for _ in 0..3 {
        f.request(pid, 6, &[]);
    }
    assert_eq!(current(&child), 1);
    assert!(f.events().iter().all(|e| e.object != a));
    let b = feedback(&mut f, manager, cid);
    f.request(cid, 6, &[]);
    f.request(cid, 6, &[]); // supersedes B while still cached
    f.request(pid, 6, &[]);
    assert_eq!(current(&child), 0);
    let events = f.events();
    for id in [a, b] {
        assert_eq!(
            events.iter().filter(|e| e.object == id && e.opcode == 2).count(),
            1
        );
    }
}
