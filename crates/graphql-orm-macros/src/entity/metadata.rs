use super::visibility::InternalKeySide;
use syn::Field;

#[derive(Default)]
pub(crate) struct EntityMetadata {
    pub(crate) stable_type_id: Option<String>,
    pub(crate) backend: Option<syn::LitStr>,
    pub(crate) table_name: Option<String>,
    pub(crate) table_span: Option<proc_macro2::Span>,
    pub(crate) plural_name: Option<syn::LitStr>,
    pub(crate) description: Option<String>,
    pub(crate) classification: String,
    pub(crate) default_sort: Option<syn::LitStr>,
    pub(crate) exact_string_filters: bool,
    pub(crate) order_expressions: Vec<OrderExpressionMetadata>,
    pub(crate) derived_scalars: Vec<crate::derived_scalar::DerivedScalarMetadata>,
    pub(crate) schema_policy: Option<String>,
    pub(crate) auth: Option<String>,
    pub(crate) schema_only: bool,
    pub(crate) append_only: bool,
    /// Dedicated entity-policy key enabling host-only bounded retention purge.
    pub(crate) retention_policy: Option<String>,
    pub(crate) repository_mutations: bool,
    pub(crate) aggregate: bool,
    pub(crate) dependent_deletes: bool,
    pub(crate) nested_create_keys: Option<(Vec<String>, proc_macro2::Span)>,
    /// Explicit AI execution policy by generated mutation category.
    pub(crate) ai_mutations: std::collections::BTreeMap<String, String>,
    pub(crate) keyset: Option<String>,
    pub(crate) keyset_span: Option<proc_macro2::Span>,
    pub(crate) query_shapes: Option<Vec<String>>,
    pub(crate) query_shapes_span: Option<proc_macro2::Span>,
    /// Selected generated mutation categories; `None` keeps every mutation.
    pub(crate) mutation_shapes: Option<Vec<String>>,
    pub(crate) queries: Option<syn::LitBool>,
    pub(crate) mutations: Option<syn::LitBool>,
    pub(crate) subscriptions: Option<syn::LitBool>,
    pub(crate) mutation_shapes_span: Option<proc_macro2::Span>,
    pub(crate) backup_enabled: Option<bool>,
    pub(crate) backup_export_order: Option<i32>,
    pub(crate) backup_restore_order: Option<i32>,
    pub(crate) read_policy: Option<String>,
    pub(crate) write_policy: Option<String>,
    /// `policy = "open"`: the entity is deliberately open; a review marker only.
    pub(crate) policy_open: bool,
    /// Optional async hook path invoked after create/update/delete mutations.
    pub(crate) notify_handler: Option<syn::LitStr>,
    pub(crate) notify_report_errors: bool,
    /// `mutation_error_codes`: generated single-row results carry `ErrorCode`.
    pub(crate) mutation_error_codes: bool,
    pub(crate) upsert: Option<UpsertTargetMetadata>,
    pub(crate) unique_composite: Vec<Vec<String>>,
    pub(crate) indexes: Vec<OrdinaryIndexMetadata>,
    pub(crate) conditional_indexes: Vec<ConditionalIndexMetadata>,
    pub(crate) projections: Vec<ProjectionMetadata>,
    pub(crate) search: Option<SearchEntityMetadata>,
    pub(crate) serde_rename_all: Option<String>,
    pub(crate) serde_rename_all_span: Option<proc_macro2::Span>,
    pub(crate) serde_serialize_rename_all: Option<String>,
    pub(crate) serde_serialize_rename_all_span: Option<proc_macro2::Span>,
    pub(crate) serde_unsupported_rename_all: Option<proc_macro2::Span>,
    pub(crate) graphql_rename_fields: Option<String>,
    pub(crate) rls: Option<RlsMetadata>,
    pub(crate) compose_complex_object: bool,
    /// `object_fields`: the generated object also hosts the handwritten
    /// resolvers of a `#[graphql_object_fields]` impl.
    pub(crate) object_fields: Option<proc_macro2::Span>,
    /// Declared Apollo Federation v2 entity keys, in declaration order.
    pub(crate) federation_keys: Vec<FederationKeyMetadata>,
    /// `node_id`: generate the global `NodeId` field and its resolvable `@key`.
    pub(crate) node_id: Option<proc_macro2::Span>,
    /// `key_only_deletes`: a `Key`/`Keys` subscriber of the exact key gets a
    /// `DELETED` event carrying only the key when no preimage is released.
    pub(crate) key_only_deletes: Option<proc_macro2::Span>,
    /// `lifetime(field = "...", format = "...")`: the field holding the
    /// record's expiry time, published in client metadata (#670).
    pub(crate) lifetime: Option<LifetimeMetadata>,
    /// `changed_started = true`: the `Changed` root accepts `Started: true`
    /// and then sends one started frame before any event (#341).
    pub(crate) changed_started: bool,
    pub(crate) changed_replay: Option<proc_macro2::Span>,
    /// `aggregate_source = true`: the aggregate root returns
    /// `<Entity>AggregateResultRow`, whose `SourceEntity` field's type names
    /// the entity (#372).
    pub(crate) aggregate_source: bool,
    /// `update_expected_version = "required"`: the generated update's
    /// `ExpectedVersion` argument is non-null (#851).
    pub(crate) update_expected_version_required: Option<proc_macro2::Span>,
    /// `delete_expected_version = "required"`: the generated delete's
    /// `ExpectedVersion` argument is non-null (#1171).
    pub(crate) delete_expected_version_required: Option<proc_macro2::Span>,
    /// `update_assurance(select = "...", levels = "...")`: the generated
    /// update selects its assurance level per request (#851).
    pub(crate) update_assurance: Option<UpdateAssuranceMetadata>,
    /// `upsert_bound_key(field = "...", binding = "...")`: conflict-key
    /// columns the generated GraphQL upsert binds from the request principal
    /// (#908).
    pub(crate) upsert_bound_keys: Vec<UpsertBoundKeyMetadata>,
    /// `transient_input(type = "...", on = "create,update,delete,upsert")`: a
    /// typed, non-persisted argument the selected mutation(s) expose to
    /// transforms and hooks (#908, #221, #1171).
    pub(crate) transient_input: Option<TransientInputMetadata>,
    /// `upsert_acknowledge = true`: the generated GraphQL upsert's `Before`
    /// hook may acknowledge a request without writing (#908).
    pub(crate) upsert_acknowledge: Option<proc_macro2::Span>,
    /// `create_acknowledge = true`: the generated GraphQL create's `Before`
    /// hook may acknowledge a request without writing, naming an existing
    /// row's key, and `<Entity>Result` gains `replayed` (#1618).
    pub(crate) create_acknowledge: Option<proc_macro2::Span>,
    /// Application-owned, authorized create receipt output type.
    pub(crate) create_receipt: Option<syn::Path>,
    pub(crate) external_create_receipt: bool,
    /// `changed_companions = ["ProjectionType", ...]`: same-table read-only
    /// companion projections that receive trusted `Changed` witnesses from
    /// this writable entity's generated writes. Codegen-only; never enters
    /// runtime `EntityMetadata` or schema fingerprints.
    pub(crate) changed_companions: Vec<(syn::Path, proc_macro2::Span)>,
    pub(crate) changed_companions_span: Option<proc_macro2::Span>,
    /// `changed_source = "companion"`: marks a read-only projection whose
    /// `Changed` witnesses come from trusted same-process writes of a source
    /// entity over the same table. Codegen-only; never enters runtime
    /// `EntityMetadata` or schema fingerprints.
    pub(crate) changed_source_companion: Option<proc_macro2::Span>,
}

pub(crate) struct UpsertTargetMetadata {
    pub(crate) columns: Vec<String>,
    /// The string literal containing the comma-separated target columns.
    pub(crate) span: proc_macro2::Span,
}

/// A declared principal-bound upsert conflict key.
#[derive(Clone)]
pub(crate) struct UpsertBoundKeyMetadata {
    /// Rust field name or column of the conflict-key member.
    pub(crate) field: String,
    /// Type implementing `PrincipalKeyBinding`.
    pub(crate) binding: syn::Type,
    pub(crate) span: proc_macro2::Span,
}

/// Which generated mutations carry a declared `transient_input` argument.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct TransientInputOperations {
    pub(crate) create: bool,
    pub(crate) update: bool,
    pub(crate) delete: bool,
    pub(crate) upsert: bool,
}

impl TransientInputOperations {
    pub(crate) fn is_upsert_only(self) -> bool {
        !self.create && !self.update && !self.delete && self.upsert
    }

    pub(crate) fn canonical_list(self) -> Vec<&'static str> {
        let mut names = Vec::new();
        if self.create {
            names.push("create");
        }
        if self.update {
            names.push("update");
        }
        if self.delete {
            names.push("delete");
        }
        if self.upsert {
            names.push("upsert");
        }
        names
    }
}

/// A declared typed transient mutation input.
#[derive(Clone)]
pub(crate) struct TransientInputMetadata {
    /// The argument's `async_graphql::InputType`.
    pub(crate) ty: syn::Type,
    /// The argument name before the schema's argument case is applied.
    pub(crate) name: String,
    pub(crate) name_span: proc_macro2::Span,
    /// Generated mutations that carry this transient input argument.
    pub(crate) on: TransientInputOperations,
    pub(crate) on_span: proc_macro2::Span,
    /// Async preparation for an ordinary SQLite create before writer acquisition.
    pub(crate) prepare_create: Option<syn::Path>,
    pub(crate) required: bool,
    /// Largest accepted request value, in bytes.
    pub(crate) max_bytes: usize,
    /// Largest accepted request value, in values.
    pub(crate) max_nodes: usize,
    pub(crate) span: proc_macro2::Span,
}

/// Default and ceiling of a transient input's `max_bytes`.
pub(crate) const TRANSIENT_INPUT_DEFAULT_MAX_BYTES: usize = 64 * 1024;
pub(crate) const TRANSIENT_INPUT_MAX_BYTES_CEILING: usize = 1024 * 1024;
/// Default and ceiling of a transient input's `max_nodes`.
pub(crate) const TRANSIENT_INPUT_DEFAULT_MAX_NODES: usize = 1024;
pub(crate) const TRANSIENT_INPUT_MAX_NODES_CEILING: usize = 65_536;

/// A declared conditional update-assurance selector.
#[derive(Clone)]
pub(crate) struct UpdateAssuranceMetadata {
    /// Path of `fn(UpdateAssuranceInput<'_, Entity, UpdateEntityInput>) -> async_graphql::Result<&'static str>`.
    pub(crate) select: syn::Path,
    /// Declared assurance policy IDs, in declaration order.
    pub(crate) levels: Vec<String>,
    pub(crate) span: proc_macro2::Span,
}

/// Whether `value` is a valid assurance policy ID (the registry's rule).
/// A declared lifetime (expiry) field.
#[derive(Clone)]
pub(crate) struct LifetimeMetadata {
    /// Rust field name.
    pub(crate) field: String,
    /// Declared encoding, when given.
    pub(crate) format: Option<String>,
    pub(crate) span: proc_macro2::Span,
}

/// One declared `@key` for a resolvable Federation entity.
///
/// `fields` is `None` for the bare `federation_key` form, which means the
/// entity's primary key in declaration order. Otherwise it holds GraphQL field
/// names exactly as they appear in the exported schema.
#[derive(Clone)]
pub(crate) struct FederationKeyMetadata {
    pub(crate) fields: Option<Vec<String>>,
    /// Accept a key whose uniqueness the ORM cannot verify because the unique
    /// constraint lives in an externally managed schema.
    pub(crate) assume_unique: bool,
    pub(crate) span: proc_macro2::Span,
}

#[derive(Clone)]
pub(crate) struct OrderExpressionMetadata {
    pub(crate) name: String,
    pub(crate) name_span: proc_macro2::Span,
    pub(crate) expression: String,
    pub(crate) parameter_provider: Option<syn::Path>,
    pub(crate) parameter_names: Vec<String>,
}

#[derive(Clone, Copy)]
pub(crate) enum OrdinaryIndexDirection {
    Asc,
    Desc,
}

#[derive(Clone, Default)]
pub(crate) struct OrdinaryIndexMetadata {
    pub(crate) name: Option<String>,
    pub(crate) columns: Vec<String>,
    pub(crate) directions: Vec<OrdinaryIndexDirection>,
    pub(crate) unique: bool,
}

#[derive(Clone, Default)]
pub(crate) struct ProjectionMetadata {
    pub(crate) name: Option<syn::LitStr>,
    pub(crate) fields: Vec<String>,
    pub(crate) private: bool,
}

#[derive(Clone, Default)]
pub(crate) struct ConditionalIndexMetadata {
    pub(crate) name: Option<String>,
    pub(crate) columns: Vec<String>,
    pub(crate) unique: bool,
    pub(crate) predicate_field: Option<String>,
    pub(crate) predicate_values: Vec<String>,
    pub(crate) predicate_not_null: bool,
}

#[derive(Clone)]
pub(crate) struct SearchEntityMetadata {
    pub(crate) index: bool,
    pub(crate) language: String,
    pub(crate) tokenizer: String,
    pub(crate) min_token_len: usize,
    pub(crate) fallback_enabled: bool,
    pub(crate) span: proc_macro2::Span,
}

impl Default for SearchEntityMetadata {
    fn default() -> Self {
        Self {
            index: true,
            language: "english".to_string(),
            tokenizer: "unicode61".to_string(),
            min_token_len: 2,
            fallback_enabled: true,
            span: proc_macro2::Span::call_site(),
        }
    }
}

#[derive(Clone, Default)]
pub(crate) struct RlsMetadata {
    pub(crate) force: bool,
    pub(crate) select: Option<RlsOperationMetadata>,
    pub(crate) insert: Option<RlsOperationMetadata>,
    pub(crate) update: Option<RlsOperationMetadata>,
    pub(crate) delete: Option<RlsOperationMetadata>,
}

#[derive(Clone, Default)]
pub(crate) struct RlsOperationMetadata {
    pub(crate) predicate: Option<String>,
    pub(crate) scope: Option<String>,
    pub(crate) tenant_column: Option<String>,
    pub(crate) owner_column: Option<String>,
    pub(crate) tenant_span: Option<proc_macro2::Span>,
    pub(crate) owner_span: Option<proc_macro2::Span>,
}

/// Explicit `filter = ...` or `order = ...` exposure declaration on a field.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PredicateExposureOption {
    /// `filter = false` / `order = false`: disabled on both Rust and GraphQL.
    Disabled,
    /// `filter = true` / `order = true`: enabled, following GraphQL readability
    /// (public when readable, repository-only when unreadable).
    Enabled,
    /// `filter = "repository"` / `order = "repository"`: typed Rust repository
    /// predicate/order only (`#[graphql(skip)]` on generated input; absent from
    /// public GraphQL SDL and operation catalog).
    Repository,
    /// `filter = "public"` / `order = "public"`: explicitly exposed on public
    /// GraphQL `WhereInput` / `OrderByInput` even when `read = false` or `#[input_only]`.
    /// Rejected on `#[graphql_orm(private)]` fields.
    Public,
}

/// Resolved exposure of a field's filter or order input.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PredicateExposure {
    /// Not generated on `WhereInput` / `OrderByInput`.
    Disabled,
    /// Generated on Rust `WhereInput` / `OrderByInput` with `#[graphql(skip)]`
    /// for trusted repository use only; absent from public GraphQL SDL and catalog.
    RepositoryOnly,
    /// Exposed on both Rust and public GraphQL `WhereInput` / `OrderByInput`.
    Public,
}

impl PredicateExposure {
    pub(crate) fn is_enabled(self) -> bool {
        !matches!(self, Self::Disabled)
    }

    pub(crate) fn is_public(self) -> bool {
        matches!(self, Self::Public)
    }

    pub(crate) fn is_repository_only(self) -> bool {
        matches!(self, Self::RepositoryOnly)
    }
}

/// How a primary-key field obtains its value on generated creates.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum AutoGeneratedMode {
    /// `auto_generated = false`: caller supplies the key value.
    None,
    /// `auto_generated = true`: the ORM generates a UUID / UUID string before `INSERT`.
    ClientUuid,
    /// `auto_generated = "mssql_identity"`: SQL Server assigns an integer `IDENTITY` key on `INSERT`.
    MssqlIdentity,
}

impl AutoGeneratedMode {
    pub(crate) fn is_generated(self) -> bool {
        matches!(self, Self::ClientUuid | Self::MssqlIdentity)
    }

    pub(crate) fn is_client_uuid(self) -> bool {
        matches!(self, Self::ClientUuid)
    }

    pub(crate) fn is_mssql_identity(self) -> bool {
        matches!(self, Self::MssqlIdentity)
    }
}

#[derive(Clone)]
pub(crate) struct FieldMetadata {
    pub(crate) graphql_name: Option<String>,
    pub(crate) serde_name: Option<String>,
    pub(crate) serde_serialize_name: Option<String>,
    pub(crate) serde_unsupported_rename: Option<proc_macro2::Span>,
    pub(crate) serde_flatten: Option<proc_macro2::Span>,
    pub(crate) db_column: Option<String>,
    pub(crate) db_column_span: Option<proc_macro2::Span>,
    pub(crate) decimal: Option<(u8, u8)>,
    pub(crate) mssql_money: bool,
    pub(crate) mssql_type: Option<String>,
    pub(crate) description: Option<String>,
    pub(crate) classification: Option<String>,
    pub(crate) non_exportable: bool,
    pub(crate) filterable: Option<String>,
    pub(crate) subscription_filterable: bool,
    pub(crate) sortable: bool,
    pub(crate) unique: bool,
    pub(crate) is_primary_key: bool,
    pub(crate) is_version: bool,
    /// `#[graphql_orm(version = "managed")]`: every generated write advances it.
    pub(crate) managed_version: bool,
    pub(crate) minimum: Option<String>,
    pub(crate) maximum: Option<String>,
    pub(crate) exclusive_minimum: Option<String>,
    pub(crate) exclusive_maximum: Option<String>,
    pub(crate) non_negative: bool,
    pub(crate) min_length: Option<usize>,
    pub(crate) max_length: Option<usize>,
    pub(crate) one_of: Vec<String>,
    pub(crate) gte_field: Option<String>,
    pub(crate) gt_field: Option<String>,
    pub(crate) lte_field: Option<String>,
    pub(crate) lt_field: Option<String>,
    pub(crate) is_relation: bool,
    pub(crate) relation_target: Option<String>,
    pub(crate) relation_target_span: Option<proc_macro2::Span>,
    pub(crate) relation_from: Option<String>,
    pub(crate) relation_to: Option<String>,
    pub(crate) relation_from_fields: Option<Vec<String>>,
    pub(crate) relation_to_fields: Option<Vec<String>>,
    pub(crate) relation_multiple: bool,
    pub(crate) relation_nested_create: bool,
    pub(crate) relation_emit_foreign_key: Option<bool>,
    pub(crate) relation_on_delete: Option<String>,
    pub(crate) relation_propagate_change: Option<String>,
    pub(crate) relation_propagate_as_updated: bool,
    pub(crate) relation_source_condition: Option<RelationConditionMetadata>,
    pub(crate) relation_target_condition: Option<RelationConditionMetadata>,
    pub(crate) relation_filter: bool,
    pub(crate) relation_order_aggregate: Option<RelationOrderAggregateMetadata>,
    /// `server_only_key(from = "...", to = "...")` pairs: complete-tuple join
    /// members whose columns have no GraphQL surface.
    pub(crate) relation_server_only_keys: Vec<RelationServerOnlyKey>,
    pub(crate) relation_hidden_source_keys: Vec<RelationServerOnlyKey>,
    /// `internal_key(from = "...", to = "...", side = "source" | "target" | "both")`
    /// pairs: complete-tuple join members that stay internal on at least one side
    /// while the other side (or target repository writes / non-read surfaces) keeps
    /// its existing admitted surface.
    pub(crate) relation_internal_keys: Vec<RelationInternalKey>,
    pub(crate) skip_db: bool,
    /// Skip from generated public GraphQL Create/Update inputs only; field remains in DB,
    /// the Rust entity, and generated trusted Rust Create/Update input structs.
    pub(crate) skip_input: bool,
    pub(crate) is_private: bool,
    pub(crate) allow_search_document: bool,
    pub(crate) allow_search_document_span: Option<proc_macro2::Span>,
    pub(crate) sensitive: bool,
    pub(crate) is_date_field: bool,
    pub(crate) time_offset_datetime: bool,
    pub(crate) is_boolean_field: bool,
    pub(crate) is_json_field: bool,
    /// `#[graphql_orm(enum_text)]`: a GraphQL enum stored as its value names.
    pub(crate) enum_text: bool,
    pub(crate) spatial: Option<SpatialFieldMetadata>,
    pub(crate) search: Option<SearchFieldMetadata>,
    pub(crate) search_json: Vec<SearchJsonPathMetadata>,
    pub(crate) search_relation: Option<SearchRelationMetadata>,
    /// Sync read transform: fn(T) -> T
    /// Applied after reading from the database row (e.g., decryption)
    pub(crate) transform_read: Option<String>,
    pub(crate) default: Option<String>,
    pub(crate) suppress_implicit_default: bool,
    pub(crate) host_managed_timestamp: bool,
    pub(crate) auto_generated: Option<AutoGeneratedMode>,
    pub(crate) auto_generated_span: Option<proc_macro2::Span>,
    pub(crate) backup_policy: Option<String>,
    /// If true, include in Create/Update inputs even if #[graphql(skip)] is set.
    /// Useful for fields that should be writable but never exposed in queries.
    pub(crate) input_only: bool,
    /// Presence of `skip`, including false, for legacy input, cursor and event rules.
    pub(crate) graphql_skip: bool,
    /// True when `#[graphql(skip)]` / `#[graphql(skip = true)]` / `#[graphql(skip_output)]`
    /// hides the field from GraphQL output (unlike `#[graphql(skip = false)]`).
    pub(crate) graphql_object_skip: bool,
    pub(crate) subscription_custom_resolver: bool,
    pub(crate) read: bool,
    pub(crate) write: bool,
    pub(crate) filter: bool,
    pub(crate) filter_option: Option<PredicateExposureOption>,
    pub(crate) filter_option_span: Option<proc_macro2::Span>,
    pub(crate) order: bool,
    pub(crate) order_option: Option<PredicateExposureOption>,
    pub(crate) order_option_span: Option<proc_macro2::Span>,
    pub(crate) subscribe: bool,
    pub(crate) read_policy: Option<String>,
    pub(crate) write_policy: Option<String>,
    pub(crate) sort_normalizer: Option<syn::Path>,
    pub(crate) sort_normalizer_span: Option<proc_macro2::Span>,
    pub(crate) sort_column: Option<String>,
    pub(crate) sort_column_span: Option<proc_macro2::Span>,
}

#[derive(Clone)]
pub(crate) enum RelationConditionValue {
    String(String),
    Integer(i64),
    Float(f64),
    Boolean(bool),
}

#[derive(Clone)]
pub(crate) struct RelationConditionMetadata {
    pub(crate) member: String,
    pub(crate) value: RelationConditionValue,
}

/// One relation key pair joined server-side only. `from` is a source Rust
/// field and `to` a target physical column, as in `from`/`to`.
#[derive(Clone)]
pub(crate) struct RelationServerOnlyKey {
    pub(crate) from: String,
    pub(crate) to: String,
    pub(crate) span: proc_macro2::Span,
}

/// One asymmetric or non-read-surface internal relation key pair (#1018).
#[derive(Clone)]
pub(crate) struct RelationInternalKey {
    pub(crate) from: String,
    pub(crate) to: String,
    pub(crate) side: InternalKeySide,
    pub(crate) span: proc_macro2::Span,
}

#[derive(Clone)]
pub(crate) struct RelationOrderAggregateMetadata {
    pub(crate) name: String,
    pub(crate) name_span: proc_macro2::Span,
    pub(crate) aggregate: String,
}

#[derive(Clone)]
pub(crate) struct SearchFieldMetadata {
    pub(crate) weight: String,
    pub(crate) alias: Option<String>,
    pub(crate) policy: Option<String>,
    pub(crate) span: proc_macro2::Span,
}

impl Default for SearchFieldMetadata {
    fn default() -> Self {
        Self {
            weight: "D".to_string(),
            alias: None,
            policy: None,
            span: proc_macro2::Span::call_site(),
        }
    }
}

#[derive(Clone)]
pub(crate) struct SearchJsonPathMetadata {
    pub(crate) path: String,
    pub(crate) weight: String,
    pub(crate) policy: Option<String>,
    pub(crate) span: proc_macro2::Span,
}

impl Default for SearchJsonPathMetadata {
    fn default() -> Self {
        Self {
            path: String::new(),
            weight: "D".to_string(),
            policy: None,
            span: proc_macro2::Span::call_site(),
        }
    }
}

#[derive(Clone)]
pub(crate) struct SearchRelationMetadata {
    pub(crate) fields: Vec<String>,
    pub(crate) weight: String,
    pub(crate) max_items: usize,
    pub(crate) policy: Option<String>,
    pub(crate) propagate_change: String,
    pub(crate) span: proc_macro2::Span,
}

impl Default for SearchRelationMetadata {
    fn default() -> Self {
        Self {
            fields: Vec::new(),
            weight: "D".to_string(),
            max_items: 100,
            policy: None,
            propagate_change: "up".to_string(),
            span: proc_macro2::Span::call_site(),
        }
    }
}

#[derive(Clone)]
pub(crate) struct SpatialFieldMetadata {
    pub(crate) kind: String,
    pub(crate) geometry_type: String,
    pub(crate) srid: i32,
    pub(crate) index: bool,
    pub(crate) index_method: String,
}

impl Default for SpatialFieldMetadata {
    fn default() -> Self {
        Self {
            kind: "geometry".to_string(),
            geometry_type: "Geometry".to_string(),
            srid: 4326,
            index: false,
            index_method: "gist".to_string(),
        }
    }
}

impl Default for FieldMetadata {
    fn default() -> Self {
        Self {
            graphql_name: None,
            serde_name: None,
            serde_serialize_name: None,
            serde_unsupported_rename: None,
            serde_flatten: None,
            db_column: None,
            db_column_span: None,
            decimal: None,
            mssql_money: false,
            mssql_type: None,
            description: None,
            classification: None,
            non_exportable: false,
            filterable: None,
            subscription_filterable: false,
            sortable: false,
            unique: false,
            is_primary_key: false,
            is_version: false,
            managed_version: false,
            minimum: None,
            maximum: None,
            exclusive_minimum: None,
            exclusive_maximum: None,
            non_negative: false,
            min_length: None,
            max_length: None,
            one_of: Vec::new(),
            gte_field: None,
            gt_field: None,
            lte_field: None,
            lt_field: None,
            is_relation: false,
            relation_target: None,
            relation_target_span: None,
            relation_from: None,
            relation_to: None,
            relation_from_fields: None,
            relation_to_fields: None,
            relation_multiple: false,
            relation_nested_create: false,
            relation_emit_foreign_key: None,
            relation_on_delete: None,
            relation_propagate_change: None,
            relation_propagate_as_updated: false,
            relation_source_condition: None,
            relation_target_condition: None,
            relation_filter: false,
            relation_order_aggregate: None,
            relation_server_only_keys: Vec::new(),
            relation_hidden_source_keys: Vec::new(),
            relation_internal_keys: Vec::new(),
            skip_db: false,
            skip_input: false,
            is_private: false,
            allow_search_document: false,
            allow_search_document_span: None,
            sensitive: false,
            is_date_field: false,
            time_offset_datetime: false,
            is_boolean_field: false,
            is_json_field: false,
            enum_text: false,
            spatial: None,
            search: None,
            search_json: Vec::new(),
            search_relation: None,
            transform_read: None,
            default: None,
            suppress_implicit_default: false,
            host_managed_timestamp: false,
            auto_generated: None,
            auto_generated_span: None,
            backup_policy: None,
            input_only: false,
            graphql_skip: false,
            graphql_object_skip: false,
            subscription_custom_resolver: false,
            read: true,
            write: true,
            filter: true,
            filter_option: None,
            filter_option_span: None,
            order: true,
            order_option: None,
            order_option_span: None,
            subscribe: true,
            read_policy: None,
            write_policy: None,
            sort_normalizer: None,
            sort_normalizer_span: None,
            sort_column: None,
            sort_column_span: None,
        }
    }
}

#[derive(Clone)]
pub(crate) struct ParsedField {
    pub(crate) field: Field,
    pub(crate) meta: FieldMetadata,
}

/// Keep legacy Rust-name input exclusion distinct from physical-column updates.
/// Host management disables both; it never changes column/default metadata.
#[derive(Clone, Copy)]
pub(crate) struct TimestampBehavior {
    pub(crate) exclude_input: bool,
    pub(crate) update_updated_at: bool,
}

impl FieldMetadata {
    /// ORM restrictions independent of the object getter. Output suppression
    /// alone must not certify a column for internal relation joins.
    pub(crate) fn orm_readable(&self) -> bool {
        self.read && !self.is_private && !self.input_only
    }

    /// Eligibility for automatic GraphQL reads, independent of explicit scalar
    /// filter/sort capabilities and additional surface-specific restrictions.
    pub(crate) fn graphql_readable(&self) -> bool {
        // A relation skips its storage slot so its separate resolver can serve it.
        self.orm_readable() && (self.is_relation || !self.graphql_object_skip)
    }

    /// Resolved filter exposure for a persisted scalar field.
    ///
    /// Statically unreadable or skipped fields (`read = false`, `#[input_only]`,
    /// `#[graphql(skip)]`) never default into public GraphQL `WhereInput`; they
    /// generate a `#[graphql(skip)]` Rust repository filter unless
    /// `filter = "public"` is declared on a non-private field. `private` fields
    /// default to `Disabled` unless `filter = "repository"` is declared.
    pub(crate) fn filter_exposure(&self) -> PredicateExposure {
        if self.filterable.is_none() || !self.filter {
            return PredicateExposure::Disabled;
        }
        match self.filter_option {
            Some(PredicateExposureOption::Disabled) => PredicateExposure::Disabled,
            Some(PredicateExposureOption::Repository) => PredicateExposure::RepositoryOnly,
            Some(PredicateExposureOption::Public) => PredicateExposure::Public,
            Some(PredicateExposureOption::Enabled) | None => {
                if self.graphql_readable() {
                    PredicateExposure::Public
                } else {
                    PredicateExposure::RepositoryOnly
                }
            }
        }
    }

    /// Resolved ordering exposure for a persisted scalar field.
    ///
    /// Statically unreadable or skipped fields (`read = false`, `#[input_only]`,
    /// `#[graphql(skip)]`) never default into public GraphQL `OrderByInput`; they
    /// generate a `#[graphql(skip)]` Rust repository sort field unless
    /// `order = "public"` is declared on a non-private field. `private` fields
    /// default to `Disabled` unless `order = "repository"` is declared.
    pub(crate) fn order_exposure(&self) -> PredicateExposure {
        if !self.sortable || !self.order {
            return PredicateExposure::Disabled;
        }
        match self.order_option {
            Some(PredicateExposureOption::Disabled) => PredicateExposure::Disabled,
            Some(PredicateExposureOption::Repository) => PredicateExposure::RepositoryOnly,
            Some(PredicateExposureOption::Public) => PredicateExposure::Public,
            Some(PredicateExposureOption::Enabled) | None => {
                if self.graphql_readable() {
                    PredicateExposure::Public
                } else {
                    PredicateExposure::RepositoryOnly
                }
            }
        }
    }

    /// Physical shadow column name for a field declaring `sort_normalizer`.
    pub(crate) fn resolved_sort_column(&self, db_col: &str) -> Option<String> {
        self.sort_normalizer.as_ref()?;
        Some(
            self.sort_column
                .clone()
                .unwrap_or_else(|| format!("{db_col}__sort")),
        )
    }

    /// A persisted scalar column with no generated GraphQL surface: not
    /// readable, filterable, orderable, subscribable, searchable, accepted as
    /// input or a primary-key member. Only such a column may be a relation's
    /// `server_only_key` target.
    pub(crate) fn graphql_server_only(&self) -> bool {
        !self.is_relation
            && !self.skip_db
            && !self.is_primary_key
            && !self.orm_readable()
            && !self.input_only
            && self.skip_input
            && !(self.filter && self.filterable.is_some())
            && !(self.sortable && self.order)
            && !self.subscribe
            && self.search.is_none()
            && !self.allow_search_document
            && self.search_json.is_empty()
            && !self.is_version
    }

    pub(crate) fn timestamp_behavior(&self, rust_name: &str) -> TimestampBehavior {
        TimestampBehavior {
            exclude_input: !self.host_managed_timestamp
                && matches!(rust_name, "created_at" | "updated_at"),
            update_updated_at: !self.host_managed_timestamp
                && !self.is_relation
                && !self.skip_db
                && self.db_column.as_deref().unwrap_or(rust_name) == "updated_at",
        }
    }
}
