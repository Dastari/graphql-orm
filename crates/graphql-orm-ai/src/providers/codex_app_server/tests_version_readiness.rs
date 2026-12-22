//! Version readiness, launch refusal and dispatch classification tests.

use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use async_trait::async_trait;

use super::super::{
    AiCodexAppServerSupportedVersions, AiCodexAppServerVersionObservation,
    AiCodexAppServerVersionReadiness,
};
use super::provider::codex_dispatch_outcome;
use super::tests::{
    Counters, FakeFactory, binding, capability_session_binding, dynamic_registration,
    initialized_protocol_actor, pool, registration,
};
use super::{
    AiCodexAppServerLaunchedProcess, AiCodexAppServerRegistration, AiCodexAppServerRunLimits,
    AiCodexAppServerRunPool, AiCodexAppServerRunProcessFactory,
};
use crate::providers::admission::AdmissionRefusal;
use crate::{
    AiProviderDispatchOutcome, AiProviderLaunchRefusal, ModelReasoningEffort, ProviderError,
};

#[tokio::test]
async fn declared_versions_refuse_legacy_launch_before_thread_creation() {
    let counters = Arc::new(Counters::new());
    let pool = pool(counters.clone(), 1, 2);
    let registration = Arc::new(
        (*registration("1.0.0"))
            .clone()
            .with_supported_versions(AiCodexAppServerSupportedVersions::exact(["1.0.0"]).unwrap()),
    );
    assert_eq!(
        pool.check_version_readiness(&registration).await,
        AiCodexAppServerVersionReadiness::Missing
    );
    assert!(pool.entry(binding(), registration).await.is_err());
    assert_eq!(counters.created_threads.load(Ordering::SeqCst), 0);
    assert_eq!(counters.kills.load(Ordering::SeqCst), 1);
    assert_eq!(pool.inner.admission.available_permits(), 1);
}

struct VersionFactory {
    counters: Arc<Counters>,
    startup: AiCodexAppServerVersionObservation,
    launch: AiCodexAppServerVersionObservation,
    stall: bool,
}

#[async_trait]
impl AiCodexAppServerRunProcessFactory for VersionFactory {
    async fn observe_version(
        &self,
        _: &AiCodexAppServerRegistration,
    ) -> AiCodexAppServerVersionObservation {
        if self.stall {
            std::future::pending::<()>().await;
        }
        self.startup.clone()
    }
    async fn launch(
        &self,
        registration: Arc<AiCodexAppServerRegistration>,
    ) -> Result<AiCodexAppServerLaunchedProcess, ProviderError> {
        Ok(FakeFactory {
            counters: self.counters.clone(),
        }
        .launch(registration)
        .await?
        .with_version_observation(self.launch.clone()))
    }
}

fn version_pool(
    counters: Arc<Counters>,
    startup: AiCodexAppServerVersionObservation,
    launch: AiCodexAppServerVersionObservation,
    stall: bool,
) -> AiCodexAppServerRunPool {
    let limits = AiCodexAppServerRunLimits::new(
        1,
        2,
        Duration::from_millis(20),
        Duration::from_secs(1),
        Duration::from_secs(1),
        Duration::from_secs(1),
    )
    .unwrap();
    AiCodexAppServerRunPool::new(
        Arc::new(VersionFactory {
            counters,
            startup,
            launch,
            stall,
        }),
        limits,
    )
}

fn declared_registration() -> Arc<AiCodexAppServerRegistration> {
    Arc::new((*registration("1.0.0")).clone().with_supported_versions(
        AiCodexAppServerSupportedVersions::exact(["1.0.0", "1.0.1"]).unwrap(),
    ))
}

fn version_observation(version: &str, digest: char) -> AiCodexAppServerVersionObservation {
    AiCodexAppServerVersionObservation::from_version_output(
        format!("codex-cli {version}\n").as_bytes(),
        true,
        &digest.to_string().repeat(64),
    )
}

#[tokio::test]
async fn version_readiness_rechecks_launch_and_preserves_cleanup() {
    use AiCodexAppServerVersionReadiness as R;
    let registration = declared_registration();
    for (observation, expected) in [
        (version_observation("1.0.0", 'a'), R::Supported),
        (version_observation("1.0.1", 'a'), R::IdentityMismatch),
        (version_observation("1.0.0", 'b'), R::IdentityMismatch),
        (version_observation("1.0.2", 'a'), R::Unsupported),
        (AiCodexAppServerVersionObservation::missing(), R::Missing),
        (
            AiCodexAppServerVersionObservation::probe_failed(),
            R::ProbeFailed,
        ),
        (version_observation("garbage", 'a'), R::Unparseable),
    ] {
        let counters = Arc::new(Counters::new());
        let pool = version_pool(
            counters.clone(),
            version_observation("1.0.0", 'a'),
            observation.clone(),
            false,
        );
        assert_eq!(
            pool.check_version_readiness(&registration).await,
            R::Supported
        );
        let result = pool.entry(binding(), registration.clone()).await;
        if expected == R::Supported {
            assert!(result.is_ok());
            drop(result);
            pool.inner.entries.lock().await.clear();
        } else {
            let Err(error) = result else {
                panic!("launch admitted incompatible image")
            };
            assert!(
                matches!(codex_dispatch_outcome(Err(error.into())), AiProviderDispatchOutcome::RejectedBeforeDispatch(ProviderError::LaunchRefused(r)) if Some(r) == expected.launch_refusal())
            );
        }
        assert_eq!(counters.kills.load(Ordering::SeqCst), 1);
        assert_eq!(counters.created_threads.load(Ordering::SeqCst), 0);
        assert_eq!(counters.turns.load(Ordering::SeqCst), 0);
        assert_eq!(pool.inner.admission.available_permits(), 1);
        // Check startup independently: no process launch or turn is needed.
        let pool = version_pool(counters.clone(), observation.clone(), observation, false);
        assert_eq!(pool.check_version_readiness(&registration).await, expected);
        let launches = counters.launches.load(Ordering::SeqCst);
        let cursor = crate::AiProviderSessionCursor::new(
            "codex.app_server.thread.v2",
            "thread-retained-test",
        )
        .unwrap();
        pool.delete_or_confirm_detached_thread_absent(registration.clone(), &cursor)
            .await
            .unwrap();
        assert_eq!(counters.launches.load(Ordering::SeqCst), launches + 2);
        assert_eq!(counters.deleted_threads.load(Ordering::SeqCst), 1);
        assert_eq!(counters.absence_confirmations.load(Ordering::SeqCst), 1);
        assert_eq!(counters.turns.load(Ordering::SeqCst), 0);
        assert_eq!(pool.check_version_readiness(&registration).await, expected);
        counters.absence_confirmed.store(false, Ordering::SeqCst);
        assert!(
            pool.delete_or_confirm_detached_thread_absent(registration.clone(), &cursor)
                .await
                .is_err()
        );
    }
}

#[tokio::test]
async fn unsupported_registered_image_can_still_delete_old_retained_resources() {
    let counters = Arc::new(Counters::new());
    let registration = Arc::new(
        (*registration("1.0.0"))
            .clone()
            .with_supported_versions(AiCodexAppServerSupportedVersions::exact(["1.0.1"]).unwrap()),
    );
    let pool = version_pool(
        counters.clone(),
        version_observation("1.0.0", 'a'),
        version_observation("1.0.0", 'a'),
        false,
    );
    assert_eq!(
        pool.check_version_readiness(&registration).await,
        AiCodexAppServerVersionReadiness::Unsupported
    );
    assert!(matches!(
        pool.entry(binding(), registration.clone()).await,
        Err(ProviderError::LaunchRefused(
            AiProviderLaunchRefusal::VersionUnsupported
        ))
    ));
    let cursor =
        crate::AiProviderSessionCursor::new("codex.app_server.thread.v2", "thread-retained-test")
            .unwrap();
    pool.delete_or_confirm_detached_thread_absent(registration.clone(), &cursor)
        .await
        .unwrap();
    assert_eq!(counters.deleted_threads.load(Ordering::SeqCst), 1);
    assert_eq!(counters.absence_confirmations.load(Ordering::SeqCst), 1);
    assert_eq!(counters.turns.load(Ordering::SeqCst), 0);
    assert_eq!(counters.created_threads.load(Ordering::SeqCst), 0);
    assert_eq!(
        pool.check_version_readiness(&registration).await,
        AiCodexAppServerVersionReadiness::Unsupported
    );
    assert_eq!(pool.inner.admission.available_permits(), 1);
}

#[tokio::test]
async fn version_readiness_timeout_and_undeclared_skip() {
    use AiCodexAppServerVersionReadiness as R;
    let counters = Arc::new(Counters::new());
    let pool = version_pool(
        counters.clone(),
        AiCodexAppServerVersionObservation::missing(),
        AiCodexAppServerVersionObservation::missing(),
        true,
    );
    assert_eq!(
        pool.check_version_readiness(&registration("1.0.0")).await,
        R::NotDeclared
    );
    assert_eq!(
        pool.check_version_readiness(&declared_registration()).await,
        R::ProbeFailed
    );
    assert_eq!(counters.launches.load(Ordering::SeqCst), 0);
}

struct UnavailableVersionFactory {
    stall: bool,
}

#[async_trait]
impl AiCodexAppServerRunProcessFactory for UnavailableVersionFactory {
    async fn launch(
        &self,
        _: Arc<AiCodexAppServerRegistration>,
    ) -> Result<AiCodexAppServerLaunchedProcess, ProviderError> {
        if self.stall {
            std::future::pending::<()>().await;
        }
        Err(ProviderError::Unavailable)
    }
}

#[tokio::test]
async fn declared_version_launch_failure_and_timeout_are_pre_transport() {
    for stall in [false, true] {
        let limits = AiCodexAppServerRunLimits::new(
            1,
            2,
            Duration::from_millis(20),
            Duration::from_secs(1),
            Duration::from_secs(1),
            Duration::from_secs(1),
        )
        .unwrap();
        let pool =
            AiCodexAppServerRunPool::new(Arc::new(UnavailableVersionFactory { stall }), limits);
        let Err(error) = pool.entry(binding(), declared_registration()).await else {
            panic!("missing launch admitted")
        };
        assert!(matches!(
            codex_dispatch_outcome(Err(error.into())),
            AiProviderDispatchOutcome::RejectedBeforeDispatch(ProviderError::LaunchRefused(
                AiProviderLaunchRefusal::ProbeFailed
            ))
        ));
        assert_eq!(pool.inner.admission.available_permits(), 1);
        assert!(matches!(
            pool.entry(binding(), registration("1.0.0")).await,
            Err(ProviderError::Unavailable)
        ));
    }
}

#[test]
fn supported_versions_are_identity_bound_and_order_independent() {
    let original = registration("1.0.0");
    let a = (*original).clone().with_supported_versions(
        AiCodexAppServerSupportedVersions::exact(["1.0.0", "1.0.1"]).unwrap(),
    );
    let b = (*original).clone().with_supported_versions(
        AiCodexAppServerSupportedVersions::exact(["1.0.1", "1.0.0"]).unwrap(),
    );
    assert_eq!(a.identity(), b.identity());
    assert_ne!(a.identity(), original.identity());
    let base = dynamic_registration("1.0.0");
    let binding = capability_session_binding(&base, ModelReasoningEffort::Unspecified);
    let admitted = (*base)
        .clone()
        .with_capability_session_binding(binding.clone())
        .unwrap();
    let declared = admitted
        .with_supported_versions(AiCodexAppServerSupportedVersions::exact(["1.0.0"]).unwrap());
    assert!(!declared.admits_provider_session_fingerprint(binding.fingerprint()));
    assert!(declared.with_capability_session_binding(binding).is_err());
}

#[test]
fn supported_version_does_not_relax_protocol_validation() {
    let registration = declared_registration();
    assert!(
        registration
            .version_readiness(&version_observation("1.0.0", 'a'))
            .is_ready()
    );
    let mut actor = initialized_protocol_actor();
    assert!(
        actor
            .accept(br#"{"method":"unknown/future/request","params":{}}"#)
            .is_err()
    );
}

#[test]
fn dispatch_classifier_proves_only_typed_pre_turn_rejections() {
    assert!(matches!(
        codex_dispatch_outcome(Err(ProviderError::RetainedTurnRejected(
            crate::AiProviderRetainedTurnRejection::ResumeLifecycle,
        )
        .into())),
        AiProviderDispatchOutcome::RejectedBeforeDispatch(ProviderError::RetainedTurnRejected(
            crate::AiProviderRetainedTurnRejection::ResumeLifecycle
        ))
    ));
    assert!(matches!(
        codex_dispatch_outcome(Err(ProviderError::NewlyBoundTurnRejected(
            crate::AiProviderBoundTurnRejection::ActivationUnavailable,
        )
        .into())),
        AiProviderDispatchOutcome::RejectedBeforeDispatch(ProviderError::NewlyBoundTurnRejected(
            crate::AiProviderBoundTurnRejection::ActivationUnavailable
        ))
    ));
    assert!(matches!(
        codex_dispatch_outcome(Err(ProviderError::Rejected.into())),
        AiProviderDispatchOutcome::FailedAfterPossibleDispatch(ProviderError::Rejected)
    ));
    // Only the pool's own admission check may state that a stored thread is
    // unused. The same error from a host's process is an uncertain turn.
    let unused = crate::AiProviderUnusedSessionReason::AtCapacity;
    assert!(matches!(
        codex_dispatch_outcome(Err(AdmissionRefusal::SessionUnused(unused))),
        AiProviderDispatchOutcome::RejectedBeforeDispatch(ProviderError::RetainedSessionUnused(
            crate::AiProviderUnusedSessionReason::AtCapacity
        ))
    ));
    assert!(matches!(
        codex_dispatch_outcome(Err(ProviderError::RetainedSessionUnused(unused).into())),
        AiProviderDispatchOutcome::FailedAfterPossibleDispatch(ProviderError::RateLimited)
    ));
}
