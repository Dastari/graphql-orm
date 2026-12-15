//! A parked approved run whose workers stop before they use the approval
//! (#1592).

use super::record::AiProviderSessionBindingRecord;
use super::tests_support::{
    let_approval_claim_lapse, parked_wait_fixture, persist_approval_wait_graph,
};
use crate::AiProviderSessionService as _;
use crate::persistence::{AiApprovalRecord, AiRunRecord, AiRunStepRecord, AiToolCallRecord};

/// The wait is offered again until the retries of the run are used up. Then the
/// run ends as failed, and its provider session is released.
#[tokio::test]
#[cfg_attr(
    not(feature = "sqlite"),
    ignore = "uses test-owned disposable database"
)]
async fn database_parity_a_parked_approval_that_no_worker_uses_ends_its_run() {
    let fixture = parked_wait_fixture().await;
    let parked = fixture
        .service
        .park_for_wait(&fixture.lease, fixture.request.clone())
        .await
        .unwrap();
    let call_id = persist_approval_wait_graph(&fixture, &parked).await;
    // The claims of this test take longer than the approval lasts. The
    // confirmation copies its expiry to the parked session.
    AiApprovalRecord::update_by_id(
        &fixture.database,
        &fixture.approval_id.0,
        crate::persistence::UpdateAiApprovalRecordInput {
            expires_at: Some(4_102_444_800),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    fixture.service.confirm_parked_wait(&parked).await.unwrap();
    let source_generation = fixture.lease.lease_generation();
    for lapsed in 1..=2 {
        let report = let_approval_claim_lapse(&fixture).await;
        assert_eq!(report.requeued, 1, "{report:?}");
        let run = AiRunRecord::find_by_id(&fixture.database, &fixture.lease.run_id().0)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(run.state, "waiting_approval");
        assert_eq!(run.error_code.as_deref(), Some("approval_wait_parked"));
        assert_eq!(run.retry_count, lapsed);
        assert_eq!(run.lease_generation, source_generation + lapsed);
        assert!(run.attempt_id.is_none() && run.lease_owner.is_none());
        assert!(run.lease_expires_at.is_none() && run.lease_heartbeat_at.is_none());
        let call = AiToolCallRecord::find_by_id(&fixture.database, &call_id)
            .await
            .unwrap()
            .unwrap();
        let step = AiRunStepRecord::find_by_id(&fixture.database, &call_id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(call.lease_generation, source_generation);
        assert_eq!(step.lease_generation, source_generation);
        // A wait that is offered again keeps its provider session.
        assert!(
            fixture
                .service
                .claim_cleanup("early-cleaner")
                .await
                .unwrap()
                .is_none()
        );
    }
    let report = let_approval_claim_lapse(&fixture).await;
    assert_eq!((report.requeued, report.failed), (0, 1), "{report:?}");
    let run = AiRunRecord::find_by_id(&fixture.database, &fixture.lease.run_id().0)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(run.state, "failed");
    assert_eq!(
        run.error_code.as_deref(),
        Some("approval_claim_retry_exhausted")
    );
    let approval = AiApprovalRecord::find_by_id(&fixture.database, &fixture.approval_id.0)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(approval.state, "expired");
    assert_eq!(approval.consumed_uses, 0);
    let binding =
        AiProviderSessionBindingRecord::find_by_id(&fixture.database, &fixture.binding_id)
            .await
            .unwrap()
            .unwrap();
    assert_eq!(binding.state, "cleanup_required");
}
