//! Generated subscriptions reached through the fixed capability broker.
//!
//! A broker-routed wait answers the provider's `graphql.capabilities.execute`
//! call, and observes the subscription that call resolved to. These tests
//! prove that both identities are durable, that the resolved subscription is
//! what rules and authority classify, and that a removed or replaced
//! subscription closes the wait as `capability_stale`.
use super::*;
use crate::{
    AI_CAPABILITY_EXECUTE_TOOL_ID, AiCapabilityBrokerOperation, AiCapabilityBrokerSession,
    AiCapabilityDeliveryLimits, AiCapabilityDeliveryMode, AiCapabilityDeliveryTurn,
    AiCapabilityIndex, AiCapabilityIndexLimits, AiCapabilityIndexSet, AiCapabilityRunBinding,
    AiProviderCapabilitySessionBinding, ModelInputBlock, ModelReasoningEffort, ModelToolDefinition,
    ProviderCapabilities, ProviderKind,
};

/// The broker's current index: the fixture's in-process subscription index,
/// replaceable so a test can remove the entry under a parked wait.
pub(super) struct WaitCurrentIndex(std::sync::RwLock<Arc<AiCapabilityIndex>>);

impl WaitCurrentIndex {
    pub(super) fn compiled(
        target_id: &crate::GraphqlExecutionTargetId,
        semantics: &GraphqlSemanticCatalog,
        catalog: &crate::AiGraphqlSubscriptionCapabilityCatalog,
    ) -> Self {
        Self(std::sync::RwLock::new(Arc::new(Self::index(
            target_id, semantics, catalog, true,
        ))))
    }

    fn index(
        target_id: &crate::GraphqlExecutionTargetId,
        semantics: &GraphqlSemanticCatalog,
        catalog: &crate::AiGraphqlSubscriptionCapabilityCatalog,
        with_subscriptions: bool,
    ) -> AiCapabilityIndex {
        let index = AiCapabilityIndex::compile(
            target_id.clone(),
            catalog.finished_schema_fingerprint(),
            semantics,
            None,
            None,
            with_subscriptions.then_some(catalog),
            [],
            "target-policy-v1",
            AiCapabilityIndexLimits::default(),
        )
        .expect("subscription capability index");
        assert_eq!(
            index.subscriptions_checked_against_finished_schema(),
            with_subscriptions
        );
        index
    }

    fn current(&self) -> Arc<AiCapabilityIndex> {
        Arc::clone(&self.0.read().expect("index lock"))
    }

    /// Replaces the current index with one that holds no subscription.
    fn remove_subscriptions(&self, fixture: &WaitFixture) {
        *self.0.write().expect("index lock") = Arc::new(Self::index(
            &fixture.target_id,
            &fixture.semantics,
            &fixture.capability_catalog,
            false,
        ));
    }
}

impl crate::AiCurrentCapabilityIndex for WaitCurrentIndex {
    fn current_index(
        &self,
        _run: &AiCapabilityRunBinding,
    ) -> Result<Arc<AiCapabilityIndex>, AiError> {
        Ok(self.current())
    }
}

/// Host capability policy that admits every entry while `allowed` holds.
///
/// When `revoke_after_next` is set, the next decision is still the current
/// one, and then the host revokes, bumping the revocation version as its
/// contract requires, before returning the old decision.
pub(super) struct WaitBrokerAuthority {
    pub(super) allowed: Arc<AtomicBool>,
    pub(super) revoke_after_next: Arc<AtomicBool>,
    pub(super) version: Arc<std::sync::atomic::AtomicU64>,
}

#[async_trait]
impl crate::AiCapabilityAuthorityPolicy for WaitBrokerAuthority {
    async fn authorize(
        &self,
        _principal: &ResolvedPrincipal,
        _owning_index: &AiCapabilityIndex,
        _entry: &crate::AiCapabilityIndexEntry,
        _run: &AiCapabilityRunBinding,
    ) -> Result<crate::AiCapabilityAuthorityDecision, AiError> {
        let allowed = self.allowed.load(Ordering::SeqCst);
        if self.revoke_after_next.swap(false, Ordering::SeqCst) {
            self.allowed.store(false, Ordering::SeqCst);
            self.version.fetch_add(1, Ordering::SeqCst);
        }
        Ok(crate::AiCapabilityAuthorityDecision {
            allowed,
            policy_fingerprint: "wait-broker-policy-v1".to_owned(),
        })
    }
}

/// The host's revocation version: a counter the tests bump with every
/// revocation.
pub(super) struct WaitRevocationVersion(pub(super) Arc<std::sync::atomic::AtomicU64>);

impl crate::AiCapabilityRevocationVersion for WaitRevocationVersion {
    fn current_version(&self) -> Option<u64> {
        Some(self.0.load(Ordering::SeqCst))
    }
}

/// The fixture's rules, narrowed to exactly `fingerprints`.
fn rules_admitting(scope: &AiScope, fingerprints: BTreeSet<String>) -> crate::AiResolvedRuleSet {
    let base = test_rules(scope.clone());
    let mut constraints = base.constraints().clone();
    constraints.allowed_tool_fingerprints = Some(fingerprints);
    crate::AiResolvedRuleSet::new(scope.clone(), constraints, base.applied_layers().to_vec())
        .expect("narrowed rules")
}

/// The fixed broker's five definition fingerprints.
fn broker_fingerprints(delivery: &AiCapabilityDeliveryTurn) -> BTreeSet<String> {
    delivery
        .current_tools()
        .into_iter()
        .map(|definition| definition.fingerprint)
        .collect()
}

fn broker_execute_fingerprint() -> String {
    crate::capability_delivery::fixed_broker_execute_fingerprint().to_owned()
}

/// Execute arguments of one bounded wait for the `wanted` parent.
fn wait_arguments(loaded_reference: &str) -> Value {
    json!({
        "loadedReference": loaded_reference,
        "arguments": [{"name": "id", "value": "wanted"}],
        "selections": ["id", "name"],
        "observation": {
            "timeoutSeconds": 60,
            "maximumEvents": 2,
            "condition": {"field": "id", "operator": "equal", "value": "wanted"}
        }
    })
}

#[derive(Default)]
struct ChangedOutcomeAudit(std::sync::Mutex<Vec<AiEgressManifest>>);

#[async_trait]
impl AiEgressDecisionAudit for ChangedOutcomeAudit {
    async fn record(
        &self,
        manifest: &AiEgressManifest,
        _decision: &crate::AiEgressDecision,
    ) -> Result<(), AiError> {
        self.0.lock().unwrap().push(manifest.clone());
        Ok(())
    }
}

mod filtered_changed {
    use graphql_orm::prelude::*;

    #[derive(
        GraphQLEntity, GraphQLOperations, serde::Serialize, serde::Deserialize, Clone, Debug,
    )]
    #[graphql_entity(
        backend = "sqlite",
        table = "broker_changed_records",
        plural = "BrokerChangedRecords",
        auth = "none"
    )]
    pub struct BrokerChangedRecord {
        #[primary_key]
        #[graphql_orm(auto_generated = false, classification = "internal")]
        #[sortable]
        pub id: String,
        #[filterable(type = "string")]
        #[subscription_filterable]
        #[graphql_orm(classification = "confidential")]
        pub status: String,
    }

    schema_roots! {
        backend: "sqlite",
        schema_policy: "managed",
        entities: [BrokerChangedRecord],
    }
}

#[tokio::test]
async fn brokered_changed_projects_annotated_where_and_direct_graphql_still_filters() {
    check_brokered_changed_where(false).await;
}

#[tokio::test]
async fn confidential_changed_predicate_is_hidden_and_refused_at_internal_ceiling() {
    check_brokered_changed_where(true).await;
}

async fn check_brokered_changed_where(internal_only: bool) {
    use filtered_changed::*;
    use futures::{StreamExt, future::poll_fn};
    use graphql_orm::{
        async_graphql::{
            Request, Variables,
            parser::{parse_schema, types::TypeSystemDefinition},
        },
        prelude::*,
    };
    use std::task::Poll;

    let fixture = wait_fixture().await;
    let migration = fixture
        .database
        .schema()
        .plan_migration_to_entities(
            "broker-changed",
            "broker Changed fixture",
            &[BrokerChangedRecord::metadata()],
        )
        .await
        .expect("plan Changed fixture");
    fixture
        .database
        .schema()
        .apply_migration(&migration, ApplyOptions::default())
        .await
        .expect("apply Changed fixture");
    let target_database = fixture.database.clone().with_subscription_key_limit(2);
    let schema = schema_builder(target_database.clone()).finish();
    let generated = graphql_orm_semantic_catalog();
    let operation = generated
        .operations
        .iter()
        .find(|operation| operation.kind == GraphqlOperationKind::Subscription)
        .expect("Changed operation")
        .clone()
        .with_subscription_observation(GraphqlSubscriptionObservationDescriptor {
            replay_mode: GraphqlSubscriptionReplayMode::ReplayThenLive,
            maximum_duration_seconds: Some(120),
            maximum_events: Some(20),
            condition_fields: Vec::new(),
        })
        .expect("host-reviewed subscription observation");
    let root = operation.field_name.clone();
    let where_arg = operation
        .arguments
        .iter()
        .find(|argument| argument.graphql_name.eq_ignore_ascii_case("where"))
        .expect("generated Where argument")
        .graphql_name
        .clone();
    let semantics = GraphqlSemanticCatalog::compose_descriptors(
        generated.entities.iter().cloned(),
        [operation],
    )
    .expect("host subscription catalogue");
    let field = |name: &str| {
        semantics
            .entities
            .iter()
            .flat_map(|entity| &entity.fields)
            .find(|field| field.field_name.eq_ignore_ascii_case(name))
            .expect("generated entity field")
            .field_name
            .as_str()
    };
    let status = field("status");
    let (eq, inclusion) = match status {
        "Status" => ("Eq", "In"),
        "STATUS" => ("EQ", "IN"),
        _ => ("eq", "in"),
    };
    let id = field("id");
    let sdl = schema.sdl();
    let directive = parse_schema(&sdl)
        .expect("generated SDL parses")
        .definitions
        .into_iter()
        .find_map(|definition| match definition {
            TypeSystemDefinition::Directive(directive)
                if directive.node.name.node == "changedWhere" =>
            {
                Some(directive.node)
            }
            _ => None,
        })
        .expect("generated Changed Where directive");
    let definition_line = directive.name.pos.line;
    let definition_start = directive
        .description
        .map_or(definition_line, |description| description.pos.line);
    let definition_lines = definition_start..=definition_line;
    let legacy_sdl = sdl
        .lines()
        .enumerate()
        .filter(|(index, _)| !definition_lines.contains(&(index + 1)))
        .map(|(_, line)| {
            line.split_once(" @changedWhere(")
                .map_or(line, |(field, _)| field)
        })
        .collect::<Vec<_>>()
        .join("\n");
    assert!(!legacy_sdl.contains("@changedWhere"));
    let filter = json!({(status): {(inclusion): ["ready", "open"]}});

    for (finished_sdl, annotated) in [(&legacy_sdl, false), (&sdl, true)] {
        let offered = annotated && !internal_only;
        let catalog = crate::AiGraphqlSubscriptionCapabilityCatalog::compile_with_options(
            "broker-changed",
            fixture.target_id.clone(),
            finished_sdl,
            &semantics,
            crate::AiGraphqlSubscriptionCapabilityLimits {
                changed_where_target_maximum_items: Some(
                    target_database.subscription_key_limit().try_into().unwrap(),
                ),
                ..Default::default()
            },
            crate::orm_subscription_capability_options(
                &target_database,
                &[BrokerChangedRecord::metadata()],
                Default::default(),
            ),
        )
        .expect("Changed capability catalogue");
        let capability = catalog.capabilities().next().expect("Changed capability");
        *fixture.broker_index.0.write().expect("index lock") = Arc::new(WaitCurrentIndex::index(
            &fixture.target_id,
            &semantics,
            &catalog,
            true,
        ));
        let lease = fixture.start_lease().await;
        let ceiling = if internal_only {
            DataClassification::Internal
        } else {
            DataClassification::Confidential
        };
        let delivery = fixture.delivery_for_changed_where(ceiling);
        let run = AiCapabilityRunBinding::from_lease(
            &lease,
            ProviderKind::OpenAi,
            delivery.session_binding(),
        );
        let discovery = fixture.broker.dispatch_discover(
            lease.principal_reference(), &run, delivery.session(),
            &json!({"text": "broker changed record", "kind": "generated_subscription", "maximumResults": 4}),
        ).await.expect("discover Changed capability");
        let candidate = &discovery["candidates"][0];
        assert_eq!(
            candidate["capabilityId"],
            capability.id().as_str(),
            "{discovery}"
        );
        let runtime = Arc::new(
            subscription_runtime(
                &fixture.database,
                &fixture.principal,
                &fixture.principal_active,
                &fixture.access_allowed,
                &fixture.clock,
                &fixture.target_id,
                &catalog,
                Some(&catalog),
                ceiling,
            )
            .await,
        );
        let metadata = crate::orm_tools::BrokerMetadataRequest {
            broker: &fixture.broker,
            principal: lease.principal_reference(),
            run: &run,
            session: delivery.session(),
            catalog: runtime.tool_catalog(),
            deployment_egress_ceiling: runtime.deployment_egress_maximum_classification(),
            maximum_output_bytes: 65_536,
        };
        let description = metadata.dispatch(
            AiCapabilityBrokerOperation::Describe, AiCapabilityDeliveryMode::FixedBroker,
            &json!({"capabilityId": candidate["capabilityId"], "candidateReference": candidate["candidateReference"]}),
        ).await.unwrap_or_else(|failure| panic!("describe Changed capability: {failure:?}")).output;
        let signature = description["operations"][0]["signature"]
            .as_str()
            .expect("broker signature");
        let advertises_where = signature.contains(&format!("{where_arg}?:"));
        if !internal_only {
            assert_eq!(advertises_where, offered, "{signature}");
        }

        if offered {
            assert!(signature.contains("ChangedWhereInput"));
            let describe_type = |name: &str| {
                let arguments = json!({
                    "loadedReference": description["loadedReference"],
                    "type": name,
                });
                let metadata = &metadata;
                async move {
                    metadata
                        .dispatch(
                            AiCapabilityBrokerOperation::DescribeType,
                            AiCapabilityDeliveryMode::FixedBroker,
                            &arguments,
                        )
                        .await
                        .unwrap_or_else(|failure| panic!("describe Changed type: {failure:?}"))
                        .output
                }
            };
            let where_type = describe_type("ChangedWhereInput").await;
            let fields = where_type["fields"].as_array().unwrap();
            assert_eq!(fields.len(), 1, "{where_type}");
            assert_eq!(fields[0]["name"], status);
            let predicate_type = describe_type(fields[0]["type"].as_str().unwrap()).await;
            assert!(
                predicate_type["fields"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|field| {
                        field["name"] == inclusion && field["description"] == "At most 2 operands."
                    }),
                "{predicate_type}"
            );
        }

        let operation_fingerprint = &semantics.operations[0].fingerprint;
        let mut sources = crate::AiReplayableSubscriptionSourceRegistry::new();
        sources
            .register(
                crate::AiReplayableSubscriptionSourceDescriptor::new(
                    "changed-test-source",
                    "v1",
                    fixture.target_id.clone(),
                    operation_fingerprint.clone(),
                )
                .expect("source descriptor"),
                Arc::new(fixture.source.clone()),
            )
            .expect("source registration");
        let audit = Arc::new(ChangedOutcomeAudit::default());
        let service = OrmAiSubscriptionWaitService::new(
            fixture.run_service.clone(),
            runtime,
            Arc::new(sources),
            Arc::new(TestRules(fixture.rules.clone())),
            audit.clone(),
            fixture.clock.clone(),
            AiSubscriptionWaitLimits::default(),
        )
        .with_capability_broker(fixture.broker.clone());

        let execute = delivery
            .broker_definition(AiCapabilityBrokerOperation::Execute)
            .unwrap();
        let result = AiProviderCallResult::test_result(
            &lease,
            None,
            "changed-broker-response",
            vec![(
                "changed-execute",
                AiCapabilityBrokerOperation::Execute.tool_id(),
                json!({
                    "loadedReference": description["loadedReference"],
                    "arguments": [
                        {"name": format!("{where_arg}.{status}.{inclusion}.0"), "value": "ready"},
                        {"name": format!("{where_arg}.{status}.{inclusion}.1"), "value": "open"}
                    ],
                    "selections": [id],
                    "observation": {"timeoutSeconds": 60, "maximumEvents": 2}
                }),
            )],
        )
        .test_with_tool_binding(
            0,
            execute.provider_name.clone(),
            execute.fingerprint.clone(),
        )
        .test_with_offered_tools(delivery.current_tools());
        let registered = fixture
            .register_result(
                &service,
                &fixture.rules,
                &lease,
                result,
                Some(delivery),
                test_rule_usage(),
            )
            .await;
        if offered {
            let registered = registered.expect("broker execute registers the filtered wait");
            let call =
                AiToolCallRecord::find_by_id(&fixture.database, &registered.tool_call_id().0)
                    .await
                    .unwrap()
                    .unwrap();
            assert_eq!(
                call.provider_facing_tool_id(),
                AI_CAPABILITY_EXECUTE_TOOL_ID
            );
            assert_eq!(call.tool_fingerprint, capability.fingerprint());
            fixture.clock.advance_seconds(60);
            assert!(matches!(
                service.process_next("changed-timeout").await.unwrap(),
                AiSubscriptionWaitWorkerOutcome::Queued { .. }
            ));
            {
                let manifests = audit.0.lock().unwrap();
                assert_eq!(manifests.len(), 1);
                assert_eq!(
                    manifests[0].maximum_classification(),
                    DataClassification::Confidential
                );
            }
            let resumed = fixture.resume().await;
            let adopted = service
                .adopt_wait(&resumed, resumed.latest_checkpoint_id().unwrap())
                .await
                .expect("classified timeout can be adopted")
                .expect("timeout continuation");
            let [manifest] = adopted.continuation().transfers() else {
                panic!("expected one timeout transfer");
            };
            assert_eq!(
                manifest.maximum_classification(),
                DataClassification::Confidential
            );
            assert!(crate::provider_calls::replay_tool_source(manifest).is_some());
        } else if annotated {
            assert_eq!(
                (
                    advertises_where,
                    matches!(
                        registered,
                        Err(AiError::InvalidInput(ref message))
                            if message == "compact subscription plan does not match the capability schema"
                    )
                ),
                (false, true),
                "{signature}"
            );
            assert!(fixture.source.captured_requests.lock().unwrap().is_empty());
        } else {
            assert!(matches!(registered, Err(AiError::InvalidInput(message))
                if message == "compact subscription plan does not match the capability schema"));
            assert!(fixture.source.captured_requests.lock().unwrap().is_empty());
        }
    }

    if internal_only {
        return;
    }
    let request = fixture
        .source
        .captured_requests
        .lock()
        .unwrap()
        .pop()
        .expect("broker's compiled request");
    assert_eq!(request.variables, json!({"v0": filter}));
    let mut compiled = Box::pin(
        schema.execute_stream(
            Request::new(request.document)
                .variables(Variables::from_json(request.variables))
                .data(AuthSubject::new("broker-changed-test")),
        ),
    );
    let mut direct = Box::pin(schema.execute_stream(Request::new(format!(
        r#"subscription {{ {root}({where_arg}: {{ {status}: {{ {eq}: "ready" }} }}) {{ {id} }} }}"#
    )).data(AuthSubject::new("broker-changed-test"))));
    for stream in [&mut compiled, &mut direct] {
        poll_fn(|cx| match stream.poll_next_unpin(cx) {
            Poll::Pending => Poll::Ready(()),
            Poll::Ready(response) => panic!("subscription admission failed: {response:?}"),
        })
        .await;
    }
    for (record_id, state) in [("skip", "pending"), ("match", "ready")] {
        BrokerChangedRecord::insert(
            &target_database,
            CreateBrokerChangedRecordInput {
                id: record_id.to_owned(),
                status: state.to_owned(),
            },
        )
        .await
        .expect("publish Changed event");
    }
    for (stream, wrapped) in [(&mut compiled, true), (&mut direct, false)] {
        let response = tokio::time::timeout(std::time::Duration::from_secs(3), stream.next())
            .await
            .expect("matching Changed event arrives")
            .expect("subscription remains open");
        assert!(response.errors.is_empty(), "{response:?}");
        let data = response.data.into_json().expect("event data");
        let event = &data[&root];
        let selected = if wrapped {
            event.as_object().unwrap().values().next().unwrap()
        } else {
            event
        };
        assert_eq!(selected[id], "match", "{data}");
    }
}

impl WaitFixture {
    /// A fixed-broker delivery over the fixture's subscription catalogue,
    /// compiled in process, with subscriptions brokered when `opted_in`.
    fn brokered_delivery(&self, opted_in: bool) -> AiCapabilityDeliveryTurn {
        self.delivery_for_model(opted_in, "coordinator-test-model", Vec::new())
    }

    fn delivery_for_changed_where(&self, ceiling: DataClassification) -> AiCapabilityDeliveryTurn {
        self.delivery_for_model_with_ceiling(true, "coordinator-test-model", Vec::new(), ceiling)
    }

    fn delivery_for_model(
        &self,
        opted_in: bool,
        model: &str,
        static_tools: Vec<ModelToolDefinition>,
    ) -> AiCapabilityDeliveryTurn {
        self.delivery_for_model_with_ceiling(
            opted_in,
            model,
            static_tools,
            DataClassification::Internal,
        )
    }

    fn delivery_for_model_with_ceiling(
        &self,
        opted_in: bool,
        model: &str,
        static_tools: Vec<ModelToolDefinition>,
        ceiling: DataClassification,
    ) -> AiCapabilityDeliveryTurn {
        let index_set =
            AiCapabilityIndexSet::compile([self.broker_index.current()]).expect("index set");
        let broker = self.broker.clone();
        let binding = AiProviderCapabilitySessionBinding::new(
            AiCapabilityDeliveryMode::FixedBroker,
            index_set.fingerprint(),
            static_tools
                .iter()
                .map(|tool| tool.fingerprint.clone())
                .collect(),
            "test-provider-projection-v1",
            model,
            ModelReasoningEffort::Unspecified,
            "a".repeat(64),
        )
        .expect("session binding");
        let session = AiCapabilityBrokerSession::new(AiCapabilityDeliveryLimits::default())
            .expect("broker session");
        let session = if opted_in {
            session
                .with_brokered_subscriptions()
                .with_changed_where_ceiling(ceiling)
        } else {
            session
        };
        AiCapabilityDeliveryTurn::select(
            &ProviderCapabilities {
                custom_tools: true,
                capability_delivery_modes: [AiCapabilityDeliveryMode::FixedBroker]
                    .into_iter()
                    .collect(),
                ..Default::default()
            },
            index_set.fingerprint(),
            static_tools,
            true,
            binding,
            broker,
            session,
        )
        .expect("fixed-broker delivery")
    }

    /// Discovers and describes the fixture's subscription through the
    /// broker and returns its loaded reference.
    async fn load_subscription(
        &self,
        delivery: &AiCapabilityDeliveryTurn,
        lease: &AiRunLease,
    ) -> String {
        self.load_subscription_for_provider(delivery, lease, ProviderKind::OpenAi)
            .await
    }

    async fn load_subscription_for_provider(
        &self,
        delivery: &AiCapabilityDeliveryTurn,
        lease: &AiRunLease,
        provider_kind: ProviderKind,
    ) -> String {
        let run =
            AiCapabilityRunBinding::from_lease(lease, provider_kind, delivery.session_binding());
        let discovery = delivery
            .broker()
            .dispatch_discover(
                lease.principal_reference(),
                &run,
                delivery.session(),
                &json!({
                    "text": "parent changed",
                    "kind": "generated_subscription",
                    "maximumResults": 4
                }),
            )
            .await
            .expect("subscription discovery");
        let candidate = &discovery["candidates"][0];
        assert_eq!(
            candidate["capabilityId"],
            self.capability_id.as_str(),
            "{discovery}"
        );
        assert_eq!(candidate["kind"], "generated_subscription");
        let description = delivery
            .broker()
            .dispatch_describe(
                lease.principal_reference(),
                &run,
                delivery.session(),
                &json!({
                    "capabilityId": candidate["capabilityId"],
                    "candidateReference": candidate["candidateReference"],
                }),
            )
            .await
            .expect("subscription description");
        assert_eq!(description.contract()["effect"], "wait");
        description.loaded_reference().to_owned()
    }

    /// One provider turn whose calls are broker executes of `loaded_reference`.
    fn broker_execute_result(
        &self,
        delivery: &AiCapabilityDeliveryTurn,
        lease: &AiRunLease,
        call_ids: &[&str],
        loaded_reference: &str,
    ) -> AiProviderCallResult {
        let execute = delivery
            .broker_definition(AiCapabilityBrokerOperation::Execute)
            .expect("execute definition");
        let mut result = AiProviderCallResult::test_result(
            lease,
            None,
            "brokered-subscription-response",
            call_ids
                .iter()
                .map(|call_id| {
                    (
                        *call_id,
                        AI_CAPABILITY_EXECUTE_TOOL_ID,
                        wait_arguments(loaded_reference),
                    )
                })
                .collect(),
        );
        for index in 0..call_ids.len() {
            result = result.test_with_tool_binding(
                index,
                execute.provider_name.clone(),
                execute.fingerprint.clone(),
            );
        }
        result.test_with_offered_tools(delivery.current_tools())
    }

    /// A direct subscription call of the fixture's capability.
    fn direct_result(&self, lease: &AiRunLease, call_ids: &[&str]) -> AiProviderCallResult {
        let plan = json!({
            "arguments": {"id": "wanted"},
            "fields": {"id": true, "name": true},
            "relationships": {},
            "condition": {"field": "id", "operator": "equal", "value": "wanted"},
            "timeoutSeconds": 60,
            "maximumEvents": 2
        });
        let mut result = AiProviderCallResult::test_result(
            lease,
            None,
            "direct-subscription-response",
            call_ids
                .iter()
                .map(|call_id| (*call_id, self.capability_id.as_str(), plan.clone()))
                .collect(),
        );
        for index in 0..call_ids.len() {
            result = result.test_with_tool_binding(
                index,
                self.provider_name.clone(),
                self.capability_fingerprint.clone(),
            );
        }
        result
    }

    /// A wait service over the same database, sources and target, with
    /// `catalog` as its registered subscriptions and `rules` as current
    /// rules.
    async fn service_with(
        &self,
        catalog: Option<&crate::AiGraphqlSubscriptionCapabilityCatalog>,
        rules: crate::AiResolvedRuleSet,
    ) -> Arc<OrmAiSubscriptionWaitService> {
        self.service_with_audit(catalog, rules, Arc::new(TestEgressAudit))
            .await
    }

    /// [`Self::service_with`] with an explicit egress-decision audit.
    async fn service_with_audit(
        &self,
        catalog: Option<&crate::AiGraphqlSubscriptionCapabilityCatalog>,
        rules: crate::AiResolvedRuleSet,
        audit: Arc<dyn AiEgressDecisionAudit>,
    ) -> Arc<OrmAiSubscriptionWaitService> {
        let runtime = subscription_runtime(
            &self.database,
            &self.principal,
            &self.principal_active,
            &self.access_allowed,
            &self.clock,
            &self.target_id,
            &self.capability_catalog,
            catalog,
            DataClassification::Internal,
        )
        .await;
        Arc::new(
            OrmAiSubscriptionWaitService::new(
                self.run_service.clone(),
                Arc::new(runtime),
                self.sources.clone(),
                Arc::new(TestRules(rules)),
                audit,
                self.clock.clone(),
                AiSubscriptionWaitLimits::default(),
            )
            .with_capability_broker(self.broker.clone()),
        )
    }

    /// The fixture's subscription recompiled under a lower event ceiling: the
    /// same root and source with a different capability fingerprint.
    fn replaced_catalog(&self) -> crate::AiGraphqlSubscriptionCapabilityCatalog {
        let replaced = crate::AiGraphqlSubscriptionCapabilityCatalog::compile(
            "subscription-test",
            self.target_id.clone(),
            WAIT_SDL,
            &self.semantics,
            crate::AiGraphqlSubscriptionCapabilityLimits {
                maximum_events: 10,
                ..Default::default()
            },
        )
        .expect("replaced subscription capabilities compile");
        let capability = replaced
            .capabilities()
            .next()
            .expect("replaced subscription capability");
        assert_eq!(capability.id(), &self.capability_id);
        assert_ne!(capability.fingerprint(), self.capability_fingerprint);
        replaced
    }

    /// Registers one brokered wait on a fresh run through `service`.
    async fn register_brokered(
        &self,
        service: &OrmAiSubscriptionWaitService,
        rules: &crate::AiResolvedRuleSet,
        call_id: &str,
    ) -> Result<AiRegisteredSubscriptionWait, AiError> {
        let delivery = self.brokered_delivery(true);
        let lease = self.start_lease().await;
        let loaded = self.load_subscription(&delivery, &lease).await;
        let result = self.broker_execute_result(&delivery, &lease, &[call_id], &loaded);
        self.register_result(
            service,
            rules,
            &lease,
            result,
            Some(delivery),
            test_rule_usage(),
        )
        .await
    }

    /// Claims and starts the fresh attempt of one queued wait outcome.
    async fn resume(&self) -> AiRunLease {
        let claimed = self
            .run_service
            .claim_next("brokered-resume-worker")
            .await
            .expect("fresh attempt claims")
            .expect("queued wait adoption exists");
        self.run_service
            .start(&claimed)
            .await
            .expect("fresh attempt starts")
    }
}

/// Runs the broker and the durable waiter against the provider executor's store.
pub(crate) struct BrokeredReplayFixture {
    fixture: WaitFixture,
    pub(crate) waits: Arc<OrmAiSubscriptionWaitService>,
}

impl BrokeredReplayFixture {
    pub(crate) async fn new(
        database: Database<SqliteBackend>,
        principal: AuthPrincipal,
        scope: AiScope,
        rules: crate::AiResolvedRuleSet,
        audit: Arc<dyn AiEgressDecisionAudit>,
    ) -> Self {
        let clock = Arc::new(FixedClock::new(OffsetDateTime::now_utc()));
        let fixture = wait_fixture_on(database, principal, scope, clock, rules, audit).await;
        let waits = fixture.service.clone();
        Self { fixture, waits }
    }

    pub(crate) async fn load(
        &self,
        lease: &AiRunLease,
        provider_kind: ProviderKind,
        model: &str,
        static_tools: Vec<ModelToolDefinition>,
    ) -> (AiCapabilityDeliveryTurn, Value) {
        let delivery = self.fixture.delivery_for_model(true, model, static_tools);
        let reference = self
            .fixture
            .load_subscription_for_provider(&delivery, lease, provider_kind)
            .await;
        (delivery, wait_arguments(&reference))
    }

    pub(crate) async fn queue_event(&self) {
        self.fixture.source.push(self.fixture.event(1, "wanted"));
        assert!(matches!(
            self.waits.process_next("brokered-event-worker").await,
            Ok(AiSubscriptionWaitWorkerOutcome::Queued { .. })
        ));
    }

    pub(crate) fn revoke(&self) {
        self.fixture.broker_allowed.store(false, Ordering::SeqCst);
        self.fixture.broker_version.fetch_add(1, Ordering::SeqCst);
    }
}

fn assert_stale(error: &AiError) {
    assert!(
        matches!(error, AiError::InvalidInput(message) if message == crate::AI_CAPABILITY_STALE),
        "{error:?}"
    );
}

#[tokio::test]
async fn sqlite_brokered_wait_keeps_both_identities_and_answers_the_broker_call() {
    let fixture = wait_fixture().await;
    let delivery = fixture.brokered_delivery(true);
    let lease = fixture.start_lease().await;
    let loaded = fixture.load_subscription(&delivery, &lease).await;
    assert!(
        delivery
            .session()
            .holds_loaded_subscription(&json!({"loadedReference": loaded}))
    );
    let result = fixture.broker_execute_result(&delivery, &lease, &["brokered-wait-call"], &loaded);
    let broker_arguments = result.tool_calls()[0].arguments().clone();
    let registered = fixture
        .register_result(
            &fixture.service,
            &fixture.rules,
            &lease,
            result,
            Some(delivery),
            test_rule_usage(),
        )
        .await
        .expect("brokered wait registers");

    // The row records the provider-facing broker call and the resolved
    // subscription: rules, authority and the plan use the resolved one.
    let call = AiToolCallRecord::find_by_id(&fixture.database, &registered.tool_call_id().0)
        .await
        .expect("tool call loads")
        .expect("tool call exists");
    assert_eq!(call.provider_call_id, "brokered-wait-call");
    assert_eq!(call.tool_id, fixture.capability_id.as_str());
    assert_eq!(call.tool_fingerprint, fixture.capability_fingerprint);
    assert_eq!(
        call.provider_tool_id.as_deref(),
        Some(AI_CAPABILITY_EXECUTE_TOOL_ID)
    );
    assert_eq!(
        call.provider_tool_fingerprint.as_deref(),
        Some(broker_execute_fingerprint().as_str())
    );
    assert_eq!(
        call.provider_facing_tool_id(),
        AI_CAPABILITY_EXECUTE_TOOL_ID
    );
    let protected = call
        .protected_arguments
        .clone()
        .expect("protected arguments");
    let (plan, evidence) = crate::orm_tools::open_call_arguments(&call, protected["value"].clone())
        .expect("brokered evidence opens");
    let evidence = evidence.expect("a brokered row keeps its broker evidence");
    assert_eq!(
        evidence.format,
        crate::orm_tools::BROKERED_CALL_EVIDENCE_FORMAT
    );
    assert_eq!(
        evidence.provider_tool_fingerprint,
        broker_execute_fingerprint()
    );
    assert_eq!(
        evidence.provider_argument_hash,
        canonical_json_hash(&broker_arguments).unwrap()
    );
    assert_eq!(evidence.rule_fingerprint, fixture.rules.fingerprint());
    assert_eq!(plan["timeoutSeconds"], 60);
    assert_eq!(plan["maximumEvents"], 2);
    assert_eq!(call.argument_hash, canonical_json_hash(&plan).unwrap());
    let waiter =
        AiSubscriptionWaiterRecord::find_by_id(&fixture.database, &registered.waiter_id().0)
            .await
            .expect("waiter loads")
            .expect("waiter exists");
    assert_eq!(
        waiter.capability_fingerprint,
        fixture.capability_fingerprint
    );
    assert_eq!(waiter.maximum_events, 2);

    // A non-matching event is examined under the resolved subscription; the
    // matching one completes the wait.
    fixture.source.push(fixture.event(1, "other"));
    assert!(matches!(
        fixture.service.process_next("brokered-wait-worker-a").await,
        Ok(AiSubscriptionWaitWorkerOutcome::Waiting { .. })
    ));
    fixture.source.push(fixture.event(2, "wanted"));
    assert!(matches!(
        fixture.service.process_next("brokered-wait-worker-b").await,
        Ok(AiSubscriptionWaitWorkerOutcome::Queued { .. })
    ));

    // The adopted result answers the provider's original broker call.
    let lease = fixture.resume().await;
    let control = AiSupervisedSubscriptionCheckpointControl::new(
        fixture.service.clone(),
        Arc::new(EmptySupervisedCheckpointControl),
    );
    let adopted = crate::AiAgentSupervisedCheckpointControl::adopt_classified(&control, &lease)
        .await
        .expect("brokered adoption validates")
        .expect("subscription checkpoint classifies");
    let crate::AiAdoptedClassifiedMutationBatch::Subscription(adopted) = adopted else {
        panic!("a wait checkpoint is never a mutation checkpoint");
    };
    let [
        ModelInputBlock::ToolResult {
            call_id,
            tool_id,
            output,
        },
    ] = adopted.continuation().input()
    else {
        panic!("one tool result answers the broker call");
    };
    assert_eq!(call_id, "brokered-wait-call");
    assert_eq!(tool_id, AI_CAPABILITY_EXECUTE_TOOL_ID);
    assert_eq!(output["data"]["ParentChanged"]["id"], "wanted", "{output}");
    let consumed =
        crate::AiAgentSupervisedCheckpointControl::consume_subscription(&control, &lease, &adopted)
            .await
            .expect("brokered wait consumes once");
    assert!(consumed.latest_checkpoint_id().is_none());
    let call = AiToolCallRecord::find_by_id(&fixture.database, &registered.tool_call_id().0)
        .await
        .expect("tool call loads")
        .expect("tool call exists");
    assert_eq!(call.state, "completed");
    assert_eq!(
        call.provider_tool_id.as_deref(),
        Some(AI_CAPABILITY_EXECUTE_TOOL_ID)
    );
}

#[tokio::test]
async fn brokered_subscriptions_need_the_opt_in_and_the_delivery() {
    let fixture = wait_fixture().await;
    let lease = fixture.start_lease().await;
    // A session that did not opt in neither discovers nor loads one.
    let closed = fixture.brokered_delivery(false);
    let run =
        AiCapabilityRunBinding::from_lease(&lease, ProviderKind::OpenAi, closed.session_binding());
    assert!(matches!(
        closed
            .broker()
            .dispatch_discover(
                lease.principal_reference(),
                &run,
                closed.session(),
                &json!({"text": "parent changed", "kind": "generated_subscription", "maximumResults": 4}),
            )
            .await,
        Err(AiError::InvalidInput(_))
    ));
    let unfiltered = closed
        .broker()
        .dispatch_discover(
            lease.principal_reference(),
            &run,
            closed.session(),
            &json!({"text": "parent changed", "maximumResults": 8}),
        )
        .await
        .expect("unfiltered discovery");
    assert!(
        unfiltered["candidates"]
            .as_array()
            .expect("candidates")
            .iter()
            .all(|candidate| candidate["kind"] != "generated_subscription"),
        "{unfiltered}"
    );

    // An opted-in session loads it, but registration refuses the broker
    // call without that delivery, or with a delivery that did not opt in.
    let open = fixture.brokered_delivery(true);
    let loaded = fixture.load_subscription(&open, &lease).await;
    assert!(
        !closed
            .session()
            .holds_loaded_subscription(&json!({"loadedReference": loaded}))
    );
    for delivery in [None, Some(closed.clone())] {
        let lease = fixture.start_lease().await;
        let loaded = fixture.load_subscription(&open, &lease).await;
        let result = fixture.broker_execute_result(&open, &lease, &["unrouted-wait-call"], &loaded);
        assert!(matches!(
            fixture
                .register_result(
                    &fixture.service,
                    &fixture.rules,
                    &lease,
                    result,
                    delivery,
                    test_rule_usage(),
                )
                .await,
            Err(AiError::Forbidden)
        ));
    }
    assert_eq!(
        AiSubscriptionWaiterRecord::query(fixture.database.pool())
            .fetch_all()
            .await
            .expect("waiters load")
            .len(),
        0
    );
}

#[tokio::test]
async fn brokered_waits_are_classified_by_the_resolved_subscription_fingerprint() {
    let fixture = wait_fixture().await;
    let delivery = fixture.brokered_delivery(true);
    // Rules that admit only the five broker definitions admit no
    // subscription: classification never uses the broker fingerprint.
    let broker_only = rules_admitting(&fixture.scope, broker_fingerprints(&delivery));
    let service = fixture
        .service_with(Some(&fixture.capability_catalog), broker_only.clone())
        .await;
    assert!(matches!(
        fixture
            .register_brokered(&service, &broker_only, "broker-only-call")
            .await,
        Err(AiError::Forbidden)
    ));

    // Rules that admit the subscription but not the broker execute
    // definition admit the direct call, and refuse the broker call the
    // provider actually made.
    let subscription_only = rules_admitting(
        &fixture.scope,
        BTreeSet::from([fixture.capability_fingerprint.clone()]),
    );
    let service = fixture
        .service_with(Some(&fixture.capability_catalog), subscription_only.clone())
        .await;
    assert!(matches!(
        fixture
            .register_brokered(&service, &subscription_only, "unadmitted-broker-call")
            .await,
        Err(AiError::Forbidden)
    ));
    let lease = fixture.start_lease().await;
    let direct = fixture.direct_result(&lease, &["direct-wait-call"]);
    fixture
        .register_result(
            &service,
            &subscription_only,
            &lease,
            direct,
            None,
            test_rule_usage(),
        )
        .await
        .expect("the direct subscription is admitted");

    // Rules that admit both register the brokered wait.
    let mut both = broker_fingerprints(&delivery);
    both.insert(fixture.capability_fingerprint.clone());
    let both = rules_admitting(&fixture.scope, both);
    let service = fixture
        .service_with(Some(&fixture.capability_catalog), both.clone())
        .await;
    fixture
        .register_brokered(&service, &both, "admitted-broker-call")
        .await
        .expect("rules admitting the resolved subscription register it");
}

#[tokio::test]
async fn brokered_waits_keep_the_direct_turn_and_run_limits() {
    let fixture = wait_fixture().await;
    // One wait per provider turn: a turn with two calls registers neither,
    // through the broker or directly.
    let delivery = fixture.brokered_delivery(true);
    let lease = fixture.start_lease().await;
    let loaded = fixture.load_subscription(&delivery, &lease).await;
    let two = fixture.broker_execute_result(
        &delivery,
        &lease,
        &["brokered-wait-a", "brokered-wait-b"],
        &loaded,
    );
    assert!(matches!(
        fixture
            .register_result(
                &fixture.service,
                &fixture.rules,
                &lease,
                two,
                Some(delivery.clone()),
                test_rule_usage(),
            )
            .await,
        Err(AiError::Conflict)
    ));
    let lease = fixture.start_lease().await;
    let two = fixture.direct_result(&lease, &["direct-wait-a", "direct-wait-b"]);
    assert!(matches!(
        fixture
            .register_result(
                &fixture.service,
                &fixture.rules,
                &lease,
                two,
                None,
                test_rule_usage(),
            )
            .await,
        Err(AiError::Conflict)
    ));

    // Rule run usage beyond the rules' step ceiling refuses both.
    let exhausted: AiRuleRunUsage = serde_json::from_value(json!({
        "startedAtUnix": TEST_NOW,
        "providerCalls": 1,
        "steps": 11,
        "outputTokens": 1,
        "costMicrounits": 0,
        "toolUnits": 0,
        "webSearchCalls": 0,
        "imageUnits": 0
    }))
    .expect("exhausted usage");
    let lease = fixture.start_lease().await;
    let loaded = fixture.load_subscription(&delivery, &lease).await;
    let brokered = fixture.broker_execute_result(&delivery, &lease, &["over-budget"], &loaded);
    let brokered = fixture
        .register_result(
            &fixture.service,
            &fixture.rules,
            &lease,
            brokered,
            Some(delivery.clone()),
            exhausted,
        )
        .await;
    let lease = fixture.start_lease().await;
    let direct = fixture.direct_result(&lease, &["over-budget-direct"]);
    let direct = fixture
        .register_result(
            &fixture.service,
            &fixture.rules,
            &lease,
            direct,
            None,
            exhausted,
        )
        .await;
    assert!(
        brokered.is_err() && direct.is_err(),
        "{brokered:?} {direct:?}"
    );
    assert_eq!(
        std::mem::discriminant(brokered.as_ref().unwrap_err()),
        std::mem::discriminant(direct.as_ref().unwrap_err())
    );

    // One wait per run: the parked run's lease cannot register another.
    let lease = fixture.start_lease().await;
    let loaded = fixture.load_subscription(&delivery, &lease).await;
    let first = fixture.broker_execute_result(&delivery, &lease, &["first-wait"], &loaded);
    fixture
        .register_result(
            &fixture.service,
            &fixture.rules,
            &lease,
            first,
            Some(delivery.clone()),
            test_rule_usage(),
        )
        .await
        .expect("the first wait registers");
    let loaded = fixture.load_subscription(&delivery, &lease).await;
    let second = fixture.broker_execute_result(&delivery, &lease, &["second-wait"], &loaded);
    assert!(
        fixture
            .register_result(
                &fixture.service,
                &fixture.rules,
                &lease,
                second,
                Some(delivery),
                test_rule_usage(),
            )
            .await
            .is_err()
    );
    assert_eq!(
        AiSubscriptionWaiterRecord::query(fixture.database.pool())
            .fetch_all()
            .await
            .expect("waiters load")
            .len(),
        1
    );
}

#[tokio::test]
async fn sqlite_a_replaced_or_removed_subscription_closes_the_wait_as_capability_stale() {
    let fixture = wait_fixture().await;
    let replaced = fixture.replaced_catalog();
    let cases = [
        ("replaced-brokered", true, Some(&replaced)),
        ("removed-brokered", true, None),
        ("replaced-direct", false, Some(&replaced)),
    ];
    for (call_id, brokered, catalog) in cases {
        let registered = if brokered {
            fixture
                .register_brokered(&fixture.service, &fixture.rules, call_id)
                .await
        } else {
            let lease = fixture.start_lease().await;
            let result = fixture.direct_result(&lease, &[call_id]);
            fixture
                .register_result(
                    &fixture.service,
                    &fixture.rules,
                    &lease,
                    result,
                    None,
                    test_rule_usage(),
                )
                .await
        }
        .expect("wait registers against the current subscription");
        let stale = fixture.service_with(catalog, fixture.rules.clone()).await;
        fixture.source.push(fixture.event(1, "wanted"));
        assert!(
            matches!(
                stale.process_next("stale-wait-worker").await,
                Ok(AiSubscriptionWaitWorkerOutcome::Closed { waiter_id, .. })
                    if waiter_id == registered.waiter_id()
            ),
            "{call_id}"
        );
        // Drop the unconsumed event so the next case starts clean.
        fixture
            .source
            .items
            .lock()
            .expect("source queue lock")
            .clear();
        let run = AiRunRecord::find_by_id(&fixture.database, &registered.run_id().0)
            .await
            .expect("run loads")
            .expect("run exists");
        assert_eq!(run.state, AiRunState::Failed.as_str(), "{call_id}");
        assert_eq!(
            run.error_code.as_deref(),
            Some("capability_stale"),
            "{call_id}"
        );
        let call = AiToolCallRecord::find_by_id(&fixture.database, &registered.tool_call_id().0)
            .await
            .expect("tool call loads")
            .expect("tool call exists");
        assert_eq!(call.authorization_code.as_deref(), Some("capability_stale"));
        assert_eq!(
            AiSubscriptionWaitAdoptionRecord::query(fixture.database.pool())
                .fetch_all()
                .await
                .expect("adoptions load")
                .len(),
            0,
            "{call_id}: nothing is delivered"
        );
    }
}

#[tokio::test]
async fn sqlite_a_subscription_replaced_before_resumption_is_stale_and_delivers_nothing() {
    let fixture = wait_fixture().await;
    fixture
        .register_brokered(&fixture.service, &fixture.rules, "resume-stale-call")
        .await
        .expect("brokered wait registers");
    fixture.source.push(fixture.event(1, "wanted"));
    assert!(matches!(
        fixture.service.process_next("resume-stale-worker").await,
        Ok(AiSubscriptionWaitWorkerOutcome::Queued { .. })
    ));
    let lease = fixture.resume().await;
    let replaced = fixture.replaced_catalog();
    let stale = fixture
        .service_with(Some(&replaced), fixture.rules.clone())
        .await;
    let control = AiSupervisedSubscriptionCheckpointControl::new(
        stale,
        Arc::new(EmptySupervisedCheckpointControl),
    );
    let error = crate::AiAgentSupervisedCheckpointControl::adopt_classified(&control, &lease)
        .await
        .expect_err("a replaced subscription is never resumed");
    assert_stale(&error);
    let adoptions = AiSubscriptionWaitAdoptionRecord::query(fixture.database.pool())
        .fetch_all()
        .await
        .expect("adoptions load");
    assert_eq!(adoptions.len(), 1);
    assert_eq!(adoptions[0].state, "queued", "the adoption was not claimed");
}

#[tokio::test]
async fn sqlite_a_brokered_wait_row_cannot_be_downgraded_to_a_direct_one() {
    let fixture = wait_fixture().await;
    let registered = fixture
        .register_brokered(&fixture.service, &fixture.rules, "downgraded-wait-call")
        .await
        .expect("brokered wait registers");
    AiToolCallRecord::update_by_id(
        &fixture.database,
        &registered.tool_call_id().0,
        UpdateAiToolCallRecordInput {
            provider_tool_id: Some(None),
            provider_tool_fingerprint: Some(None),
            ..Default::default()
        },
    )
    .await
    .expect("columns clear");
    fixture.source.push(fixture.event(1, "wanted"));
    assert!(matches!(
        fixture.service.process_next("downgraded-wait-worker").await,
        Err(AiError::Conflict)
    ));
    assert_eq!(
        AiSubscriptionWaitAdoptionRecord::query(fixture.database.pool())
            .fetch_all()
            .await
            .expect("adoptions load")
            .len(),
        0
    );
}

#[tokio::test]
async fn sqlite_the_read_broker_path_describes_a_subscription_and_never_runs_one() {
    let fixture = wait_fixture().await;
    let delivery = fixture.brokered_delivery(true);
    let lease = fixture.start_lease().await;
    let run = AiCapabilityRunBinding::from_lease(
        &lease,
        ProviderKind::OpenAi,
        delivery.session_binding(),
    );
    let discovery = delivery
        .broker()
        .dispatch_discover(
            lease.principal_reference(),
            &run,
            delivery.session(),
            &json!({"text": "parent changed", "kind": "generated_subscription", "maximumResults": 4}),
        )
        .await
        .expect("subscription discovery");
    let candidate = &discovery["candidates"][0];
    let runtime = subscription_runtime(
        &fixture.database,
        &fixture.principal,
        &fixture.principal_active,
        &fixture.access_allowed,
        &fixture.clock,
        &fixture.target_id,
        &fixture.capability_catalog,
        Some(&fixture.capability_catalog),
        DataClassification::Internal,
    )
    .await;
    let tools = crate::OrmAiApplicationToolCallService::new(
        fixture.run_service.clone(),
        Arc::new(runtime),
        Arc::new(TestEgressAudit),
        fixture.clock.clone(),
        crate::AiApplicationToolCallLimits::new(
            8_192,
            65_536,
            4,
            4,
            Duration::seconds(30),
            Duration::seconds(10),
        )
        .expect("tool limits"),
    );
    let route = AiToolResultEgressRoute::new(
        "test-profile",
        "local-test",
        crate::AiDestinationTrust::Local,
        "continue_broker_call",
        "none",
        "egress-v1",
    )
    .expect("egress route");
    let broker_call = |lease: &AiRunLease,
                       operation: AiCapabilityBrokerOperation,
                       call_id: &str,
                       arguments: Value| {
        let definition = delivery
            .broker_definition(operation)
            .expect("broker definition");
        AiProviderCallResult::test_result(
            lease,
            None,
            "read-broker-response",
            vec![(call_id, operation.tool_id(), arguments)],
        )
        .test_with_tool_binding(
            0,
            definition.provider_name.clone(),
            definition.fingerprint.clone(),
        )
        .test_with_offered_tools(delivery.current_tools())
    };
    let context = |turn: u32| {
        crate::AiApplicationToolCallContext::new(
            turn,
            0,
            fixture.scope.clone(),
            "read-broker-correlation",
            "read-broker-response",
        )
        .expect("tool context")
    };

    // Describe returns the compact signature and the observation bounds.
    let describe = broker_call(
        &lease,
        AiCapabilityBrokerOperation::Describe,
        "describe-call",
        json!({
            "capabilityId": candidate["capabilityId"],
            "candidateReference": candidate["candidateReference"],
        }),
    );
    let described = tools
        .execute_capability_broker_call(&lease, &describe, context(0), route.clone(), &delivery)
        .await
        .expect("describe persists");
    let Some(ModelInputBlock::ToolResult { output, .. }) = described.model_input() else {
        panic!("describe answers the broker call");
    };
    let rendered = output.to_string();
    assert!(rendered.contains("ParentChanged("), "{rendered}");
    assert!(rendered.contains(r#""effect":"wait""#), "{rendered}");
    assert!(
        rendered.contains(r#""maximumTimeoutSeconds":120"#),
        "{rendered}"
    );
    assert!(rendered.contains(r#""maximumEvents":20"#), "{rendered}");
    assert!(rendered.contains(r#""operators":["equal"]"#), "{rendered}");
    let loaded_reference = delivery
        .session()
        .loaded_bindings()
        .first()
        .expect("describe loaded the subscription")
        .audit_reference();
    assert!(rendered.contains(&loaded_reference), "{rendered}");
    let lease = described.into_lease();

    // Execute on the read path waits for nothing and runs nothing: the
    // fixed correction answers the broker call.
    let execute = broker_call(
        &lease,
        AiCapabilityBrokerOperation::Execute,
        "unrouted-execute-call",
        wait_arguments(&loaded_reference),
    );
    let refused = tools
        .execute_capability_broker_call(&lease, &execute, context(1), route, &delivery)
        .await
        .expect("a durable refusal");
    assert_eq!(
        refused.state(),
        crate::AiApplicationToolCallState::ExecutionFailed
    );
    let Some(ModelInputBlock::ToolResult {
        call_id,
        tool_id,
        output,
    }) = refused.model_input()
    else {
        panic!("the refusal answers the broker call");
    };
    assert_eq!(call_id, "unrouted-execute-call");
    assert_eq!(tool_id, AI_CAPABILITY_EXECUTE_TOOL_ID);
    assert!(
        output["correction"]
            .as_str()
            .is_some_and(|text| text.contains("cannot wait for events")),
        "{output}"
    );
    assert_eq!(
        AiSubscriptionWaiterRecord::query(fixture.database.pool())
            .fetch_all()
            .await
            .expect("waiters load")
            .len(),
        0
    );
}

/// The run state, run error code and tool-call authorization code of one wait.
async fn closed_codes(
    fixture: &WaitFixture,
    registered: &AiRegisteredSubscriptionWait,
) -> (String, Option<String>, Option<String>) {
    let run = AiRunRecord::find_by_id(&fixture.database, &registered.run_id().0)
        .await
        .expect("run loads")
        .expect("run exists");
    let call = AiToolCallRecord::find_by_id(&fixture.database, &registered.tool_call_id().0)
        .await
        .expect("tool call loads")
        .expect("tool call exists");
    (run.state, run.error_code, call.authorization_code)
}

async fn adoption_count(fixture: &WaitFixture) -> usize {
    AiSubscriptionWaitAdoptionRecord::query(fixture.database.pool())
        .fetch_all()
        .await
        .expect("adoptions load")
        .len()
}

#[tokio::test]
async fn sqlite_revoked_broker_policy_closes_a_parked_brokered_wait_but_not_a_direct_one() {
    let fixture = wait_fixture().await;
    let brokered = fixture
        .register_brokered(&fixture.service, &fixture.rules, "policy-revoked-call")
        .await
        .expect("brokered wait registers");
    let lease = fixture.start_lease().await;
    let direct = fixture.direct_result(&lease, &["direct-unaffected-call"]);
    let direct = fixture
        .register_result(
            &fixture.service,
            &fixture.rules,
            &lease,
            direct,
            None,
            test_rule_usage(),
        )
        .await
        .expect("direct wait registers");

    // The host revokes the broker's capability policy after both parked.
    // The runtime catalogue and every direct-wait policy still admit the
    // subscription; only broker admission changed.
    fixture.broker_allowed.store(false, Ordering::SeqCst);
    let mut closed = false;
    let mut queued = false;
    for worker in ["revoked-worker-a", "revoked-worker-b"] {
        fixture.source.push(fixture.event(1, "wanted"));
        match fixture.service.process_next(worker).await {
            Ok(AiSubscriptionWaitWorkerOutcome::Closed { waiter_id, .. }) => {
                assert_eq!(waiter_id, brokered.waiter_id());
                closed = true;
            }
            Ok(AiSubscriptionWaitWorkerOutcome::Queued { waiter_id, .. }) => {
                assert_eq!(waiter_id, direct.waiter_id());
                queued = true;
            }
            other => panic!("unexpected outcome: {other:?}"),
        }
    }
    assert!(closed && queued);
    assert_eq!(
        closed_codes(&fixture, &brokered).await,
        (
            AiRunState::Failed.as_str().to_owned(),
            Some("subscription_authority_revoked".to_owned()),
            Some("subscription_authority_revoked".to_owned()),
        )
    );
    assert_eq!(
        adoption_count(&fixture).await,
        1,
        "only the direct wait delivered"
    );
}

#[tokio::test]
async fn sqlite_revoked_broker_policy_refuses_resuming_a_queued_brokered_wait() {
    let fixture = wait_fixture().await;
    fixture
        .register_brokered(&fixture.service, &fixture.rules, "resume-revoked-call")
        .await
        .expect("brokered wait registers");
    fixture.source.push(fixture.event(1, "wanted"));
    assert!(matches!(
        fixture.service.process_next("resume-revoked-worker").await,
        Ok(AiSubscriptionWaitWorkerOutcome::Queued { .. })
    ));
    let lease = fixture.resume().await;
    fixture.broker_allowed.store(false, Ordering::SeqCst);
    let control = AiSupervisedSubscriptionCheckpointControl::new(
        fixture.service.clone(),
        Arc::new(EmptySupervisedCheckpointControl),
    );
    assert!(matches!(
        crate::AiAgentSupervisedCheckpointControl::adopt_classified(&control, &lease).await,
        Err(AiError::Forbidden)
    ));
    let adoptions = AiSubscriptionWaitAdoptionRecord::query(fixture.database.pool())
        .fetch_all()
        .await
        .expect("adoptions load");
    assert_eq!(adoptions[0].state, "queued", "the adoption was not claimed");
}

#[tokio::test]
async fn sqlite_a_removed_loaded_subscription_answers_as_an_unknown_reference() {
    let fixture = wait_fixture().await;
    let delivery = fixture.brokered_delivery(true);
    let lease = fixture.start_lease().await;
    let reference = fixture.load_subscription(&delivery, &lease).await;
    let run = AiCapabilityRunBinding::from_lease(
        &lease,
        ProviderKind::OpenAi,
        delivery.session_binding(),
    );
    fixture.broker_index.remove_subscriptions(&fixture);
    let unknown = "f".repeat(64);
    assert_ne!(reference, unknown);
    for reference in [reference, unknown] {
        for arguments in [
            wait_arguments(&reference),
            json!({"loadedReference": reference, "continuation": "a".repeat(64)}),
        ] {
            assert!(
                matches!(
                    fixture.broker.authorize_broker_execution(
                        lease.principal_reference(), &run, delivery.session(), &arguments,
                    ).await,
                    Err(AiError::InvalidInput(code)) if code == crate::AI_CAPABILITY_SELECTION_STALE
                ),
                "execute {reference}"
            );
        }
        assert!(
            matches!(
                fixture.broker.dispatch_describe_type(
                    lease.principal_reference(), &run, delivery.session(),
                    &json!({"loadedReference": reference, "type": "Parent"}),
                ).await,
                Err(AiError::InvalidInput(code)) if code == crate::AI_CAPABILITY_SELECTION_STALE
            ),
            "describe_type {reference}"
        );
    }
}

#[tokio::test]
async fn sqlite_a_broker_entry_removed_under_a_parked_wait_is_capability_stale() {
    let fixture = wait_fixture().await;
    let parked = fixture
        .register_brokered(&fixture.service, &fixture.rules, "entry-removed-call")
        .await
        .expect("brokered wait registers");
    let queued = fixture
        .register_brokered(
            &fixture.service,
            &fixture.rules,
            "entry-removed-queued-call",
        )
        .await
        .expect("second brokered wait registers");
    // Deliver the second wait's outcome while the entry still exists; the
    // first stays parked.
    fixture.source.push(fixture.event(1, "wanted"));
    let delivered = fixture
        .service
        .process_next("entry-worker-a")
        .await
        .expect("one wait delivers");
    let AiSubscriptionWaitWorkerOutcome::Queued {
        waiter_id: delivered,
        ..
    } = delivered
    else {
        panic!("one wait queues: {delivered:?}");
    };
    let still_parked = if delivered == parked.waiter_id() {
        &queued
    } else {
        &parked
    };

    // The host removes the subscription from the broker's index. The
    // runtime catalogue still registers it with the same fingerprint.
    fixture.broker_index.remove_subscriptions(&fixture);
    fixture.source.push(fixture.event(2, "wanted"));
    assert!(matches!(
        fixture.service.process_next("entry-worker-b").await,
        Ok(AiSubscriptionWaitWorkerOutcome::Closed { waiter_id, .. })
            if waiter_id == still_parked.waiter_id()
    ));
    assert_eq!(
        closed_codes(&fixture, still_parked).await,
        (
            AiRunState::Failed.as_str().to_owned(),
            Some("capability_stale".to_owned()),
            Some("capability_stale".to_owned()),
        )
    );
    // The delivered wait cannot resume either.
    let lease = fixture.resume().await;
    let control = AiSupervisedSubscriptionCheckpointControl::new(
        fixture.service.clone(),
        Arc::new(EmptySupervisedCheckpointControl),
    );
    let error = crate::AiAgentSupervisedCheckpointControl::adopt_classified(&control, &lease)
        .await
        .expect_err("a removed broker entry is never resumed");
    assert_stale(&error);
    assert_eq!(adoption_count(&fixture).await, 1);
}

#[tokio::test]
async fn sqlite_a_service_without_the_broker_refuses_and_closes_brokered_waits() {
    let fixture = wait_fixture().await;
    let runtime = subscription_runtime(
        &fixture.database,
        &fixture.principal,
        &fixture.principal_active,
        &fixture.access_allowed,
        &fixture.clock,
        &fixture.target_id,
        &fixture.capability_catalog,
        Some(&fixture.capability_catalog),
        DataClassification::Internal,
    )
    .await;
    let unbrokered = Arc::new(OrmAiSubscriptionWaitService::new(
        fixture.run_service.clone(),
        Arc::new(runtime),
        fixture.sources.clone(),
        Arc::new(TestRules(fixture.rules.clone())),
        Arc::new(TestEgressAudit),
        fixture.clock.clone(),
        AiSubscriptionWaitLimits::default(),
    ));
    assert!(matches!(
        fixture
            .register_brokered(&unbrokered, &fixture.rules, "unbrokered-call")
            .await,
        Err(AiError::Forbidden)
    ));
    let registered = fixture
        .register_brokered(&fixture.service, &fixture.rules, "claimed-unbrokered-call")
        .await
        .expect("brokered wait registers");
    fixture.source.push(fixture.event(1, "wanted"));
    assert!(matches!(
        unbrokered.process_next("unbrokered-worker").await,
        Ok(AiSubscriptionWaitWorkerOutcome::Closed { waiter_id, .. })
            if waiter_id == registered.waiter_id()
    ));
    assert_eq!(adoption_count(&fixture).await, 0);
}

/// An egress-decision audit that applies `revoke` while its record awaits:
/// the host's change lands after every earlier delivery check passed.
struct RevokingEgressAudit {
    revoke: Box<dyn Fn() + Send + Sync>,
}

#[async_trait]
impl AiEgressDecisionAudit for RevokingEgressAudit {
    async fn record(
        &self,
        _manifest: &AiEgressManifest,
        _decision: &crate::AiEgressDecision,
    ) -> Result<(), AiError> {
        (self.revoke)();
        tokio::task::yield_now().await;
        Ok(())
    }
}

#[tokio::test]
async fn sqlite_a_broker_change_while_delivery_awaits_queues_nothing() {
    let fixture = wait_fixture().await;
    let policy = {
        let allowed = fixture.broker_allowed.clone();
        fixture
            .service_with_audit(
                Some(&fixture.capability_catalog),
                fixture.rules.clone(),
                Arc::new(RevokingEgressAudit {
                    revoke: Box::new(move || allowed.store(false, Ordering::SeqCst)),
                }),
            )
            .await
    };
    let registered = fixture
        .register_brokered(&fixture.service, &fixture.rules, "delivery-revoked-call")
        .await
        .expect("brokered wait registers");
    // The claim, the open and the first delivery check pass; the policy is
    // revoked while the egress decision is audited, before the durable
    // write.
    fixture.source.push(fixture.event(1, "wanted"));
    assert!(matches!(
        policy.process_next("delivery-revoked-worker").await,
        Ok(AiSubscriptionWaitWorkerOutcome::Closed { waiter_id, .. })
            if waiter_id == registered.waiter_id()
    ));
    assert_eq!(
        closed_codes(&fixture, &registered).await.1.as_deref(),
        Some("subscription_authority_revoked")
    );
    assert_eq!(adoption_count(&fixture).await, 0, "nothing was queued");
}

#[tokio::test]
async fn sqlite_a_broker_entry_removed_while_delivery_awaits_queues_nothing() {
    let fixture = wait_fixture().await;
    let index = fixture.broker_index.clone();
    let without = Arc::new(WaitCurrentIndex::index(
        &fixture.target_id,
        &fixture.semantics,
        &fixture.capability_catalog,
        false,
    ));
    let removing = fixture
        .service_with_audit(
            Some(&fixture.capability_catalog),
            fixture.rules.clone(),
            Arc::new(RevokingEgressAudit {
                revoke: Box::new(move || {
                    *index.0.write().expect("index lock") = Arc::clone(&without);
                }),
            }),
        )
        .await;
    let registered = fixture
        .register_brokered(&fixture.service, &fixture.rules, "delivery-removed-call")
        .await
        .expect("brokered wait registers");
    fixture.source.push(fixture.event(1, "wanted"));
    assert!(matches!(
        removing.process_next("delivery-removed-worker").await,
        Ok(AiSubscriptionWaitWorkerOutcome::Closed { waiter_id, .. })
            if waiter_id == registered.waiter_id()
    ));
    assert_eq!(
        closed_codes(&fixture, &registered).await.1.as_deref(),
        Some("capability_stale")
    );
    assert_eq!(adoption_count(&fixture).await, 0, "nothing was queued");
}

#[tokio::test]
async fn sqlite_a_broker_change_between_adoption_and_consumption_delivers_nothing() {
    for revoke_policy in [true, false] {
        let fixture = wait_fixture().await;
        let registered = fixture
            .register_brokered(&fixture.service, &fixture.rules, "consume-revoked-call")
            .await
            .expect("brokered wait registers");
        fixture.source.push(fixture.event(1, "wanted"));
        assert!(matches!(
            fixture.service.process_next("consume-revoked-worker").await,
            Ok(AiSubscriptionWaitWorkerOutcome::Queued { .. })
        ));
        let lease = fixture.resume().await;
        let control = AiSupervisedSubscriptionCheckpointControl::new(
            fixture.service.clone(),
            Arc::new(EmptySupervisedCheckpointControl),
        );
        let Some(crate::AiAdoptedClassifiedMutationBatch::Subscription(adopted)) =
            crate::AiAgentSupervisedCheckpointControl::adopt_classified(&control, &lease)
                .await
                .expect("adoption validates while the broker admits it")
        else {
            panic!("subscription checkpoint classifies");
        };
        // The host's change lands after adoption returned and before the
        // result is handed to the provider.
        if revoke_policy {
            fixture.broker_allowed.store(false, Ordering::SeqCst);
        } else {
            fixture.broker_index.remove_subscriptions(&fixture);
        }
        let error = crate::AiAgentSupervisedCheckpointControl::consume_subscription(
            &control, &lease, &adopted,
        )
        .await
        .expect_err("nothing is consumed or delivered");
        if revoke_policy {
            assert!(matches!(error, AiError::Forbidden), "{error:?}");
        } else {
            assert_stale(&error);
        }
        let call = AiToolCallRecord::find_by_id(&fixture.database, &registered.tool_call_id().0)
            .await
            .expect("tool call loads")
            .expect("tool call exists");
        assert_eq!(call.state, "waiting_subscription");
        let adoptions = AiSubscriptionWaitAdoptionRecord::query(fixture.database.pool())
            .fetch_all()
            .await
            .expect("adoptions load");
        assert!(adoptions[0].consumed_at.is_none());
    }
}

#[tokio::test]
async fn sqlite_a_late_timeout_refusal_closes_the_wait_with_its_code() {
    for revoke_policy in [true, false] {
        let fixture = wait_fixture().await;
        let audit: Arc<dyn AiEgressDecisionAudit> = if revoke_policy {
            let allowed = fixture.broker_allowed.clone();
            Arc::new(RevokingEgressAudit {
                revoke: Box::new(move || allowed.store(false, Ordering::SeqCst)),
            })
        } else {
            let index = fixture.broker_index.clone();
            let without = Arc::new(WaitCurrentIndex::index(
                &fixture.target_id,
                &fixture.semantics,
                &fixture.capability_catalog,
                false,
            ));
            Arc::new(RevokingEgressAudit {
                revoke: Box::new(move || {
                    *index.0.write().expect("index lock") = Arc::clone(&without);
                }),
            })
        };
        let late = fixture
            .service_with_audit(
                Some(&fixture.capability_catalog),
                fixture.rules.clone(),
                audit,
            )
            .await;
        let registered = fixture
            .register_brokered(&fixture.service, &fixture.rules, "timeout-refused-call")
            .await
            .expect("brokered wait registers");
        // The wait times out; the change lands while the timeout's egress
        // decision is audited.
        fixture.clock.advance_seconds(61);
        assert!(matches!(
            late.process_next("timeout-refused-worker").await,
            Ok(AiSubscriptionWaitWorkerOutcome::Closed { waiter_id, .. })
                if waiter_id == registered.waiter_id()
        ));
        let expected = if revoke_policy {
            "subscription_authority_revoked"
        } else {
            "capability_stale"
        };
        assert_eq!(
            closed_codes(&fixture, &registered).await,
            (
                AiRunState::Failed.as_str().to_owned(),
                Some(expected.to_owned()),
                Some(expected.to_owned()),
            )
        );
        let waiter =
            AiSubscriptionWaiterRecord::find_by_id(&fixture.database, &registered.waiter_id().0)
                .await
                .expect("waiter loads")
                .expect("waiter exists");
        assert!(waiter.claim_owner.is_none(), "the claim is not left held");
        assert_eq!(adoption_count(&fixture).await, 0);
    }
}

#[tokio::test]
async fn sqlite_final_admission_withholds_delivered_brokered_results_after_a_change() {
    let fixture = wait_fixture().await;
    let registered = fixture
        .register_brokered(&fixture.service, &fixture.rules, "admitted-result-call")
        .await
        .expect("brokered wait registers");
    let lease = fixture.start_lease().await;
    let direct = fixture.direct_result(&lease, &["direct-result-call"]);
    fixture
        .register_result(
            &fixture.service,
            &fixture.rules,
            &lease,
            direct,
            None,
            test_rule_usage(),
        )
        .await
        .expect("direct wait registers");
    fixture.source.push(fixture.event(1, "wanted"));
    fixture.source.push(fixture.event(2, "wanted"));
    for worker in ["admission-worker-a", "admission-worker-b"] {
        assert!(matches!(
            fixture.service.process_next(worker).await,
            Ok(AiSubscriptionWaitWorkerOutcome::Queued { .. })
        ));
    }
    // Resume the brokered run and deliver its result.
    let mut brokered_lease = None;
    for _ in 0..2 {
        let lease = fixture.resume().await;
        if lease.run_id() == registered.run_id() {
            brokered_lease = Some(lease);
        }
    }
    let lease = brokered_lease.expect("the brokered run resumes");
    let control = AiSupervisedSubscriptionCheckpointControl::new(
        fixture.service.clone(),
        Arc::new(EmptySupervisedCheckpointControl),
    );
    let Some(crate::AiAdoptedClassifiedMutationBatch::Subscription(adopted)) =
        crate::AiAgentSupervisedCheckpointControl::adopt_classified(&control, &lease)
            .await
            .expect("adoption validates")
    else {
        panic!("subscription checkpoint classifies");
    };
    let lease =
        crate::AiAgentSupervisedCheckpointControl::consume_subscription(&control, &lease, &adopted)
            .await
            .expect("the result is consumed");
    let admit = |lease: AiRunLease| {
        let control = &control;
        async move {
            crate::AiAgentSupervisedCheckpointControl::admit_subscription_results(control, &lease)
                .await
                .expect("admission decides")
        }
    };
    assert_eq!(
        admit(lease.clone()).await,
        Vec::new(),
        "admitted while current"
    );
    // Revoked after consumption (for example while its transaction
    // retried, or between provider turns): the result is withheld.
    fixture.broker_allowed.store(false, Ordering::SeqCst);
    assert_eq!(
        admit(lease.clone()).await,
        vec![crate::AiWithheldSubscriptionResult::new(
            "admitted-result-call",
            crate::AiSubscriptionResultRefusal::AuthorityRevoked,
        )]
    );
    fixture.broker_allowed.store(true, Ordering::SeqCst);
    fixture.broker_index.remove_subscriptions(&fixture);
    assert_eq!(
        admit(lease).await,
        vec![crate::AiWithheldSubscriptionResult::new(
            "admitted-result-call",
            crate::AiSubscriptionResultRefusal::CapabilityStale,
        )]
    );
}

impl WaitFixture {
    /// Registers, delivers and consumes one brokered wait.
    async fn deliver_wait(&self, call_id: &str) -> AiRunLease {
        self.register_brokered(&self.service, &self.rules, call_id)
            .await
            .expect("brokered wait registers");
        self.source.push(self.event(1, "wanted"));
        assert!(matches!(
            self.service.process_next("admission-worker").await,
            Ok(AiSubscriptionWaitWorkerOutcome::Queued { .. })
        ));
        let lease = self.resume().await;
        let checkpoint = lease.latest_checkpoint_id().expect("adopted checkpoint");
        self.service
            .adopt_wait(&lease, checkpoint)
            .await
            .expect("adoption validates")
            .expect("adopted wait");
        self.service
            .consume_wait_adoption(&lease, checkpoint)
            .await
            .expect("the result is consumed")
    }
}

/// A fallback adapter whose own admission applies `change` once while it
/// runs: a host change that lands after every wait was checked.
struct ChangingFallback {
    change: Box<dyn Fn() + Send + Sync>,
    remaining: AtomicUsize,
}

#[async_trait]
impl crate::AiAgentSupervisedCheckpointControl for ChangingFallback {
    async fn adopt(
        &self,
        _lease: &AiRunLease,
    ) -> Result<Option<crate::AiAdoptedSupervisedToolBatch>, AiError> {
        Ok(None)
    }

    async fn consume(
        &self,
        _lease: &AiRunLease,
        _adopted: &crate::AiAdoptedSupervisedToolBatch,
    ) -> Result<AiRunLease, AiError> {
        Err(AiError::Conflict)
    }

    async fn admit_subscription_results(
        &self,
        _lease: &AiRunLease,
    ) -> Result<Vec<crate::AiWithheldSubscriptionResult>, AiError> {
        if self
            .remaining
            .fetch_update(Ordering::SeqCst, Ordering::SeqCst, |left| {
                left.checked_sub(1)
            })
            .is_ok()
        {
            (self.change)();
        }
        tokio::task::yield_now().await;
        Ok(Vec::new())
    }

    async fn subscription_adoption_egress_denied_closed(
        &self,
        _lease: &AiRunLease,
    ) -> Result<bool, AiError> {
        Ok(false)
    }
}

fn withheld_ids(
    withheld: &[crate::AiWithheldSubscriptionResult],
    refusal: crate::AiSubscriptionResultRefusal,
) -> BTreeSet<String> {
    assert!(
        withheld.iter().all(|result| result.refusal() == refusal),
        "{withheld:?}"
    );
    withheld
        .iter()
        .map(|result| result.provider_call_id().to_owned())
        .collect()
}

#[tokio::test]
async fn sqlite_a_revocation_after_the_policy_decision_withholds_the_result() {
    let fixture = wait_fixture().await;
    let lease = fixture.deliver_wait("admitted-wait").await;
    assert!(
        fixture
            .service
            .admit_subscription_results(&lease)
            .await
            .expect("admission decides")
            .is_empty(),
        "the result is admitted while current"
    );
    // The policy returns its earlier allow decision after publishing the
    // revocation. Admission must notice that publication before returning.
    fixture
        .broker_revoke_after_next
        .store(true, Ordering::SeqCst);
    let withheld = fixture
        .service
        .admit_subscription_results(&lease)
        .await
        .expect("admission decides");
    assert_eq!(
        withheld_ids(
            &withheld,
            crate::AiSubscriptionResultRefusal::AuthorityRevoked
        ),
        BTreeSet::from(["admitted-wait".to_owned()])
    );
}

#[tokio::test]
async fn sqlite_a_change_during_fallback_admission_withholds_the_result() {
    // Revoked policy (with a version bump), and a replaced index (without
    // one: the index fingerprint comparison catches it).
    for revoke_policy in [true, false] {
        let fixture = wait_fixture().await;
        let lease = fixture.deliver_wait("fallback-wait").await;
        let change: Box<dyn Fn() + Send + Sync> = if revoke_policy {
            let allowed = fixture.broker_allowed.clone();
            let version = fixture.broker_version.clone();
            Box::new(move || {
                allowed.store(false, Ordering::SeqCst);
                version.fetch_add(1, Ordering::SeqCst);
            })
        } else {
            let index = fixture.broker_index.clone();
            let without = Arc::new(WaitCurrentIndex::index(
                &fixture.target_id,
                &fixture.semantics,
                &fixture.capability_catalog,
                false,
            ));
            Box::new(move || {
                *index.0.write().expect("index lock") = Arc::clone(&without);
            })
        };
        let control = AiSupervisedSubscriptionCheckpointControl::new(
            fixture.service.clone(),
            Arc::new(ChangingFallback {
                change,
                remaining: AtomicUsize::new(1),
            }),
        );
        let withheld =
            crate::AiAgentSupervisedCheckpointControl::admit_subscription_results(&control, &lease)
                .await
                .expect("admission decides");
        let refusal = if revoke_policy {
            crate::AiSubscriptionResultRefusal::AuthorityRevoked
        } else {
            crate::AiSubscriptionResultRefusal::CapabilityStale
        };
        assert_eq!(
            withheld_ids(&withheld, refusal),
            BTreeSet::from(["fallback-wait".to_owned()]),
            "revoke policy {revoke_policy}"
        );
    }
}

#[tokio::test]
async fn sqlite_admission_that_never_settles_fails_closed() {
    let fixture = wait_fixture().await;
    let lease = fixture.deliver_wait("unsettled-wait-call").await;
    let version = fixture.broker_version.clone();
    let control = AiSupervisedSubscriptionCheckpointControl::new(
        fixture.service.clone(),
        Arc::new(ChangingFallback {
            change: Box::new(move || {
                version.fetch_add(1, Ordering::SeqCst);
            }),
            remaining: AtomicUsize::new(usize::MAX),
        }),
    );
    assert!(matches!(
        crate::AiAgentSupervisedCheckpointControl::admit_subscription_results(&control, &lease)
            .await,
        Err(AiError::Conflict)
    ));
}

#[tokio::test]
async fn sqlite_a_broker_without_a_revocation_version_cannot_broker_waits() {
    let fixture = wait_fixture().await;
    let unversioned = Arc::new(
        crate::AiCapabilityDiscoveryBroker::new(
            Arc::new(TestPrincipalResolver {
                principal: fixture.principal.clone(),
                active: fixture.principal_active.clone(),
                clock: fixture.clock.clone(),
            }),
            fixture.broker_index.clone(),
            Arc::new(WaitBrokerAuthority {
                allowed: fixture.broker_allowed.clone(),
                revoke_after_next: Arc::new(AtomicBool::new(false)),
                version: fixture.broker_version.clone(),
            }),
            fixture.clock.clone(),
            Duration::seconds(30),
        )
        .expect("broker"),
    );
    let runtime = subscription_runtime(
        &fixture.database,
        &fixture.principal,
        &fixture.principal_active,
        &fixture.access_allowed,
        &fixture.clock,
        &fixture.target_id,
        &fixture.capability_catalog,
        Some(&fixture.capability_catalog),
        DataClassification::Internal,
    )
    .await;
    let service = OrmAiSubscriptionWaitService::new(
        fixture.run_service.clone(),
        Arc::new(runtime),
        fixture.sources.clone(),
        Arc::new(TestRules(fixture.rules.clone())),
        Arc::new(TestEgressAudit),
        fixture.clock.clone(),
        AiSubscriptionWaitLimits::default(),
    )
    .with_capability_broker(unversioned);
    assert!(matches!(
        fixture
            .register_brokered(&service, &fixture.rules, "unversioned-call")
            .await,
        Err(AiError::Forbidden)
    ));
    // A run that already holds a delivered brokered wait cannot be admitted
    // through it either.
    let lease = fixture.deliver_wait("versioned-call").await;
    assert!(matches!(
        service.admit_subscription_results(&lease).await,
        Err(AiError::Forbidden)
    ));
}

struct CappedEgressPolicy {
    maximum_classification: DataClassification,
}

#[async_trait]
impl crate::AiEgressPolicy for CappedEgressPolicy {
    async fn authorize(
        &self,
        principal: &ResolvedPrincipal,
        manifest: &AiEgressManifest,
    ) -> crate::AiEgressDecision {
        if manifest.maximum_classification() > self.maximum_classification {
            crate::AiEgressDecision::deny(
                manifest,
                crate::AiEgressReason::ClassificationDenied,
                "capped-egress-v1",
                principal.principal().subject(),
            )
        } else {
            crate::AiEgressDecision::allow(
                manifest,
                "capped-egress-v1",
                principal.principal().subject(),
            )
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn changed_runtime_with_egress(
    fixture: &WaitFixture,
    catalog: &crate::AiGraphqlSubscriptionCapabilityCatalog,
    deployment_maximum: DataClassification,
    egress_policy: Arc<dyn crate::AiEgressPolicy>,
) -> Arc<crate::AiRuntime> {
    let mut tool_catalog = crate::AiToolCatalog::new();
    tool_catalog
        .register_subscription_capability_catalog(catalog)
        .expect("subscription catalog registers");
    let mut generated_policy = crate::AiGeneratedGraphqlTargetPolicySet::new();
    generated_policy
        .bind(
            crate::AiGeneratedGraphqlTargetPolicyBinding::new(
                fixture.target_id.clone(),
                catalog.finished_schema_fingerprint(),
                catalog.semantic_catalog_fingerprint(),
            )
            .expect("target binding")
            .allow_replayable_subscriptions(),
        )
        .expect("target policy binds");
    let mut targets = crate::GraphqlExecutionTargetRegistry::new();
    targets
        .register(crate::GraphqlExecutionTarget {
            id: fixture.target_id.clone(),
            class: crate::GraphqlExecutionTargetClass::Local,
            audience: None,
            resource_type: None,
            resource_id: None,
            schema_fingerprint: catalog.finished_schema_fingerprint().to_owned(),
        })
        .expect("target registers");
    let runtime = crate::AiRuntime::builder()
        .principal_resolver(Arc::new(TestPrincipalResolver {
            principal: fixture.principal.clone(),
            active: fixture.principal_active.clone(),
            clock: fixture.clock.clone(),
        }))
        .access_policy(Arc::new(TestAccess(fixture.access_allowed.clone())))
        .tool_authorization_policy(Arc::new(TestToolPolicy))
        .request_context_factory(Arc::new(TestContextFactory))
        .graphql_executor(Arc::new(TestGraphqlExecutor))
        .graphql_targets(targets)
        .egress_policy(egress_policy)
        .deployment_egress(crate::AiDeploymentEgressBoundary {
            allowed_destination_trust: BTreeSet::from([crate::AiDestinationTrust::Local]),
            allowed_capabilities: BTreeSet::from([crate::AiEgressCapability::ToolResult]),
            maximum_classification: deployment_maximum,
            maximum_bytes: 64 * 1024,
            maximum_attachments: 0,
        })
        .maximum_tool_maturity(ToolMaturity::ReadOnly)
        .generated_graphql_target_policy(generated_policy)
        .tool_catalog(tool_catalog)
        .secret_store(Arc::new(crate::EnvironmentSecretStore::new()))
        .content_protection_policy_resolver(Arc::new(TestProtection))
        .content_protector(Arc::new(crate::DatabaseManagedContentProtector))
        .build()
        .expect("changed runtime builds");
    runtime
        .start_gate()
        .open(&crate::orm_runtime_recovery::open_test_epoch(&fixture.database).await)
        .expect("runtime opens");
    Arc::new(runtime)
}

async fn setup_filtered_changed_fixture(
    fixture: &WaitFixture,
) -> (
    crate::AiGraphqlSubscriptionCapabilityCatalog,
    GraphqlSemanticCatalog,
    String,
    String,
    String,
    String,
) {
    use filtered_changed::*;
    use graphql_orm::prelude::*;

    let migration = fixture
        .database
        .schema()
        .plan_migration_to_entities(
            "broker-changed",
            "broker Changed fixture",
            &[BrokerChangedRecord::metadata()],
        )
        .await
        .expect("plan Changed fixture");
    fixture
        .database
        .schema()
        .apply_migration(&migration, ApplyOptions::default())
        .await
        .expect("apply Changed fixture");
    let target_database = fixture.database.clone().with_subscription_key_limit(2);
    let schema = schema_builder(target_database.clone()).finish();
    let generated = graphql_orm_semantic_catalog();
    let operation = generated
        .operations
        .iter()
        .find(|operation| operation.kind == GraphqlOperationKind::Subscription)
        .expect("Changed operation")
        .clone()
        .with_subscription_observation(GraphqlSubscriptionObservationDescriptor {
            replay_mode: GraphqlSubscriptionReplayMode::ReplayThenLive,
            maximum_duration_seconds: Some(120),
            maximum_events: Some(20),
            condition_fields: Vec::new(),
        })
        .expect("host-reviewed subscription observation");
    let root = operation.field_name.clone();
    let where_arg = operation
        .arguments
        .iter()
        .find(|argument| argument.graphql_name.eq_ignore_ascii_case("where"))
        .expect("generated Where argument")
        .graphql_name
        .clone();
    let semantics = GraphqlSemanticCatalog::compose_descriptors(
        generated.entities.iter().cloned(),
        [operation],
    )
    .expect("host subscription catalogue");
    let field = |name: &str| {
        semantics
            .entities
            .iter()
            .flat_map(|entity| &entity.fields)
            .find(|field| field.field_name.eq_ignore_ascii_case(name))
            .expect("generated entity field")
            .field_name
            .clone()
    };
    let status = field("status");
    let id = field("id");
    let sdl = schema.sdl();
    let catalog = crate::AiGraphqlSubscriptionCapabilityCatalog::compile_with_options(
        "broker-changed",
        fixture.target_id.clone(),
        &sdl,
        &semantics,
        crate::AiGraphqlSubscriptionCapabilityLimits {
            changed_where_target_maximum_items: Some(
                target_database.subscription_key_limit().try_into().unwrap(),
            ),
            ..Default::default()
        },
        crate::orm_subscription_capability_options(
            &target_database,
            &[BrokerChangedRecord::metadata()],
            Default::default(),
        ),
    )
    .expect("Changed capability catalogue");
    *fixture.broker_index.0.write().expect("index lock") = Arc::new(WaitCurrentIndex::index(
        &fixture.target_id,
        &semantics,
        &catalog,
        true,
    ));
    (catalog, semantics, root, where_arg, status, id)
}

#[tokio::test]
async fn broker_changed_where_ceiling_clamped_to_deployment_egress_and_uniform_registration_errors()
{
    let fixture = wait_fixture().await;
    let (catalog, semantics, _root, where_arg, status, id) =
        setup_filtered_changed_fixture(&fixture).await;
    let eq = match status.as_str() {
        "Status" => "Eq",
        "STATUS" => "EQ",
        _ => "eq",
    };

    // `Secret` is clamped to `Restricted` on the broker session itself.
    let secret_session = AiCapabilityBrokerSession::new(AiCapabilityDeliveryLimits::default())
        .expect("broker session")
        .with_changed_where_ceiling(DataClassification::Secret);
    assert_eq!(
        secret_session.changed_where_ceiling(),
        DataClassification::Restricted
    );

    // Host requests Confidential predicates on the broker session, but the
    // runtime's deployment egress boundary permits only Internal.
    let delivery = fixture.delivery_for_changed_where(DataClassification::Confidential);
    let runtime = changed_runtime_with_egress(
        &fixture,
        &catalog,
        DataClassification::Internal,
        Arc::new(TestEgress),
    )
    .await;
    let tools = crate::OrmAiApplicationToolCallService::new(
        fixture.run_service.clone(),
        runtime.clone(),
        Arc::new(TestEgressAudit),
        fixture.clock.clone(),
        crate::AiApplicationToolCallLimits::new(
            8_192,
            65_536,
            4,
            4,
            Duration::seconds(30),
            Duration::seconds(10),
        )
        .expect("tool limits"),
    );
    let route = AiToolResultEgressRoute::new(
        "test-profile",
        "local-test",
        crate::AiDestinationTrust::Local,
        "continue_broker_call",
        "none",
        "egress-v1",
    )
    .expect("egress route");
    let lease = fixture.start_lease().await;
    let run = AiCapabilityRunBinding::from_lease(
        &lease,
        ProviderKind::OpenAi,
        delivery.session_binding(),
    );
    let discovery = fixture
        .broker
        .dispatch_discover(
            lease.principal_reference(),
            &run,
            delivery.session(),
            &json!({"text": "broker changed record", "kind": "generated_subscription", "maximumResults": 4}),
        )
        .await
        .expect("discover Changed capability");
    let candidate = &discovery["candidates"][0];
    let describe_def = delivery
        .broker_definition(AiCapabilityBrokerOperation::Describe)
        .expect("describe definition");
    let describe_call = AiProviderCallResult::test_result(
        &lease,
        None,
        "clamped-describe-response",
        vec![(
            "clamped-describe",
            AiCapabilityBrokerOperation::Describe.tool_id(),
            json!({
                "capabilityId": candidate["capabilityId"],
                "candidateReference": candidate["candidateReference"],
            }),
        )],
    )
    .test_with_tool_binding(
        0,
        describe_def.provider_name.clone(),
        describe_def.fingerprint.clone(),
    )
    .test_with_offered_tools(delivery.current_tools());
    let described = tools
        .execute_capability_broker_call(
            &lease,
            &describe_call,
            crate::AiApplicationToolCallContext::new(
                0,
                0,
                fixture.scope.clone(),
                "clamped-describe-correlation",
                "clamped-describe-response",
            )
            .expect("tool context"),
            route,
            &delivery,
        )
        .await
        .expect("describe persists");
    let Some(ModelInputBlock::ToolResult { output, .. }) = described.model_input() else {
        panic!("describe answers the broker call");
    };
    let rendered = output.to_string();
    assert!(
        !rendered.contains(&format!("{where_arg}?:")) && !rendered.contains("ChangedWhereInput"),
        "describe must clamp Changed predicates to deployment egress: {rendered}"
    );
    let loaded_reference = delivery
        .session()
        .loaded_bindings()
        .first()
        .expect("describe loaded the subscription")
        .audit_reference();
    let lease = described.into_lease();

    let mut sources = crate::AiReplayableSubscriptionSourceRegistry::new();
    sources
        .register(
            crate::AiReplayableSubscriptionSourceDescriptor::new(
                "changed-test-source",
                "v1",
                fixture.target_id.clone(),
                semantics.operations[0].fingerprint.clone(),
            )
            .expect("source descriptor"),
            Arc::new(fixture.source.clone()),
        )
        .expect("source registration");
    let service = OrmAiSubscriptionWaitService::new(
        fixture.run_service.clone(),
        runtime,
        Arc::new(sources),
        Arc::new(TestRules(fixture.rules.clone())),
        Arc::new(TestEgressAudit),
        fixture.clock.clone(),
        AiSubscriptionWaitLimits::default(),
    )
    .with_capability_broker(fixture.broker.clone());
    let execute = delivery
        .broker_definition(AiCapabilityBrokerOperation::Execute)
        .expect("execute definition");

    let try_register = |call_id: &str, arg_name: String, arg_value: Value| {
        let result = AiProviderCallResult::test_result(
            &lease,
            None,
            "clamped-register-response",
            vec![(
                call_id,
                AiCapabilityBrokerOperation::Execute.tool_id(),
                json!({
                    "loadedReference": loaded_reference,
                    "arguments": [{"name": arg_name, "value": arg_value}],
                    "selections": [id],
                    "observation": {"timeoutSeconds": 60, "maximumEvents": 2}
                }),
            )],
        )
        .test_with_tool_binding(
            0,
            execute.provider_name.clone(),
            execute.fingerprint.clone(),
        )
        .test_with_offered_tools(delivery.current_tools());
        let resolution = AiAgentRuleResolution::new(fixture.rules.clone(), fixture.clock.now())
            .expect("rule resolution");
        let context = AiSubscriptionWaitRegistrationContext::new(
            fixture.scope.clone(),
            "subscription-wait-correlation",
            AiToolResultEgressRoute::new(
                "test-profile",
                "local-test",
                crate::AiDestinationTrust::Local,
                "continue_subscription_wait",
                "none",
                "egress-v1",
            )
            .expect("egress route"),
            resolution,
            test_rule_usage(),
            1,
            1,
        )
        .expect("registration context")
        .with_capability_delivery(delivery.clone());
        let service = &service;
        let lease = &lease;
        async move { service.register_wait(lease, &result, context).await }
    };

    let hidden_err = try_register(
        "hidden-predicate",
        format!("{where_arg}.{status}.{eq}"),
        json!("ready"),
    )
    .await
    .expect_err("predicate above deployment egress ceiling must be refused");
    let hidden_bad_operand_err = try_register(
        "hidden-bad-operand",
        format!("{where_arg}.{status}.{eq}"),
        json!(123),
    )
    .await
    .expect_err("hidden predicate with bad operand must be refused");
    let unknown_err = try_register(
        "unknown-predicate",
        format!("{where_arg}.unknownField.{eq}"),
        json!("ready"),
    )
    .await
    .expect_err("unknown predicate field must be refused");
    let unknown_bad_operand_err = try_register(
        "unknown-bad-operand",
        format!("{where_arg}.unknownField.{eq}"),
        json!(123),
    )
    .await
    .expect_err("unknown predicate field with bad operand must be refused");

    assert_eq!(format!("{hidden_err:?}"), format!("{unknown_err:?}"));
    assert_eq!(
        format!("{hidden_bad_operand_err:?}"),
        format!("{unknown_err:?}")
    );
    assert_eq!(
        format!("{unknown_bad_operand_err:?}"),
        format!("{unknown_err:?}")
    );
    assert!(matches!(
        hidden_err,
        AiError::InvalidInput(ref message)
            if message == "compact subscription plan does not match the capability schema"
    ));
    assert!(fixture.source.captured_requests.lock().unwrap().is_empty());
}

#[tokio::test]
async fn egress_denied_subscription_wait_outcome_closes_with_terminal_code() {
    for mode in ["timeout", "matched"] {
        let fixture = wait_fixture().await;
        let (catalog, semantics, root, where_arg, status, id) =
            setup_filtered_changed_fixture(&fixture).await;
        let eq = match status.as_str() {
            "Status" => "Eq",
            "STATUS" => "EQ",
            _ => "eq",
        };
        let operation_fingerprint = &semantics.operations[0].fingerprint;

        // Deployment allows Confidential (e.g. for another destination), host
        // raises broker session ceiling to Confidential, but the destination's
        // egress policy only allows Internal.
        let delivery = fixture.delivery_for_changed_where(DataClassification::Confidential);
        let runtime = changed_runtime_with_egress(
            &fixture,
            &catalog,
            DataClassification::Confidential,
            Arc::new(CappedEgressPolicy {
                maximum_classification: DataClassification::Internal,
            }),
        )
        .await;
        let lease = fixture.start_lease().await;
        let run = AiCapabilityRunBinding::from_lease(
            &lease,
            ProviderKind::OpenAi,
            delivery.session_binding(),
        );
        let discovery = fixture
            .broker
            .dispatch_discover(
                lease.principal_reference(),
                &run,
                delivery.session(),
                &json!({"text": "broker changed record", "kind": "generated_subscription", "maximumResults": 4}),
            )
            .await
            .expect("discover Changed capability");
        let candidate = &discovery["candidates"][0];
        let tools = crate::OrmAiApplicationToolCallService::new(
            fixture.run_service.clone(),
            runtime.clone(),
            Arc::new(TestEgressAudit),
            fixture.clock.clone(),
            crate::AiApplicationToolCallLimits::new(
                8_192,
                65_536,
                4,
                4,
                Duration::seconds(30),
                Duration::seconds(10),
            )
            .expect("tool limits"),
        );
        let route = AiToolResultEgressRoute::new(
            "test-profile",
            "local-test",
            crate::AiDestinationTrust::Local,
            "continue_broker_call",
            "none",
            "egress-v1",
        )
        .expect("egress route");
        let describe_def = delivery
            .broker_definition(AiCapabilityBrokerOperation::Describe)
            .expect("describe definition");
        let describe_call = AiProviderCallResult::test_result(
            &lease,
            None,
            "egress-denied-describe",
            vec![(
                "egress-denied-describe",
                AiCapabilityBrokerOperation::Describe.tool_id(),
                json!({
                    "capabilityId": candidate["capabilityId"],
                    "candidateReference": candidate["candidateReference"],
                }),
            )],
        )
        .test_with_tool_binding(
            0,
            describe_def.provider_name.clone(),
            describe_def.fingerprint.clone(),
        )
        .test_with_offered_tools(delivery.current_tools());
        let described = tools
            .execute_capability_broker_call(
                &lease,
                &describe_call,
                crate::AiApplicationToolCallContext::new(
                    0,
                    0,
                    fixture.scope.clone(),
                    "egress-denied-describe-correlation",
                    "egress-denied-describe",
                )
                .expect("tool context"),
                route,
                &delivery,
            )
            .await
            .expect("describe persists");
        let loaded_reference = delivery
            .session()
            .loaded_bindings()
            .first()
            .expect("describe loaded the subscription")
            .audit_reference();
        let lease = described.into_lease();

        let mut sources = crate::AiReplayableSubscriptionSourceRegistry::new();
        sources
            .register(
                crate::AiReplayableSubscriptionSourceDescriptor::new(
                    "changed-test-source",
                    "v1",
                    fixture.target_id.clone(),
                    operation_fingerprint.clone(),
                )
                .expect("source descriptor"),
                Arc::new(fixture.source.clone()),
            )
            .expect("source registration");
        let audit = Arc::new(ChangedOutcomeAudit::default());
        let service = OrmAiSubscriptionWaitService::new(
            fixture.run_service.clone(),
            runtime,
            Arc::new(sources),
            Arc::new(TestRules(fixture.rules.clone())),
            audit.clone(),
            fixture.clock.clone(),
            AiSubscriptionWaitLimits::default(),
        )
        .with_capability_broker(fixture.broker.clone());
        let execute = delivery
            .broker_definition(AiCapabilityBrokerOperation::Execute)
            .expect("execute definition");

        let call_id = format!("egress-denied-{mode}");
        let result = AiProviderCallResult::test_result(
            &lease,
            None,
            "egress-denied-register",
            vec![(
                call_id.as_str(),
                AiCapabilityBrokerOperation::Execute.tool_id(),
                json!({
                    "loadedReference": loaded_reference,
                    "arguments": [{"name": format!("{where_arg}.{status}.{eq}"), "value": "ready"}],
                    "selections": [id],
                    "observation": {"timeoutSeconds": 60, "maximumEvents": 1},
                }),
            )],
        )
        .test_with_tool_binding(
            0,
            execute.provider_name.clone(),
            execute.fingerprint.clone(),
        )
        .test_with_offered_tools(delivery.current_tools());
        let registered = fixture
            .register_result(
                &service,
                &fixture.rules,
                &lease,
                result,
                Some(delivery),
                test_rule_usage(),
            )
            .await
            .expect("wait registers under deployment boundary");

        if mode == "timeout" {
            fixture.clock.advance_seconds(60);
        } else {
            let captured_doc = fixture
                .source
                .captured_requests
                .lock()
                .unwrap()
                .last()
                .expect("captured subscription request")
                .document
                .clone();
            let wrapper = captured_doc
                .split("{ ")
                .nth(2)
                .and_then(|rest| rest.split_whitespace().next())
                .expect("Changed wrapper field in compiled document");
            let position =
                AiSubscriptionReplayPosition::new(json!({"sequence": 1}), json!({"head": 1}))
                    .expect("event position");
            fixture
                .source
                .push(AiReplayableSubscriptionSourceItem::Event(
                    AiReplayableSubscriptionEvent::new(
                        "event-1",
                        position,
                        json!({(root): {(wrapper): {(id): "rec-1"}}}),
                    )
                    .expect("source event"),
                ));
        }

        let outcome = service
            .process_next(format!("egress-denied-worker-{mode}"))
            .await
            .unwrap_or_else(|error| panic!("{mode}: process_next should close cleanly: {error:?}"));
        assert!(
            matches!(
                outcome,
                AiSubscriptionWaitWorkerOutcome::Closed { waiter_id, run_id }
                    if waiter_id == registered.waiter_id() && run_id == registered.run_id()
            ),
            "{mode}: expected Closed outcome, got {outcome:?}"
        );
        assert_eq!(
            audit.0.lock().unwrap().len(),
            1,
            "{mode}: denial must be audited"
        );
        assert_eq!(
            audit.0.lock().unwrap()[0].maximum_classification(),
            DataClassification::Confidential
        );

        let waiter =
            AiSubscriptionWaiterRecord::find_by_id(&fixture.database, &registered.waiter_id().0)
                .await
                .unwrap()
                .unwrap();
        let run_row = AiRunRecord::find_by_id(&fixture.database, &registered.run_id().0)
            .await
            .unwrap()
            .unwrap();
        let call = AiToolCallRecord::find_by_id(&fixture.database, &registered.tool_call_id().0)
            .await
            .unwrap()
            .unwrap();
        let step = AiRunStepRecord::find_by_id(&fixture.database, &registered.tool_call_id().0)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(waiter.state, "failed", "{mode}");
        assert!(waiter.claim_owner.is_none(), "{mode}");
        assert!(waiter.claim_expires_at.is_none(), "{mode}");
        assert_eq!(run_row.state, AiRunState::Failed.as_str(), "{mode}");
        assert_eq!(
            run_row.error_code.as_deref(),
            Some("subscription_egress_denied"),
            "{mode}"
        );
        assert_eq!(call.state, "failed", "{mode}");
        assert_eq!(
            call.authorization_code.as_deref(),
            Some("subscription_egress_denied"),
            "{mode}"
        );
        assert_eq!(step.state, "failed", "{mode}");
        assert_eq!(
            step.error_code.as_deref(),
            Some("subscription_egress_denied"),
            "{mode}"
        );
        assert!(matches!(
            service
                .process_next("second-worker")
                .await
                .expect("idle poll"),
            AiSubscriptionWaitWorkerOutcome::Idle
        ));
    }

    // Event-limit refusal also closes with `subscription_egress_denied`.
    let fixture = wait_fixture().await;
    let runtime = changed_runtime_with_egress(
        &fixture,
        &fixture.capability_catalog,
        DataClassification::Internal,
        Arc::new(CappedEgressPolicy {
            maximum_classification: DataClassification::Public,
        }),
    )
    .await;
    let audit = Arc::new(ChangedOutcomeAudit::default());
    let service = OrmAiSubscriptionWaitService::new(
        fixture.run_service.clone(),
        runtime,
        fixture.sources.clone(),
        Arc::new(TestRules(fixture.rules.clone())),
        audit.clone(),
        fixture.clock.clone(),
        AiSubscriptionWaitLimits::default(),
    )
    .with_capability_broker(fixture.broker.clone());
    let lease = fixture.start_lease().await;
    let delivery = fixture.brokered_delivery(true);
    let loaded = fixture.load_subscription(&delivery, &lease).await;
    let execute = delivery
        .broker_definition(AiCapabilityBrokerOperation::Execute)
        .expect("execute definition");
    let result = AiProviderCallResult::test_result(
        &lease,
        None,
        "egress-denied-event-limit",
        vec![(
            "egress-denied-event-limit",
            AiCapabilityBrokerOperation::Execute.tool_id(),
            json!({
                "loadedReference": loaded,
                "arguments": [{"name": "id", "value": "wanted"}],
                "selections": ["id", "name"],
                "observation": {
                    "timeoutSeconds": 60,
                    "maximumEvents": 1,
                    "condition": {"field": "id", "operator": "equal", "value": "wanted"}
                }
            }),
        )],
    )
    .test_with_tool_binding(
        0,
        execute.provider_name.clone(),
        execute.fingerprint.clone(),
    )
    .test_with_offered_tools(delivery.current_tools());
    let registered = fixture
        .register_result(
            &service,
            &fixture.rules,
            &lease,
            result,
            Some(delivery),
            test_rule_usage(),
        )
        .await
        .expect("event-limit wait registers");
    fixture.source.push(fixture.event(1, "other"));
    let outcome = service
        .process_next("egress-denied-event-limit-worker")
        .await
        .expect("event-limit egress denial closes cleanly");
    assert!(matches!(
        outcome,
        AiSubscriptionWaitWorkerOutcome::Closed { waiter_id, run_id }
            if waiter_id == registered.waiter_id() && run_id == registered.run_id()
    ));
    let run_row = AiRunRecord::find_by_id(&fixture.database, &registered.run_id().0)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(run_row.state, AiRunState::Failed.as_str());
    assert_eq!(
        run_row.error_code.as_deref(),
        Some("subscription_egress_denied")
    );
    assert!(matches!(
        service
            .process_next("second-worker")
            .await
            .expect("idle poll"),
        AiSubscriptionWaitWorkerOutcome::Idle
    ));
}

struct ToggleableEgressPolicy {
    allow: Arc<AtomicBool>,
}

#[async_trait]
impl crate::AiEgressPolicy for ToggleableEgressPolicy {
    async fn authorize(
        &self,
        principal: &ResolvedPrincipal,
        manifest: &AiEgressManifest,
    ) -> crate::AiEgressDecision {
        if self.allow.load(Ordering::SeqCst) {
            crate::AiEgressDecision::allow(
                manifest,
                "toggleable-egress-v1",
                principal.principal().subject(),
            )
        } else {
            crate::AiEgressDecision::deny(
                manifest,
                crate::AiEgressReason::PolicyDenied,
                "toggleable-egress-v1",
                principal.principal().subject(),
            )
        }
    }
}

struct RecordingFaultEgressAudit {
    fail_after: usize,
    decisions: std::sync::Mutex<Vec<bool>>,
}

impl RecordingFaultEgressAudit {
    fn always_fail_egress_denied() -> Self {
        Self {
            fail_after: 0,
            decisions: std::sync::Mutex::new(Vec::new()),
        }
    }

    fn fail_on_call(call_index: usize) -> Self {
        Self {
            fail_after: call_index,
            decisions: std::sync::Mutex::new(Vec::new()),
        }
    }

    fn record_all() -> Self {
        Self {
            fail_after: usize::MAX,
            decisions: std::sync::Mutex::new(Vec::new()),
        }
    }
}

#[async_trait]
impl AiEgressDecisionAudit for RecordingFaultEgressAudit {
    async fn record(
        &self,
        _manifest: &AiEgressManifest,
        decision: &crate::AiEgressDecision,
    ) -> Result<(), AiError> {
        let mut guard = self.decisions.lock().unwrap();
        if guard.len() >= self.fail_after {
            return Err(AiError::EgressDenied);
        }
        guard.push(decision.outcome == crate::AiEgressOutcome::Allow);
        Ok(())
    }
}

struct UnusedCoordinatorStub;

#[async_trait]
impl crate::AiAgentProviderTurnExecutor for UnusedCoordinatorStub {
    async fn execute_turn(
        &self,
        _lease: &AiRunLease,
        _plan: crate::AiProviderCallPlan,
    ) -> Result<AiProviderCallResult, AiError> {
        panic!("provider executor must not be called when adoption fails");
    }
}

#[async_trait]
impl crate::AiAgentReadOnlyToolExecutor for UnusedCoordinatorStub {
    async fn execute_tool(
        &self,
        _lease: &AiRunLease,
        _provider_result: &AiProviderCallResult,
        _context: crate::AiApplicationToolCallContext,
        _route: AiToolResultEgressRoute,
    ) -> Result<crate::AiPersistedApplicationToolCall, AiError> {
        panic!("tool executor must not be called when adoption fails");
    }
}

#[async_trait]
impl crate::AiAgentProviderOutputWriter for UnusedCoordinatorStub {
    async fn persist_output(
        &self,
        _lease: &AiRunLease,
        _result: &AiProviderCallResult,
    ) -> Result<crate::AiPersistedProviderOutput, AiError> {
        panic!("output writer must not be called when adoption fails");
    }
}

#[async_trait]
impl crate::AiAgentCheckpointWriter for UnusedCoordinatorStub {
    async fn persist_provider_turn(
        &self,
        _lease: &AiRunLease,
        _result: &AiProviderCallResult,
        _scope: &AiScope,
        _correlation_id: &str,
        _route: &AiToolResultEgressRoute,
        _rules: &crate::AiResolvedRuleSet,
        _rule_usage: AiRuleRunUsage,
        _provider_turns: u32,
        _total_tool_calls: u32,
    ) -> Result<AiRunLease, AiError> {
        panic!("checkpoint writer must not be called when adoption fails");
    }

    async fn persist_tool_batch(
        &self,
        _lease: &AiRunLease,
        _result: &AiProviderCallResult,
        _completed_tools: &[crate::AiPersistedApplicationToolCall],
        _continuation: &crate::AiAgentContinuation,
        _scope: &AiScope,
        _correlation_id: &str,
        _route: &AiToolResultEgressRoute,
        _rules: &crate::AiResolvedRuleSet,
        _rule_usage: AiRuleRunUsage,
        _provider_turns: u32,
        _total_tool_calls: u32,
    ) -> Result<AiRunLease, AiError> {
        panic!("checkpoint writer must not be called when adoption fails");
    }
}

#[async_trait]
impl crate::AiAgentCheckpointAdopter for UnusedCoordinatorStub {
    async fn adopt_tool_batch(
        &self,
        _lease: &AiRunLease,
    ) -> Result<Option<crate::AiAdoptedReadOnlyToolBatch>, AiError> {
        Ok(None)
    }

    async fn consume_before_provider(
        &self,
        _lease: &AiRunLease,
        _checkpoint_id: Uuid,
    ) -> Result<AiRunLease, AiError> {
        panic!("fallback consume must not be called when adoption fails");
    }

    async fn admit_subscription_results(
        &self,
        _lease: &AiRunLease,
    ) -> Result<Vec<crate::AiWithheldSubscriptionResult>, AiError> {
        Ok(Vec::new())
    }

    async fn subscription_adoption_egress_denied_closed(
        &self,
        _lease: &AiRunLease,
    ) -> Result<bool, AiError> {
        Ok(false)
    }
}

#[async_trait]
impl crate::AiAgentRuleResolver for UnusedCoordinatorStub {
    async fn resolve_rules(
        &self,
        _lease: &AiRunLease,
        _scope: &AiScope,
    ) -> Result<AiAgentRuleResolution, AiError> {
        panic!("rule resolver must not be called when adoption fails");
    }
}

#[async_trait]
impl crate::AiReadOnlyAgentTurnPlanner for UnusedCoordinatorStub {
    async fn initial_plan(
        &self,
        _lease: &AiRunLease,
    ) -> Result<crate::AiReadOnlyAgentTurnPlan, AiError> {
        panic!("initial planner must not be called when adoption fails");
    }

    async fn continuation_plan(
        &self,
        _lease: &AiRunLease,
        _provider_turns: u32,
        _continuation: crate::AiAgentContinuation,
    ) -> Result<crate::AiReadOnlyAgentTurnPlan, AiError> {
        panic!("continuation planner must not be called when adoption fails");
    }
}

#[async_trait]
impl crate::AiAgentSupervisedApprovalStager for UnusedCoordinatorStub {
    async fn stage(
        &self,
        _lease: &AiRunLease,
        _result: &AiProviderCallResult,
        _context: crate::AiApplicationToolCallContext,
        _expires_at: time::OffsetDateTime,
        _recent_mfa_required: bool,
    ) -> Result<crate::AiSupervisedApprovalWait, AiError> {
        panic!("approval stager must not be called when adoption fails");
    }
}

#[async_trait]
impl crate::AiAgentAutomaticMutationExecutor for UnusedCoordinatorStub {
    async fn execute(
        &self,
        _lease: &AiRunLease,
        _result: &AiProviderCallResult,
        _context: crate::AiApplicationToolCallContext,
        _route: AiToolResultEgressRoute,
    ) -> Result<crate::AiConsequentialToolCallOutcome, AiError> {
        panic!("automatic executor must not be called when adoption fails");
    }
}

#[async_trait]
impl crate::AiAgentSupervisedResumeExecutor for UnusedCoordinatorStub {
    async fn resume(
        &self,
        _claim: &crate::AiApprovedRunClaim,
    ) -> Result<crate::AiSupervisedResumeOutcome, AiError> {
        panic!("resume executor must not be called when adoption fails");
    }
}

#[async_trait]
impl crate::AiSupervisedAgentTurnPlanner for UnusedCoordinatorStub {
    async fn initial_plan(
        &self,
        _lease: &AiRunLease,
    ) -> Result<crate::AiSupervisedAgentTurnPlan, AiError> {
        panic!("supervised initial planner must not be called when adoption fails");
    }

    async fn continuation_plan(
        &self,
        _lease: &AiRunLease,
        _provider_turns: u32,
        _continuation: crate::AiAgentContinuation,
    ) -> Result<crate::AiSupervisedAgentTurnPlan, AiError> {
        panic!("supervised continuation planner must not be called when adoption fails");
    }
}

#[tokio::test]
async fn adoption_egress_denial_closes_run_with_terminal_code_in_both_coordinators() {
    for coordinator_kind in ["read_only", "supervised"] {
        let fixture = wait_fixture().await;
        let allow_egress = Arc::new(AtomicBool::new(true));
        let runtime = changed_runtime_with_egress(
            &fixture,
            &fixture.capability_catalog,
            DataClassification::Internal,
            Arc::new(ToggleableEgressPolicy {
                allow: allow_egress.clone(),
            }),
        )
        .await;
        let audit = Arc::new(RecordingFaultEgressAudit::record_all());
        let service = Arc::new(
            OrmAiSubscriptionWaitService::new(
                fixture.run_service.clone(),
                runtime,
                fixture.sources.clone(),
                Arc::new(TestRules(fixture.rules.clone())),
                audit.clone(),
                fixture.clock.clone(),
                AiSubscriptionWaitLimits::default(),
            )
            .with_capability_broker(fixture.broker.clone()),
        );
        let registered = fixture
            .register_brokered(&service, &fixture.rules, "adopt-egress-denied")
            .await
            .expect("wait registers while egress policy allows");
        fixture.source.push(fixture.event(1, "wanted"));
        assert!(matches!(
            service.process_next("adopt-queue-worker").await,
            Ok(AiSubscriptionWaitWorkerOutcome::Queued { .. })
        ));
        assert_eq!(*audit.decisions.lock().unwrap(), vec![true]);

        // Policy changes to deny after the outcome was queued and before
        // adoption resumes the run.
        allow_egress.store(false, Ordering::SeqCst);

        let claimed = fixture
            .run_service
            .claim_next("adopt-resume-worker")
            .await
            .expect("claim succeeds")
            .expect("queued adoption is claimable");
        let checkpoint_id = claimed
            .latest_checkpoint_id()
            .expect("claimed run points at queued adoption");
        let stub = Arc::new(UnusedCoordinatorStub);
        let loop_limits = crate::AiAgentLoopLimits::new(4, 4).expect("loop limits");
        if coordinator_kind == "read_only" {
            let adopter = Arc::new(AiSubscriptionCheckpointAdopter::new(
                service.clone(),
                stub.clone(),
            ));
            let coordinator = crate::AiReadOnlyAgentCoordinator::new(
                Arc::new(fixture.run_service.clone()),
                stub.clone(),
                stub.clone(),
                stub.clone(),
                stub.clone(),
                adopter,
                stub.clone(),
                stub.clone(),
                crate::AiReadOnlyAgentCoordinatorLimits::new(loop_limits, Duration::seconds(5))
                    .expect("coordinator limits"),
            );
            let outcome = coordinator
                .execute_claimed(&claimed)
                .await
                .expect("read-only coordinator closes denied adoption cleanly");
            assert_eq!(
                outcome,
                crate::AiReadOnlyAgentRunOutcome::Failed {
                    provider_turns: 0,
                    total_tool_calls: 0,
                }
            );
        } else {
            let control = Arc::new(AiSupervisedSubscriptionCheckpointControl::new(
                service.clone(),
                Arc::new(EmptySupervisedCheckpointControl),
            ));
            let coordinator = crate::AiSupervisedAgentCoordinator::new(
                Arc::new(fixture.run_service.clone()),
                stub.clone(),
                stub.clone(),
                stub.clone(),
                control,
                stub.clone(),
                stub.clone(),
                stub.clone(),
                stub.clone(),
                stub.clone(),
                fixture.clock.clone(),
                crate::AiSupervisedAgentCoordinatorLimits::new(
                    loop_limits,
                    Duration::seconds(5),
                    Duration::minutes(10),
                    false,
                )
                .expect("supervised coordinator limits"),
            );
            let outcome = coordinator
                .execute_claimed(&claimed)
                .await
                .expect("supervised coordinator closes denied adoption cleanly");
            assert_eq!(
                outcome,
                crate::AiSupervisedAgentRunOutcome::Failed {
                    provider_turns: 0,
                    total_tool_calls: 0,
                }
            );
        }

        assert_eq!(
            *audit.decisions.lock().unwrap(),
            vec![true, false],
            "{coordinator_kind}: adoption denial must be audited"
        );
        let run_row = AiRunRecord::find_by_id(&fixture.database, &registered.run_id().0)
            .await
            .unwrap()
            .unwrap();
        let waiter =
            AiSubscriptionWaiterRecord::find_by_id(&fixture.database, &registered.waiter_id().0)
                .await
                .unwrap()
                .unwrap();
        let adoption =
            AiSubscriptionWaitAdoptionRecord::find_by_id(&fixture.database, &checkpoint_id)
                .await
                .unwrap()
                .unwrap();
        let call = AiToolCallRecord::find_by_id(&fixture.database, &registered.tool_call_id().0)
            .await
            .unwrap()
            .unwrap();
        let step = AiRunStepRecord::find_by_id(&fixture.database, &registered.tool_call_id().0)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            run_row.state,
            AiRunState::Failed.as_str(),
            "{coordinator_kind}"
        );
        assert_eq!(
            run_row.error_code.as_deref(),
            Some("subscription_egress_denied"),
            "{coordinator_kind}"
        );
        assert!(run_row.latest_checkpoint_id.is_none(), "{coordinator_kind}");
        assert!(run_row.lease_owner.is_none(), "{coordinator_kind}");
        assert_eq!(waiter.state, "failed", "{coordinator_kind}");
        assert!(waiter.claim_owner.is_none(), "{coordinator_kind}");
        assert!(waiter.claim_expires_at.is_none(), "{coordinator_kind}");
        assert_eq!(adoption.state, "failed", "{coordinator_kind}");
        assert!(adoption.claimed_attempt_id.is_none(), "{coordinator_kind}");
        assert!(adoption.consumed_at.is_none(), "{coordinator_kind}");
        assert_eq!(call.state, "failed", "{coordinator_kind}");
        assert_eq!(
            call.authorization_code.as_deref(),
            Some("subscription_egress_denied"),
            "{coordinator_kind}"
        );
        assert!(call.completed_at.is_some(), "{coordinator_kind}");
        assert_eq!(step.state, "failed", "{coordinator_kind}");
        assert_eq!(
            step.error_code.as_deref(),
            Some("subscription_egress_denied"),
            "{coordinator_kind}"
        );
        assert!(step.finished_at.is_some(), "{coordinator_kind}");
        let attempt_outcomes = AiRunAttemptOutcomeRecord::query(fixture.database.pool())
            .filter(AiRunAttemptOutcomeRecordWhereInput {
                run_id: Some(UuidFilter {
                    eq: Some(registered.run_id().0),
                    ..Default::default()
                }),
                ..Default::default()
            })
            .fetch_all()
            .await
            .unwrap();
        assert!(
            attempt_outcomes.iter().any(|row| {
                row.attempt_id == claimed.attempt_id()
                    && row.final_state == AiRunState::Failed.as_str()
                    && row.outcome_code == "subscription_egress_denied"
            }),
            "{coordinator_kind}: expected terminal attempt outcome"
        );
    }

    // If the audit sink itself fails with AiError::EgressDenied during
    // adoption under an allowing policy, the adoption is NOT closed as
    // `subscription_egress_denied`.
    let fixture = wait_fixture().await;
    let runtime = changed_runtime_with_egress(
        &fixture,
        &fixture.capability_catalog,
        DataClassification::Internal,
        Arc::new(TestEgress),
    )
    .await;
    let audit = Arc::new(RecordingFaultEgressAudit::fail_on_call(1));
    let service = Arc::new(
        OrmAiSubscriptionWaitService::new(
            fixture.run_service.clone(),
            runtime,
            fixture.sources.clone(),
            Arc::new(TestRules(fixture.rules.clone())),
            audit,
            fixture.clock.clone(),
            AiSubscriptionWaitLimits::default(),
        )
        .with_capability_broker(fixture.broker.clone()),
    );
    let registered = fixture
        .register_brokered(&service, &fixture.rules, "adopt-audit-sink-fault")
        .await
        .expect("wait registers");
    fixture.source.push(fixture.event(1, "wanted"));
    assert!(matches!(
        service.process_next("adopt-audit-queue-worker").await,
        Ok(AiSubscriptionWaitWorkerOutcome::Queued { .. })
    ));
    let claimed = fixture
        .run_service
        .claim_next("adopt-audit-resume-worker")
        .await
        .expect("claim succeeds")
        .expect("queued adoption is claimable");
    let checkpoint_id = claimed
        .latest_checkpoint_id()
        .expect("claimed run points at queued adoption");
    let stub = Arc::new(UnusedCoordinatorStub);
    let adopter = Arc::new(AiSubscriptionCheckpointAdopter::new(service, stub.clone()));
    let coordinator = crate::AiReadOnlyAgentCoordinator::new(
        Arc::new(fixture.run_service.clone()),
        stub.clone(),
        stub.clone(),
        stub.clone(),
        stub.clone(),
        adopter,
        stub.clone(),
        stub,
        crate::AiReadOnlyAgentCoordinatorLimits::new(
            crate::AiAgentLoopLimits::new(4, 4).expect("loop limits"),
            Duration::seconds(5),
        )
        .expect("coordinator limits"),
    );
    let outcome = coordinator
        .execute_claimed(&claimed)
        .await
        .expect("coordinator routes audit-sink error to recovery");
    assert!(matches!(
        outcome,
        crate::AiReadOnlyAgentRunOutcome::RecoveryRequired { .. }
    ));
    let run_row = AiRunRecord::find_by_id(&fixture.database, &registered.run_id().0)
        .await
        .unwrap()
        .unwrap();
    let waiter =
        AiSubscriptionWaiterRecord::find_by_id(&fixture.database, &registered.waiter_id().0)
            .await
            .unwrap()
            .unwrap();
    let adoption = AiSubscriptionWaitAdoptionRecord::find_by_id(&fixture.database, &checkpoint_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(run_row.state, AiRunState::RecoveryRequired.as_str());
    assert_ne!(
        run_row.error_code.as_deref(),
        Some("subscription_egress_denied")
    );
    assert_eq!(waiter.state, "adopted");
    assert_eq!(adoption.state, "queued");
}

#[tokio::test]
async fn audit_sink_egress_denied_error_does_not_close_wait_as_egress_denied() {
    for mode in ["timeout", "matched"] {
        let fixture = wait_fixture().await;
        let runtime = changed_runtime_with_egress(
            &fixture,
            &fixture.capability_catalog,
            DataClassification::Internal,
            Arc::new(TestEgress),
        )
        .await;
        let service = OrmAiSubscriptionWaitService::new(
            fixture.run_service.clone(),
            runtime,
            fixture.sources.clone(),
            Arc::new(TestRules(fixture.rules.clone())),
            Arc::new(RecordingFaultEgressAudit::always_fail_egress_denied()),
            fixture.clock.clone(),
            AiSubscriptionWaitLimits::default(),
        )
        .with_capability_broker(fixture.broker.clone());
        let registered = fixture
            .register_brokered(
                &service,
                &fixture.rules,
                &format!("audit-sink-fault-{mode}"),
            )
            .await
            .expect("wait registers");
        if mode == "timeout" {
            fixture.clock.advance_seconds(60);
        } else {
            fixture.source.push(fixture.event(1, "wanted"));
        }

        let err = service
            .process_next(format!("audit-sink-fault-worker-{mode}"))
            .await
            .expect_err("audit sink EgressDenied must propagate as error, not close the wait");
        assert!(
            matches!(err, AiError::EgressDenied),
            "{mode}: expected EgressDenied, got {err:?}"
        );

        let run_row = AiRunRecord::find_by_id(&fixture.database, &registered.run_id().0)
            .await
            .unwrap()
            .unwrap();
        let waiter =
            AiSubscriptionWaiterRecord::find_by_id(&fixture.database, &registered.waiter_id().0)
                .await
                .unwrap()
                .unwrap();
        let call = AiToolCallRecord::find_by_id(&fixture.database, &registered.tool_call_id().0)
            .await
            .unwrap()
            .unwrap();
        let step = AiRunStepRecord::find_by_id(&fixture.database, &registered.tool_call_id().0)
            .await
            .unwrap()
            .unwrap();
        let adoptions = AiSubscriptionWaitAdoptionRecord::query(fixture.database.pool())
            .filter(AiSubscriptionWaitAdoptionRecordWhereInput {
                waiter_id: Some(UuidFilter {
                    eq: Some(registered.waiter_id().0),
                    ..Default::default()
                }),
                ..Default::default()
            })
            .fetch_all()
            .await
            .unwrap();
        assert_eq!(
            run_row.state,
            AiRunState::WaitingSubscription.as_str(),
            "{mode}"
        );
        assert_eq!(
            run_row.error_code.as_deref(),
            Some("subscription_wait_registered"),
            "{mode}"
        );
        assert_eq!(waiter.state, "claimed", "{mode}");
        assert_eq!(call.state, "waiting_subscription", "{mode}");
        assert_eq!(
            call.authorization_code.as_deref(),
            Some("waiting_subscription"),
            "{mode}"
        );
        assert_eq!(step.state, "waiting_subscription", "{mode}");
        assert!(step.error_code.is_none(), "{mode}");
        assert!(adoptions.is_empty(), "{mode}");
    }
}
