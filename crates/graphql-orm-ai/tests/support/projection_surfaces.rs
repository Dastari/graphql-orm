//! Exact column sets of the session, run, message, attachment and approval
//! summaries on every generated surface. A newly mapped column fails here
//! until it is reviewed and listed, whatever its name.

use super::projection_fixtures::gql;
use graphql_orm::graphql::orm::{
    EntityMetadata, FieldMetadata, GraphqlOperationCatalog, GraphqlOperationKind,
    GraphqlSemanticCatalog, GraphqlSemanticFieldMetadata,
};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};

struct Surface {
    kind: &'static str,
    plural: &'static str,
    columns: &'static [&'static str],
    private: &'static [&'static str],
    relations: &'static [&'static str],
    filters: &'static [&'static str],
    sorts: &'static [&'static str],
}

const SURFACES: [Surface; 5] = [
    Surface {
        kind: "Session",
        plural: "aiSessionSummaries",
        columns: &[
            "id",
            "scopeKind",
            "scopeId",
            "title",
            "state",
            "lastActivityAt",
            "archivedAt",
        ],
        private: &[
            "owner_principal_kind",
            "owner_subject",
            "tenant_id",
            "deleted_at",
        ],
        relations: &["runs", "messages", "attachments", "approvals"],
        filters: &["id", "scopeKind", "scopeId", "state"],
        sorts: &["lastActivityAt"],
    },
    Surface {
        kind: "Run",
        plural: "aiRunSummaries",
        columns: &[
            "id",
            "sessionId",
            "inputMessageId",
            "state",
            "cancellationRequestedAt",
            "createdAt",
        ],
        private: &[],
        relations: &["session", "messages"],
        filters: &["id", "sessionId", "state"],
        sorts: &["createdAt"],
    },
    Surface {
        kind: "Message",
        plural: "aiMessageSummaries",
        columns: &[
            "id",
            "sessionId",
            "sequence",
            "messageRole",
            "runId",
            "blockCount",
            "completionState",
            "createdAt",
            "finalizedAt",
            "contentPurgedAt",
        ],
        private: &[],
        relations: &["session", "run", "attachments"],
        filters: &["id", "sessionId", "messageRole", "runId"],
        sorts: &["sequence", "createdAt"],
    },
    Surface {
        kind: "Attachment",
        plural: "aiAttachmentSummaries",
        columns: &[
            "id",
            "sessionId",
            "messageId",
            "safeFilename",
            "declaredMime",
            "detectedMime",
            "expectedByteCount",
            "byteCount",
            "quarantineState",
            "scanState",
            "rejectionCode",
            "createdAt",
            "finalizedAt",
        ],
        private: &["owner_principal_kind", "owner_subject", "deleted_at"],
        relations: &["session", "message"],
        filters: &["id", "sessionId", "messageId", "quarantineState"],
        sorts: &["createdAt"],
    },
    Surface {
        kind: "Approval",
        plural: "aiApprovalSummaries",
        columns: &[
            "id",
            "sessionId",
            "toolCallId",
            "state",
            "createdAt",
            "expiresAt",
            "decidedAt",
            "consumedAt",
            "payloadPurgedAt",
        ],
        private: &[],
        relations: &["session"],
        filters: &["id", "sessionId", "state"],
        sorts: &["createdAt"],
    },
];

type Names = BTreeSet<String>;

fn names(values: &[&str]) -> Names {
    values.iter().copied().map(gql).collect()
}

/// Name to argument names, for a list of introspected fields.
fn fields(list: &Value) -> BTreeMap<String, Names> {
    let name = |value: &Value| value["name"].as_str().unwrap().to_owned();
    list.as_array()
        .into_iter()
        .flatten()
        .map(|field| {
            let args = field["args"].as_array();
            (name(field), args.into_iter().flatten().map(name).collect())
        })
        .collect()
}

pub(super) async fn check(
    schema: &impl async_graphql::Executor,
    metadata: &[&EntityMetadata],
    operations: &GraphqlOperationCatalog,
    semantics: &GraphqlSemanticCatalog,
) {
    let response = schema
        .execute(async_graphql::Request::new(
            "{ __schema {
                queryType { fields { name args { name } } }
                mutationType { fields { name } }
                subscriptionType { fields { name args { name } } }
                types { name fields { name args { name } } inputFields { name } enumValues { name } }
            } }",
        ))
        .await;
    assert!(response.errors.is_empty(), "{:?}", response.errors);
    let sdl = &response.data.into_json().unwrap()["__schema"];
    let types = sdl["types"].as_array().unwrap();
    let mut wrong = Vec::new();
    for surface in &SURFACES {
        let entity = format!("Ai{}Summary", surface.kind);
        let single = format!("ai{}Summary", surface.kind);
        let changed = format!("{single}Changed");
        let mut expect = |what: &str, found: Names, expected: Names| {
            if found != expected {
                wrong.push(format!(
                    "{entity} {what}\n  added {:?}\n  missing {:?}",
                    found.difference(&expected).collect::<Vec<_>>(),
                    expected.difference(&found).collect::<Vec<_>>()
                ));
            }
        };
        let columns = names(surface.columns);
        let filters = names(surface.filters);
        let sorts = names(surface.sorts);

        // Any other type, such as an aggregate, group or write input, is new surface.
        let prefix = format!("Ai{}Summar", surface.kind);
        let suffixes = [
            "",
            "Connection",
            "Edge",
            "WhereInput",
            "OrderByInput",
            "ChangedEvent",
        ];
        expect(
            "types",
            types
                .iter()
                .map(|ty| ty["name"].as_str().unwrap().to_owned())
                .filter(|name| name.contains(&prefix))
                .collect(),
            suffixes
                .iter()
                .map(|suffix| format!("{entity}{suffix}"))
                .collect(),
        );
        let members = |suffix: &str, list: &str| -> Names {
            types
                .iter()
                .find(|ty| ty["name"] == format!("{entity}{suffix}"))
                .map(|ty| fields(&ty[list]).into_keys().collect())
                .unwrap_or_default()
        };
        expect(
            "output fields",
            members("", "fields"),
            &columns | &names(surface.relations),
        );
        expect(
            "filter input",
            members("WhereInput", "inputFields"),
            &filters | &names(&["and", "or", "not"]),
        );
        expect(
            "order input",
            members("OrderByInput", "inputFields"),
            sorts.clone(),
        );
        expect(
            "changed event",
            members("ChangedEvent", "fields"),
            names(&[
                "id",
                "action",
                "changeKind",
                "path",
                "sourceEntity",
                "sourceId",
                &single,
            ]),
        );

        // Root fields and their arguments, in the schema and in the catalogue.
        let roots = [
            ("queryType", single.as_str(), &["id"][..]),
            ("queryType", surface.plural, &["where", "orderBy", "page"]),
            ("subscriptionType", &changed, &["filter", "key", "keys"]),
        ];
        let signature = |root: &str, field: &str, args: &Names| format!("{root}.{field}{args:?}");
        let expected = roots
            .iter()
            .map(|(root, field, args)| signature(root, &gql(field), &names(args)))
            .collect::<Names>();
        let mut found = Names::new();
        for root in ["queryType", "mutationType", "subscriptionType"] {
            for (field, args) in fields(&sdl[root]["fields"]) {
                if field.to_lowercase().contains(&prefix.to_lowercase()) {
                    found.insert(signature(root, &field, &args));
                }
            }
        }
        expect("schema roots", found, expected.clone());
        let root = |kind: GraphqlOperationKind| match kind {
            GraphqlOperationKind::Query => "queryType",
            GraphqlOperationKind::Mutation => "mutationType",
            GraphqlOperationKind::Subscription => "subscriptionType",
            _ => "unknownType",
        };
        expect(
            "operation catalogue",
            operations
                .operations()
                .iter()
                .filter(|operation| operation.entity_name() == entity && operation.is_exposed())
                .map(|operation| {
                    let args = operation.arguments().iter();
                    let args = args.map(|arg| arg.graphql_name().to_owned()).collect();
                    signature(root(operation.kind()), operation.field_name(), &args)
                })
                .collect(),
            expected.clone(),
        );
        expect(
            "semantic operations",
            semantics
                .operations
                .iter()
                .filter(|operation| {
                    operation.generated_entity_name.as_deref() == Some(entity.as_str())
                })
                .map(|operation| {
                    let args = operation.arguments.iter();
                    let args = args.map(|arg| arg.graphql_name.clone()).collect();
                    signature(root(operation.kind), &operation.field_name, &args)
                })
                .collect(),
            expected,
        );

        let semantic = semantics
            .entities
            .iter()
            .find(|candidate| candidate.entity_name == entity)
            .unwrap_or_else(|| panic!("{entity} is missing from the semantic catalogue"));
        let described = |keep: &dyn Fn(&GraphqlSemanticFieldMetadata) -> bool| -> Names {
            semantic
                .fields
                .iter()
                .filter(|field| keep(field))
                .map(|field| field.field_name.clone())
                .collect()
        };
        expect(
            "semantic columns",
            described(&|field| field.relationship.is_none()),
            columns.clone(),
        );
        expect(
            "semantic relations",
            described(&|field| field.relationship.is_some()),
            names(surface.relations),
        );
        expect(
            "semantic filters",
            described(&|field| !field.filter_operators.is_empty() || field.filter_input.is_some()),
            filters.clone(),
        );
        expect(
            "semantic order",
            described(&|field| field.sortable),
            sorts.clone(),
        );
        // Derived from the column type. The root checks above exclude an aggregate.
        expect(
            "semantic aggregates",
            described(&|field| field.groupable || !field.aggregate_operators.is_empty()),
            columns.clone(),
        );
        expect(
            "undisclosed input members",
            semantic
                .generated_input_members
                .iter()
                .map(|member| format!("{:?}.{}", member.kind, member.field_name))
                .collect(),
            Names::new(),
        );

        let metadata = metadata
            .iter()
            .find(|candidate| candidate.entity_name == entity)
            .unwrap_or_else(|| panic!("{entity} is missing from the entity metadata"));
        let mapped = |keep: &dyn Fn(&FieldMetadata) -> bool| -> Names {
            metadata
                .fields
                .iter()
                .filter(|field| keep(field))
                .map(|field| field.api_name.to_owned())
                .collect()
        };
        expect(
            "public columns",
            mapped(&|field| !surface.private.contains(&field.name)),
            columns,
        );
        expect(
            "private columns",
            metadata
                .fields
                .iter()
                .filter(|field| surface.private.contains(&field.name))
                .map(|field| field.name.to_owned())
                .collect(),
            surface
                .private
                .iter()
                .map(|name| (*name).to_owned())
                .collect(),
        );
        // Each entity has a read policy, so no column is readable without it.
        expect(
            "unconditionally readable columns",
            mapped(&|field| field.is_readable),
            Names::new(),
        );
        expect(
            "filterable columns",
            mapped(&|field| field.is_filterable),
            filters,
        );
        expect(
            "sortable columns",
            mapped(&|field| field.is_sortable),
            sorts,
        );
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}
