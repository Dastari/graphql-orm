// This fixture selects one backend per build; coexistence has dedicated targets.
#![cfg(not(any(
    all(feature = "sqlite", feature = "postgres"),
    all(feature = "sqlite", feature = "_mssql"),
    all(feature = "postgres", feature = "_mssql"),
)))]
#![cfg(any(feature = "sqlite", feature = "postgres", feature = "_mssql"))]

/// Compile-time multi-backend parity check across sqlite, postgres, and mssql.
/// Exercises chunked custom roots, `queries = false`, and `generated_subscriptions`
/// on whichever single backend feature is active.
mod backend_compile_parity {
    use graphql_orm::prelude::*;

    macro_rules! parity_custom_queries {
        ($($name:ident => $field:ident),* $(,)?) => {
            $(
                #[derive(Default)]
                pub struct $name;

                #[graphql_orm::graphql_orm_root_fields]
                #[graphql_orm::async_graphql::Object]
                impl $name {
                    async fn $field(&self) -> bool {
                        true
                    }
                }
            )*
        };
    }

    macro_rules! parity_custom_mutations {
        ($($name:ident => $field:ident),* $(,)?) => {
            $(
                #[derive(Default)]
                pub struct $name;

                #[graphql_orm::graphql_orm_root_fields]
                #[graphql_orm::async_graphql::Object]
                impl $name {
                    async fn $field(&self) -> bool {
                        true
                    }
                }
            )*
        };
    }

    parity_custom_queries! {
        ParityQuery00 => parity_q00,
        ParityQuery01 => parity_q01,
        ParityQuery02 => parity_q02,
        ParityQuery03 => parity_q03,
        ParityQuery04 => parity_q04,
        ParityQuery05 => parity_q05,
        ParityQuery06 => parity_q06,
        ParityQuery07 => parity_q07,
        ParityQuery08 => parity_q08,
        ParityQuery09 => parity_q09,
        ParityQuery10 => parity_q10,
        ParityQuery11 => parity_q11,
        ParityQuery12 => parity_q12,
        ParityQuery13 => parity_q13,
    }

    parity_custom_mutations! {
        ParityMutation00 => parity_m00,
        ParityMutation01 => parity_m01,
        ParityMutation02 => parity_m02,
        ParityMutation03 => parity_m03,
        ParityMutation04 => parity_m04,
        ParityMutation05 => parity_m05,
        ParityMutation06 => parity_m06,
        ParityMutation07 => parity_m07,
        ParityMutation08 => parity_m08,
        ParityMutation09 => parity_m09,
        ParityMutation10 => parity_m10,
        ParityMutation11 => parity_m11,
        ParityMutation12 => parity_m12,
        ParityMutation13 => parity_m13,
    }

    #[derive(
        GraphQLEntity, GraphQLOperations, Clone, Debug, serde::Serialize, serde::Deserialize,
    )]
    #[cfg_attr(
        feature = "sqlite",
        graphql_entity(
            backend = "sqlite",
            table = "parity_deliveries",
            auth = "none",
            queries = false,
            subscriptions = false,
            mutation_shapes = "create"
        )
    )]
    #[cfg_attr(
        feature = "postgres",
        graphql_entity(
            backend = "postgres",
            table = "parity_deliveries",
            auth = "none",
            queries = false,
            subscriptions = false,
            mutation_shapes = "create"
        )
    )]
    #[cfg_attr(
        feature = "_mssql",
        graphql_entity(
            backend = "mssql",
            table = "parity_deliveries",
            schema_policy = "external_writable",
            auth = "none",
            queries = false,
            subscriptions = false,
            mutation_shapes = "create"
        )
    )]
    pub struct ParityDelivery {
        #[primary_key]
        #[sortable]
        #[graphql_orm(auto_generated = false)]
        pub id: String,
        pub payload: String,
    }

    #[derive(
        GraphQLEntity, GraphQLOperations, Clone, Debug, serde::Serialize, serde::Deserialize,
    )]
    #[cfg_attr(
        feature = "sqlite",
        graphql_entity(backend = "sqlite", table = "parity_views", auth = "none")
    )]
    #[cfg_attr(
        feature = "postgres",
        graphql_entity(backend = "postgres", table = "parity_views", auth = "none")
    )]
    #[cfg_attr(
        feature = "_mssql",
        graphql_entity(
            backend = "mssql",
            table = "parity_views",
            schema_policy = "external_writable",
            auth = "none"
        )
    )]
    pub struct ParityView {
        #[primary_key]
        #[sortable]
        #[graphql_orm(auto_generated = false)]
        pub id: String,
        pub label: String,
    }

    #[cfg(feature = "sqlite")]
    schema_roots! {
        backend: "sqlite",
        generated_subscriptions: "allowlist",
        generated_subscription_allowlist: [ParityView],
        entities: [ParityDelivery, ParityView],
        extra_query_types: [
            ParityQuery00, ParityQuery01, ParityQuery02, ParityQuery03,
            ParityQuery04, ParityQuery05, ParityQuery06, ParityQuery07,
            ParityQuery08, ParityQuery09, ParityQuery10, ParityQuery11,
            ParityQuery12, ParityQuery13,
        ],
        extra_mutation_types: [
            ParityMutation00, ParityMutation01, ParityMutation02, ParityMutation03,
            ParityMutation04, ParityMutation05, ParityMutation06, ParityMutation07,
            ParityMutation08, ParityMutation09, ParityMutation10, ParityMutation11,
            ParityMutation12, ParityMutation13,
        ],
    }

    #[cfg(feature = "postgres")]
    schema_roots! {
        backend: "postgres",
        generated_subscriptions: "allowlist",
        generated_subscription_allowlist: [ParityView],
        entities: [ParityDelivery, ParityView],
        extra_query_types: [
            ParityQuery00, ParityQuery01, ParityQuery02, ParityQuery03,
            ParityQuery04, ParityQuery05, ParityQuery06, ParityQuery07,
            ParityQuery08, ParityQuery09, ParityQuery10, ParityQuery11,
            ParityQuery12, ParityQuery13,
        ],
        extra_mutation_types: [
            ParityMutation00, ParityMutation01, ParityMutation02, ParityMutation03,
            ParityMutation04, ParityMutation05, ParityMutation06, ParityMutation07,
            ParityMutation08, ParityMutation09, ParityMutation10, ParityMutation11,
            ParityMutation12, ParityMutation13,
        ],
    }

    #[cfg(feature = "_mssql")]
    schema_roots! {
        backend: "mssql",
        schema_policy: "external_writable",
        generated_subscriptions: "allowlist",
        generated_subscription_allowlist: [ParityView],
        entities: [ParityDelivery, ParityView],
        extra_query_types: [
            ParityQuery00, ParityQuery01, ParityQuery02, ParityQuery03,
            ParityQuery04, ParityQuery05, ParityQuery06, ParityQuery07,
            ParityQuery08, ParityQuery09, ParityQuery10, ParityQuery11,
            ParityQuery12, ParityQuery13,
        ],
        extra_mutation_types: [
            ParityMutation00, ParityMutation01, ParityMutation02, ParityMutation03,
            ParityMutation04, ParityMutation05, ParityMutation06, ParityMutation07,
            ParityMutation08, ParityMutation09, ParityMutation10, ParityMutation11,
            ParityMutation12, ParityMutation13,
        ],
    }

    #[test]
    fn multi_backend_parity_emits_chunked_custom_roots_and_catalog() {
        let _q0 = QueryRootCustomOpsChunk0::default();
        let _q1 = QueryRootCustomOpsChunk1::default();
        let _m0 = MutationRootCustomOpsChunk0::default();
        let _m1 = MutationRootCustomOpsChunk1::default();
        let catalog = graphql_orm_operation_catalog();
        assert!(
            catalog
                .exposed_operations()
                .all(|op| !(op.entity_name() == "ParityDelivery"
                    && op.kind() == GraphqlOperationKind::Query))
        );
        let subscriptions: Vec<_> = catalog
            .exposed_operations()
            .filter(|op| op.kind() == GraphqlOperationKind::Subscription)
            .map(|op| op.field_name())
            .collect();
        assert_eq!(subscriptions, vec!["parityViewChanged"]);
    }
}

#[cfg(feature = "sqlite")]
mod sqlite_tests {
    use graphql_orm::futures::StreamExt;
    use graphql_orm::futures::future::BoxFuture;
    use graphql_orm::graphql::orm::{
        ChangeAction, EntityAccessKind, EntityAccessSurface, EntityPolicy, MutationContext,
        MutationEvent, MutationHook, MutationPhase,
    };
    use graphql_orm::prelude::*;
    use std::collections::BTreeSet;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;

    // -------------------------------------------------------------------------
    // 1. Chunked custom operation roots (>24 custom queries & mutations + >12 subscriptions)
    // -------------------------------------------------------------------------
    mod chunked_custom_roots {
        use graphql_orm::futures;
        use graphql_orm::prelude::*;

        macro_rules! define_custom_queries {
            ($($name:ident => ($field:ident, $value:expr)),* $(,)?) => {
                $(
                    #[derive(Default)]
                    pub struct $name;

                    #[graphql_orm::graphql_orm_root_fields]
                    #[graphql_orm::async_graphql::Object]
                    impl $name {
                        async fn $field(&self) -> i32 {
                            $value
                        }
                    }
                )*
            };
        }

        macro_rules! define_custom_mutations {
            ($($name:ident => ($field:ident, $value:expr)),* $(,)?) => {
                $(
                    #[derive(Default)]
                    pub struct $name;

                    #[graphql_orm::graphql_orm_root_fields]
                    #[graphql_orm::async_graphql::Object]
                    impl $name {
                        async fn $field(&self) -> i32 {
                            $value
                        }
                    }
                )*
            };
        }

        macro_rules! define_custom_subscriptions {
            ($($name:ident => ($field:ident, $value:expr)),* $(,)?) => {
                $(
                    #[derive(Default)]
                    pub struct $name;

                    #[graphql_orm::graphql_orm_root_fields]
                    #[graphql_orm::async_graphql::Subscription]
                    impl $name {
                        async fn $field(&self) -> impl futures::Stream<Item = i32> {
                            futures::stream::once(async { $value })
                        }
                    }
                )*
            };
        }

        define_custom_queries! {
            CustomQ00 => (custom_q00, 0),
            CustomQ01 => (custom_q01, 1),
            CustomQ02 => (custom_q02, 2),
            CustomQ03 => (custom_q03, 3),
            CustomQ04 => (custom_q04, 4),
            CustomQ05 => (custom_q05, 5),
            CustomQ06 => (custom_q06, 6),
            CustomQ07 => (custom_q07, 7),
            CustomQ08 => (custom_q08, 8),
            CustomQ09 => (custom_q09, 9),
            CustomQ10 => (custom_q10, 10),
            CustomQ11 => (custom_q11, 11),
            CustomQ12 => (custom_q12, 12),
            CustomQ13 => (custom_q13, 13),
            CustomQ14 => (custom_q14, 14),
            CustomQ15 => (custom_q15, 15),
            CustomQ16 => (custom_q16, 16),
            CustomQ17 => (custom_q17, 17),
            CustomQ18 => (custom_q18, 18),
            CustomQ19 => (custom_q19, 19),
            CustomQ20 => (custom_q20, 20),
            CustomQ21 => (custom_q21, 21),
            CustomQ22 => (custom_q22, 22),
            CustomQ23 => (custom_q23, 23),
            CustomQ24 => (custom_q24, 24),
            CustomQ25 => (custom_q25, 25),
            CustomQ26 => (custom_q26, 26),
            CustomQ27 => (custom_q27, 27),
        }

        define_custom_mutations! {
            CustomM00 => (custom_m00, 100),
            CustomM01 => (custom_m01, 101),
            CustomM02 => (custom_m02, 102),
            CustomM03 => (custom_m03, 103),
            CustomM04 => (custom_m04, 104),
            CustomM05 => (custom_m05, 105),
            CustomM06 => (custom_m06, 106),
            CustomM07 => (custom_m07, 107),
            CustomM08 => (custom_m08, 108),
            CustomM09 => (custom_m09, 109),
            CustomM10 => (custom_m10, 110),
            CustomM11 => (custom_m11, 111),
            CustomM12 => (custom_m12, 112),
            CustomM13 => (custom_m13, 113),
            CustomM14 => (custom_m14, 114),
            CustomM15 => (custom_m15, 115),
            CustomM16 => (custom_m16, 116),
            CustomM17 => (custom_m17, 117),
            CustomM18 => (custom_m18, 118),
            CustomM19 => (custom_m19, 119),
            CustomM20 => (custom_m20, 120),
            CustomM21 => (custom_m21, 121),
            CustomM22 => (custom_m22, 122),
            CustomM23 => (custom_m23, 123),
            CustomM24 => (custom_m24, 124),
            CustomM25 => (custom_m25, 125),
            CustomM26 => (custom_m26, 126),
            CustomM27 => (custom_m27, 127),
        }

        define_custom_subscriptions! {
            CustomS00 => (custom_s00, 200),
            CustomS01 => (custom_s01, 201),
            CustomS02 => (custom_s02, 202),
            CustomS03 => (custom_s03, 203),
            CustomS04 => (custom_s04, 204),
            CustomS05 => (custom_s05, 205),
            CustomS06 => (custom_s06, 206),
            CustomS07 => (custom_s07, 207),
            CustomS08 => (custom_s08, 208),
            CustomS09 => (custom_s09, 209),
            CustomS10 => (custom_s10, 210),
            CustomS11 => (custom_s11, 211),
            CustomS12 => (custom_s12, 212),
            CustomS13 => (custom_s13, 213),
            CustomS14 => (custom_s14, 214),
        }

        #[derive(
            GraphQLEntity, GraphQLOperations, Clone, Debug, serde::Serialize, serde::Deserialize,
        )]
        #[graphql_entity(table = "chunked_items", auth = "none")]
        pub struct ChunkedItem {
            #[primary_key]
            #[sortable]
            #[graphql_orm(auto_generated = false)]
            pub id: String,
            pub title: String,
        }

        schema_roots! {
            entities: [ChunkedItem],
            extra_query_types: [
                CustomQ00, CustomQ01, CustomQ02, CustomQ03, CustomQ04, CustomQ05,
                CustomQ06, CustomQ07, CustomQ08, CustomQ09, CustomQ10, CustomQ11,
                CustomQ12, CustomQ13, CustomQ14, CustomQ15, CustomQ16, CustomQ17,
                CustomQ18, CustomQ19, CustomQ20, CustomQ21, CustomQ22, CustomQ23,
                CustomQ24, CustomQ25, CustomQ26, CustomQ27,
            ],
            extra_mutation_types: [
                CustomM00, CustomM01, CustomM02, CustomM03, CustomM04, CustomM05,
                CustomM06, CustomM07, CustomM08, CustomM09, CustomM10, CustomM11,
                CustomM12, CustomM13, CustomM14, CustomM15, CustomM16, CustomM17,
                CustomM18, CustomM19, CustomM20, CustomM21, CustomM22, CustomM23,
                CustomM24, CustomM25, CustomM26, CustomM27,
            ],
            extra_subscription_types: [
                CustomS00, CustomS01, CustomS02, CustomS03, CustomS04, CustomS05,
                CustomS06, CustomS07, CustomS08, CustomS09, CustomS10, CustomS11,
                CustomS12, CustomS13, CustomS14,
            ],
        }
    }

    #[tokio::test]
    async fn chunked_custom_operation_roots_resolve_and_preserve_sdl_order() {
        let _q0 = chunked_custom_roots::QueryRootCustomOpsChunk0::default();
        let _q1 = chunked_custom_roots::QueryRootCustomOpsChunk1::default();
        let _q2 = chunked_custom_roots::QueryRootCustomOpsChunk2::default();
        let _m0 = chunked_custom_roots::MutationRootCustomOpsChunk0::default();
        let _m1 = chunked_custom_roots::MutationRootCustomOpsChunk1::default();
        let _m2 = chunked_custom_roots::MutationRootCustomOpsChunk2::default();
        let _s0 = chunked_custom_roots::SubscriptionRootCustomOpsChunk0::default();
        let _s1 = chunked_custom_roots::SubscriptionRootCustomOpsChunk1::default();

        let database = Database::connect_sqlite("sqlite::memory:").await.unwrap();
        let schema = chunked_custom_roots::schema_builder(database).finish();
        let sdl = schema.sdl();

        // Verify all 28 custom queries, 28 custom mutations, and 15 custom subscriptions appear in order.
        let mut last_query_pos = 0usize;
        for index in 0..28 {
            let needle = format!("customQ{index:02}");
            let pos = sdl
                .find(&needle)
                .unwrap_or_else(|| panic!("missing {needle} in SDL"));
            assert!(
                pos >= last_query_pos,
                "custom query {needle} appeared out of order"
            );
            last_query_pos = pos;
        }
        let mut last_mutation_pos = 0usize;
        for index in 0..28 {
            let needle = format!("customM{index:02}");
            let pos = sdl
                .find(&needle)
                .unwrap_or_else(|| panic!("missing {needle} in SDL"));
            assert!(
                pos >= last_mutation_pos,
                "custom mutation {needle} appeared out of order"
            );
            last_mutation_pos = pos;
        }
        let mut last_sub_pos = 0usize;
        for index in 0..15 {
            let needle = format!("customS{index:02}");
            let pos = sdl
                .find(&needle)
                .unwrap_or_else(|| panic!("missing {needle} in SDL"));
            assert!(
                pos >= last_sub_pos,
                "custom subscription {needle} appeared out of order"
            );
            last_sub_pos = pos;
        }

        // Resolve across chunk 0, chunk 1, and chunk 2 for Query, Mutation, and Subscription.
        let query_response = schema.execute("{ customQ00 customQ15 customQ27 }").await;
        assert!(query_response.errors.is_empty(), "{query_response:?}");
        assert_eq!(
            query_response.data.into_json().unwrap(),
            serde_json::json!({
                "customQ00": 0,
                "customQ15": 15,
                "customQ27": 27
            })
        );

        let mutation_response = schema
            .execute("mutation { customM00 customM15 customM27 }")
            .await;
        assert!(mutation_response.errors.is_empty(), "{mutation_response:?}");
        assert_eq!(
            mutation_response.data.into_json().unwrap(),
            serde_json::json!({
                "customM00": 100,
                "customM15": 115,
                "customM27": 127
            })
        );

        let mut stream = schema.execute_stream("subscription { customS14 }");
        let sub_response = tokio::time::timeout(Duration::from_secs(5), stream.next())
            .await
            .unwrap()
            .expect("subscription frame");
        assert!(sub_response.errors.is_empty(), "{sub_response:?}");
        assert_eq!(
            sub_response.data.into_json().unwrap(),
            serde_json::json!({ "customS14": 214 })
        );
    }

    // -------------------------------------------------------------------------
    // 2. Write-only / delivery entities (`queries = false`)
    // -------------------------------------------------------------------------
    mod write_only_delivery {
        use graphql_orm::prelude::*;

        #[derive(
            GraphQLEntity, GraphQLOperations, Clone, Debug, serde::Serialize, serde::Deserialize,
        )]
        #[graphql_entity(
            table = "delivery_submissions",
            plural = "DeliverySubmissions",
            auth = "none",
            queries = false,
            subscriptions = false,
            mutation_shapes = "create"
        )]
        pub struct DeliverySubmission {
            #[primary_key]
            #[sortable]
            #[graphql_orm(auto_generated = false)]
            pub id: String,
            pub payload: String,
        }

        #[derive(
            GraphQLEntity, GraphQLOperations, Clone, Debug, serde::Serialize, serde::Deserialize,
        )]
        #[graphql_entity(
            table = "append_only_deliveries",
            plural = "AppendOnlyDeliveries",
            auth = "none",
            append_only = true,
            queries = false,
            subscriptions = false
        )]
        pub struct AppendOnlyDelivery {
            #[primary_key]
            #[sortable]
            #[graphql_orm(auto_generated = false)]
            pub id: String,
            pub note: String,
        }

        #[derive(
            GraphQLEntity, GraphQLOperations, Clone, Debug, serde::Serialize, serde::Deserialize,
        )]
        #[graphql_entity(
            table = "projected_summaries",
            plural = "ProjectedSummaries",
            auth = "none",
            mutations = false,
            subscriptions = false
        )]
        pub struct ProjectedSummary {
            #[primary_key]
            #[sortable]
            #[graphql_orm(auto_generated = false)]
            pub id: String,
            pub summary: String,
        }

        schema_roots! {
            entities: [DeliverySubmission, AppendOnlyDelivery, ProjectedSummary],
            client_metadata: true,
        }
    }

    struct DeliveryProjectionHook {
        before_count: Arc<AtomicUsize>,
        after_count: Arc<AtomicUsize>,
    }

    impl MutationHook for DeliveryProjectionHook {
        fn on_mutation<'a>(
            &'a self,
            _ctx: Option<&'a async_graphql::Context<'_>>,
            hook_ctx: &'a mut MutationContext<'_>,
            event: &'a MutationEvent,
        ) -> BoxFuture<'a, async_graphql::Result<()>> {
            Box::pin(async move {
                if event.entity_name != "DeliverySubmission"
                    || event.action != ChangeAction::Created
                {
                    return Ok(());
                }
                match event.phase {
                    MutationPhase::Before => {
                        self.before_count.fetch_add(1, Ordering::SeqCst);
                    }
                    MutationPhase::After => {
                        self.after_count.fetch_add(1, Ordering::SeqCst);
                        let row = event
                            .after::<write_only_delivery::DeliverySubmission>()?
                            .expect("created delivery row");
                        hook_ctx
                            .insert::<write_only_delivery::ProjectedSummary>(
                                write_only_delivery::CreateProjectedSummaryInput {
                                    id: row.id.clone(),
                                    summary: format!("projected-{}", row.payload),
                                },
                            )
                            .await?;
                    }
                }
                Ok(())
            })
        }
    }

    #[tokio::test]
    async fn write_only_entity_omits_query_roots_while_running_create_and_hooks() {
        let before_count = Arc::new(AtomicUsize::new(0));
        let after_count = Arc::new(AtomicUsize::new(0));

        let mut database = Database::connect_sqlite("sqlite::memory:").await.unwrap();
        database.set_mutation_hook(DeliveryProjectionHook {
            before_count: before_count.clone(),
            after_count: after_count.clone(),
        });

        sqlx::raw_sql(
            "CREATE TABLE delivery_submissions (id TEXT PRIMARY KEY, payload TEXT NOT NULL);
             CREATE TABLE append_only_deliveries (id TEXT PRIMARY KEY, note TEXT NOT NULL);
             CREATE TABLE projected_summaries (id TEXT PRIMARY KEY, summary TEXT NOT NULL);",
        )
        .execute(database.pool())
        .await
        .unwrap();

        let schema = write_only_delivery::schema_builder(database.clone()).finish();
        let sdl = schema.sdl();

        // Zero query fields for write-only entities; readable projection entity retains its queries.
        assert!(!sdl.contains("deliverySubmission("), "{sdl}");
        assert!(!sdl.contains("deliverySubmissions("), "{sdl}");
        assert!(!sdl.contains("appendOnlyDelivery("), "{sdl}");
        assert!(!sdl.contains("appendOnlyDeliveries("), "{sdl}");
        assert!(sdl.contains("projectedSummary("), "{sdl}");
        assert!(sdl.contains("projectedSummaries("), "{sdl}");

        // Generated create mutations remain exposed; no other mutations for delivery entities.
        assert!(sdl.contains("createDeliverySubmission("), "{sdl}");
        assert!(!sdl.contains("updateDeliverySubmission("), "{sdl}");
        assert!(!sdl.contains("deleteDeliverySubmission("), "{sdl}");
        assert!(sdl.contains("createAppendOnlyDelivery("), "{sdl}");
        assert!(!sdl.contains("createProjectedSummary("), "{sdl}");

        // Catalogues, metadata, backups, and resolver catalogue stay consistent.
        let catalog = write_only_delivery::graphql_orm_operation_catalog();
        let semantic = write_only_delivery::graphql_orm_semantic_catalog();
        let query_fields: BTreeSet<_> = catalog
            .exposed_operations()
            .filter(|op| op.kind() == GraphqlOperationKind::Query)
            .map(|op| op.field_name())
            .collect();
        assert_eq!(
            query_fields,
            BTreeSet::from(["projectedSummary", "projectedSummaries"])
        );
        let mutation_fields: BTreeSet<_> = catalog
            .exposed_operations()
            .filter(|op| op.kind() == GraphqlOperationKind::Mutation)
            .map(|op| op.field_name())
            .collect();
        assert_eq!(
            mutation_fields,
            BTreeSet::from(["createDeliverySubmission", "createAppendOnlyDelivery"])
        );
        assert!(
            semantic
                .operations
                .iter()
                .all(
                    |op| !(op.generated_entity_name.as_deref() == Some("DeliverySubmission")
                        && op.kind == GraphqlOperationKind::Query)
                )
        );
        assert!(write_only_delivery::graphql_orm_resolver_catalog().is_ok());

        let metadata_names: BTreeSet<_> = write_only_delivery::graphql_orm_entity_metadata()
            .into_iter()
            .map(|meta| meta.entity_name)
            .collect();
        assert_eq!(
            metadata_names,
            BTreeSet::from([
                "DeliverySubmission",
                "AppendOnlyDelivery",
                "ProjectedSummary",
            ])
        );
        assert_eq!(write_only_delivery::graphql_orm_backup_entities().len(), 3);

        // Execute Create mutation and verify Before/After hooks + downstream projection.
        let response = schema
            .execute(
                r#"mutation {
                    createDeliverySubmission(input: { id: "d1", payload: "alpha" }) {
                        success
                        deliverySubmission { id payload }
                    }
                }"#,
            )
            .await;
        assert!(response.errors.is_empty(), "{response:?}");
        assert_eq!(
            response.data.into_json().unwrap(),
            serde_json::json!({
                "createDeliverySubmission": {
                    "success": true,
                    "deliverySubmission": { "id": "d1", "payload": "alpha" }
                }
            })
        );
        assert_eq!(before_count.load(Ordering::SeqCst), 1);
        assert_eq!(after_count.load(Ordering::SeqCst), 1);

        let projected = schema
            .execute(r#"{ projectedSummary(id: "d1") { id summary } }"#)
            .await;
        assert!(projected.errors.is_empty(), "{projected:?}");
        assert_eq!(
            projected.data.into_json().unwrap(),
            serde_json::json!({
                "projectedSummary": { "id": "d1", "summary": "projected-alpha" }
            })
        );

        // Append-only write-only entity also creates cleanly.
        let append_resp = schema
            .execute(
                r#"mutation {
                    createAppendOnlyDelivery(input: { id: "a1", note: "recorded" }) {
                        success
                        appendOnlyDelivery { id note }
                    }
                }"#,
            )
            .await;
        assert!(append_resp.errors.is_empty(), "{append_resp:?}");
        assert_eq!(
            append_resp.data.into_json().unwrap(),
            serde_json::json!({
                "createAppendOnlyDelivery": {
                    "success": true,
                    "appendOnlyDelivery": { "id": "a1", "note": "recorded" }
                }
            })
        );

        // Repository reads remain available to trusted host code.
        let stored = write_only_delivery::DeliverySubmission::find_by_id(&database, &"d1".into())
            .await
            .unwrap()
            .expect("stored row");
        assert_eq!(stored.payload, "alpha");
    }

    mod write_only_with_custom_query_and_policies {
        use graphql_orm::prelude::*;

        #[derive(Default)]
        pub struct HealthQueries;

        #[graphql_orm::graphql_orm_root_fields]
        #[graphql_orm::async_graphql::Object]
        impl HealthQueries {
            async fn health(&self) -> &'static str {
                "ok"
            }
        }

        #[derive(
            GraphQLEntity, GraphQLOperations, Clone, Debug, serde::Serialize, serde::Deserialize,
        )]
        #[graphql_entity(
            table = "policy_deliveries",
            auth = "optional",
            queries = false,
            subscriptions = false,
            mutation_shapes = "create",
            write_policy = "delivery.write"
        )]
        pub struct PolicyDelivery {
            #[primary_key]
            #[sortable]
            #[graphql_orm(auto_generated = false)]
            pub id: String,
            pub body: String,
        }

        schema_roots! {
            require_policies: true,
            entities: [PolicyDelivery],
            extra_query_types: [HealthQueries],
        }
    }

    struct DenyWritePolicy {
        allow_write: bool,
    }

    impl EntityPolicy for DenyWritePolicy {
        fn can_access_entity<'a>(
            &'a self,
            _ctx: Option<&'a async_graphql::Context<'_>>,
            _db: &'a Database,
            _entity: &'static str,
            policy: Option<&'static str>,
            kind: EntityAccessKind,
            _surface: EntityAccessSurface,
        ) -> BoxFuture<'a, async_graphql::Result<bool>> {
            let allow = self.allow_write;
            Box::pin(async move {
                if kind == EntityAccessKind::Write && policy == Some("delivery.write") && !allow {
                    return Ok(false);
                }
                Ok(true)
            })
        }
    }

    #[tokio::test]
    async fn write_only_entity_with_custom_query_satisfies_require_policies_and_enforces_write_policy()
     {
        let mut database = Database::connect_sqlite("sqlite::memory:").await.unwrap();
        database.set_entity_policy(DenyWritePolicy { allow_write: false });
        sqlx::query("CREATE TABLE policy_deliveries (id TEXT PRIMARY KEY, body TEXT NOT NULL)")
            .execute(database.pool())
            .await
            .unwrap();

        let schema = write_only_with_custom_query_and_policies::schema_builder(database).finish();
        let sdl = schema.sdl();
        assert!(sdl.contains("health: String!"), "{sdl}");
        assert!(!sdl.contains("policyDelivery("), "{sdl}");
        assert!(!sdl.contains("policyDeliveries("), "{sdl}");
        assert!(sdl.contains("createPolicyDelivery("), "{sdl}");

        let health = schema.execute("{ health }").await;
        assert!(health.errors.is_empty(), "{health:?}");
        assert_eq!(
            health.data.into_json().unwrap(),
            serde_json::json!({ "health": "ok" })
        );

        let denied = schema
            .execute(
                r#"mutation { createPolicyDelivery(input: { id: "p1", body: "x" }) { success } }"#,
            )
            .await;
        assert!(!denied.errors.is_empty(), "write_policy must be enforced");
    }

    // -------------------------------------------------------------------------
    // 3. Optional subscription allowlist / denylist / none in `schema_roots!`
    // -------------------------------------------------------------------------
    mod subscription_exposure {
        use graphql_orm::futures;
        use graphql_orm::prelude::*;

        #[derive(
            GraphQLEntity, GraphQLOperations, Clone, Debug, serde::Serialize, serde::Deserialize,
        )]
        #[graphql_entity(table = "sub_alphas", auth = "none", changed_started = true)]
        pub struct SubAlpha {
            #[primary_key]
            #[sortable]
            #[graphql_orm(auto_generated = false)]
            pub id: String,
            pub title: String,
        }

        #[derive(
            GraphQLEntity, GraphQLOperations, Clone, Debug, serde::Serialize, serde::Deserialize,
        )]
        #[graphql_entity(table = "sub_betas", auth = "none")]
        pub struct SubBeta {
            #[primary_key]
            #[sortable]
            #[graphql_orm(auto_generated = false)]
            pub id: String,
            pub title: String,
        }

        #[derive(
            GraphQLEntity, GraphQLOperations, Clone, Debug, serde::Serialize, serde::Deserialize,
        )]
        #[graphql_entity(table = "sub_gammas", auth = "none", subscriptions = false)]
        pub struct SubGamma {
            #[primary_key]
            #[sortable]
            #[graphql_orm(auto_generated = false)]
            pub id: String,
            pub title: String,
        }

        #[derive(Default)]
        pub struct CustomHeartbeatSubscription;

        #[graphql_orm::graphql_orm_root_fields]
        #[graphql_orm::async_graphql::Subscription]
        impl CustomHeartbeatSubscription {
            async fn heartbeat(&self) -> impl futures::Stream<Item = &'static str> {
                futures::stream::once(async { "alive" })
            }
        }

        pub mod allowlist_schema {
            use super::*;
            schema_roots! {
                generated_subscriptions: "allowlist",
                generated_subscription_allowlist: [SubAlpha],
                entities: [SubAlpha, SubBeta, SubGamma],
                client_metadata: true,
            }
        }

        pub mod denylist_schema {
            use super::*;
            schema_roots! {
                generated_subscriptions: "denylist",
                generated_subscription_denylist: [SubBeta],
                entities: [SubAlpha, SubBeta, SubGamma],
                client_metadata: true,
            }
        }

        pub mod denylist_all_empty_schema {
            use super::*;
            schema_roots! {
                generated_subscriptions: "denylist",
                generated_subscription_denylist: [SubAlpha, SubBeta],
                entities: [SubAlpha, SubBeta, SubGamma],
                client_metadata: true,
            }
        }

        pub mod none_schema {
            use super::*;
            schema_roots! {
                generated_subscriptions: "none",
                entities: [SubAlpha, SubBeta, SubGamma],
                client_metadata: true,
            }
        }

        pub mod none_with_custom_schema {
            use super::*;
            schema_roots! {
                generated_subscriptions: "none",
                entities: [SubAlpha, SubBeta],
                extra_subscription_types: [CustomHeartbeatSubscription],
            }
        }
    }

    #[tokio::test]
    async fn generated_subscriptions_allowlist_exposes_only_allowlisted_entities() {
        let database = Database::connect_sqlite("sqlite::memory:").await.unwrap();
        let schema = subscription_exposure::allowlist_schema::schema_builder(database).finish();
        let sdl = schema.sdl();

        assert!(sdl.contains("subAlphaChanged("), "{sdl}");
        assert!(!sdl.contains("subBetaChanged("), "{sdl}");
        assert!(!sdl.contains("subGammaChanged("), "{sdl}");

        let catalog = subscription_exposure::allowlist_schema::graphql_orm_operation_catalog();
        let exposed_subs: Vec<_> = catalog
            .exposed_operations()
            .filter(|op| op.kind() == GraphqlOperationKind::Subscription)
            .map(|op| op.field_name())
            .collect();
        assert_eq!(exposed_subs, vec!["subAlphaChanged"]);

        let client_meta = subscription_exposure::allowlist_schema::graphql_orm_client_metadata();
        let semantic = subscription_exposure::allowlist_schema::graphql_orm_semantic_catalog();
        client_meta.validate_against(semantic).unwrap();
        let streams: Vec<_> = client_meta
            .entities
            .iter()
            .filter(|e| e.changed_stream.is_some())
            .map(|e| e.entity_name.as_str())
            .collect();
        assert_eq!(streams, vec!["SubAlpha"]);

        let mut stream =
            schema.execute_stream("subscription { subAlphaChanged(started: true) { started } }");
        let frame = tokio::time::timeout(Duration::from_secs(5), stream.next())
            .await
            .unwrap()
            .expect("started frame");
        assert!(frame.errors.is_empty(), "{frame:?}");
        assert_eq!(
            frame.data.into_json().unwrap(),
            serde_json::json!({ "subAlphaChanged": { "started": true } })
        );
    }

    #[tokio::test]
    async fn generated_subscriptions_denylist_and_none_collapse_cleanly() {
        let database = Database::connect_sqlite("sqlite::memory:").await.unwrap();

        // Denylist excludes SubBeta; SubGamma also sets subscriptions = false -> only SubAlpha remains.
        let deny_schema =
            subscription_exposure::denylist_schema::schema_builder(database.clone()).finish();
        let deny_sdl = deny_schema.sdl();
        assert!(deny_sdl.contains("subAlphaChanged("), "{deny_sdl}");
        assert!(!deny_sdl.contains("subBetaChanged("), "{deny_sdl}");
        assert!(!deny_sdl.contains("subGammaChanged("), "{deny_sdl}");

        // Denylist excludes SubAlpha & SubBeta; remaining SubGamma has subscriptions = false -> EmptySubscription!
        let empty_deny_schema: graphql_orm::async_graphql::Schema<
            subscription_exposure::denylist_all_empty_schema::QueryRoot,
            subscription_exposure::denylist_all_empty_schema::MutationRoot,
            graphql_orm::async_graphql::EmptySubscription,
        > = subscription_exposure::denylist_all_empty_schema::schema_builder(database.clone())
            .finish();
        let empty_deny_sdl = empty_deny_schema.sdl();
        assert!(
            !empty_deny_sdl.contains("type Subscription"),
            "{empty_deny_sdl}"
        );
        assert!(
            subscription_exposure::denylist_all_empty_schema::graphql_orm_client_metadata()
                .entities
                .iter()
                .all(|e| e.changed_stream.is_none())
        );

        // None mode with no custom subscriptions -> EmptySubscription!
        let none_schema: graphql_orm::async_graphql::Schema<
            subscription_exposure::none_schema::QueryRoot,
            subscription_exposure::none_schema::MutationRoot,
            graphql_orm::async_graphql::EmptySubscription,
        > = subscription_exposure::none_schema::schema_builder(database.clone()).finish();
        let none_sdl = none_schema.sdl();
        assert!(!none_sdl.contains("type Subscription"), "{none_sdl}");
        assert!(
            subscription_exposure::none_schema::graphql_orm_operation_catalog()
                .exposed_operations()
                .all(|op| op.kind() != GraphqlOperationKind::Subscription)
        );

        // None mode with custom subscription keeps only the custom subscription!
        let custom_schema =
            subscription_exposure::none_with_custom_schema::schema_builder(database).finish();
        let custom_sdl = custom_schema.sdl();
        assert!(custom_sdl.contains("heartbeat: String!"), "{custom_sdl}");
        assert!(!custom_sdl.contains("subAlphaChanged("), "{custom_sdl}");
        assert!(!custom_sdl.contains("subBetaChanged("), "{custom_sdl}");

        let mut stream = custom_schema.execute_stream("subscription { heartbeat }");
        let frame = tokio::time::timeout(Duration::from_secs(5), stream.next())
            .await
            .unwrap()
            .expect("heartbeat frame");
        assert!(frame.errors.is_empty(), "{frame:?}");
        assert_eq!(
            frame.data.into_json().unwrap(),
            serde_json::json!({ "heartbeat": "alive" })
        );
    }
}
