use super::super::dialect::DatabaseBackend;
use super::super::query::{DatabaseEntity, DatabaseSchema, DatabaseSearchSchema, EntityRelations};
use super::decimal::DecimalDef;
use super::migration_types::SchemaPolicy;
use super::schema_model::CheckConstraintDef;

#[derive(Clone, Debug, PartialEq)]
pub struct ColumnDef {
    pub name: &'static str,
    pub rust_name: &'static str,
    /// Public GraphQL field name after rename attributes and case features are
    /// applied. Defaults to `name` for hand-built definitions.
    pub api_name: &'static str,
    pub sql_type: &'static str,
    /// Exact portable decimal definition when the column stores a decimal.
    pub decimal: Option<DecimalDef>,
    pub spatial: Option<SpatialColumnDef>,
    pub search: Option<SearchFieldDef>,
    pub logical_type: BackupValueKind,
    pub nullable: bool,
    pub is_primary_key: bool,
    pub is_unique: bool,
    pub is_generated: bool,
    /// Scalar output eligibility under the static object owner, independent of
    /// host authorization. False also marks output restrictions the runtime IR
    /// cannot preserve (such as delegated visibility or field policy hooks).
    pub is_readable: bool,
    pub is_filterable: bool,
    /// The derive generated an order-input term for this column.
    pub is_sortable: bool,
    /// The column stores a date-time value rendered per backend; its
    /// `logical_type` remains [`BackupValueKind::String`] for backup and
    /// schema-hash compatibility.
    pub is_date_time: bool,
    pub backup_policy: ColumnBackupPolicy,
    pub default: Option<&'static str>,
    pub references: Option<&'static str>,
}

impl ColumnDef {
    pub const fn text(name: &'static str) -> Self {
        Self::new(name, "TEXT")
    }

    pub const fn integer(name: &'static str) -> Self {
        Self::new(name, "INTEGER")
    }

    pub const fn blob(name: &'static str) -> Self {
        Self::new(name, "BLOB")
    }

    pub const fn new(name: &'static str, sql_type: &'static str) -> Self {
        Self {
            name,
            rust_name: name,
            api_name: name,
            sql_type,
            decimal: None,
            spatial: None,
            search: None,
            logical_type: BackupValueKind::String,
            nullable: true,
            is_primary_key: false,
            is_unique: false,
            is_generated: false,
            is_readable: true,
            is_filterable: false,
            is_sortable: false,
            is_date_time: false,
            backup_policy: ColumnBackupPolicy::Include,
            default: None,
            references: None,
        }
    }

    pub const fn not_null(mut self) -> Self {
        self.nullable = false;
        self
    }

    pub const fn primary_key(mut self) -> Self {
        self.is_primary_key = true;
        self.nullable = false;
        self
    }

    pub const fn unique(mut self) -> Self {
        self.is_unique = true;
        self
    }

    pub const fn generated(mut self) -> Self {
        self.is_generated = true;
        self
    }

    /// Sets structural GraphQL output eligibility for hand-built metadata.
    pub const fn readable(mut self, readable: bool) -> Self {
        self.is_readable = readable;
        self
    }

    pub const fn filterable(mut self) -> Self {
        self.is_filterable = true;
        self
    }

    pub const fn sortable(mut self) -> Self {
        self.is_sortable = true;
        self
    }

    pub const fn date_time(mut self) -> Self {
        self.is_date_time = true;
        self
    }

    pub const fn rust_name(mut self, rust_name: &'static str) -> Self {
        self.rust_name = rust_name;
        self
    }

    pub const fn api_name(mut self, api_name: &'static str) -> Self {
        self.api_name = api_name;
        self
    }

    pub const fn logical_type(mut self, logical_type: BackupValueKind) -> Self {
        self.logical_type = logical_type;
        self
    }

    /// Marks this column as an exact fixed-precision decimal.
    pub const fn decimal(mut self, definition: DecimalDef) -> Self {
        self.decimal = Some(definition);
        self
    }

    pub const fn backup_policy(mut self, policy: ColumnBackupPolicy) -> Self {
        self.backup_policy = policy;
        self
    }

    pub const fn default(mut self, default: &'static str) -> Self {
        self.default = Some(default);
        self
    }

    pub const fn references(mut self, references: &'static str) -> Self {
        self.references = Some(references);
        self
    }

    pub const fn spatial(mut self, spatial: SpatialColumnDef) -> Self {
        self.spatial = Some(spatial);
        self
    }

    pub const fn search(mut self, search: SearchFieldDef) -> Self {
        self.search = Some(search);
        self
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct FieldMetadata {
    pub name: &'static str,
    pub rust_name: &'static str,
    /// Public GraphQL field name after rename attributes and case features are
    /// applied. Defaults to `name` for hand-built definitions.
    pub api_name: &'static str,
    pub sql_type: &'static str,
    /// Exact portable decimal definition when the field stores a decimal.
    pub decimal: Option<DecimalDef>,
    pub spatial: Option<SpatialColumnDef>,
    pub search: Option<SearchFieldDef>,
    pub logical_type: BackupValueKind,
    pub nullable: bool,
    pub is_primary_key: bool,
    pub is_unique: bool,
    pub is_generated: bool,
    /// Scalar output eligibility under the static object owner, independent of
    /// host authorization. False also marks output restrictions the runtime IR
    /// cannot preserve (such as delegated visibility or field policy hooks).
    pub is_readable: bool,
    pub is_filterable: bool,
    /// The derive generated an order-input term for this column.
    pub is_sortable: bool,
    /// The column stores a date-time value rendered per backend; its
    /// `logical_type` remains [`BackupValueKind::String`] for backup and
    /// schema-hash compatibility.
    pub is_date_time: bool,
    pub backup_policy: ColumnBackupPolicy,
    pub default: Option<&'static str>,
    pub references: Option<&'static str>,
}

impl From<&ColumnDef> for FieldMetadata {
    fn from(value: &ColumnDef) -> Self {
        Self {
            name: value.name,
            rust_name: value.rust_name,
            api_name: value.api_name,
            sql_type: value.sql_type,
            decimal: value.decimal,
            spatial: value.spatial,
            search: value.search,
            logical_type: value.logical_type,
            nullable: value.nullable,
            is_primary_key: value.is_primary_key,
            is_unique: value.is_unique,
            is_generated: value.is_generated,
            is_readable: value.is_readable,
            is_filterable: value.is_filterable,
            is_sortable: value.is_sortable,
            is_date_time: value.is_date_time,
            backup_policy: value.backup_policy,
            default: value.default,
            references: value.references,
        }
    }
}

#[derive(
    Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize, async_graphql::Enum,
)]
pub enum ColumnBackupPolicy {
    Include,
    Exclude,
    Redact,
}

/// Logical type of a backed-up column: how the backup codec reads, encodes, validates and
/// binds its values.
///
/// Non-exhaustive: later releases may add kinds, so matches outside this crate need a wildcard
/// arm.
#[derive(
    Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize, async_graphql::Enum,
)]
#[non_exhaustive]
pub enum BackupValueKind {
    Null,
    Bool,
    Integer,
    Float,
    Decimal,
    String,
    Uuid,
    Json,
    Bytes,
    /// A runtime `DateTime` column (`TEXT` on SQLite, `TIMESTAMPTZ` on PostgreSQL). Values are
    /// `BackupValue::String` in supported SQLite/PostgreSQL backup codecs, holding the canonical
    /// [`RuntimeDateTime`](super::super::RuntimeDateTime) text, `YYYY-MM-DDTHH:MM:SS.ffffffZ`, on every
    /// backend. Static derived date fields keep [`BackupValueKind::String`].
    DateTime,
}

/// Relative importance for a field inside a denormalized search document.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum SearchWeight {
    /// Highest importance.
    A,
    /// High importance.
    B,
    /// Medium importance.
    C,
    /// Lowest importance.
    D,
}

impl SearchWeight {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::A => "A",
            Self::B => "B",
            Self::C => "C",
            Self::D => "D",
        }
    }

    pub const fn score_multiplier(self) -> f64 {
        match self {
            Self::A => 1.0,
            Self::B => 0.7,
            Self::C => 0.4,
            Self::D => 0.1,
        }
    }

    pub const fn fallback_weight(self) -> i64 {
        match self {
            Self::A => 10,
            Self::B => 7,
            Self::C => 4,
            Self::D => 1,
        }
    }
}

/// Whether a search index should use a backend-native implementation or fallback matching.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum SearchBackendStrategy {
    Native,
    Fallback,
}

/// Physical search storage strategy selected for a generated entity.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum SearchIndexStrategy {
    /// PostgreSQL shadow table with `tsvector` and a GIN index.
    PostgresTsvector,
    /// SQLite FTS5 virtual table.
    SqliteFts5,
    /// Portable token/document table fallback.
    FallbackTable,
    /// Reserved for future MySQL `FULLTEXT` support.
    MysqlFullText,
    /// Reserved for future SQL Server full-text catalog support.
    MssqlFullText,
}

impl SearchIndexStrategy {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::PostgresTsvector => "postgres_tsvector",
            Self::SqliteFts5 => "sqlite_fts5",
            Self::FallbackTable => "fallback_table",
            Self::MysqlFullText => "mysql_fulltext",
            Self::MssqlFullText => "mssql_fulltext",
        }
    }
}

/// Search metadata for one local persisted text field.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SearchFieldDef {
    /// Rust field name on the entity.
    pub field_name: &'static str,
    /// Database column name used for writes and schema metadata.
    pub column_name: &'static str,
    /// Field weight inside the search document.
    pub weight: SearchWeight,
    /// Optional logical label for diagnostics.
    pub alias: Option<&'static str>,
    /// Optional policy key required for read-policy-protected source fields.
    pub policy: Option<&'static str>,
}

/// Search metadata for one JSON path extracted from a local persisted JSON field.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SearchJsonPathDef {
    /// Rust field name on the entity.
    pub field_name: &'static str,
    /// Database column name used for writes and schema metadata.
    pub column_name: &'static str,
    /// Portable JSON path, such as `$.description.summary` or `$.tags[*].label`.
    pub path: &'static str,
    /// Field weight inside the search document.
    pub weight: SearchWeight,
    /// Optional policy key required for read-policy-protected source fields.
    pub policy: Option<&'static str>,
}

/// Search metadata for related fields copied into a parent entity search document.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SearchRelationFieldDef {
    /// Rust relation field on the source entity.
    pub relation_field: &'static str,
    /// Target entity type name.
    pub target_type: &'static str,
    /// Target Rust field names included in the document.
    pub fields: &'static [&'static str],
    /// Weight assigned to all copied target fields.
    pub weight: SearchWeight,
    /// Maximum related rows included for multi-value relations.
    pub max_items: usize,
    /// Optional policy key required for protected related fields.
    pub policy: Option<&'static str>,
}

/// Entity-level full-text search definition emitted by generated code.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SearchIndexDef {
    /// Rust entity type name.
    pub entity_name: &'static str,
    /// Database table name for the searched entity.
    pub table_name: &'static str,
    /// Primary-key column used to join search rows back to entities.
    pub primary_key: &'static str,
    /// Generated physical search index or table name.
    pub index_name: &'static str,
    /// Backend strategy for physical search storage.
    pub strategy: SearchIndexStrategy,
    /// Whether search storage should be created and queried.
    pub enabled: bool,
    /// Backend search language/config, such as PostgreSQL `english`.
    pub language: &'static str,
    /// SQLite FTS tokenizer, such as `unicode61`.
    pub tokenizer: &'static str,
    /// Minimum token length used by fallback tokenization.
    pub min_token_len: usize,
    /// Whether runtime fallback scoring may be used when native search fails.
    pub fallback_enabled: bool,
    /// Local searchable fields.
    pub fields: &'static [SearchFieldDef],
    /// Local persisted JSON paths copied into denormalized documents.
    pub json_paths: &'static [SearchJsonPathDef],
    /// Related fields copied into denormalized documents.
    pub relations: &'static [SearchRelationFieldDef],
}

/// Logical spatial storage kind.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum SpatialKind {
    /// OGC/PostGIS geometry semantics.
    Geometry,
}

impl SpatialKind {
    pub const fn as_sql(self) -> &'static str {
        match self {
            Self::Geometry => "geometry",
        }
    }
}

/// Supported GeoJSON/PostGIS geometry type declarations.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum SpatialGeometryType {
    Geometry,
    Point,
    LineString,
    Polygon,
    MultiPoint,
    MultiLineString,
    MultiPolygon,
    GeometryCollection,
}

impl SpatialGeometryType {
    pub const fn as_sql(self) -> &'static str {
        match self {
            Self::Geometry => "Geometry",
            Self::Point => "Point",
            Self::LineString => "LineString",
            Self::Polygon => "Polygon",
            Self::MultiPoint => "MultiPoint",
            Self::MultiLineString => "MultiLineString",
            Self::MultiPolygon => "MultiPolygon",
            Self::GeometryCollection => "GeometryCollection",
        }
    }

    pub fn from_sql(value: &str) -> Option<Self> {
        match value.to_ascii_lowercase().as_str() {
            "geometry" => Some(Self::Geometry),
            "point" => Some(Self::Point),
            "linestring" => Some(Self::LineString),
            "polygon" => Some(Self::Polygon),
            "multipoint" => Some(Self::MultiPoint),
            "multilinestring" => Some(Self::MultiLineString),
            "multipolygon" => Some(Self::MultiPolygon),
            "geometrycollection" => Some(Self::GeometryCollection),
            _ => None,
        }
    }
}

/// Spatial column metadata used by schema planning and generated SQL.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct SpatialColumnDef {
    /// Spatial kind. Only geometry is currently supported.
    pub kind: SpatialKind,
    /// Declared geometry type.
    pub geometry_type: SpatialGeometryType,
    /// Spatial reference identifier. Defaults to 4326 in generated metadata.
    pub srid: i32,
}

impl SpatialColumnDef {
    pub const fn geometry(geometry_type: SpatialGeometryType, srid: i32) -> Self {
        Self {
            kind: SpatialKind::Geometry,
            geometry_type,
            srid,
        }
    }

    pub fn sql_type(self) -> String {
        format!(
            "{}({},{})",
            self.kind.as_sql(),
            self.geometry_type.as_sql(),
            self.srid
        )
    }
}

/// Optional physical index method for generated index metadata.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum IndexMethod {
    /// Backend default index method.
    Default,
    /// PostgreSQL GiST index method, used for PostGIS spatial indexes.
    Gist,
}

impl IndexMethod {
    pub const fn as_sql(self) -> Option<&'static str> {
        match self {
            Self::Default => None,
            Self::Gist => Some("GIST"),
        }
    }
}

/// Physical order for one ordinary-index column.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub enum IndexDirection {
    /// Ascending index order.
    #[default]
    Asc,
    /// Descending index order.
    Desc,
}

impl IndexDirection {
    /// SQL keyword for this index direction.
    pub const fn as_sql(self) -> &'static str {
        match self {
            Self::Asc => "ASC",
            Self::Desc => "DESC",
        }
    }
}

#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct IndexDef {
    pub name: &'static str,
    pub columns: &'static [&'static str],
    /// Per-column order aligned with [`Self::columns`].
    ///
    /// An empty slice is the compatibility representation for all-ascending
    /// columns. Non-empty metadata must contain exactly one direction per
    /// column.
    pub column_directions: &'static [IndexDirection],
    /// SQL Server covering columns, stored separately from the ordered key.
    pub included_columns: &'static [&'static str],
    pub is_unique: bool,
    pub method: IndexMethod,
    pub is_spatial: bool,
    /// Optional partial-index predicate or opaque catalog index metadata.
    /// Declarations use the portable closed-set form.
    pub predicate: Option<IndexPredicateDef>,
}

impl PartialEq for IndexDef {
    fn eq(&self, other: &Self) -> bool {
        super::super::owned_schema::IndexRef::from(self)
            == super::super::owned_schema::IndexRef::from(other)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IndexPredicateDef {
    /// Physical column, or empty for opaque catalog index metadata.
    pub column: &'static str,
    /// Closed-set literals. An empty list represents `IS NOT NULL` when a
    /// column is present. For an opaque filter this holds the catalog
    /// expression or definition, if available. For a covering index the
    /// values are `"INCLUDE"` and a JSON object with `columns` (in catalog
    /// order), `has_filter`, and `filter` (null when absent or unavailable).
    /// Other unsupported index properties use `"INDEX DEFINITION"` followed
    /// by the catalog's index SQL.
    pub values: &'static [&'static str],
}

impl IndexDef {
    pub const fn new(name: &'static str, columns: &'static [&'static str]) -> Self {
        Self {
            name,
            columns,
            column_directions: &[],
            included_columns: &[],
            is_unique: false,
            method: IndexMethod::Default,
            is_spatial: false,
            predicate: None,
        }
    }

    pub const fn unique(mut self) -> Self {
        self.is_unique = true;
        self
    }

    /// Set explicit per-column index directions.
    ///
    /// Schema validation rejects a non-empty slice whose arity differs from
    /// [`Self::columns`].
    pub const fn with_directions(mut self, column_directions: &'static [IndexDirection]) -> Self {
        self.column_directions = column_directions;
        self
    }

    /// Add SQL Server covering columns to an ordinary index.
    pub const fn with_included_columns(
        mut self,
        included_columns: &'static [&'static str],
    ) -> Self {
        self.included_columns = included_columns;
        self
    }

    /// Return one column's effective order. Missing compatibility metadata is
    /// ascending.
    pub fn direction_at(&self, index: usize) -> IndexDirection {
        self.column_directions
            .get(index)
            .copied()
            .unwrap_or(IndexDirection::Asc)
    }

    /// Restrict the index to rows whose column is not null.
    pub const fn where_not_null(mut self, column: &'static str) -> Self {
        self.predicate = Some(IndexPredicateDef {
            column,
            values: &[],
        });
        self
    }

    pub const fn where_in(mut self, column: &'static str, values: &'static [&'static str]) -> Self {
        self.predicate = Some(IndexPredicateDef { column, values });
        self
    }

    pub const fn spatial_gist(name: &'static str, columns: &'static [&'static str]) -> Self {
        Self {
            name,
            columns,
            column_directions: &[],
            included_columns: &[],
            is_unique: false,
            method: IndexMethod::Gist,
            is_spatial: true,
            predicate: None,
        }
    }
}

pub type IndexMetadata = IndexDef;

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, serde::Serialize, serde::Deserialize)]
pub enum DeletePolicy {
    Restrict,
    Cascade,
    SetNull,
}

impl DeletePolicy {
    pub fn as_sql(&self) -> &'static str {
        match self {
            DeletePolicy::Restrict => "RESTRICT",
            DeletePolicy::Cascade => "CASCADE",
            DeletePolicy::SetNull => "SET NULL",
        }
    }

    /// The `ON DELETE` action as `backend` spells it.
    ///
    /// SQL Server has no `RESTRICT` keyword; its `NO ACTION` refuses the
    /// delete in the same way. [`Self::as_sql`] stays the backend-neutral
    /// spelling used for schema hashes.
    pub fn as_sql_for(&self, backend: DatabaseBackend) -> &'static str {
        match (self, backend) {
            (DeletePolicy::Restrict, DatabaseBackend::Mssql) => "NO ACTION",
            _ => self.as_sql(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RelationChangePropagation {
    None,
    Up,
}

/// Static disclosure visibility of one `(from, to)` key pair in a relation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RelationKeyVisibility {
    /// Both source and target key columns are GraphQL-readable.
    Public,
    /// Key pair declared with `server_only_key`.
    ServerOnly,
    /// Key pair declared with `internal_key`.
    Internal,
}

#[derive(Clone, Debug, PartialEq)]
pub struct RelationMetadata {
    /// Whether the static resolver requires a source guard/discriminator.
    /// Presence only: the predicate itself is not represented by runtime relations.
    pub has_source_condition: bool,
    /// Whether the static resolver applies an additional target filter.
    /// Presence only: both runtime conversion entry points must refuse this relation.
    pub has_target_condition: bool,
    /// Static disclosure visibility of each `(from, to)` key pair in
    /// `source_columns` / `target_columns`, in the same order.
    ///
    /// This slice must contain exactly one entry (`Public`, `ServerOnly`, or
    /// `Internal`) for every `(from, to)` pair in `source_columns` /
    /// `target_columns` (with non-empty, equal-length column slices). Generated
    /// derives populate one entry per key pair automatically. Static-to-runtime
    /// conversion (`RuntimeSchema::from_static_entities*`,
    /// `RuntimeSchema::from_static_entities_for_repository*`),
    /// `OwnedSchemaModel::with_static_entities`, and entity-driven
    /// `SchemaManager` validation/planning (`validate_against_entities`,
    /// `plan_migration_to_entities*`) fail closed when `key_visibility` is
    /// empty or does not match the relation's key-pair count, and refuse
    /// relations that combine any non-public key pair (`ServerOnly` or
    /// `Internal`) with `emit_foreign_key = true`.
    ///
    /// Infallible direct constructors (`SchemaModel::from_entities`,
    /// `TableModel::from`, `SchemaTarget::from_entities`,
    /// `SchemaStage::from_entities`, `backup_descriptors_from_entities`) read
    /// `emit_foreign_key` directly and do not validate this slice; callers
    /// constructing `RelationMetadata` by hand must populate `key_visibility`
    /// with one entry per key pair and set `emit_foreign_key = false` whenever
    /// any pair is non-public.
    pub key_visibility: &'static [RelationKeyVisibility],
    /// Effective static output eligibility. Host authority cannot reopen hidden relations.
    pub is_readable: bool,
    pub field_name: &'static str,
    pub target_type: &'static str,
    pub source_column: &'static str,
    pub target_column: &'static str,
    pub source_columns: &'static [&'static str],
    pub target_columns: &'static [&'static str],
    pub is_multiple: bool,
    pub emit_foreign_key: bool,
    pub on_delete: DeletePolicy,
    pub propagate_change: RelationChangePropagation,
    pub search_fields: Option<SearchRelationFieldDef>,
}

impl RelationMetadata {
    /// Whether any key pair is declared with `server_only_key` or `internal_key`.
    pub fn has_non_public_keys(&self) -> bool {
        self.key_visibility
            .iter()
            .any(|visibility| !matches!(visibility, RelationKeyVisibility::Public))
    }

    /// Whether any key pair is declared with `server_only_key`.
    pub fn has_server_only_keys(&self) -> bool {
        self.key_visibility
            .contains(&RelationKeyVisibility::ServerOnly)
    }

    /// Whether any key pair is declared with `internal_key`.
    pub fn has_internal_keys(&self) -> bool {
        self.key_visibility
            .contains(&RelationKeyVisibility::Internal)
    }

    /// Diagnostic wording `(declared_option, key_phrase)` for any non-public key pairs.
    pub(in crate::graphql::orm) fn non_public_key_diagnostic_labels(
        &self,
    ) -> Option<(&'static str, &'static str)> {
        match (self.has_server_only_keys(), self.has_internal_keys()) {
            (false, false) => None,
            (true, false) => Some(("server_only_key", "a server-only key")),
            (false, true) => Some(("internal_key", "an internal key")),
            (true, true) => Some(("server_only_key and internal_key", "non-public keys")),
        }
    }

    /// Validation error when `key_visibility` does not match the relation's
    /// `(source_columns, target_columns)` key pairs.
    pub(in crate::graphql::orm) fn key_visibility_length_error(&self) -> Option<String> {
        if self.source_columns.is_empty() || self.source_columns.len() != self.target_columns.len()
        {
            return Some(format!(
                "relation `{}` declares {} source and {} target columns with {} key_visibility entries; source_columns, target_columns, and key_visibility must be non-empty and have matching lengths",
                self.field_name,
                self.source_columns.len(),
                self.target_columns.len(),
                self.key_visibility.len(),
            ));
        }
        if self.key_visibility.len() != self.source_columns.len() {
            return Some(format!(
                "relation `{}` declares {} key_visibility entries for {} key pair(s); populate one RelationKeyVisibility per (from, to) pair in source_columns/target_columns",
                self.field_name,
                self.key_visibility.len(),
                self.source_columns.len(),
            ));
        }
        None
    }
}

/// Static declarations for a persisted entity, including its table mapping and policies.
#[derive(Clone, Debug)]
pub struct EntityMetadata {
    /// Declared entity name.
    pub entity_name: &'static str,
    /// Database table name from the entity mapping.
    pub table_name: &'static str,
    /// Declared plural name used by generated APIs.
    pub plural_name: &'static str,
    /// Compatibility accessor for the first primary-key column.
    pub primary_key: &'static str,
    /// All primary-key columns in declaration order.
    pub primary_keys: Box<[&'static str]>,
    /// Optional schema ownership policy declared for this entity.
    pub schema_policy: Option<SchemaPolicy>,
    /// Default ordering clause declared by the entity.
    pub default_sort: &'static str,
    /// Structured terms for runtime schema conversion.
    pub default_sort_terms: &'static [super::super::DefaultSortTerm],
    /// Whether the entity participates in ORM backup.
    pub backup_enabled: bool,
    /// Optional sort priority for exporting this entity.
    pub backup_export_order: Option<i32>,
    /// Optional sort priority for restoring this entity.
    pub backup_restore_order: Option<i32>,
    /// Optional key for the entity's read policy.
    pub read_policy: Option<&'static str>,
    /// Optional key for the entity's write policy.
    pub write_policy: Option<&'static str>,
    /// Whether ordinary generated mutations are restricted to appends.
    pub append_only: bool,
    /// Dedicated policy key required by host-only retention maintenance.
    /// `None` means the append-only entity cannot be purged.
    pub retention_policy: Option<&'static str>,
    /// Declared table check constraints.
    pub check_constraints: Box<[CheckConstraintDef]>,
    /// Metadata derived from the entity's persisted columns.
    pub fields: Box<[FieldMetadata]>,
    /// Declared index definitions.
    pub indexes: Box<[IndexMetadata]>,
    /// Ordered column lists for declared composite unique indexes.
    pub composite_unique_indexes: Box<[Box<[&'static str]>]>,
    /// Declared relations to other entities.
    pub relations: Box<[RelationMetadata]>,
    /// Optional full-text search index definition.
    pub search: Option<&'static SearchIndexDef>,
}

impl EntityMetadata {
    /// Build metadata for an entity without append-only retention maintenance.
    ///
    /// This compatibility constructor preserves the pre-0.9 signature.
    pub fn from_schema<T>(
        entity_name: &'static str,
        backup_enabled: bool,
        backup_export_order: Option<i32>,
        backup_restore_order: Option<i32>,
        read_policy: Option<&'static str>,
        write_policy: Option<&'static str>,
        append_only: bool,
    ) -> Self
    where
        T: DatabaseEntity + DatabaseSchema + EntityRelations + DatabaseSearchSchema,
    {
        Self::from_schema_with_retention::<T>(
            entity_name,
            backup_enabled,
            backup_export_order,
            backup_restore_order,
            read_policy,
            write_policy,
            append_only,
            None,
        )
    }

    /// Build metadata with an optional dedicated append-only retention policy.
    #[expect(
        clippy::too_many_arguments,
        reason = "maintain the constructor used by generated code"
    )]
    pub fn from_schema_with_retention<T>(
        entity_name: &'static str,
        backup_enabled: bool,
        backup_export_order: Option<i32>,
        backup_restore_order: Option<i32>,
        read_policy: Option<&'static str>,
        write_policy: Option<&'static str>,
        append_only: bool,
        retention_policy: Option<&'static str>,
    ) -> Self
    where
        T: DatabaseEntity + DatabaseSchema + EntityRelations + DatabaseSearchSchema,
    {
        // #851: record a guarded table from every typed constructor, so a
        // conversion refuses it whichever path built the metadata first.
        if T::__gom_guarded_update() {
            super::super::__register_guarded_update_table(T::TABLE_NAME);
        }
        if T::__gom_guarded_delete() {
            super::super::__register_guarded_delete_table(T::TABLE_NAME);
        }
        if T::__gom_has_sort_keys() {
            super::super::__register_sort_keyed_table(T::TABLE_NAME);
        }
        Self {
            entity_name,
            table_name: T::TABLE_NAME,
            plural_name: T::PLURAL_NAME,
            primary_key: T::PRIMARY_KEY,
            primary_keys: T::PRIMARY_KEYS.to_vec().into_boxed_slice(),
            schema_policy: T::SCHEMA_POLICY,
            default_sort: T::DEFAULT_SORT,
            default_sort_terms: T::DEFAULT_SORT_TERMS,
            backup_enabled,
            backup_export_order,
            backup_restore_order,
            read_policy,
            write_policy,
            append_only,
            retention_policy,
            check_constraints: T::check_constraints().to_vec().into_boxed_slice(),
            fields: T::columns()
                .iter()
                .map(FieldMetadata::from)
                .collect::<Vec<_>>()
                .into_boxed_slice(),
            indexes: T::indexes().to_vec().into_boxed_slice(),
            composite_unique_indexes: T::composite_unique_indexes()
                .iter()
                .map(|columns| columns.to_vec().into_boxed_slice())
                .collect::<Vec<_>>()
                .into_boxed_slice(),
            relations: T::relation_metadata().to_vec().into_boxed_slice(),
            search: T::search_index(),
        }
    }
}
