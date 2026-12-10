//! Provider-profile endpoint identity and credential authority tests.

use std::sync::{Arc, Mutex};

use agql_auth::{
    AccessTokenMetadata, AssuranceMatchMode, AuthPrincipal, AuthUser, FixedClock, MfaAcceptance,
    RecentMfaPolicy, SessionAssurance, SessionContext,
};
use async_trait::async_trait;
use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
use graphql_orm::graphql::orm::{
    ApplyOptions, ConditionalUpdateOutcome, OrmSchemaModule, TransactionMode,
};
use graphql_orm::prelude::{Database, SqliteBackend};
use secrecy::SecretString;
use time::Duration;
use uuid::Uuid;

use super::{AiProviderProfileEndpointIssue, OrmAiConfigurationService, update_reason_code};
use crate::AiOrmBackend;
use crate::orm_support::map_orm;
use crate::persistence::{
    AiAuditEventRecord, AiProviderProfileRecord, AiProviderProfileRecordWhereInput,
    UpdateAiProviderProfileRecordInput,
};
use crate::{
    AiConfigurationAccessPolicy, AiConfigurationAction, AiConfigurationService, AiError,
    AiOpenAiCompatibleProfileInput, AiProviderEndpointPathError, AiProviderEndpointPolicy,
    AiProviderKindInput, AiProviderProfileView, AiScope, AiScopeInput, AiSecretStore,
    RemoveAiProviderCredentialInput, SecretRef, UpsertAiProviderProfileInput,
};

const TENANT: &str = "tenant-profiles";
const ORIGINAL_ENDPOINT: &str = "https://provider.example/v1";
const OTHER_ENDPOINT: &str = "https://other-provider.example/v1";

/// Grants exactly the listed actions and records every evaluated action.
struct GrantedActions {
    granted: Vec<AiConfigurationAction>,
    evaluated: Mutex<Vec<AiConfigurationAction>>,
}

impl GrantedActions {
    fn new(granted: &[AiConfigurationAction]) -> Arc<Self> {
        Arc::new(Self {
            granted: granted.to_vec(),
            evaluated: Mutex::new(Vec::new()),
        })
    }

    fn evaluated(&self) -> Vec<AiConfigurationAction> {
        self.evaluated
            .lock()
            .expect("evaluated actions lock should not be poisoned")
            .clone()
    }
}

#[async_trait]
impl AiConfigurationAccessPolicy for GrantedActions {
    async fn can_configure(
        &self,
        _principal: &AuthPrincipal,
        _scope: &AiScope,
        action: AiConfigurationAction,
    ) -> bool {
        self.evaluated
            .lock()
            .expect("evaluated actions lock should not be poisoned")
            .push(action);
        self.granted.contains(&action)
    }
}

struct AllowEndpoints;

impl AiProviderEndpointPolicy for AllowEndpoints {
    fn authorize_endpoint(&self, _provider_kind: AiProviderKindInput, _url: &str) -> bool {
        true
    }
}

#[derive(Default)]
struct CountingSecretStore {
    next: Mutex<u32>,
    fail_delete: std::sync::atomic::AtomicBool,
    deleted: Mutex<Vec<String>>,
}

#[async_trait]
impl AiSecretStore for CountingSecretStore {
    async fn resolve(&self, _reference: &SecretRef) -> Result<SecretString, crate::SecretError> {
        Err(crate::SecretError::Unavailable)
    }

    async fn put(
        &self,
        _reference: Option<&SecretRef>,
        _value: SecretString,
    ) -> Result<SecretRef, crate::SecretError> {
        let mut next = self
            .next
            .lock()
            .expect("secret counter lock should not be poisoned");
        *next += 1;
        SecretRef::parse(format!("test/profile-key-{next}"))
            .map_err(|_| crate::SecretError::Unavailable)
    }

    async fn delete(&self, reference: &SecretRef) -> Result<(), crate::SecretError> {
        if self.fail_delete.load(std::sync::atomic::Ordering::SeqCst) {
            return Err(crate::SecretError::Unavailable);
        }
        self.deleted
            .lock()
            .unwrap()
            .push(reference.as_str().to_owned());
        Ok(())
    }
}

fn now() -> time::OffsetDateTime {
    time::OffsetDateTime::from_unix_timestamp(1_800_000_000)
        .expect("fixed test timestamp should be valid")
}

fn scope_input() -> AiScopeInput {
    AiScopeInput {
        kind: "tenant".to_owned(),
        id: TENANT.to_owned(),
        tenant_id: Some(TENANT.to_owned()),
    }
}

fn principal() -> AuthPrincipal {
    let now = now();
    let assurance = SessionAssurance::new(
        now,
        ["otp", "pwd"],
        Some("urn:test:loa:2".to_owned()),
        Some("test".to_owned()),
        MfaAcceptance::Satisfied,
    )
    .expect("test assurance should validate");
    AuthPrincipal::from(
        AuthUser::new("profile-admin".to_owned(), Uuid::new_v4())
            .with_roles(vec!["admin".to_owned()])
            .with_session(SessionContext::default().with_assurance(assurance))
            .with_token_claims(AccessTokenMetadata {
                expires_at: Some(time::OffsetDateTime::from_unix_timestamp(4_102_444_800).unwrap()),
                auth_time: Some(now.unix_timestamp()),
                amr: Some(vec!["otp".to_owned(), "pwd".to_owned()]),
                acr: Some("urn:test:loa:2".to_owned()),
                tenant_id: Some(TENANT.to_owned()),
                ..AccessTokenMetadata::default()
            }),
    )
}

async fn database() -> Database<SqliteBackend> {
    let database = Database::<SqliteBackend>::connect_sqlite("sqlite::memory:")
        .await
        .expect("in-memory SQLite should open");
    let module = crate::AiSchemaModule;
    let plan = database
        .schema()
        .plan_migration_to_entities(
            "ai-provider-profile-test-v1",
            "AI provider profile test",
            module.entities(),
        )
        .await
        .expect("AI schema migration should plan");
    database
        .schema()
        .apply_migration(&plan, ApplyOptions::default())
        .await
        .expect("AI schema migration should apply");
    crate::orm_runtime_recovery::open_test_epoch(&database).await;
    database
}

fn service(
    database: &Database<SqliteBackend>,
    access_policy: Arc<dyn AiConfigurationAccessPolicy>,
) -> OrmAiConfigurationService {
    OrmAiConfigurationService::new(
        database.clone(),
        access_policy,
        Arc::new(AllowEndpoints),
        RecentMfaPolicy {
            maximum_age: Duration::minutes(5),
            clock_skew: Duration::seconds(30),
            allowed_amr: vec!["otp".to_owned()],
            allowed_acr: vec!["urn:test:loa:2".to_owned()],
            required_amr: Vec::new(),
            required_context: None,
            match_mode: AssuranceMatchMode::All,
        },
        Arc::new(FixedClock::new(now())),
        Arc::new(CountingSecretStore::default()),
    )
}

fn compatible_contract() -> AiOpenAiCompatibleProfileInput {
    AiOpenAiCompatibleProfileInput {
        retention: "zero-retention".to_owned(),
        custom_tools: false,
        parallel_tool_calls: false,
        structured_output: false,
        provider_retained_continuation: false,
    }
}

fn input(
    id: Option<Uuid>,
    expected_version: Option<i64>,
    provider_kind: AiProviderKindInput,
    base_url: Option<&str>,
) -> UpsertAiProviderProfileInput {
    let compatible = matches!(
        provider_kind,
        AiProviderKindInput::OpenAiCompatible | AiProviderKindInput::ChatCompletions
    );
    UpsertAiProviderProfileInput {
        id,
        scope: scope_input(),
        provider_kind,
        display_name: "Primary provider".to_owned(),
        base_url: base_url.map(str::to_owned),
        openai_compatible: compatible.then(compatible_contract),
        enabled: true,
        expected_version,
    }
}

/// Creates a profile and attaches a credential with full authority.
async fn credentialed_profile(
    database: &Database<SqliteBackend>,
    provider_kind: AiProviderKindInput,
    base_url: Option<&str>,
) -> AiProviderProfileView {
    let administrator = service(
        database,
        GrantedActions::new(&[
            AiConfigurationAction::ManageProviderProfiles,
            AiConfigurationAction::ManageProviderCredentials,
        ]),
    );
    let created = administrator
        .upsert_provider_profile(&principal(), input(None, None, provider_kind, base_url))
        .await
        .expect("profile creation should succeed");
    let credentialed = administrator
        .set_provider_credential(
            &principal(),
            created.id,
            SecretString::from("provider-api-key".to_owned()),
            created.row_version,
        )
        .await
        .expect("credential attachment should succeed");
    assert!(credentialed.credential_configured);
    credentialed
}

async fn stored(database: &Database<SqliteBackend>, id: Uuid) -> AiProviderProfileRecord {
    AiProviderProfileRecord::find_by_id(database, &id)
        .await
        .expect("profile lookup should succeed")
        .expect("profile should exist")
}

async fn audit_reasons(database: &Database<SqliteBackend>, id: Uuid) -> Vec<String> {
    let reference = id.to_string();
    let mut events = database
        .transaction(TransactionMode::Default, move |tx| {
            Box::pin(async move {
                tx.query::<AiAuditEventRecord>()
                    .fetch_all()
                    .await
                    .map_err(OrmPublicError::from)
            })
        })
        .await
        .expect("audit query should succeed");
    events.retain(|record| record.resource_reference == reference);
    let mut reasons: Vec<String> = events
        .into_iter()
        .map(|record| record.reason_code)
        .collect();
    reasons.sort();
    reasons
}

fn profiles_only() -> Arc<GrantedActions> {
    GrantedActions::new(&[AiConfigurationAction::ManageProviderProfiles])
}

#[tokio::test]
async fn profile_authority_alone_cannot_move_a_credentialed_endpoint() {
    let database = database().await;
    let profile = credentialed_profile(
        &database,
        AiProviderKindInput::OpenAiCompatible,
        Some(ORIGINAL_ENDPOINT),
    )
    .await;
    let before = stored(&database, profile.id).await;
    let audits_before = audit_reasons(&database, profile.id).await;

    let policy = profiles_only();
    let result = service(&database, policy.clone())
        .upsert_provider_profile(
            &principal(),
            input(
                Some(profile.id),
                Some(profile.row_version),
                AiProviderKindInput::OpenAiCompatible,
                Some(OTHER_ENDPOINT),
            ),
        )
        .await;

    assert!(matches!(result, Err(AiError::Forbidden)), "{result:?}");
    assert!(
        policy
            .evaluated()
            .contains(&AiConfigurationAction::ManageProviderCredentials),
        "the host must be asked for credential authority"
    );
    assert_eq!(stored(&database, profile.id).await, before);
    assert_eq!(audit_reasons(&database, profile.id).await, audits_before);

    // Spellings that survive normalization as a different URL are moves too.
    for spelling in [
        "https://provider.example/v1/",
        "https://provider.example/%761",
    ] {
        let result = service(&database, profiles_only())
            .upsert_provider_profile(
                &principal(),
                input(
                    Some(profile.id),
                    Some(profile.row_version),
                    AiProviderKindInput::OpenAiCompatible,
                    Some(spelling),
                ),
            )
            .await;
        assert!(
            matches!(result, Err(AiError::Forbidden)),
            "{spelling}: {result:?}"
        );
    }
    assert_eq!(stored(&database, profile.id).await, before);
}

#[tokio::test]
async fn profile_authority_alone_cannot_change_a_credentialed_provider_kind() {
    let database = database().await;
    let native = credentialed_profile(&database, AiProviderKindInput::OpenAi, None).await;
    let native_before = stored(&database, native.id).await;
    let compatible = credentialed_profile(
        &database,
        AiProviderKindInput::OpenAiCompatible,
        Some(ORIGINAL_ENDPOINT),
    )
    .await;
    let compatible_before = stored(&database, compatible.id).await;
    let profiles = service(&database, profiles_only());

    // A deployment-fixed native endpoint cannot become a configurable one.
    let native_result = profiles
        .upsert_provider_profile(
            &principal(),
            input(
                Some(native.id),
                Some(native.row_version),
                AiProviderKindInput::OpenAiCompatible,
                Some(OTHER_ENDPOINT),
            ),
        )
        .await;
    assert!(
        matches!(native_result, Err(AiError::Forbidden)),
        "{native_result:?}"
    );
    assert_eq!(stored(&database, native.id).await, native_before);

    // The same URL under another wire protocol is a different destination.
    let kind_result = profiles
        .upsert_provider_profile(
            &principal(),
            input(
                Some(compatible.id),
                Some(compatible.row_version),
                AiProviderKindInput::ChatCompletions,
                Some(ORIGINAL_ENDPOINT),
            ),
        )
        .await;
    assert!(
        matches!(kind_result, Err(AiError::Forbidden)),
        "{kind_result:?}"
    );
    assert_eq!(stored(&database, compatible.id).await, compatible_before);
}

#[tokio::test]
async fn profile_authority_still_edits_a_credentialed_profile_in_place() {
    let database = database().await;
    let profile = credentialed_profile(
        &database,
        AiProviderKindInput::OpenAiCompatible,
        Some(ORIGINAL_ENDPOINT),
    )
    .await;
    let before = stored(&database, profile.id).await;
    let policy = profiles_only();

    let mut update = input(
        Some(profile.id),
        Some(profile.row_version),
        AiProviderKindInput::OpenAiCompatible,
        Some("  HTTPS://Provider.EXAMPLE:443/v1  "),
    );
    update.display_name = "Renamed provider".to_owned();
    update.enabled = false;
    let updated = service(&database, policy.clone())
        .upsert_provider_profile(&principal(), update)
        .await
        .expect("an in-place edit should not need credential authority");

    assert_eq!(updated.display_name, "Renamed provider");
    assert!(!updated.enabled);
    assert!(updated.credential_configured);
    assert_eq!(updated.base_url.as_deref(), Some(ORIGINAL_ENDPOINT));
    assert_eq!(
        stored(&database, profile.id).await.credential_reference,
        before.credential_reference
    );
    assert_eq!(
        policy.evaluated(),
        vec![AiConfigurationAction::ManageProviderProfiles]
    );
}

#[tokio::test]
async fn profile_authority_moves_an_uncredentialed_endpoint() {
    let database = database().await;
    let policy = profiles_only();
    let profiles = service(&database, policy.clone());
    let created = profiles
        .upsert_provider_profile(
            &principal(),
            input(
                None,
                None,
                AiProviderKindInput::OpenAiCompatible,
                Some(ORIGINAL_ENDPOINT),
            ),
        )
        .await
        .expect("profile creation should succeed");
    assert!(!created.credential_configured);

    let moved = profiles
        .upsert_provider_profile(
            &principal(),
            input(
                Some(created.id),
                Some(created.row_version),
                AiProviderKindInput::ChatCompletions,
                Some(OTHER_ENDPOINT),
            ),
        )
        .await
        .expect("an uncredentialed profile can be re-pointed");

    assert_eq!(moved.base_url.as_deref(), Some(OTHER_ENDPOINT));
    assert_eq!(moved.provider_kind, "chat_completions");
    assert!(!moved.credential_configured);
    assert!(
        !policy
            .evaluated()
            .contains(&AiConfigurationAction::ManageProviderCredentials)
    );
}

#[tokio::test]
async fn credential_authority_may_move_a_credentialed_endpoint() {
    let database = database().await;
    let profile = credentialed_profile(
        &database,
        AiProviderKindInput::OpenAiCompatible,
        Some(ORIGINAL_ENDPOINT),
    )
    .await;
    let before = stored(&database, profile.id).await;
    let policy = GrantedActions::new(&[
        AiConfigurationAction::ManageProviderProfiles,
        AiConfigurationAction::ManageProviderCredentials,
    ]);

    let moved = service(&database, policy.clone())
        .upsert_provider_profile(
            &principal(),
            input(
                Some(profile.id),
                Some(profile.row_version),
                AiProviderKindInput::OpenAiCompatible,
                Some(OTHER_ENDPOINT),
            ),
        )
        .await
        .expect("credential authority may re-point a credentialed profile");

    assert_eq!(moved.base_url.as_deref(), Some(OTHER_ENDPOINT));
    assert!(moved.credential_configured);
    assert_eq!(
        stored(&database, profile.id).await.credential_reference,
        before.credential_reference
    );
    assert_eq!(
        policy.evaluated(),
        vec![
            AiConfigurationAction::ManageProviderProfiles,
            AiConfigurationAction::ManageProviderCredentials,
        ]
    );
    assert!(
        audit_reasons(&database, profile.id)
            .await
            .iter()
            .any(|reason| reason == "credentialed_endpoint_changed")
    );
}

#[tokio::test]
async fn stale_version_is_refused_before_credential_authority_is_asked() {
    let database = database().await;
    let profile = credentialed_profile(
        &database,
        AiProviderKindInput::OpenAiCompatible,
        Some(ORIGINAL_ENDPOINT),
    )
    .await;
    let before = stored(&database, profile.id).await;
    let policy = GrantedActions::new(&[
        AiConfigurationAction::ManageProviderProfiles,
        AiConfigurationAction::ManageProviderCredentials,
    ]);

    let stale = service(&database, policy.clone())
        .upsert_provider_profile(
            &principal(),
            input(
                Some(profile.id),
                Some(profile.row_version - 1),
                AiProviderKindInput::OpenAiCompatible,
                Some(OTHER_ENDPOINT),
            ),
        )
        .await;

    assert!(matches!(stale, Err(AiError::Conflict)), "{stale:?}");
    assert_eq!(
        policy.evaluated(),
        vec![AiConfigurationAction::ManageProviderProfiles]
    );
    assert_eq!(stored(&database, profile.id).await, before);
}

#[tokio::test]
async fn in_transaction_decision_refuses_an_unchecked_credentialed_move() {
    let database = database().await;
    let profile = credentialed_profile(
        &database,
        AiProviderKindInput::OpenAiCompatible,
        Some(ORIGINAL_ENDPOINT),
    )
    .await;
    let current = stored(&database, profile.id).await;
    let kind = AiProviderKindInput::OpenAiCompatible.as_str();

    // The row seen inside the transaction carries a credential and the
    // update moves it, but no credential authority was checked beforehand.
    let refused = update_reason_code(&current, kind, Some(OTHER_ENDPOINT), false)
        .expect_err("an unchecked credentialed move must be refused");
    assert_eq!(refused.code, OrmErrorCode::Forbidden);
    assert!(matches!(map_orm(refused), AiError::Forbidden));
    assert!(matches!(
        update_reason_code(&current, "chat_completions", Some(ORIGINAL_ENDPOINT), false),
        Err(error) if error.code == OrmErrorCode::Forbidden
    ));

    assert_eq!(
        update_reason_code(&current, kind, Some(OTHER_ENDPOINT), true)
            .expect("a checked move is allowed"),
        "credentialed_endpoint_changed"
    );
    assert_eq!(
        update_reason_code(&current, kind, Some(ORIGINAL_ENDPOINT), false)
            .expect("an in-place edit needs no credential authority"),
        "configuration_updated"
    );
    let mut uncredentialed = current.clone();
    uncredentialed.credential_reference = None;
    assert_eq!(
        update_reason_code(&uncredentialed, kind, Some(OTHER_ENDPOINT), false)
            .expect("an uncredentialed move needs no credential authority"),
        "configuration_updated"
    );
}

#[tokio::test]
async fn local_harness_conversion_of_a_credentialed_profile_is_refused() {
    let database = database().await;
    let profile = credentialed_profile(&database, AiProviderKindInput::OpenAi, None).await;
    let before = stored(&database, profile.id).await;
    let conversion = || {
        input(
            Some(profile.id),
            Some(profile.row_version),
            AiProviderKindInput::LocalHarness,
            None,
        )
    };

    // Without credential authority the kind change itself is refused first.
    let without_credentials = service(&database, profiles_only())
        .upsert_provider_profile(&principal(), conversion())
        .await;
    assert!(
        matches!(without_credentials, Err(AiError::Forbidden)),
        "{without_credentials:?}"
    );

    // With it, the existing local-harness credential refusal still applies.
    let with_credentials = service(
        &database,
        GrantedActions::new(&[
            AiConfigurationAction::ManageProviderProfiles,
            AiConfigurationAction::ManageProviderCredentials,
        ]),
    )
    .upsert_provider_profile(&principal(), conversion())
    .await;
    assert!(
        matches!(with_credentials, Err(AiError::InvalidInput(_))),
        "{with_credentials:?}"
    );
    assert_eq!(stored(&database, profile.id).await, before);
}

#[tokio::test]
async fn rotation_immediately_deletes_an_unshared_old_secret() {
    let database = database().await;
    let mut host = database.clone();
    host.set_field_policy(crate::custody_field_policy::tests::DenyEverything);
    let secrets = Arc::new(CountingSecretStore::default());
    let mut admin = service(
        &host,
        GrantedActions::new(&[
            AiConfigurationAction::ManageProviderProfiles,
            AiConfigurationAction::ManageProviderCredentials,
        ]),
    );
    admin.secret_store = secrets.clone();
    let profile = admin
        .upsert_provider_profile(
            &principal(),
            input(None, None, AiProviderKindInput::OpenAi, None),
        )
        .await
        .unwrap();
    let first = admin
        .set_provider_credential(
            &principal(),
            profile.id,
            SecretString::from("first".to_owned()),
            profile.row_version,
        )
        .await
        .unwrap();
    let old = stored(&database, first.id)
        .await
        .credential_reference
        .unwrap();
    let rotated = admin
        .set_provider_credential(
            &principal(),
            first.id,
            SecretString::from("second".to_owned()),
            first.row_version,
        )
        .await
        .unwrap();
    assert_ne!(
        stored(&database, rotated.id)
            .await
            .credential_reference
            .as_deref(),
        Some(old.as_str())
    );
    assert_eq!(*secrets.deleted.lock().unwrap(), vec![old]);
    let scope: AiScope = scope_input().into();
    assert!(
        admin
            .pending_secret_cleanups(&principal(), &scope, None)
            .await
            .unwrap()
            .entries
            .is_empty()
    );
}

#[tokio::test]
async fn secret_cleanup_is_scoped_retryable_and_preserves_shared_references() {
    for shared in [false, true] {
        let database = database().await;
        let mut host = database.clone();
        host.set_field_policy(crate::custody_field_policy::tests::DenyEverything);
        host.set_pagination_config(graphql_orm::graphql::orm::PaginationConfig::explicit_only(
            1,
        ));
        let policy = GrantedActions::new(&[
            AiConfigurationAction::ManageProviderProfiles,
            AiConfigurationAction::ManageProviderCredentials,
        ]);
        let secrets = Arc::new(CountingSecretStore::default());
        let mut admin = service(&host, policy);
        admin.secret_store = secrets.clone();
        let created = admin
            .upsert_provider_profile(
                &principal(),
                input(None, None, AiProviderKindInput::OpenAi, None),
            )
            .await
            .unwrap();
        let first = admin
            .set_provider_credential(
                &principal(),
                created.id,
                SecretString::from("one".to_owned()),
                created.row_version,
            )
            .await
            .unwrap();
        let old = stored(&database, first.id)
            .await
            .credential_reference
            .unwrap();
        let mut other = None;
        if shared {
            let profile = admin
                .upsert_provider_profile(
                    &principal(),
                    input(None, None, AiProviderKindInput::OpenAi, None),
                )
                .await
                .unwrap();
            // Legacy sharing is seeded through the unrestricted test handle.
            AiProviderProfileRecord::update_by_id(
                &database,
                &profile.id,
                UpdateAiProviderProfileRecordInput {
                    credential_reference: Some(Some(old.clone())),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
            other = Some(profile.id);
        }
        // A failed store deletion must not roll back the new credential or lose its command.
        secrets
            .fail_delete
            .store(true, std::sync::atomic::Ordering::SeqCst);
        let rotated = admin
            .set_provider_credential(
                &principal(),
                first.id,
                SecretString::from("two".to_owned()),
                first.row_version,
            )
            .await
            .unwrap();
        let scope: AiScope = scope_input().into();
        let pending = admin
            .pending_secret_cleanups(&principal(), &scope, None)
            .await
            .unwrap();
        assert_eq!(pending.entries.len(), 1);
        let command = &pending.entries[0];
        assert_eq!(command.reference.as_str(), old);
        assert!(secrets.deleted.lock().unwrap().is_empty());
        let denied = service(&database, GrantedActions::new(&[]));
        assert!(matches!(
            denied
                .pending_secret_cleanups(&principal(), &scope, None)
                .await,
            Err(AiError::Forbidden)
        ));
        assert!(matches!(
            denied
                .complete_secret_cleanup(&principal(), &scope, command.id, command.row_version)
                .await,
            Err(AiError::NotFound)
        ));
        assert!(matches!(
            admin
                .complete_secret_cleanup(
                    &principal(),
                    &AiScope::new("tenant", "other"),
                    command.id,
                    command.row_version
                )
                .await,
            Err(AiError::NotFound)
        ));
        assert!(matches!(
            admin
                .complete_secret_cleanup(&principal(), &scope, command.id, command.row_version + 1)
                .await,
            Err(AiError::Conflict)
        ));
        let failed = admin
            .complete_secret_cleanup(&principal(), &scope, command.id, command.row_version)
            .await;
        assert!(matches!(failed, Err(AiError::Conflict)) == shared);
        assert!(matches!(failed, Err(AiError::PersistenceFailed)) == !shared);
        assert_eq!(
            admin
                .pending_secret_cleanups(&principal(), &scope, None)
                .await
                .unwrap()
                .entries
                .len(),
            1
        );
        let mut filtered = database.clone();
        filtered.set_row_policy(PossiblyFilteredProfiles);
        let mut filtered_admin = service(
            &filtered,
            GrantedActions::new(&[AiConfigurationAction::ManageProviderCredentials]),
        );
        filtered_admin.secret_store = secrets.clone();
        assert!(
            matches!(
                filtered_admin
                    .complete_secret_cleanup(&principal(), &scope, command.id, command.row_version)
                    .await,
                Err(AiError::Conflict)
            ),
            "filtered absence is never deletion authority"
        );
        secrets
            .fail_delete
            .store(false, std::sync::atomic::Ordering::SeqCst);
        if let Some(id) = other {
            // A shared command remains pending until its final profile releases it.
            assert!(matches!(
                admin
                    .complete_secret_cleanup(&principal(), &scope, command.id, command.row_version)
                    .await,
                Err(AiError::Conflict)
            ));
            AiProviderProfileRecord::update_by_id(
                &database,
                &id,
                UpdateAiProviderProfileRecordInput {
                    credential_reference: Some(None),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        }
        admin
            .complete_secret_cleanup(&principal(), &scope, command.id, command.row_version)
            .await
            .unwrap();
        assert_eq!(secrets.deleted.lock().unwrap().as_slice(), &[old]);
        assert!(
            admin
                .pending_secret_cleanups(&principal(), &scope, None)
                .await
                .unwrap()
                .entries
                .is_empty()
        );
        admin
            .remove_provider_credential(
                &principal(),
                RemoveAiProviderCredentialInput {
                    profile_id: rotated.id,
                    expected_version: rotated.row_version,
                },
            )
            .await
            .unwrap();
        assert_eq!(
            secrets.deleted.lock().unwrap().len(),
            2,
            "unshared removals finish immediately"
        );
        assert!(
            admin
                .pending_secret_cleanups(&principal(), &scope, None)
                .await
                .unwrap()
                .entries
                .is_empty()
        );
    }
}

#[tokio::test]
async fn inaccessible_profile_ids_are_masked_like_missing_ids() {
    let database = database().await;
    let profile = credentialed_profile(&database, AiProviderKindInput::OpenAi, None).await;
    let denied = service(&database, GrantedActions::new(&[]));
    for id in [profile.id, Uuid::new_v4()] {
        assert!(matches!(
            denied
                .set_provider_credential(
                    &principal(),
                    id,
                    SecretString::from("never-stored".to_owned()),
                    profile.row_version
                )
                .await,
            Err(AiError::NotFound)
        ));
        assert!(matches!(
            denied
                .remove_provider_credential(
                    &principal(),
                    RemoveAiProviderCredentialInput {
                        profile_id: id,
                        expected_version: profile.row_version
                    }
                )
                .await,
            Err(AiError::NotFound)
        ));
    }
}

struct PossiblyFilteredProfiles;
impl graphql_orm::graphql::orm::RowPolicy<AiOrmBackend> for PossiblyFilteredProfiles {
    fn can_read_row<'a>(
        &'a self,
        _: Option<&'a async_graphql::Context<'_>>,
        _: &'a Database<AiOrmBackend>,
        entity: &'static str,
        _: Option<&'static str>,
        _: graphql_orm::graphql::orm::EntityAccessSurface,
        _: &'a (dyn std::any::Any + Send + Sync),
    ) -> graphql_orm::futures::future::BoxFuture<'a, async_graphql::Result<bool>> {
        Box::pin(async move { Ok(entity != "AiProviderProfileRecord") })
    }
    fn can_write_row<'a>(
        &'a self,
        _: Option<&'a async_graphql::Context<'_>>,
        _: &'a Database<AiOrmBackend>,
        _: &'static str,
        _: Option<&'static str>,
        _: graphql_orm::graphql::orm::EntityAccessSurface,
        _: &'a (dyn std::any::Any + Send + Sync),
    ) -> graphql_orm::futures::future::BoxFuture<'a, async_graphql::Result<bool>> {
        Box::pin(async { Ok(true) })
    }
}

#[tokio::test]
async fn profile_saves_enforce_the_adapter_path_contract() {
    let database = database().await;
    let service = service(&database, profiles_only());
    let principal = principal();
    let encoded_limit = format!("https://provider.example/{}x", "é".repeat(341));
    let over_limit = format!("{encoded_limit}x");

    for (kind, valid, invalid, reason) in [
        (
            AiProviderKindInput::Ollama,
            "https://provider.example/",
            ORIGINAL_ENDPOINT,
            AiProviderEndpointPathError::OriginRequired,
        ),
        (
            AiProviderKindInput::OpenAiCompatible,
            ORIGINAL_ENDPOINT,
            "https://provider.example/",
            AiProviderEndpointPathError::ExactEndpointRequired,
        ),
        (
            AiProviderKindInput::ChatCompletions,
            encoded_limit.as_str(),
            over_limit.as_str(),
            AiProviderEndpointPathError::ExactEndpointRequired,
        ),
    ] {
        assert!(matches!(
            service
                .upsert_provider_profile(&principal, input(None, None, kind, Some(invalid)))
                .await,
            Err(AiError::InvalidProviderEndpointPath(error)) if error == reason
        ));
        let profile = service
            .upsert_provider_profile(&principal, input(None, None, kind, Some(valid)))
            .await
            .unwrap();
        assert!(
            service
                .upsert_provider_profile(
                    &principal,
                    input(
                        Some(profile.id),
                        Some(profile.row_version),
                        kind,
                        Some(invalid)
                    ),
                )
                .await
                .is_err(),
            "{kind:?} accepted an invalid path on edit"
        );
        assert_eq!(
            stored(&database, profile.id).await.base_url.as_deref(),
            Some(url::Url::parse(valid).unwrap().as_str())
        );
        if kind == AiProviderKindInput::ChatCompletions {
            assert_eq!(
                url::Url::parse(profile.base_url.as_deref().unwrap())
                    .unwrap()
                    .path()
                    .len(),
                2_048
            );
            assert_eq!(url::Url::parse(invalid).unwrap().path().len(), 2_049);
        }
    }
}

#[tokio::test]
async fn profile_saves_validate_normalized_ipv6_endpoints() {
    let database = database().await;
    let service = service(&database, profiles_only());
    let principal = principal();

    for endpoint in ["http://[::1]:11434/v1/..", "http://[::1]:11434/%2e%2e"] {
        for kind in [
            AiProviderKindInput::OpenAiCompatible,
            AiProviderKindInput::ChatCompletions,
        ] {
            assert!(matches!(
                service
                    .upsert_provider_profile(&principal, input(None, None, kind, Some(endpoint)))
                    .await,
                Err(AiError::InvalidProviderEndpointPath(
                    AiProviderEndpointPathError::ExactEndpointRequired
                ))
            ));
        }
        let ollama = service
            .upsert_provider_profile(
                &principal,
                input(None, None, AiProviderKindInput::Ollama, Some(endpoint)),
            )
            .await
            .unwrap();
        assert_eq!(ollama.base_url.as_deref(), Some("http://[::1]:11434/"));
    }

    assert!(matches!(
        service
            .upsert_provider_profile(
                &principal,
                input(
                    None,
                    None,
                    AiProviderKindInput::ChatCompletions,
                    Some("https://user:pass@[::1]/v1/chat/completions"),
                ),
            )
            .await,
        Err(AiError::InvalidInput(message)) if message == "unsafe provider endpoint"
    ));
}

#[tokio::test]
async fn endpoint_report_includes_malformed_stored_urls() {
    let database = database().await;
    let service = service(
        &database,
        GrantedActions::new(&[
            AiConfigurationAction::ManageProviderProfiles,
            AiConfigurationAction::ReadProviderProfiles,
        ]),
    );
    let principal = principal();
    let scope: AiScope = scope_input().into();
    let mut expected = Vec::new();
    for invalid in [None, Some("unparseable stored endpoint")] {
        let profile = service
            .upsert_provider_profile(
                &principal,
                input(
                    None,
                    None,
                    AiProviderKindInput::ChatCompletions,
                    Some(ORIGINAL_ENDPOINT),
                ),
            )
            .await
            .unwrap();
        seed_profile_endpoint(&database, &profile, invalid).await;
        expected.push(profile.id);
    }

    let issues = service
        .provider_profile_endpoint_issues(&principal, scope)
        .await
        .unwrap();
    let mut ids = Vec::new();
    for issue in issues {
        assert_eq!(issue.reason, AiProviderEndpointPathError::MalformedEndpoint);
        ids.push(issue.id);
    }
    ids.sort_unstable();
    expected.sort_unstable();
    assert_eq!(ids, expected);
}

async fn seed_profile_endpoint(
    database: &Database<SqliteBackend>,
    profile: &AiProviderProfileView,
    endpoint: Option<&str>,
) {
    let id = profile.id;
    let row_version = profile.row_version;
    let endpoint = endpoint.map(str::to_owned);
    let seeded = database
        .transaction(TransactionMode::StateMachine, move |tx| {
            Box::pin(async move {
                tx.compare_and_swap::<AiProviderProfileRecord>(
                    &id,
                    row_version,
                    AiProviderProfileRecordWhereInput::default(),
                    UpdateAiProviderProfileRecordInput {
                        base_url: Some(endpoint),
                        ..Default::default()
                    },
                )
                .await
                .map_err(OrmPublicError::from)
            })
        })
        .await
        .unwrap();
    assert!(matches!(seeded, ConditionalUpdateOutcome::Updated(_)));
}

#[tokio::test]
async fn grandfathered_profile_paths_load_and_are_listed_until_corrected() {
    let database = database().await;
    let service = service(
        &database,
        GrantedActions::new(&[
            AiConfigurationAction::ManageProviderProfiles,
            AiConfigurationAction::ReadProviderProfiles,
        ]),
    );
    let principal = principal();
    let scope: AiScope = scope_input().into();

    for (kind, valid, invalid, reason) in [
        (
            AiProviderKindInput::Ollama,
            "https://provider.example/",
            ORIGINAL_ENDPOINT,
            AiProviderEndpointPathError::OriginRequired,
        ),
        (
            AiProviderKindInput::ChatCompletions,
            ORIGINAL_ENDPOINT,
            "https://provider.example/",
            AiProviderEndpointPathError::ExactEndpointRequired,
        ),
    ] {
        let profile = service
            .upsert_provider_profile(&principal, input(None, None, kind, Some(valid)))
            .await
            .unwrap();
        assert!(
            service
                .provider_profile_endpoint_issues(&principal, scope.clone())
                .await
                .unwrap()
                .is_empty()
        );
        #[cfg(feature = "provider-ollama-core")]
        if kind == AiProviderKindInput::Ollama {
            init_ollama(&profile).unwrap();
        }
        #[cfg(feature = "provider-chat-completions-core")]
        if kind == AiProviderKindInput::ChatCompletions {
            init_chat_completions(&profile).unwrap();
        }

        // Seed a URL accepted by the old save path in the test-owned database.
        seed_profile_endpoint(&database, &profile, Some(invalid)).await;
        let loaded = service
            .provider_profiles(&principal, scope.clone())
            .await
            .unwrap()
            .into_iter()
            .find(|loaded| loaded.id == profile.id)
            .unwrap();
        assert_eq!(loaded.base_url.as_deref(), Some(invalid));
        assert_eq!(
            service
                .provider_profile_endpoint_issues(&principal, scope.clone())
                .await
                .unwrap(),
            [AiProviderProfileEndpointIssue {
                id: profile.id,
                reason
            }]
        );
        #[cfg(feature = "provider-ollama-core")]
        if kind == AiProviderKindInput::Ollama {
            assert!(matches!(
                init_ollama(&loaded),
                Err(crate::ProviderError::InvalidEndpointPath(error)) if error == reason
            ));
        }
        #[cfg(feature = "provider-chat-completions-core")]
        if kind == AiProviderKindInput::ChatCompletions {
            assert!(matches!(
                init_chat_completions(&loaded),
                Err(crate::ProviderError::InvalidEndpointPath(error)) if error == reason
            ));
        }

        let mut metadata_only = input(
            Some(loaded.id),
            Some(loaded.row_version),
            kind,
            Some(invalid),
        );
        metadata_only.display_name = "New display name".to_owned();
        let error = service
            .upsert_provider_profile(&principal, metadata_only)
            .await
            .unwrap_err();
        assert!(!error.to_string().contains("provider.example"));
        assert_eq!(error.public_code(), "AI_INVALID_PROVIDER_ENDPOINT_PATH");
        assert!(matches!(
            error,
            AiError::InvalidProviderEndpointPath(error) if error == reason
        ));
        service
            .upsert_provider_profile(
                &principal,
                input(Some(loaded.id), Some(loaded.row_version), kind, Some(valid)),
            )
            .await
            .unwrap();
    }
    assert!(
        service
            .provider_profile_endpoint_issues(&principal, scope.clone())
            .await
            .unwrap()
            .is_empty()
    );
    let unprivileged = self::service(&database, GrantedActions::new(&[]));
    assert!(matches!(
        unprivileged
            .provider_profile_endpoint_issues(&principal, scope)
            .await,
        Err(AiError::Forbidden)
    ));
}

#[cfg(feature = "provider-ollama-core")]
fn init_ollama(profile: &AiProviderProfileView) -> Result<(), crate::ProviderError> {
    use crate::providers::{OllamaProvider, OllamaProviderConfig};

    OllamaProvider::new(
        OllamaProviderConfig::new(profile.base_url.clone().unwrap()),
        Arc::new(AllowEndpoints),
    )
    .map(|_| ())
}

#[cfg(feature = "provider-chat-completions-core")]
fn init_chat_completions(profile: &AiProviderProfileView) -> Result<(), crate::ProviderError> {
    use crate::providers::{ChatCompletionsProvider, ChatCompletionsProviderConfig};

    ChatCompletionsProvider::new(
        ChatCompletionsProviderConfig::from_profile(profile, None)?,
        Arc::new(AllowEndpoints),
        Arc::new(CountingSecretStore::default()),
    )
    .map(|_| ())
}
