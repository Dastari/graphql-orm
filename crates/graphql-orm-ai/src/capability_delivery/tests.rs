//! Shared fixtures for the capability delivery unit tests.

mod pinned_resolver_catalog;

use std::collections::BTreeSet;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, RwLock};

use agql_auth::{
    AccessTokenMetadata, AuthPrincipal, AuthUser, CurrentPrincipalResolver, FixedClock,
    PrincipalReference, ResolvedPrincipal, SessionContext,
};
use async_trait::async_trait;
use graphql_orm::graphql::orm::{
    GeneratedGraphqlOperationDescriptor, GraphqlEntitySemanticMetadata, GraphqlOperationCatalog,
    GraphqlOperationKind, GraphqlSemanticArgumentDescriptor, GraphqlSemanticCatalog,
    GraphqlSemanticClassification, GraphqlSemanticExport, GraphqlSemanticFieldMetadata,
    GraphqlSemanticOperationDescriptor, GraphqlSemanticTypeKind, GraphqlSemanticTypeRef,
};
use serde_json::json;
use sha2::{Digest, Sha256};
use time::{Duration, OffsetDateTime};
use uuid::Uuid;

use super::candidates::IssuedSearch;
use super::fingerprints::hash_json;
use super::{
    AI_CAPABILITY_SELECTION_STALE, AI_CAPABILITY_STALE, AiCapabilityAuthorityDecision,
    AiCapabilityAuthorityPolicy, AiCapabilityBrokerOperation, AiCapabilityBrokerSession,
    AiCapabilityDeliveryLimits, AiCapabilityDeliveryMode, AiCapabilityDescription,
    AiCapabilityDiscoveryBroker, AiCapabilityExecution, AiCapabilityRunBinding,
    AiCurrentCapabilityIndex, AiCurrentCapabilityIndexSet,
};
use crate::{
    AiCapabilityIndex, AiCapabilityIndexEntry, AiCapabilityIndexSet, AiCapabilityKind, AiError,
    AiRunId, AiSessionId, AiToolId, GraphqlExecutionTargetRegistry, ModelToolDefinition,
    ProviderKind,
};

pub(super) fn definition(id: &str) -> ModelToolDefinition {
    ModelToolDefinition {
        tool_id: id.to_owned(),
        provider_name: id.replace('.', "_"),
        fingerprint: hash_json(&json!({"id": id})),
        description: "Read one reviewed record.".to_owned(),
        parameters: json!({
            "type": "object",
            "properties": {"id": {"type": "string"}},
            "required": ["id"],
            "additionalProperties": false
        }),
        strict: true,
        defer_loading: false,
    }
}

pub(super) fn principal() -> AuthPrincipal {
    AuthPrincipal::from(
        AuthUser::new("capability-user".to_owned(), Uuid::from_u128(10))
            .with_scopes(vec!["jim.read".to_owned()])
            .with_session(SessionContext::default())
            .with_token_claims(AccessTokenMetadata {
                expires_at: Some(time::OffsetDateTime::from_unix_timestamp(4_102_444_800).unwrap()),
                tenant_id: Some("tenant-1".to_owned()),
                ..AccessTokenMetadata::default()
            }),
    )
}

pub(super) fn index(target_policy: &str) -> Arc<AiCapabilityIndex> {
    let operation_catalogue = GraphqlOperationCatalog::compose(Vec::<(
        &'static [GeneratedGraphqlOperationDescriptor],
        bool,
        bool,
    )>::new());
    let semantics = GraphqlSemanticCatalog::compose(Vec::new(), &operation_catalogue)
        .expect("semantic catalogue");
    let descriptor = crate::AiToolDescriptor::new(
        "jim.jobs_list",
        "List the latest Jim jobs.",
        crate::AiToolOperationKind::Query,
        "query ReviewedJobs { jobs }",
        json!({
            "type": "object",
            "properties": {},
            "required": [],
            "additionalProperties": false
        }),
    )
    .expect("descriptor")
    .with_maximum_classification(crate::DataClassification::Public);
    Arc::new(
        AiCapabilityIndex::compile(
            crate::GraphqlExecutionTargetId::parse("jim-production").expect("target"),
            "schema-v1",
            &semantics,
            None,
            None,
            None,
            [descriptor],
            target_policy,
            crate::AiCapabilityIndexLimits::default(),
        )
        .expect("capability index"),
    )
}

pub(super) fn generated_index(target_policy: &str) -> Arc<AiCapabilityIndex> {
    generated_index_for(
        "generated-read-application",
        "generated-read",
        target_policy,
    )
}

pub(super) fn generated_index_for(
    target_id: &str,
    profile_id: &str,
    target_policy: &str,
) -> Arc<AiCapabilityIndex> {
    generated_index_with_schema(target_id, profile_id, target_policy, None, false)
}

/// The `Record` entity with two query roots, `GeneratedRecord` and
/// `RecordBySubject`, grouped into one entity capability.
pub(super) fn two_root_entity_index(target_policy: &str) -> Arc<AiCapabilityIndex> {
    generated_index_with_schema(
        "generated-read-application",
        "generated-read",
        target_policy,
        None,
        true,
    )
}

/// `added_field` publishes one more `Record` scalar: a real schema change
/// with a different schema, catalogue, entry and index fingerprint.
/// `second_root` adds the `RecordBySubject` root of the same entity.
pub(super) fn generated_index_with_schema(
    target_id: &str,
    profile_id: &str,
    target_policy: &str,
    added_field: Option<&str>,
    second_root: bool,
) -> Arc<AiCapabilityIndex> {
    generated_index_with_roots(
        target_id,
        profile_id,
        target_policy,
        added_field,
        second_root.then_some("Read one reviewed application record by its subject heading."),
    )
}

/// [`generated_index_with_schema`] whose `RecordBySubject` root, when
/// present, carries `second_root` as its description.
pub(super) fn generated_index_with_roots(
    target_id: &str,
    profile_id: &str,
    target_policy: &str,
    added_field: Option<&str>,
    second_root: Option<&str>,
) -> Arc<AiCapabilityIndex> {
    let added_sdl = added_field
        .map(|field| format!(", {field}: String!"))
        .unwrap_or_default();
    let second_root_sdl = if second_root.is_some() {
        ", RecordBySubject(subject: String!): Record!"
    } else {
        ""
    };
    let sdl = format!(
        "schema {{ query: Query }}
            type Query {{ GeneratedRecord(recordId: ID!): Record!{second_root_sdl} }}
            type Record {{ recordId: ID!, subject: String!{added_sdl} }}"
    );
    let scalar = |field_name: &str, scalar_name: &str| GraphqlSemanticFieldMetadata {
        field_name: field_name.to_owned(),
        description: format!("Reviewed public {field_name}."),
        type_ref: GraphqlSemanticTypeRef::named(
            scalar_name,
            GraphqlSemanticTypeKind::Scalar,
            false,
        ),
        selectable: true,
        filter_operators: Vec::new(),
        filter_input: None,
        sortable: false,
        groupable: false,
        aggregate_operators: Vec::new(),
        aggregate_value_kind: None,
        relationship: None,
        classification: GraphqlSemanticClassification::Internal,
        export: GraphqlSemanticExport::Exportable,
        has_field_policy: false,
    };
    let entity = GraphqlEntitySemanticMetadata {
        generated_input_members: Vec::new(),
        entity_name: "Record".to_owned(),
        description: "A reviewed application record.".to_owned(),
        default_classification: GraphqlSemanticClassification::Internal,
        fields: [scalar("recordId", "ID"), scalar("subject", "String")]
            .into_iter()
            .chain(added_field.map(|field| scalar(field, "String")))
            .collect::<Vec<_>>()
            .into_boxed_slice(),
        label_fields: Vec::new(),
        record_version: None,
    };
    let operation = GraphqlSemanticOperationDescriptor::custom(
        GraphqlOperationKind::Query,
        "GeneratedRecord",
        "Read one reviewed application record.",
        vec![GraphqlSemanticArgumentDescriptor {
            graphql_name: "recordId".to_owned(),
            description: "Reviewed record identifier.".to_owned(),
            type_ref: GraphqlSemanticTypeRef::named("ID", GraphqlSemanticTypeKind::Scalar, false),
        }],
        GraphqlSemanticTypeRef::named("Record", GraphqlSemanticTypeKind::Object, false),
        true,
    )
    .expect("test query semantics should validate");
    let second_operation = second_root.map(|description| {
        GraphqlSemanticOperationDescriptor::custom(
            GraphqlOperationKind::Query,
            "RecordBySubject",
            description,
            vec![GraphqlSemanticArgumentDescriptor {
                graphql_name: "subject".to_owned(),
                description: "Reviewed record subject.".to_owned(),
                type_ref: GraphqlSemanticTypeRef::named(
                    "String",
                    GraphqlSemanticTypeKind::Scalar,
                    false,
                ),
            }],
            GraphqlSemanticTypeRef::named("Record", GraphqlSemanticTypeKind::Object, false),
            true,
        )
        .expect("second query semantics should validate")
    });
    let semantics = GraphqlSemanticCatalog::compose_with_custom(
        [entity],
        &GraphqlOperationCatalog::compose(std::iter::empty()),
        std::iter::once(operation).chain(second_operation),
    )
    .expect("test query catalogue should validate");
    let target = crate::GraphqlExecutionTargetId::parse(target_id)
        .expect("generated target should validate");
    let catalogue = crate::AiGraphqlQueryCapabilityCatalog::compile(
        profile_id,
        target.clone(),
        &sdl,
        &semantics,
        crate::AiGraphqlQueryCapabilityLimits::default(),
    )
    .expect("generated query capabilities should compile");
    Arc::new(
        AiCapabilityIndex::compile(
            target,
            catalogue.finished_schema_fingerprint(),
            &semantics,
            Some(&catalogue),
            None,
            None,
            [],
            target_policy,
            crate::AiCapabilityIndexLimits::default(),
        )
        .expect("generated capability index"),
    )
}

pub(super) struct Resolver(pub(super) AuthPrincipal);

#[async_trait]
impl CurrentPrincipalResolver for Resolver {
    async fn resolve(
        &self,
        reference: &PrincipalReference,
    ) -> agql_auth::AuthResult<ResolvedPrincipal> {
        ResolvedPrincipal::new(
            reference.clone(),
            self.0.clone(),
            OffsetDateTime::UNIX_EPOCH,
        )
    }
}

pub(super) struct CurrentIndex(pub(super) RwLock<Arc<AiCapabilityIndex>>);

impl AiCurrentCapabilityIndex for CurrentIndex {
    fn current_index(
        &self,
        _run: &AiCapabilityRunBinding,
    ) -> Result<Arc<AiCapabilityIndex>, AiError> {
        self.0
            .read()
            .map(|index| Arc::clone(&index))
            .map_err(|_| AiError::PersistenceFailed)
    }
}

pub(super) struct CurrentIndexes(pub(super) RwLock<Arc<AiCapabilityIndexSet>>);

impl AiCurrentCapabilityIndexSet for CurrentIndexes {
    fn current_index_set(
        &self,
        _run: &AiCapabilityRunBinding,
    ) -> Result<Arc<AiCapabilityIndexSet>, AiError> {
        self.0
            .read()
            .map(|indexes| Arc::clone(&indexes))
            .map_err(|_| AiError::PersistenceFailed)
    }
}

pub(super) struct Authority {
    pub(super) allowed: AtomicBool,
    pub(super) policy_fingerprint: RwLock<String>,
}

#[async_trait]
impl AiCapabilityAuthorityPolicy for Authority {
    async fn authorize(
        &self,
        _principal: &ResolvedPrincipal,
        _owning_index: &AiCapabilityIndex,
        _entry: &AiCapabilityIndexEntry,
        _run: &AiCapabilityRunBinding,
    ) -> Result<AiCapabilityAuthorityDecision, AiError> {
        Ok(AiCapabilityAuthorityDecision {
            allowed: self.allowed.load(Ordering::SeqCst),
            policy_fingerprint: self
                .policy_fingerprint
                .read()
                .map_err(|_| AiError::PersistenceFailed)?
                .clone(),
        })
    }
}

pub(super) fn run_binding() -> AiCapabilityRunBinding {
    AiCapabilityRunBinding {
        session_id: AiSessionId::new(),
        run_id: AiRunId::new(),
        attempt_id: Uuid::new_v4(),
        lease_generation: 1,
        provider_kind: ProviderKind::OpenAi,
        provider_session_fingerprint: "provider-session-v1".to_owned(),
    }
}

pub(super) fn large_static_index(entry_count: usize) -> Arc<AiCapabilityIndex> {
    let operation_catalogue = GraphqlOperationCatalog::compose(Vec::<(
        &'static [GeneratedGraphqlOperationDescriptor],
        bool,
        bool,
    )>::new());
    let semantics = GraphqlSemanticCatalog::compose(Vec::new(), &operation_catalogue)
        .expect("semantic catalogue");
    let descriptors = (0..entry_count).map(|position| {
        crate::AiToolDescriptor::new(
            format!("catalogue.record_{position:04}"),
            "Read one reviewed catalogue record.",
            crate::AiToolOperationKind::Query,
            "query ReviewedRecord { record }",
            json!({
                "type": "object",
                "properties": {},
                "required": [],
                "additionalProperties": false
            }),
        )
        .expect("descriptor")
        .with_maximum_classification(crate::DataClassification::Public)
    });
    Arc::new(
        AiCapabilityIndex::compile(
            crate::GraphqlExecutionTargetId::parse("catalogue-application").expect("target"),
            "schema-v1",
            &semantics,
            None,
            None,
            None,
            descriptors,
            "target-policy-v1",
            crate::AiCapabilityIndexLimits::default(),
        )
        .expect("large capability index"),
    )
}

pub(super) struct PermittedSet {
    pub(super) permitted: BTreeSet<String>,
    pub(super) calls: std::sync::atomic::AtomicUsize,
}

impl PermittedSet {
    pub(super) fn new<'a>(permitted: impl IntoIterator<Item = &'a str>) -> Self {
        Self {
            permitted: permitted.into_iter().map(str::to_owned).collect(),
            calls: std::sync::atomic::AtomicUsize::new(0),
        }
    }
}

#[async_trait]
impl AiCapabilityAuthorityPolicy for PermittedSet {
    async fn authorize(
        &self,
        _principal: &ResolvedPrincipal,
        _owning_index: &AiCapabilityIndex,
        entry: &AiCapabilityIndexEntry,
        _run: &AiCapabilityRunBinding,
    ) -> Result<AiCapabilityAuthorityDecision, AiError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        Ok(AiCapabilityAuthorityDecision {
            allowed: self.permitted.contains(entry.id.as_str()),
            policy_fingerprint: "current-policy-v1".to_owned(),
        })
    }
}

pub(super) struct DiscoveryCacheFixture {
    pub(super) broker: AiCapabilityDiscoveryBroker,
    pub(super) principal: PrincipalReference,
    pub(super) run: AiCapabilityRunBinding,
    pub(super) clock: Arc<FixedClock>,
    pub(super) authority: Arc<Authority>,
    pub(super) index: Arc<CurrentIndex>,
}

impl DiscoveryCacheFixture {
    pub(super) fn new(capacity: u16) -> Self {
        let principal = principal();
        let reference = principal.reference();
        let clock = Arc::new(FixedClock::new(OffsetDateTime::UNIX_EPOCH));
        let authority = Arc::new(Authority {
            allowed: AtomicBool::new(true),
            policy_fingerprint: RwLock::new("current-policy-v1".to_owned()),
        });
        let index = Arc::new(CurrentIndex(RwLock::new(generated_index(
            "target-policy-v1",
        ))));
        let broker = AiCapabilityDiscoveryBroker::new(
            Arc::new(Resolver(principal)),
            index.clone(),
            authority.clone(),
            clock.clone(),
            Duration::seconds(30),
        )
        .expect("broker")
        .with_discovery_cache(Duration::days(1), capacity)
        .expect("cache");
        Self {
            broker,
            principal: reference,
            run: run_binding(),
            clock,
            authority,
            index,
        }
    }

    pub(super) async fn discover(&self, run: &AiCapabilityRunBinding) -> serde_json::Value {
        let result = self.broker.dispatch_discover(
            &self.principal, run, &Self::session(),
            &json!({"text": "reviewed application record", "kind": "generated_query", "maximumResults": 1}),
        ).await.expect("discovery");
        json!({
            "capabilityId": result["candidates"][0]["capabilityId"],
            "candidateReference": result["candidates"][0]["candidateReference"]
        })
    }

    pub(super) fn session() -> AiCapabilityBrokerSession {
        AiCapabilityBrokerSession::new(AiCapabilityDeliveryLimits::default()).expect("run state")
    }
}

pub(super) fn brokering<S: AsRef<str>>(fingerprints: &[S]) -> AiCapabilityBrokerSession {
    AiCapabilityBrokerSession::new(AiCapabilityDeliveryLimits::default())
        .expect("broker session")
        .with_brokered_static_tools(
            fingerprints
                .iter()
                .map(|fingerprint| fingerprint.as_ref().to_owned())
                .collect(),
        )
        .expect("brokered static tools")
}

pub(super) fn candidate_kinds(discovery: &serde_json::Value) -> BTreeSet<String> {
    discovery["candidates"]
        .as_array()
        .expect("candidates")
        .iter()
        .map(|candidate| candidate["kind"].as_str().expect("kind").to_owned())
        .collect()
}

/// Asserts that `describe_type` of a held reference answers exactly as
/// for an unknown reference, with `selection_stale`.
pub(super) async fn describe_type_matches_unknown(
    broker: &AiCapabilityDiscoveryBroker,
    principal: &PrincipalReference,
    run: &AiCapabilityRunBinding,
    session: &AiCapabilityBrokerSession,
    held: &str,
    label: &str,
) {
    let unknown = "f".repeat(64);
    assert_ne!(held, unknown);
    let call = |reference: &str| json!({"loadedReference": reference, "type": "select"});
    let held = broker
        .dispatch_describe_type(principal, run, session, &call(held))
        .await
        .err();
    let unknown = broker
        .dispatch_describe_type(principal, run, session, &call(&unknown))
        .await
        .err();
    assert!(
        matches!(&held, Some(AiError::InvalidInput(message)) if message == AI_CAPABILITY_SELECTION_STALE),
        "{label}: {held:?}"
    );
    assert_eq!(format!("{held:?}"), format!("{unknown:?}"), "{label}");
}

pub(super) fn mutation_rules(allowed: Option<BTreeSet<String>>) -> crate::AiResolvedRuleSet {
    let scope = crate::AiScope {
        kind: "workspace".to_owned(),
        id: "workspace-1".to_owned(),
        tenant_id: Some("tenant-1".to_owned()),
    };
    crate::AiResolvedRuleSet::new(
        scope.clone(),
        crate::AiRuleConstraints {
            enabled: true,
            maximum_classification: crate::DataClassification::Restricted,
            maximum_tool_maturity: crate::ToolMaturity::AutonomousWrite,
            approval_requirement: crate::AiRuleApprovalRequirement::DescriptorPolicy,
            allowed_tool_fingerprints: allowed,
            allowed_provider_kinds: None,
            allowed_provider_capabilities: None,
            allow_provider_retention: true,
            allow_byok: true,
            budget: crate::AiRuleBudgetCeilings::default(),
        },
        vec![crate::AiAppliedRuleLayer {
            scope,
            row_version: 1,
        }],
    )
    .expect("rules")
}

/// Denies the listed root capability IDs and allows everything else.
pub(super) struct RootAuthority {
    pub(super) denied: RwLock<BTreeSet<String>>,
    pub(super) policy_fingerprint: RwLock<String>,
}

#[async_trait]
impl AiCapabilityAuthorityPolicy for RootAuthority {
    async fn authorize(
        &self,
        _principal: &ResolvedPrincipal,
        _owning_index: &AiCapabilityIndex,
        entry: &AiCapabilityIndexEntry,
        _run: &AiCapabilityRunBinding,
    ) -> Result<AiCapabilityAuthorityDecision, AiError> {
        Ok(AiCapabilityAuthorityDecision {
            allowed: !self
                .denied
                .read()
                .map_err(|_| AiError::PersistenceFailed)?
                .contains(entry.id.as_str()),
            policy_fingerprint: self
                .policy_fingerprint
                .read()
                .map_err(|_| AiError::PersistenceFailed)?
                .clone(),
        })
    }
}

pub(super) struct EntityBrokerFixture {
    pub(super) broker: AiCapabilityDiscoveryBroker,
    pub(super) clock: FixedClock,
    pub(super) principal: PrincipalReference,
    pub(super) run: AiCapabilityRunBinding,
    pub(super) authority: Arc<RootAuthority>,
    pub(super) index: Arc<CurrentIndex>,
    pub(super) session: AiCapabilityBrokerSession,
}

impl EntityBrokerFixture {
    pub(super) fn new() -> Self {
        Self::with_principal(principal(), two_root_entity_index("target-policy-v1"))
    }

    pub(super) fn with_principal(principal: AuthPrincipal, index: Arc<AiCapabilityIndex>) -> Self {
        let reference = principal.reference();
        let authority = Arc::new(RootAuthority {
            denied: RwLock::new(BTreeSet::new()),
            policy_fingerprint: RwLock::new("current-policy-v1".to_owned()),
        });
        let index = Arc::new(CurrentIndex(RwLock::new(index)));
        let clock = FixedClock::new(OffsetDateTime::UNIX_EPOCH);
        let broker = AiCapabilityDiscoveryBroker::new(
            Arc::new(Resolver(principal)),
            index.clone(),
            authority.clone(),
            Arc::new(clock.clone()),
            Duration::seconds(30),
        )
        .expect("broker");
        Self {
            broker,
            clock,
            principal: reference,
            run: run_binding(),
            authority,
            index,
            session: DiscoveryCacheFixture::session(),
        }
    }

    pub(super) fn root_id(&self, operation: &str) -> AiToolId {
        let index = self.index.0.read().expect("index").clone();
        let entity = index
            .entries()
            .find(|entry| entry.kind == AiCapabilityKind::GeneratedEntity)
            .expect("entity entry")
            .clone();
        index
            .operation_entry(&entity.id, operation)
            .expect("root entry")
            .id
            .clone()
    }

    pub(super) async fn discover(&self) -> serde_json::Value {
        self.broker
            .dispatch_discover(
                &self.principal,
                &self.run,
                &self.session,
                &json!({"text": "reviewed application record", "maximumResults": 4}),
            )
            .await
            .expect("discovery")
    }

    pub(super) async fn describe(&self) -> Result<AiCapabilityDescription, AiError> {
        let discovered = self.discover().await;
        let candidate = &discovered["candidates"][0];
        self.broker
            .dispatch_describe(
                &self.principal,
                &self.run,
                &self.session,
                &json!({
                    "capabilityId": candidate["capabilityId"],
                    "candidateReference": candidate["candidateReference"],
                }),
            )
            .await
    }

    pub(super) async fn execute(
        &self,
        arguments: serde_json::Value,
    ) -> Result<AiCapabilityExecution, AiError> {
        self.broker
            .authorize_broker_execution(&self.principal, &self.run, &self.session, &arguments)
            .await
    }
}

pub(super) fn assert_input_error(error: &AiError, expected: &str) {
    assert!(
        matches!(error, AiError::InvalidInput(message) if message == expected),
        "{error:?}"
    );
}

impl EntityBrokerFixture {
    pub(super) fn deny(&self, operation: &str) {
        let id = self.root_id(operation);
        self.authority
            .denied
            .write()
            .expect("policy")
            .insert(id.as_str().to_owned());
    }

    pub(super) fn entity_id(&self) -> AiToolId {
        self.index
            .0
            .read()
            .expect("index")
            .entries()
            .find(|entry| entry.kind == AiCapabilityKind::GeneratedEntity)
            .expect("entity entry")
            .id
            .clone()
    }

    pub(super) async fn discover_text(&self, text: &str) -> serde_json::Value {
        self.broker
            .dispatch_discover(
                &self.principal,
                &self.run,
                &self.session,
                &json!({"text": text, "maximumResults": 4}),
            )
            .await
            .expect("discovery")
    }
}

impl EntityBrokerFixture {
    pub(super) async fn browse(
        &self,
        arguments: serde_json::Value,
    ) -> Result<serde_json::Value, AiError> {
        self.broker
            .dispatch_browse(&self.principal, &self.run, &self.session, &arguments)
            .await
    }
}

impl AiCapabilityBrokerSession {
    /// The newest retained search that holds `capability_id`, with the
    /// references it issued.
    pub(super) fn issued_search_holding(&self, capability_id: &AiToolId) -> IssuedSearch {
        self.state()
            .searches
            .iter()
            .rev()
            .find(|issued| {
                issued
                    .search
                    .candidates
                    .iter()
                    .any(|candidate| &candidate.id == capability_id)
            })
            .cloned()
            .expect("issued search")
    }
}

pub(super) fn principal_named(user_id: &str) -> AuthPrincipal {
    let mut named = principal();
    if let AuthPrincipal::User(user) = &mut named {
        user.user_id = user_id.to_owned();
    }
    named
}

/// A model-facing broker response with each opaque per-call reference
/// replaced by a placeholder, after checking that it is one and that the
/// response carries no fingerprint member at all.
pub(super) fn without_references(mut value: serde_json::Value) -> serde_json::Value {
    fn walk(value: &mut serde_json::Value) {
        match value {
            serde_json::Value::Object(object) => {
                for (key, member) in object.iter_mut() {
                    assert!(
                        !key.to_ascii_lowercase().contains("fingerprint"),
                        "model-facing {key}"
                    );
                    if key == "candidateReference" || key == "loadedReference" {
                        assert!(member.as_str().is_some_and(crate::valid_sha256), "{member}");
                        *member = json!("<reference>");
                    } else {
                        walk(member);
                    }
                }
            }
            serde_json::Value::Array(items) => items.iter_mut().for_each(walk),
            _ => {}
        }
    }
    walk(&mut value);
    value
}

/// Describes the entity and authorizes one first page of `operation`.
pub(super) async fn first_page(
    fixture: &EntityBrokerFixture,
    operation: &str,
) -> (AiCapabilityDescription, AiCapabilityExecution) {
    let described = fixture.describe().await.expect("describe");
    let execution = fixture
        .execute(json!({
            "loadedReference": described.loaded_reference(),
            "operation": operation,
            "arguments": [{"name": "recordId", "value": "record-1"}],
            "selections": ["subject"],
        }))
        .await
        .expect("first page");
    (described, execution)
}

pub(super) fn more(cursor: &str) -> crate::AiGraphqlQueryPageInfo {
    crate::AiGraphqlQueryPageInfo {
        has_next_page: true,
        end_cursor: Some(cursor.to_owned()),
    }
}
