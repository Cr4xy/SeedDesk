use super::*;

#[test]
fn email_publication_fence_boundaries_rollbacks_outcomes_and_preferences() {
    let retired = Fence::default();
    assert!(
        retired.claim_rollback() && retired.begin().is_none() && retired.take_response() == Some(2)
    );

    let fence = Fence::default();
    fence.close();
    assert!(
        fence.closed()
            && fence.begin().is_none()
            && fence.claim_rollback()
            && fence.take_response().is_none()
    );

    for result in [Result::Acknowledged, Result::Unconfirmed] {
        let fence = Fence::default();
        let worker = fence.clone();
        let ticket = worker.begin().unwrap();
        assert!(fence.begin().is_none() && !fence.claim_rollback());
        fence.close();
        ticket.finish(result);
        assert!(
            !worker.claim_rollback() && fence.take_response().is_none() && worker.begin().is_none()
        );
        drop(fence);
        assert!(!worker.claim_rollback());
    }

    let fence = Fence::default();
    let ticket = fence.begin().unwrap();
    assert_eq!(fence.take_response(), None);
    drop(ticket);
    assert!(
        !fence.claim_rollback()
            && fence.take_response() == Some(2)
            && fence.take_response().is_none()
            && fence.begin().is_none()
    );

    let fence = Fence::default();
    let ticket = fence.begin().unwrap();
    fence.close();
    ticket.finish(Result::RefusedBeforeDelivery);
    assert!(fence.claim_rollback() && fence.take_response().is_none() && fence.begin().is_none());

    for (end, expected) in [
        (PreparationEnd::Failed, 2),
        (PreparationEnd::UserCancelled, 1),
    ] {
        let fence = Fence::default();
        assert!(fence.finish_preparation(end) && !fence.finish_preparation(end));
        assert!(fence.begin().is_none() && fence.claim_rollback());
        assert_eq!(
            (fence.take_response(), fence.take_response()),
            (Some(expected), None)
        );
    }
    let fence = Fence::default();
    let ticket = fence.begin().unwrap();
    assert!(!fence.finish_preparation(PreparationEnd::Failed));
    ticket.finish(Result::Acknowledged);
    assert_eq!(
        (fence.take_response(), fence.take_response()),
        (Some(0), None)
    );
    fence.close();
    assert!(!fence.claim_rollback());

    let fence = Fence::default();
    assert!(!fence.claim_preference());
    fence.begin().unwrap().finish(Result::Acknowledged);
    assert!(fence.claim_preference());
    fence.close();
    assert!(!fence.claim_preference() && fence.take_response().is_none());

    let fence = Fence::default();
    fence.begin().unwrap().finish(Result::Acknowledged);
    fence.close();
    assert!(!fence.claim_preference());

    let fence = Fence::default();
    fence.begin().unwrap().cancel_before_delivery();
    assert_eq!(fence.take_response(), Some(1));
    assert!(fence.claim_rollback() && !fence.claim_preference());
}
