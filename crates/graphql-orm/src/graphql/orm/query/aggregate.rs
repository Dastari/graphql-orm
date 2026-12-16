use super::super::core::{DbAuthContext, DecimalDef, SqlValue};
use super::super::dialect::{DatabaseBackend, SqlDialect};
use super::super::{DefaultBackend, OrmBackend};
use super::expressions::{FilterExpression, RenderedQuery};
use super::filter_sql::{composed_filter_expression, render_filter_expression};
use super::pagination::PaginationConfig;
use super::traits::{DatabaseFilter, Entity};
use std::marker::PhantomData;

/// SQL aggregate function rendered by [`render_aggregate_query`](super::render::render_aggregate_query).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AggregateFunction {
    /// `COUNT`.
    Count,
    /// `MAX`.
    Max,
    /// `MIN`.
    Min,
}

impl AggregateFunction {
    /// The SQL function name: `"COUNT"`, `"MAX"` or `"MIN"`.
    pub fn as_sql(self) -> &'static str {
        match self {
            Self::Count => "COUNT",
            Self::Max => "MAX",
            Self::Min => "MIN",
        }
    }
}

/// A single-aggregate query over one table, rendered by
/// [`render_aggregate_query`](super::render::render_aggregate_query).
#[derive(Clone, Debug, PartialEq)]
pub struct AggregateQuery {
    /// Table name, rendered as a quoted identifier path.
    pub table: &'static str,
    /// Aggregate to compute.
    pub function: AggregateFunction,
    /// Aggregated column, spliced into the SQL as given and not quoted. `None` renders
    /// `*`, which only `COUNT` accepts.
    pub column: Option<String>,
    /// Optional `WHERE` filter.
    pub filter: Option<FilterExpression>,
}

/// Portable scalar family for one generated aggregate field.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum AggregateFieldKind {
    /// Signed or unsigned integral values stored through the portable integer contract.
    Integral,
    /// Exact fixed-precision decimal values.
    Decimal(DecimalDef),
    /// IEEE floating-point values.
    Floating,
    /// Text and text-rendered comparable scalar values.
    Text,
    /// Boolean values.
    Boolean,
}

/// Closed generated field evidence accepted by the aggregate builder.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct AggregateFieldRef {
    /// Stable Rust field identity used by repository policy metadata.
    rust_name: &'static str,
    /// Public GraphQL/policy field identity.
    api_name: &'static str,
    /// Physical column identity emitted only by trusted generated metadata.
    #[doc(hidden)]
    column_name: &'static str,
    /// Portable scalar family.
    kind: AggregateFieldKind,
    /// Whether SQL NULL is possible.
    nullable: bool,
    /// Whether this field may be grouped.
    groupable: bool,
    /// Canonical supported aggregate operators.
    operators: &'static [super::super::GraphqlAggregateOperator],
}

impl AggregateFieldRef {
    /// Creates immutable evidence emitted by `GraphQLEntity`.
    ///
    /// This is a macro ABI. Applications should use the generated aggregate
    /// field enum instead of constructing field evidence directly.
    #[doc(hidden)]
    pub const fn generated(
        rust_name: &'static str,
        api_name: &'static str,
        column_name: &'static str,
        kind: AggregateFieldKind,
        nullable: bool,
        groupable: bool,
        operators: &'static [super::super::GraphqlAggregateOperator],
    ) -> Self {
        Self {
            rust_name,
            api_name,
            column_name,
            kind,
            nullable,
            groupable,
            operators,
        }
    }

    /// Public GraphQL field identity.
    pub const fn api_name(&self) -> &'static str {
        self.api_name
    }

    /// Portable scalar family.
    pub const fn kind(&self) -> AggregateFieldKind {
        self.kind
    }

    /// Whether this field can contain SQL `NULL`.
    pub const fn nullable(&self) -> bool {
        self.nullable
    }

    /// Whether this field supports grouping.
    pub const fn groupable(&self) -> bool {
        self.groupable
    }

    /// Canonical supported aggregate operators.
    pub const fn operators(&self) -> &'static [super::super::GraphqlAggregateOperator] {
        self.operators
    }
}

/// Implemented by macro-generated per-entity aggregate field enums.
pub trait TypedAggregateField<T: Entity>: Copy + Eq + Send + Sync + 'static {
    /// Returns immutable generated field evidence.
    fn aggregate_field(self) -> &'static AggregateFieldRef;
    /// Generated entity identity for validating complete SQL visibility.
    /// Handwritten implementations remain compatible; Complete visibility requires
    /// this token, while explicitly Unrestricted reads need no token.
    #[doc(hidden)]
    fn entity_type_id() -> Option<std::any::TypeId> {
        None
    }
    /// Refuse returned text that the field cannot hold, named by its Rust
    /// field. Derive output overrides it for `enum_text` fields, whose stored
    /// text otherwise reaches a result without the entity's decoder (#1588).
    /// The error must not contain the text.
    #[doc(hidden)]
    fn __check_text(_rust_name: &str, _text: &str) -> crate::Result<()> {
        Ok(())
    }
}

/// An aggregate operator this version renders.
///
/// [`GraphqlAggregateOperator`](super::super::GraphqlAggregateOperator) is
/// non-exhaustive: a newer operation catalogue can name an operator this
/// version cannot render. Such an operator is refused with a typed error
/// when the metric is added, so rendering and decoding never meet one.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum SupportedAggregateOperator {
    Count,
    Min,
    Max,
    Sum,
}

impl SupportedAggregateOperator {
    pub(super) fn new(operator: super::super::GraphqlAggregateOperator) -> Option<Self> {
        #[allow(unreachable_patterns)]
        match operator {
            super::super::GraphqlAggregateOperator::Count => Some(Self::Count),
            super::super::GraphqlAggregateOperator::Min => Some(Self::Min),
            super::super::GraphqlAggregateOperator::Max => Some(Self::Max),
            super::super::GraphqlAggregateOperator::Sum => Some(Self::Sum),
            _ => None,
        }
    }

    /// The SQL aggregate function, which is also the canonical operator name.
    pub(super) fn sql(self) -> &'static str {
        match self {
            Self::Count => "COUNT",
            Self::Min => "MIN",
            Self::Max => "MAX",
            Self::Sum => "SUM",
        }
    }

    pub(super) fn public(self) -> super::super::GraphqlAggregateOperator {
        match self {
            Self::Count => super::super::GraphqlAggregateOperator::Count,
            Self::Min => super::super::GraphqlAggregateOperator::Min,
            Self::Max => super::super::GraphqlAggregateOperator::Max,
            Self::Sum => super::super::GraphqlAggregateOperator::Sum,
        }
    }
}

/// Canonical name of an operator in a result: the SQL function of a supported
/// one, and the upper-cased variant name of one this version does not render.
pub(super) fn aggregate_operator_name(operator: super::super::GraphqlAggregateOperator) -> String {
    match SupportedAggregateOperator::new(operator) {
        Some(operator) => operator.sql().to_owned(),
        None => format!("{operator:?}").to_uppercase(),
    }
}

/// One requested aggregate expression.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct AggregateExpression {
    /// Aggregate operator.
    pub(super) operator: SupportedAggregateOperator,
    /// Selected field, or `None` for row count.
    pub(super) field: Option<AggregateFieldRef>,
}

/// One exact decoded grouped or aggregate scalar.
#[derive(Clone, Debug, PartialEq)]
pub enum AggregateValue {
    /// SQL NULL for minimum, maximum, sum, or a nullable grouping key.
    Null,
    /// Non-negative count.
    Count(i64),
    /// Widened signed integral aggregate or grouping value.
    Integral(i128),
    /// Exact fixed-precision decimal.
    Decimal(rust_decimal::Decimal),
    /// Floating-point aggregate or grouping value.
    Floating(f64),
    /// Text or canonically rendered comparable value.
    Text(String),
    /// Boolean grouping value.
    Boolean(bool),
}

/// One named grouping key or aggregate result.
#[derive(Clone, Debug, PartialEq)]
pub struct AggregateResultValue {
    /// Public field name, or `None` for row count.
    pub field: Option<&'static str>,
    /// Aggregate operator for metrics; absent for grouping keys.
    pub operator: Option<super::super::GraphqlAggregateOperator>,
    /// Decoded value.
    pub value: AggregateValue,
}

/// One deterministically ordered aggregate result group.
#[derive(Clone, Debug, PartialEq)]
pub struct AggregateResultRow {
    /// Grouping values in declaration order.
    pub groups: Vec<AggregateResultValue>,
    /// Aggregate metrics in declaration order.
    pub metrics: Vec<AggregateResultValue>,
}

/// GraphQL aggregate operator used by generated opt-in aggregate inputs.
#[derive(Clone, Copy, Debug, Eq, PartialEq, async_graphql::Enum)]
pub enum GraphqlAggregateInputOperator {
    /// Count matching rows or non-null values.
    Count,
    /// Minimum non-null value.
    Min,
    /// Maximum non-null value.
    Max,
    /// Sum non-null numeric values.
    Sum,
}

impl From<GraphqlAggregateInputOperator> for super::super::GraphqlAggregateOperator {
    fn from(value: GraphqlAggregateInputOperator) -> Self {
        match value {
            GraphqlAggregateInputOperator::Count => Self::Count,
            GraphqlAggregateInputOperator::Min => Self::Min,
            GraphqlAggregateInputOperator::Max => Self::Max,
            GraphqlAggregateInputOperator::Sum => Self::Sum,
        }
    }
}

/// Portable scalar family exposed by generated aggregate result entries.
#[derive(Clone, Copy, Debug, Eq, PartialEq, async_graphql::Enum)]
pub enum GraphqlAggregateResultKind {
    /// SQL NULL.
    Null,
    /// Non-negative count.
    Count,
    /// Widened integral value serialized exactly as decimal text.
    Integral,
    /// Exact fixed-precision decimal serialized as decimal text.
    Decimal,
    /// Floating-point value serialized using Rust's finite scalar form.
    Floating,
    /// Text value.
    Text,
    /// Boolean value.
    Boolean,
}

/// One typed entry in a generated aggregate result.
///
/// Every `graphql-orm` subgraph with an aggregate entity exports this same
/// object. Federation v2 composition rejects two subgraphs that define the same
/// non-entity object field unless the type is `@shareable`. The type carries no
/// owned data, so, as with `PageInfo`, the directive describes it accurately.
#[derive(Clone, Debug, PartialEq, async_graphql::SimpleObject)]
#[graphql(shareable)]
#[cfg_attr(
    graphql_orm_field_case = "pascal",
    graphql(rename_fields = "PascalCase")
)]
#[cfg_attr(
    graphql_orm_field_case = "snake",
    graphql(rename_fields = "snake_case")
)]
#[cfg_attr(
    graphql_orm_field_case = "screaming_snake",
    graphql(rename_fields = "SCREAMING_SNAKE_CASE")
)]
#[cfg_attr(graphql_orm_field_case = "lower", graphql(rename_fields = "lowercase"))]
#[cfg_attr(graphql_orm_field_case = "upper", graphql(rename_fields = "UPPERCASE"))]
pub struct GraphqlAggregateResultValue {
    /// Public field name; absent only for row count.
    pub field: Option<String>,
    /// Canonical operator name; absent for group keys.
    pub operator: Option<String>,
    /// Portable scalar family.
    pub kind: GraphqlAggregateResultKind,
    /// Exact bounded scalar representation; absent for SQL NULL.
    pub value: Option<String>,
}

/// One generated aggregate result group.
///
/// Shared by every aggregate-enabled subgraph and therefore `@shareable`, like
/// [`GraphqlAggregateResultValue`].
#[derive(Clone, Debug, PartialEq, async_graphql::SimpleObject)]
#[graphql(shareable)]
#[cfg_attr(
    graphql_orm_field_case = "pascal",
    graphql(rename_fields = "PascalCase")
)]
#[cfg_attr(
    graphql_orm_field_case = "snake",
    graphql(rename_fields = "snake_case")
)]
#[cfg_attr(
    graphql_orm_field_case = "screaming_snake",
    graphql(rename_fields = "SCREAMING_SNAKE_CASE")
)]
#[cfg_attr(graphql_orm_field_case = "lower", graphql(rename_fields = "lowercase"))]
#[cfg_attr(graphql_orm_field_case = "upper", graphql(rename_fields = "UPPERCASE"))]
pub struct GraphqlAggregateResultRow {
    /// Group keys in requested order.
    pub groups: Vec<GraphqlAggregateResultValue>,
    /// Metrics in requested order.
    pub metrics: Vec<GraphqlAggregateResultValue>,
}

impl From<AggregateResultValue> for GraphqlAggregateResultValue {
    fn from(value: AggregateResultValue) -> Self {
        let (kind, rendered) = match value.value {
            AggregateValue::Null => (GraphqlAggregateResultKind::Null, None),
            AggregateValue::Count(value) => {
                (GraphqlAggregateResultKind::Count, Some(value.to_string()))
            }
            AggregateValue::Integral(value) => (
                GraphqlAggregateResultKind::Integral,
                Some(value.to_string()),
            ),
            AggregateValue::Decimal(value) => {
                (GraphqlAggregateResultKind::Decimal, Some(value.to_string()))
            }
            AggregateValue::Floating(value) => (
                GraphqlAggregateResultKind::Floating,
                Some(value.to_string()),
            ),
            AggregateValue::Text(value) => (GraphqlAggregateResultKind::Text, Some(value)),
            AggregateValue::Boolean(value) => {
                (GraphqlAggregateResultKind::Boolean, Some(value.to_string()))
            }
        };
        Self {
            field: value.field.map(str::to_owned),
            operator: value.operator.map(aggregate_operator_name),
            kind,
            value: rendered,
        }
    }
}

impl From<AggregateResultRow> for GraphqlAggregateResultRow {
    fn from(value: AggregateResultRow) -> Self {
        Self {
            groups: value.groups.into_iter().map(Into::into).collect(),
            metrics: value.metrics.into_iter().map(Into::into).collect(),
        }
    }
}

/// Validated internal grouped aggregate query representation.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct GroupedAggregateSqlQuery {
    /// Trusted table identity from entity metadata.
    pub(super) table: &'static str,
    /// Grouping fields in declaration order.
    pub(super) groups: Vec<AggregateFieldRef>,
    /// Aggregate expressions in declaration order.
    pub(super) metrics: Vec<AggregateExpression>,
    /// Fully SQL-renderable filter.
    pub(super) filter: Option<FilterExpression>,
    /// Positive maximum result groups.
    pub(super) group_limit: i64,
}

fn aggregate_group_projection(
    dialect: DatabaseBackend,
    column: &str,
    kind: AggregateFieldKind,
    alias: &str,
) -> String {
    match dialect {
        DatabaseBackend::Mssql => format!("{} AS {alias}", mssql_lossless_text(column, kind)),
        _ => format!("CAST({column} AS TEXT) AS {alias}"),
    }
}

/// SQL Server text for one aggregate value that loses nothing.
///
/// A plain `CAST(... AS NVARCHAR(4000))` renders a float with six significant
/// digits, a `datetime` as `Nov  9 2026 12:34PM` and cuts text at 4,000
/// characters. Style 3 is the 17-digit float form, style 126 is ISO 8601 for
/// date and time types and leaves character types unchanged, and
/// `NVARCHAR(MAX)` holds text of any length.
fn mssql_lossless_text(expression: &str, kind: AggregateFieldKind) -> String {
    match kind {
        AggregateFieldKind::Floating => super::super::dialect::mssql_float_text(expression),
        AggregateFieldKind::Text => format!("CONVERT(NVARCHAR(MAX), {expression}, 126)"),
        AggregateFieldKind::Integral
        | AggregateFieldKind::Decimal(_)
        | AggregateFieldKind::Boolean => format!("CAST({expression} AS NVARCHAR(4000))"),
    }
}

fn aggregate_metric_projection(
    dialect: DatabaseBackend,
    expression: &AggregateExpression,
    alias: &str,
) -> String {
    use SupportedAggregateOperator as Operator;
    let column = expression
        .field
        .map(|field| dialect.quote_identifier_path(field.column_name));
    let argument = column.as_deref().unwrap_or("*");
    let kind = expression.field.map(|field| field.kind);
    match (expression.operator, kind, dialect) {
        (Operator::Count, _, DatabaseBackend::Mssql) => {
            format!("COUNT_BIG({argument}) AS {alias}")
        }
        (Operator::Count, _, _) => format!("COUNT({argument}) AS {alias}"),
        (Operator::Sum, Some(AggregateFieldKind::Integral), DatabaseBackend::Postgres) => {
            format!("CAST(SUM(CAST({argument} AS NUMERIC(38,0))) AS TEXT) AS {alias}")
        }
        (Operator::Sum, Some(AggregateFieldKind::Integral), DatabaseBackend::Mssql) => {
            format!("CAST(SUM(CAST({argument} AS DECIMAL(38,0))) AS NVARCHAR(64)) AS {alias}")
        }
        (Operator::Sum, Some(AggregateFieldKind::Decimal(_)), DatabaseBackend::Postgres) => {
            format!("CAST(SUM({argument}) AS TEXT) AS {alias}")
        }
        (Operator::Sum, Some(AggregateFieldKind::Decimal(_)), DatabaseBackend::Mssql) => {
            format!("CAST(SUM({argument}) AS NVARCHAR(64)) AS {alias}")
        }
        (operator, Some(AggregateFieldKind::Decimal(_)), DatabaseBackend::Postgres) => {
            format!("CAST({}({argument}) AS TEXT) AS {alias}", operator.sql())
        }
        (operator, Some(AggregateFieldKind::Decimal(_)), DatabaseBackend::Mssql) => format!(
            "CAST({}({argument}) AS NVARCHAR(64)) AS {alias}",
            operator.sql()
        ),
        (operator, Some(AggregateFieldKind::Text), DatabaseBackend::Postgres) => {
            format!("CAST({}({argument}) AS TEXT) AS {alias}", operator.sql())
        }
        (operator, Some(AggregateFieldKind::Text), DatabaseBackend::Mssql) => format!(
            "{} AS {alias}",
            mssql_lossless_text(
                &format!("{}({argument})", operator.sql()),
                AggregateFieldKind::Text
            )
        ),
        (operator, _, _) => {
            format!("{}({argument}) AS {alias}", operator.sql())
        }
    }
}

/// Renders one validated multi-expression grouped aggregate query.
pub(super) fn render_grouped_aggregate_query(
    dialect: DatabaseBackend,
    query: &GroupedAggregateSqlQuery,
) -> RenderedQuery {
    render_grouped_aggregate_query_page(dialect, query, None)
}

pub(super) fn render_grouped_aggregate_query_page(
    dialect: DatabaseBackend,
    query: &GroupedAggregateSqlQuery,
    page: Option<(AggregateGroupOrder, Option<&AggregateGroupCursor>)>,
) -> RenderedQuery {
    let mut quoted_groups = query
        .groups
        .iter()
        .map(|field| dialect.quote_identifier_path(field.column_name))
        .collect::<Vec<_>>();
    // PostgreSQL page identities are exact text, independent of the source's
    // locale/nondeterministic collation. Ordinary aggregates retain native equality.
    if page.is_some() && dialect == DatabaseBackend::Postgres {
        quoted_groups = quoted_groups
            .iter()
            .map(|column| format!("CAST({column} AS TEXT) COLLATE pg_catalog.\"C\""))
            .collect();
    }
    // Preserve native SQLite GROUP BY equality. A deterministic original representative
    // makes continuation stable even if native equality folds text variants.
    let ordered_groups = if page.is_some() {
        quoted_groups
            .iter()
            .map(|column| match dialect {
                DatabaseBackend::Postgres => column.clone(),
                DatabaseBackend::Mssql => format!("MIN({column} COLLATE {MSSQL_BINARY_COLLATION})"),
                DatabaseBackend::Sqlite | DatabaseBackend::Mysql => {
                    format!("MIN({column} COLLATE BINARY)")
                }
            })
            .collect::<Vec<_>>()
    } else {
        quoted_groups.clone()
    };
    let mut projections = ordered_groups
        .iter()
        .zip(&query.groups)
        .enumerate()
        .map(|(index, (column, field))| {
            aggregate_group_projection(
                dialect,
                column,
                field.kind,
                &format!("__gom_group_{index:03}"),
            )
        })
        .collect::<Vec<_>>();
    projections.extend(query.metrics.iter().enumerate().map(|(index, expression)| {
        aggregate_metric_projection(dialect, expression, &format!("__gom_metric_{index:03}"))
    }));

    let mut sql = format!(
        "SELECT {} FROM {}",
        projections.join(", "),
        dialect.render_identifier_path(query.table)
    );
    let mut values = Vec::new();
    let mut next_index = 1usize;
    if let Some(filter) = &query.filter {
        let where_sql = render_filter_expression(dialect, filter, &mut next_index, &mut values);
        if !where_sql.is_empty() {
            sql.push_str(" WHERE ");
            sql.push_str(&where_sql);
        }
    }
    if !quoted_groups.is_empty() {
        sql.push_str(" GROUP BY ");
        sql.push_str(&quoted_groups.join(", "));
        if let Some((order, Some(cursor))) = page {
            let column = &ordered_groups[0];
            let boundary = match &cursor.key {
                None => FilterExpression::trusted_fragment(format!("{column} IS NOT NULL"), vec![]),
                Some(key) => {
                    let binary = group_binary_comparison(dialect, column);
                    let (clause, values) = match order {
                        AggregateGroupOrder::Binary => {
                            (format!("{binary} > ?"), vec![SqlValue::String(key.clone())])
                        }
                        AggregateGroupOrder::SqliteNoCase => {
                            let folded = group_ascii_comparison(dialect, column);
                            let bound = group_ascii_comparison(dialect, "?");
                            (
                                format!(
                                    "({folded} > {bound} OR ({folded} = {bound} AND {binary} > ?))"
                                ),
                                vec![SqlValue::String(key.clone()); 3],
                            )
                        }
                    };
                    FilterExpression::trusted_fragment(clause, values)
                }
            };
            sql.push_str(" HAVING ");
            sql.push_str(&render_filter_expression(
                dialect,
                &boundary,
                &mut next_index,
                &mut values,
            ));
        }
        sql.push_str(" ORDER BY ");
        sql.push_str(
            &ordered_groups
                .iter()
                .flat_map(|column| {
                    let mut order =
                        vec![format!("CASE WHEN {column} IS NULL THEN 0 ELSE 1 END ASC")];
                    if let Some((mode, _)) = page {
                        if mode == AggregateGroupOrder::SqliteNoCase {
                            order.push(format!("{} ASC", group_ascii_comparison(dialect, column)));
                        }
                        order.push(format!("{} ASC", group_binary_comparison(dialect, column)));
                    } else {
                        order.push(format!("{column} ASC"));
                    }
                    order
                })
                .collect::<Vec<_>>()
                .join(", "),
        );
        sql.push_str(&dialect.render_pagination(Some(query.group_limit), 0));
    }
    RenderedQuery { sql, values }
}

/// A binary SQL Server collation, for the explicit SQL Server arms of the
/// group-page renderers. `fetch_group_page` refuses SQL Server before it
/// renders, so these arms only keep the rendered text valid T-SQL.
const MSSQL_BINARY_COLLATION: &str = "Latin1_General_100_BIN2";

fn group_binary_comparison(dialect: DatabaseBackend, value: &str) -> String {
    match dialect {
        DatabaseBackend::Postgres => format!("({value}) COLLATE pg_catalog.\"C\""),
        DatabaseBackend::Mssql => format!("({value}) COLLATE {MSSQL_BINARY_COLLATION}"),
        DatabaseBackend::Sqlite | DatabaseBackend::Mysql => format!("{value} COLLATE BINARY"),
    }
}

fn group_ascii_comparison(dialect: DatabaseBackend, value: &str) -> String {
    match dialect {
        DatabaseBackend::Postgres => format!(
            "pg_catalog.translate(({value})::pg_catalog.text, 'ABCDEFGHIJKLMNOPQRSTUVWXYZ', 'abcdefghijklmnopqrstuvwxyz') COLLATE pg_catalog.\"C\""
        ),
        DatabaseBackend::Mssql => {
            format!("LOWER({value}) COLLATE {MSSQL_BINARY_COLLATION}")
        }
        DatabaseBackend::Sqlite | DatabaseBackend::Mysql => format!("{value} COLLATE NOCASE"),
    }
}

/// Ascending text-group comparison on supported page providers.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum AggregateGroupOrder {
    /// Byte comparison (SQLite BINARY / PostgreSQL C), with SQL NULL first.
    #[default]
    Binary,
    /// ASCII-only folding followed by byte comparison for deterministic ties.
    /// The historical name is retained: PostgreSQL uses explicit ASCII translation
    /// and C comparison, equivalent to SQLite NOCASE on UTF-8 text.
    SqliteNoCase,
}

/// Request-local settings for complete bounded string-group enumeration.
#[derive(Clone, Debug)]
pub struct AggregateGroupPageOptions {
    /// Comparison applied to grouping representatives; not to group equality.
    pub order: AggregateGroupOrder,
    /// Apply SQL TRIM(key) <> '' before grouping. Original nonblank keys are retained.
    pub exclude_blank: bool,
    /// Trusted host authorization partition/public revision, never an authority grant.
    pub context: String,
}

/// Framework-neutral typed boundary. Hosts may wrap/protect its bounded JSON.
/// No existing static or runtime cursor format is changed.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
pub struct AggregateGroupCursor {
    pub(super) format_version: u8,
    pub(super) fingerprint: String,
    pub(super) key: Option<String>,
}
impl AggregateGroupCursor {
    /// Parse bounded JSON with strict shape checking before allocating an unbounded cursor.
    pub fn from_json(text: &str) -> crate::Result<Self> {
        if text.len() > 256 * 1024 {
            return Err(invalid_aggregate("invalid aggregate group cursor"));
        }
        #[derive(serde::Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Wire {
            format_version: u8,
            fingerprint: String,
            key: serde_json::Value,
        }
        let wire: Wire = serde_json::from_str(text)
            .map_err(|_| invalid_aggregate("invalid aggregate group cursor"))?;
        let cursor = Self {
            format_version: wire.format_version,
            fingerprint: wire.fingerprint,
            key: match wire.key {
                serde_json::Value::Null => None,
                serde_json::Value::String(key) => Some(key),
                _ => return Err(invalid_aggregate("invalid aggregate group cursor")),
            },
        };
        cursor.validate()?;
        Ok(cursor)
    }
    /// Serialize the complete boundary for a host-owned cursor envelope.
    pub fn to_json(&self) -> crate::Result<String> {
        self.validate()?;
        let text = serde_json::to_string(self)
            .map_err(|_| invalid_aggregate("invalid aggregate group cursor"))?;
        if text.len() > 256 * 1024 {
            return Err(invalid_aggregate("invalid aggregate group cursor"));
        }
        Ok(text)
    }
    /// Exact original grouping representative; None means SQL NULL.
    pub fn key(&self) -> Option<&str> {
        self.key.as_deref()
    }
    fn validate(&self) -> crate::Result<()> {
        if self.format_version != 1
            || self.fingerprint.len() != 64
            || !self
                .fingerprint
                .bytes()
                .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
            || self.key.as_ref().is_some_and(|key| key.len() > 65536)
        {
            return Err(invalid_aggregate("invalid aggregate group cursor"));
        }
        Ok(())
    }
}

/// At most group_limit result groups, with a database lookahead and typed continuation.
#[derive(Clone, Debug)]
pub struct AggregateGroupPage {
    /// Ordered groups with exact original representatives and optional metric values.
    pub rows: Vec<AggregateResultRow>,
    /// True only when the database returned one additional authorized group.
    pub has_next_page: bool,
    /// Last returned boundary, including on the final nonempty page.
    pub end_cursor: Option<AggregateGroupCursor>,
}

/// Policy-aware typed multi-expression aggregate builder.
pub struct GroupedAggregateQuery<'a, T, F, A, B: OrmBackend = DefaultBackend>
where
    T: Entity,
    F: DatabaseFilter,
    A: TypedAggregateField<T>,
{
    db: &'a crate::db::Database<B>,
    auth: Option<DbAuthContext>,
    filter: Option<F>,
    groups: Vec<AggregateFieldRef>,
    metrics: Vec<AggregateExpression>,
    group_limit: i64,
    _entity: PhantomData<(T, A)>,
}

impl<'a, T, F, A, B> GroupedAggregateQuery<'a, T, F, A, B>
where
    B: OrmBackend,
    T: Entity,
    F: DatabaseFilter,
    A: TypedAggregateField<T>,
{
    /// Creates an aggregate builder with the database's bounded default group limit.
    pub fn new(db: &'a crate::db::Database<B>) -> Self {
        let group_limit = db
            .pagination_config()
            .resolve_page(None, true)
            .limit
            .unwrap_or(PaginationConfig::SECURE_DEFAULT_LIMIT);
        Self {
            db,
            auth: None,
            filter: None,
            groups: Vec::new(),
            metrics: Vec::new(),
            group_limit,
            _entity: PhantomData,
        }
    }

    /// Applies backend transaction-local authorization such as PostgreSQL RLS context.
    pub fn with_auth(mut self, auth: Option<&DbAuthContext>) -> Self {
        self.auth = auth.cloned();
        self
    }

    /// Applies one generated typed filter.
    pub fn filter(mut self, filter: F) -> Self {
        self.filter = Some(filter);
        self
    }

    /// Adds one grouping field in deterministic declaration order.
    pub fn group_by(mut self, field: A) -> crate::Result<Self> {
        let field = *field.aggregate_field();
        if !field.groupable || self.groups.contains(&field) || self.groups.len() >= 16 {
            return Err(invalid_aggregate(
                "invalid or duplicate aggregate grouping field",
            ));
        }
        self.groups.push(field);
        Ok(self)
    }

    /// Adds a row-count metric.
    pub fn count_rows(self) -> crate::Result<Self> {
        self.push_metric(super::super::GraphqlAggregateOperator::Count, None)
    }

    /// Adds a non-null-value count metric.
    pub fn count(self, field: A) -> crate::Result<Self> {
        self.push_metric(
            super::super::GraphqlAggregateOperator::Count,
            Some(*field.aggregate_field()),
        )
    }

    /// Adds a minimum metric.
    pub fn min(self, field: A) -> crate::Result<Self> {
        self.push_metric(
            super::super::GraphqlAggregateOperator::Min,
            Some(*field.aggregate_field()),
        )
    }

    /// Adds a maximum metric.
    pub fn max(self, field: A) -> crate::Result<Self> {
        self.push_metric(
            super::super::GraphqlAggregateOperator::Max,
            Some(*field.aggregate_field()),
        )
    }

    /// Adds an exact sum metric.
    pub fn sum(self, field: A) -> crate::Result<Self> {
        self.push_metric(
            super::super::GraphqlAggregateOperator::Sum,
            Some(*field.aggregate_field()),
        )
    }

    fn push_metric(
        mut self,
        operator: super::super::GraphqlAggregateOperator,
        field: Option<AggregateFieldRef>,
    ) -> crate::Result<Self> {
        if self.metrics.len() >= 32 {
            return Err(invalid_aggregate("too many aggregate expressions"));
        }
        if let Some(field) = field
            && !field.operators.contains(&operator)
        {
            return Err(invalid_aggregate(
                "aggregate operator is not valid for field",
            ));
        }
        // An operator of a newer operation catalogue that this version cannot
        // render is refused here, before anything is rendered.
        let Some(operator) = SupportedAggregateOperator::new(operator) else {
            return Err(invalid_aggregate("unsupported aggregate operator"));
        };
        if self
            .metrics
            .iter()
            .any(|metric| metric.operator == operator && metric.field == field)
        {
            return Err(invalid_aggregate("duplicate aggregate expression"));
        }
        self.metrics.push(AggregateExpression { operator, field });
        Ok(self)
    }

    /// Sets a positive result-group bound that may not exceed the database maximum.
    pub fn group_limit(mut self, limit: i64) -> crate::Result<Self> {
        if limit <= 0
            || self
                .db
                .pagination_config()
                .max_limit
                .is_some_and(|maximum| limit > maximum)
        {
            return Err(invalid_aggregate(
                "aggregate group limit is outside configured bounds",
            ));
        }
        self.group_limit = limit;
        Ok(self)
    }

    async fn authorize(
        &self,
        graphql_context: Option<&async_graphql::Context<'_>>,
    ) -> crate::Result<()> {
        let metadata = T::metadata();
        let surface = if graphql_context.is_some() {
            super::super::core::EntityAccessSurface::GraphqlQuery
        } else {
            super::super::core::EntityAccessSurface::Repository
        };
        self.db
            .ensure_entity_access(
                graphql_context,
                metadata.entity_name,
                metadata.read_policy,
                super::super::core::EntityAccessKind::Read,
                surface,
            )
            .await
            .map_err(crate::graphql::errors::sqlx_error_from_graphql)?;
        let mut fields = self
            .groups
            .iter()
            .chain(
                self.metrics
                    .iter()
                    .filter_map(|metric| metric.field.as_ref()),
            )
            .map(|field| field.api_name)
            .collect::<Vec<_>>();
        if let Some(filter) = &self.filter {
            if filter.requires_in_memory_filtering(B::DIALECT) {
                return Err(invalid_aggregate(
                    "aggregate filters must be rendered completely by the database",
                ));
            }
            let referenced = filter.referenced_fields();
            if !filter.is_empty()
                && referenced.is_empty()
                && !filter.has_request_authorized_predicates()
            {
                return Err(invalid_aggregate(
                    "aggregate filter did not provide field authorization evidence",
                ));
            }
            fields.extend(referenced);
        }
        fields.sort_unstable();
        fields.dedup();
        for field_name in fields {
            let field = T::repository_field_policies()
                .iter()
                .find(|field| field.api_name == field_name)
                .ok_or_else(|| invalid_aggregate("aggregate field policy metadata is missing"))?;
            if let Some(context) = graphql_context {
                self.db
                    .ensure_readable_field(
                        context,
                        metadata.entity_name,
                        field.api_name,
                        field.read_policy,
                        None,
                    )
                    .await
                    .map_err(crate::graphql::errors::sqlx_error_from_graphql)?;
            } else {
                self.db
                    .ensure_repository_readable_field(
                        None,
                        metadata.entity_name,
                        field.api_name,
                        field.read_policy,
                        None,
                    )
                    .await
                    .map_err(crate::graphql::errors::sqlx_error_from_public)?;
            }
        }
        Ok(())
    }

    /// Enumerate all distinct string groups through bounded SQLite/PostgreSQL pages.
    ///
    /// Exactly one text group, ascending byte/ASCII-folded ordering, optional
    /// existing metrics and fully SQL-authorized rows. Unsupported backends,
    /// scalar groups and residual policies fail before the aggregate SELECT.
    /// The existing group_limit bounds each page (1..=1000 plus one lookahead).
    pub async fn fetch_group_page(
        self,
        options: AggregateGroupPageOptions,
        after: Option<&AggregateGroupCursor>,
    ) -> crate::Result<AggregateGroupPage>
    where
        T: 'static,
    {
        if !matches!(
            B::DIALECT,
            DatabaseBackend::Sqlite | DatabaseBackend::Postgres
        ) || self.groups.len() != 1
        {
            return Err(invalid_aggregate(
                "unsupported aggregate group pagination capability",
            ));
        }
        let field = self.groups[0];
        let text_storage = T::columns()
            .iter()
            .find(|c| c.name == field.column_name)
            .is_some_and(|c| {
                let ty = c.sql_type.to_ascii_uppercase();
                if B::DIALECT == DatabaseBackend::Postgres {
                    ty == "TEXT" || ty.starts_with("VARCHAR") || ty.starts_with("CHARACTER VARYING")
                } else {
                    ty.contains("TEXT") || ty.contains("CHAR") || ty.contains("CLOB")
                }
            });
        if field.kind != AggregateFieldKind::Text || !text_storage {
            return Err(invalid_aggregate(
                "aggregate group pages require text storage",
            ));
        }
        if !(1..=1000).contains(&self.group_limit)
            || self
                .db
                .pagination_config()
                .max_limit
                .is_some_and(|max| self.group_limit > max)
            || options.context.is_empty()
            || options.context.len() > 4096
        {
            return Err(invalid_aggregate(
                "invalid aggregate group page bounds or context",
            ));
        }
        if let Some(cursor) = after {
            cursor.validate()?;
            if cursor.key.is_none() && !field.nullable {
                return Err(invalid_aggregate("invalid aggregate group cursor"));
            }
        }
        if let Some(filter) = &self.filter {
            filter.validate()?;
        }
        self.authorize(None).await?;
        let authority = match self.filter.as_ref().and_then(DatabaseFilter::policy_clock) {
            Some(clock) => self.db.policy_authority().with_policy_clock(clock),
            None => self.db.policy_authority(),
        };
        let call = self.db.read_visibility_as::<T>(
            authority,
            None,
            super::super::EntityAccessSurface::Repository,
        );
        let visibility = match authority.policy_clock() {
            Some(clock) => super::super::with_scoped_policy_clock(clock, call).await,
            None => call.await,
        }
        .map_err(crate::graphql::errors::sqlx_error_from_graphql)?;
        if visibility.requires_residual_checks() {
            return Err(residual_visibility_refused(
                "aggregate group pages require complete SQL row authorization",
            ));
        }
        // A related-row filter carries its target's policy in its own SQL.
        let policed = visibility.predicate_expression().is_some()
            || self
                .filter
                .as_ref()
                .is_some_and(DatabaseFilter::has_request_authorized_predicates);
        let mut filters: Vec<FilterExpression> = match self.filter.as_ref() {
            Some(filter) => composed_filter_expression::<_, B>(filter, policed)?,
            None => None,
        }
        .into_iter()
        .collect();
        if let Some(predicate) = visibility.predicate_expression() {
            filters.push(predicate);
        }
        if options.exclude_blank {
            filters.push(FilterExpression::trusted_fragment(
                {
                    let trim = format!(
                        "TRIM({})",
                        B::DIALECT.quote_identifier_path(field.column_name)
                    );
                    if B::DIALECT == DatabaseBackend::Postgres {
                        format!("{} <> ?", group_binary_comparison(B::DIALECT, &trim))
                    } else {
                        format!("{trim} <> ?")
                    }
                },
                vec![SqlValue::String(String::new())],
            ));
        }
        let query = GroupedAggregateSqlQuery {
            table: T::TABLE_NAME,
            groups: self.groups.clone(),
            metrics: self.metrics.clone(),
            filter: if filters.is_empty() {
                None
            } else {
                Some(FilterExpression::And(filters))
            },
            group_limit: self.group_limit + 1,
        };
        use sha2::Digest;
        let identity = format!(
            "aggregate-groups-v1:{:?}",
            (
                B::DIALECT,
                T::metadata().entity_name,
                query.table,
                &query.groups,
                &query.metrics,
                &query.filter,
                options.order,
                options.exclude_blank,
                &options.context,
                self.auth.as_ref().map(DbAuthContext::canonical_key)
            )
        );
        let fingerprint = format!("{:x}", sha2::Sha256::digest(identity.as_bytes()));
        if after.is_some_and(|cursor| cursor.fingerprint != fingerprint) {
            return Err(invalid_aggregate("invalid aggregate group cursor"));
        }
        let rendered =
            render_grouped_aggregate_query_page(B::DIALECT, &query, Some((options.order, after)));
        if B::DIALECT == DatabaseBackend::Mssql
            && self
                .filter
                .as_ref()
                .is_some_and(DatabaseFilter::has_derived_filters)
            && rendered.values.len() > B::DIALECT.max_statement_binds()
        {
            return Err(crate::graphql::errors::sqlx_error_from_public(
                crate::graphql::errors::OrmPublicError::new(
                    crate::graphql::errors::OrmErrorCode::InvalidInput,
                )
                .with_internal(
                    "aggregate query with derived scalar filters exceeds SQL Server bind parameter limit",
                ),
            ));
        }
        let fetched = B::fetch_rows_with_auth(
            self.db.pool(),
            &rendered.sql,
            &rendered.values,
            self.auth.as_ref(),
        )
        .await?;
        self.db.observe_read(&rendered.sql, fetched.len());
        let has_next_page = fetched.len() > self.group_limit as usize;
        let rows: Vec<AggregateResultRow> = fetched
            .iter()
            .take(self.group_limit as usize)
            .map(|row| {
                decode_aggregate_row::<B>(row, &query.groups, &query.metrics, A::__check_text)
            })
            .collect::<crate::Result<_>>()?;
        let end_cursor = rows
            .last()
            .map(|row| {
                let key = match &row.groups[0].value {
                    AggregateValue::Null => None,
                    AggregateValue::Text(key) => Some(key.clone()),
                    _ => return Err(invalid_aggregate("invalid aggregate group value")),
                };
                let cursor = AggregateGroupCursor {
                    format_version: 1,
                    fingerprint,
                    key,
                };
                cursor.to_json()?;
                Ok(cursor)
            })
            .transpose()?;
        Ok(AggregateGroupPage {
            rows,
            has_next_page,
            end_cursor,
        })
    }

    /// Executes aggregation in the database and decodes bounded result groups.
    pub async fn fetch(self) -> crate::Result<Vec<AggregateResultRow>> {
        self.fetch_authorized(None).await
    }

    /// Executes aggregation for a generated GraphQL resolver using GraphQL field policy context.
    #[doc(hidden)]
    pub async fn fetch_with_graphql_context(
        self,
        context: &async_graphql::Context<'_>,
    ) -> crate::Result<Vec<AggregateResultRow>> {
        self.fetch_authorized(Some(context)).await
    }

    async fn fetch_authorized(
        self,
        context: Option<&async_graphql::Context<'_>>,
    ) -> crate::Result<Vec<AggregateResultRow>> {
        if self.metrics.is_empty() {
            return Err(invalid_aggregate(
                "at least one aggregate expression is required",
            ));
        }
        if let Some(filter) = &self.filter {
            filter.validate()?;
        }
        self.authorize(context).await?;
        let authority = match self.filter.as_ref().and_then(DatabaseFilter::policy_clock) {
            Some(clock) => self.db.policy_authority().with_policy_clock(clock),
            None => self.db.policy_authority(),
        };
        let call = self
            .db
            .aggregate_read_visibility_as::<T, A>(authority, context);
        let visibility = match authority.policy_clock() {
            Some(clock) => super::super::with_scoped_policy_clock(clock, call).await,
            None => call.await,
        }
        .map_err(crate::graphql::errors::sqlx_error_from_graphql)?;
        if visibility.requires_residual_checks() {
            return Err(residual_visibility_refused(
                "aggregate queries require complete SQL row authorization",
            ));
        }
        // A related-row filter carries its target's policy in its own SQL.
        let policed = visibility.predicate_expression().is_some()
            || self
                .filter
                .as_ref()
                .is_some_and(DatabaseFilter::has_request_authorized_predicates);
        let filters: Vec<_> = match self.filter.as_ref() {
            Some(filter) => composed_filter_expression::<_, B>(filter, policed)?,
            None => None,
        }
        .into_iter()
        .chain(visibility.predicate_expression())
        .collect();
        let filter = if filters.is_empty() {
            None
        } else {
            Some(FilterExpression::And(filters))
        };
        let query = GroupedAggregateSqlQuery {
            table: T::TABLE_NAME,
            groups: self.groups.clone(),
            metrics: self.metrics.clone(),
            filter,
            group_limit: self.group_limit,
        };
        let rendered = render_grouped_aggregate_query(B::DIALECT, &query);
        if B::DIALECT == DatabaseBackend::Mssql
            && self
                .filter
                .as_ref()
                .is_some_and(DatabaseFilter::has_derived_filters)
            && rendered.values.len() > B::DIALECT.max_statement_binds()
        {
            return Err(crate::graphql::errors::sqlx_error_from_public(
                crate::graphql::errors::OrmPublicError::new(
                    crate::graphql::errors::OrmErrorCode::InvalidInput,
                )
                .with_internal(
                    "aggregate query with derived scalar filters exceeds SQL Server bind parameter limit",
                ),
            ));
        }
        let rows = B::fetch_rows_with_auth(
            self.db.pool(),
            &rendered.sql,
            &rendered.values,
            self.auth.as_ref(),
        )
        .await?;
        self.db.observe_read(&rendered.sql, rows.len());
        rows.iter()
            .map(|row| {
                decode_aggregate_row::<B>(row, &query.groups, &query.metrics, A::__check_text)
            })
            .collect()
    }
}

fn invalid_aggregate(message: &'static str) -> sqlx::Error {
    sqlx::Error::Protocol(message.to_owned())
}

/// A read path that needs SQL-only row visibility got a residual decision.
pub(crate) fn residual_visibility_refused(message: &'static str) -> sqlx::Error {
    crate::graphql::errors::sqlx_error_from_public(
        crate::graphql::errors::OrmPublicError::new(
            crate::graphql::errors::OrmErrorCode::AuthorizationMisconfigured,
        )
        .with_internal(message),
    )
}

/// [`TypedAggregateField::__check_text`] of the queried field type.
type TextCheck = fn(&str, &str) -> crate::Result<()>;

fn decode_group_value<B: OrmBackend>(
    row: &B::Row,
    alias: &str,
    field: AggregateFieldRef,
    check_text: TextCheck,
) -> crate::Result<AggregateValue> {
    let Some(value) = B::try_get_optional_string(row, alias)? else {
        return Ok(AggregateValue::Null);
    };
    match field.kind {
        AggregateFieldKind::Integral => value
            .parse::<i128>()
            .map(AggregateValue::Integral)
            .map_err(|_| invalid_aggregate("invalid integral aggregate group value")),
        AggregateFieldKind::Decimal(definition) if B::DIALECT == DatabaseBackend::Sqlite => value
            .parse::<i64>()
            .map(|value| AggregateValue::Decimal(definition.from_scaled_i64(value)))
            .map_err(|_| invalid_aggregate("invalid decimal aggregate group value")),
        AggregateFieldKind::Decimal(definition) => value
            .parse::<rust_decimal::Decimal>()
            .map_err(|_| invalid_aggregate("invalid decimal aggregate group value"))
            .and_then(|value| {
                definition
                    .normalize(value)
                    .map_err(|_| invalid_aggregate("invalid decimal aggregate group value"))
            })
            .map(AggregateValue::Decimal),
        AggregateFieldKind::Floating => value
            .parse::<f64>()
            .map(AggregateValue::Floating)
            .map_err(|_| invalid_aggregate("invalid floating aggregate group value")),
        AggregateFieldKind::Boolean => match value.as_str() {
            "1" | "true" | "TRUE" => Ok(AggregateValue::Boolean(true)),
            "0" | "false" | "FALSE" => Ok(AggregateValue::Boolean(false)),
            _ => Err(invalid_aggregate("invalid boolean aggregate group value")),
        },
        AggregateFieldKind::Text => {
            check_text(field.rust_name, &value)?;
            Ok(AggregateValue::Text(value))
        }
    }
}

fn decode_metric_value<B: OrmBackend>(
    row: &B::Row,
    alias: &str,
    metric: AggregateExpression,
    check_text: TextCheck,
) -> crate::Result<AggregateValue> {
    use SupportedAggregateOperator as Operator;
    if metric.operator == Operator::Count {
        return B::try_get_i64(row, alias).map(AggregateValue::Count);
    }
    let field = metric
        .field
        .ok_or_else(|| invalid_aggregate("aggregate field is missing"))?;
    match field.kind {
        AggregateFieldKind::Integral
            if metric.operator == Operator::Sum && B::DIALECT != DatabaseBackend::Sqlite =>
        {
            let value = B::try_get_optional_string(row, alias)?;
            value
                .map(|value| {
                    value
                        .parse::<i128>()
                        .map(AggregateValue::Integral)
                        .map_err(|_| invalid_aggregate("integral aggregate overflow"))
                })
                .transpose()
                .map(|value| value.unwrap_or(AggregateValue::Null))
        }
        AggregateFieldKind::Integral => B::try_get_optional_i64(row, alias).map(|value| {
            value
                .map(|value| AggregateValue::Integral(i128::from(value)))
                .unwrap_or(AggregateValue::Null)
        }),
        AggregateFieldKind::Decimal(definition) if B::DIALECT == DatabaseBackend::Sqlite => {
            B::try_get_optional_i64(row, alias).map(|value| {
                value
                    .map(|value| AggregateValue::Decimal(definition.from_scaled_i64(value)))
                    .unwrap_or(AggregateValue::Null)
            })
        }
        AggregateFieldKind::Decimal(definition) => {
            let value = B::try_get_optional_string(row, alias)?;
            value
                .map(|value| {
                    value
                        .parse::<rust_decimal::Decimal>()
                        .map_err(|_| invalid_aggregate("invalid decimal aggregate value"))
                        .and_then(|value| {
                            definition
                                .normalize(value)
                                .map_err(|_| invalid_aggregate("invalid decimal aggregate value"))
                        })
                        .map(AggregateValue::Decimal)
                })
                .transpose()
                .map(|value| value.unwrap_or(AggregateValue::Null))
        }
        AggregateFieldKind::Floating => B::try_get_optional_f64(row, alias).map(|value| {
            value
                .map(AggregateValue::Floating)
                .unwrap_or(AggregateValue::Null)
        }),
        AggregateFieldKind::Text => {
            let Some(value) = B::try_get_optional_string(row, alias)? else {
                return Ok(AggregateValue::Null);
            };
            check_text(field.rust_name, &value)?;
            Ok(AggregateValue::Text(value))
        }
        AggregateFieldKind::Boolean => Err(invalid_aggregate("boolean min/max is not portable")),
    }
}

fn decode_aggregate_row<B: OrmBackend>(
    row: &B::Row,
    groups: &[AggregateFieldRef],
    metrics: &[AggregateExpression],
    check_text: TextCheck,
) -> crate::Result<AggregateResultRow> {
    let groups = groups
        .iter()
        .enumerate()
        .map(|(index, field)| {
            Ok(AggregateResultValue {
                field: Some(field.api_name),
                operator: None,
                value: decode_group_value::<B>(
                    row,
                    &format!("__gom_group_{index:03}"),
                    *field,
                    check_text,
                )?,
            })
        })
        .collect::<crate::Result<Vec<_>>>()?;
    let metrics = metrics
        .iter()
        .enumerate()
        .map(|(index, metric)| {
            Ok(AggregateResultValue {
                field: metric.field.map(|field| field.api_name),
                operator: Some(metric.operator.public()),
                value: decode_metric_value::<B>(
                    row,
                    &format!("__gom_metric_{index:03}"),
                    *metric,
                    check_text,
                )?,
            })
        })
        .collect::<crate::Result<Vec<_>>>()?;
    Ok(AggregateResultRow { groups, metrics })
}
