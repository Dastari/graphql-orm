use super::helpers::implicit_id_db_column;
use super::metadata::{FieldMetadata, ParsedField};
use crate::backend::{BackendKind, backend_render_identifier_path};
use quote::quote;
use syn::Field;
use syn::ext::IdentExt;
use syn::spanned::Spanned;

const READABLE_COLUMN_HELP: &str = "remove private/input_only, #[graphql(skip)] and #[graphql(skip_output)] and set read = true. Use #[graphql_orm(skip_input)] for input exclusion only";

/// Whether `graphql_policy_object` was applied to this struct. It runs before
/// the derives and leaves the inert `graphql_orm_policy_object` helper marker.
pub(crate) fn has_policy_object_marker(attrs: &[syn::Attribute]) -> bool {
    attrs
        .iter()
        .any(|attr| attr.path().is_ident("graphql_orm_policy_object"))
}

fn is_pure_orm_policy_object_guard(option: &syn::Meta) -> bool {
    let syn::Meta::NameValue(value) = option else {
        return false;
    };
    let syn::Expr::Lit(literal) = &value.value else {
        return false;
    };
    let syn::Lit::Str(raw) = &literal.lit else {
        return false;
    };
    let Ok(syn::Expr::Call(call)) = raw.parse::<syn::Expr>() else {
        return false;
    };
    if call.args.len() != 1 {
        return false;
    }
    let syn::Expr::Path(arg_path) = &call.args[0] else {
        return false;
    };
    if !arg_path.path.is_ident("self") {
        return false;
    }
    let syn::Expr::Path(func_path) = call.func.as_ref() else {
        return false;
    };
    let segments = func_path
        .path
        .segments
        .iter()
        .map(|segment| segment.ident.to_string())
        .collect::<Vec<_>>();
    func_path.path.leading_colon.is_some()
        && segments
            == [
                "graphql_orm",
                "graphql",
                "orm",
                "EntityFieldPolicyGuard",
                "new",
            ]
}

/// Only admit options consumed by entity_attrs and field_attrs. Bare
/// `complex` selects delegation before this check. Match the readers' exact
/// spellings so e.g. a raw `r#skip` cannot silently leave a getter exposed.
pub(super) fn validate_owned_graphql_options<'a>(
    object_attrs: &'a [syn::Attribute],
    fields: impl Iterator<Item = &'a Field>,
) -> syn::Result<()> {
    const STRUCT_OPTIONS: &[&str] = &["rename_fields"];
    const FIELD_OPTIONS: &[&str] = &["name", "skip", "skip_output"];

    let mut errors: Option<syn::Error> = None;
    let attrs = object_attrs
        .iter()
        .map(|a| (a, STRUCT_OPTIONS))
        .chain(fields.flat_map(|field| field.attrs.iter().map(|a| (a, FIELD_OPTIONS))));
    for (attr, allowed) in attrs {
        let path = attr.path();
        if !path.is_ident("graphql") && !path.is_ident("r#graphql") {
            continue;
        }
        attr.parse_nested_meta(|option| {
            if !path.is_ident("graphql") || !allowed.iter().any(|key| option.path.is_ident(key)) {
                let key = &option.path;
                let name = key.get_ident().map_or_else(
                    || quote!(#key).to_string(),
                    |ident| ident.unraw().to_string(),
                );
                let message = if allowed.contains(&name.as_str()) {
                    format!("ORM-owned GraphQLEntity requires #[graphql({name})] without raw identifiers")
                } else {
                    format!(
                        "ORM-owned GraphQLEntity does not support #[graphql({name})] here. Supported options are {}. Use ORM policies, #[graphql_orm(...)] or delegate to #[derive(async_graphql::SimpleObject)] with #[graphql(complex)]",
                        allowed.join(", ")
                    )
                };
                let error = syn::Error::new_spanned(key, message);
                if let Some(errors) = &mut errors {
                    errors.combine(error);
                } else {
                    errors = Some(error);
                }
            }
            skip_foreign_option(&option)
        })?;
    }
    errors.map_or(Ok(()), Err)
}

fn graphql_attrs_have_output_restriction(
    attrs: &[syn::Attribute],
    check_field_options: bool,
    allow_implementation_skip: bool,
    allow_pure_policy_object_guard: bool,
) -> bool {
    attrs
        .iter()
        .filter(|attr| attr.path().is_ident("graphql"))
        .any(|attr| {
            attr.parse_args_with(
                syn::punctuated::Punctuated::<syn::Meta, syn::Token![,]>::parse_terminated,
            )
            .map_or(true, |options| {
                options.iter().any(|option| {
                    let path = option.path();
                    // Dynamic visibility or guards are not runtime authority grants.
                    // Refuse rather than silently stripping those static constraints,
                    // except for the bare ORM FieldPolicy object guard installed by
                    // `#[graphql_policy_object]` when the caller enforces FieldPolicy
                    // at runtime.
                    if path.is_ident("guard") {
                        return !(!check_field_options
                            && allow_pure_policy_object_guard
                            && is_pure_orm_policy_object_guard(option));
                    }
                    let is_skip = path.is_ident("skip") || path.is_ident("skip_output");
                    let boolean_constraint = path.is_ident("visible")
                        || (check_field_options
                            && ((!allow_implementation_skip && is_skip)
                                || path.is_ident("flatten")
                                || path.is_ident("inaccessible")));
                    if !boolean_constraint {
                        return false;
                    }
                    let boolean = match option {
                        syn::Meta::Path(_) => Some(true),
                        syn::Meta::NameValue(value) => match &value.value {
                            syn::Expr::Lit(literal) => match &literal.lit {
                                syn::Lit::Bool(value) => Some(value.value),
                                _ => None,
                            },
                            _ => None,
                        },
                        _ => None,
                    };
                    if path.is_ident("visible") {
                        boolean != Some(true)
                    } else {
                        boolean != Some(false)
                    }
                })
            })
        })
}

/// Whether a field's GraphQL output is statically readable without checking
/// `FieldMetadata::read_policy` (which runtime per-hit checks enforce).
/// All scalar getters honor output skips. Delegated and metadata-only objects
/// also preserve other SimpleObject restrictions. Custom visibility and guards
/// cannot be copied to the IR or exposed through search documents.
pub(super) fn graphql_output_is_statically_readable(
    field: &Field,
    metadata: &FieldMetadata,
    owns_output: bool,
    object_attrs: &[syn::Attribute],
    allow_orm_policy_object_guard: bool,
) -> bool {
    if !metadata.graphql_readable() {
        return false;
    }
    if owns_output {
        return true;
    }
    let has_policy_marker = allow_orm_policy_object_guard && has_policy_object_marker(object_attrs);
    !graphql_attrs_have_output_restriction(&field.attrs, true, false, false)
        && !graphql_attrs_have_output_restriction(object_attrs, false, false, has_policy_marker)
}

/// Whether a relation field can be statically readable when `GraphQLRelations`
/// owns its GraphQL resolver (proven by `__GOM_EXPOSED_RELATION_FIELDS`).
///
/// `SimpleObject` requires an implementation `#[graphql(skip)]` or
/// `#[graphql(skip_output)]` on the struct storage field so the generated
/// `ComplexObject` resolver serves the relation instead. Struct-level `visible`
/// or custom `guard` attributes still wrap the GraphQL object (including
/// `ComplexObject` fields), and field-level `visible`, `guard`, `inaccessible`,
/// or `flatten` attributes are never implementation skips and must fail closed.
pub(crate) fn relation_generated_output_is_statically_readable(
    field: &Field,
    metadata: &FieldMetadata,
    object_attrs: &[syn::Attribute],
    allow_orm_policy_object_guard: bool,
) -> bool {
    if !metadata.graphql_readable() {
        return false;
    }
    let has_policy_marker = allow_orm_policy_object_guard && has_policy_object_marker(object_attrs);
    !graphql_attrs_have_output_restriction(&field.attrs, true, true, false)
        && !graphql_attrs_have_output_restriction(object_attrs, false, false, has_policy_marker)
}

/// Scalar conversion also excludes fields that need a runtime read policy.
pub(super) fn scalar_output_is_readable(
    field: &Field,
    metadata: &FieldMetadata,
    owns_output: bool,
    object_attrs: &[syn::Attribute],
) -> bool {
    metadata.read_policy.is_none()
        && graphql_output_is_statically_readable(field, metadata, owns_output, object_attrs, false)
}

// Resolve target references as generated SQL does. Metadata column names are
// physical names; PostgreSQL folds only unquoted SQL references.
pub(crate) fn relation_column_identity(
    backend: BackendKind,
    name: &str,
    reference: bool,
) -> String {
    let rendered = reference.then(|| backend_render_identifier_path(backend, name));
    let name = rendered.as_deref().map_or(name, |rendered| {
        crate::backend::identifier_path_parts(backend, rendered)
            .last()
            .unwrap_or("")
    });
    if name.len() >= 2 {
        if name.starts_with('"') && name.ends_with('"') {
            return name[1..name.len() - 1].replace("\"\"", "\"");
        }
        if backend != BackendKind::Postgres && name.starts_with('[') && name.ends_with(']') {
            return name[1..name.len() - 1].replace("]]", "]");
        }
        if backend == BackendKind::Sqlite && name.starts_with('`') && name.ends_with('`') {
            return name[1..name.len() - 1].replace("``", "`");
        }
    }
    if reference && backend == BackendKind::Postgres {
        name.to_ascii_lowercase()
    } else {
        name.to_owned()
    }
}

/// Which side(s) of an `internal_key` join pair stay internal (off public
/// projections and relation coordinates).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum InternalKeySide {
    /// Source member is statically unreadable; target keeps its admitted surface.
    Source,
    /// Source member is readable; target stays statically unreadable while
    /// keeping repository writes or admitted non-read surfaces.
    Target,
    /// Both sides stay statically unreadable while target keeps repository
    /// writes or admitted non-read surfaces.
    Both,
}

/// Effective disclosure mode for one `(from, to)` key pair of a relation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RelationKeyDisclosure {
    /// Default: both source and target must be GraphQL-readable.
    Public,
    /// Strict `server_only_key(from, to)` (#898): source exempt, target must be
    /// in `SERVER_ONLY_COLUMNS` (zero GraphQL surface).
    ServerOnly,
    /// Explicit `internal_key(from, to, side = ...)` (#1018).
    Internal(InternalKeySide),
    HiddenSource,
}

impl RelationKeyDisclosure {
    pub(crate) fn is_non_public(self) -> bool {
        !matches!(self, Self::Public)
    }
}

pub(crate) fn relation_key_visibility_tokens(
    disclosures: &[RelationKeyDisclosure],
) -> proc_macro2::TokenStream {
    let entries = disclosures.iter().map(|disclosure| match disclosure {
        RelationKeyDisclosure::Public => {
            quote! { ::graphql_orm::graphql::orm::RelationKeyVisibility::Public }
        }
        RelationKeyDisclosure::ServerOnly => {
            quote! { ::graphql_orm::graphql::orm::RelationKeyVisibility::ServerOnly }
        }
        RelationKeyDisclosure::HiddenSource | RelationKeyDisclosure::Internal(_) => {
            quote! { ::graphql_orm::graphql::orm::RelationKeyVisibility::Internal }
        }
    });
    quote! { &[#(#entries),*] }
}

// Zero means that the stored value cannot be faithfully rebound.
pub(super) fn exact_key_kind(field: &ParsedField) -> u8 {
    use crate::relations::RelationValueKind;
    let m = &field.meta;
    if m.skip_db
        || m.is_relation
        || m.transform_read.is_some()
        || m.is_json_field
        || m.is_date_field
        || m.is_boolean_field
        || m.decimal.is_some()
        || m.mssql_money
        || m.spatial.is_some()
        || m.enum_text
    {
        return 0;
    }
    match crate::relations::classify_relation_value_type(&field.field.ty) {
        Some((RelationValueKind::Int, _)) => 1,
        Some((RelationValueKind::String, _)) => 2,
        Some((RelationValueKind::Uuid, _)) => 3,
        _ => 0,
    }
}

/// Physical columns an entity certifies for server-side relation key checks.
pub(crate) struct RelationCertifiedColumns {
    /// Columns with zero generated GraphQL surface (`SERVER_ONLY_COLUMNS`).
    pub(crate) server_only: Vec<String>,
    /// Columns off every public GraphQL projection and primary key while
    /// retaining repository writes or admitted non-read surfaces
    /// (`INTERNAL_UNREADABLE_COLUMNS`).
    pub(crate) internal_unreadable: Vec<String>,
    /// Declared persisted columns on an identifier-safe entity
    /// (`INTERNAL_JOIN_COLUMNS`).
    pub(crate) internal_join: Vec<String>,
}

/// Resolve a relation's `server_only_key` and `internal_key` declarations to
/// per-pair disclosure modes.
///
/// Ordinary disclosure checks remain the default. Any declared non-public pair
/// requires exact key types on the relation, persisted read-as-stored source
/// values on the declared pair, and refuses capabilities that evaluate the join
/// outside the relation field itself.
pub(crate) fn relation_key_disclosure_mask(
    metadata: &FieldMetadata,
    fields: &[ParsedField],
    source_columns: &[String],
    target_columns: &[String],
) -> syn::Result<Vec<RelationKeyDisclosure>> {
    let mut mask = vec![RelationKeyDisclosure::Public; source_columns.len()];
    let server_only_decls = &metadata.relation_server_only_keys;
    let internal_decls = &metadata.relation_internal_keys;
    let hidden = &metadata.relation_hidden_source_keys;
    if let Some(first) = hidden.first() {
        if !server_only_decls.is_empty() || !internal_decls.is_empty() {
            return Err(syn::Error::new(
                first.span,
                "hidden_source_key cannot mix with internal_key or server_only_key",
            ));
        }
        if metadata.read
            || !metadata.graphql_object_skip
            || metadata.input_only
            || metadata.relation_multiple
            || metadata.relation_propagate_change.as_deref() != Some("up")
            || metadata.relation_emit_foreign_key != Some(false)
        {
            return Err(syn::Error::new(
                first.span,
                "hidden_source_key requires a skipped, read = false to-one relation with propagate_change = \"up\" and emit_fk = false",
            ));
        }
        for key in hidden {
            let Some(index) = source_columns
                .iter()
                .zip(target_columns)
                .position(|(a, b)| *a == key.from && *b == key.to)
            else {
                return Err(syn::Error::new(
                    key.span,
                    "hidden_source_key must name a declared from/to pair at the same position",
                ));
            };
            if mask[index].is_non_public() {
                return Err(syn::Error::new(key.span, "duplicate hidden_source_key"));
            }
            mask[index] = RelationKeyDisclosure::HiddenSource;
        }
    } else if server_only_decls.is_empty() && internal_decls.is_empty() {
        return Ok(mask);
    }
    for key in server_only_decls {
        let Some(index) = source_columns
            .iter()
            .zip(target_columns)
            .position(|(from, to)| *from == key.from && *to == key.to)
        else {
            return Err(syn::Error::new(
                key.span,
                format!(
                    "server_only_key(from = \"{}\", to = \"{}\") must name one declared from/to key pair of this relation, in the same position",
                    key.from, key.to
                ),
            ));
        };
        if std::mem::replace(&mut mask[index], RelationKeyDisclosure::ServerOnly)
            != RelationKeyDisclosure::Public
        {
            return Err(syn::Error::new(key.span, "duplicate server_only_key"));
        }
    }
    for key in internal_decls {
        let Some(index) = source_columns
            .iter()
            .zip(target_columns)
            .position(|(from, to)| *from == key.from && *to == key.to)
        else {
            return Err(syn::Error::new(
                key.span,
                format!(
                    "internal_key(from = \"{}\", to = \"{}\") must name one declared from/to key pair of this relation, in the same position",
                    key.from, key.to
                ),
            ));
        };
        if std::mem::replace(&mut mask[index], RelationKeyDisclosure::Internal(key.side))
            != RelationKeyDisclosure::Public
        {
            return Err(syn::Error::new(key.span, "duplicate internal_key"));
        }
    }
    let first_span = hidden
        .iter()
        .chain(server_only_decls)
        .next()
        .map(|key| key.span)
        .unwrap_or_else(|| internal_decls[0].span);
    let option_name = if !hidden.is_empty() {
        "hidden_source_key"
    } else if internal_decls.is_empty() {
        "server_only_key"
    } else {
        "internal_key"
    };
    let source_field = |name: &str| {
        fields.iter().find(|parsed| {
            parsed
                .field
                .ident
                .as_ref()
                .is_some_and(|ident| ident == name)
        })
    };
    // Exact comparison only: float text is lossy and SQLite booleans rebind
    // any nonzero integer as `1`, so the bound value need not be the stored one.
    for column in source_columns {
        let kind = source_field(column)
            .and_then(|parsed| crate::relations::classify_relation_value_type(&parsed.field.ty));
        let refused = match kind {
            Some((crate::relations::RelationValueKind::Float, _)) => Some("floating-point"),
            Some((crate::relations::RelationValueKind::Bool, _)) => Some("boolean"),
            _ => None,
        };
        if let Some(refused) = refused {
            return Err(syn::Error::new(
                first_span,
                format!(
                    "{option_name} relations require exactly comparable key members; `{column}` is {refused}, use an integer, string or UUID key"
                ),
            ));
        }
    }
    // The bound value must be the stored value: a skipped field is defaulted on
    // hydration, a read transform rewrites it, and JSON, date, boolean-field,
    // decimal and spatial mappings decode it into another representation before
    // it is bound again.
    let check_stored_source = |from: &str, span: proc_macro2::Span, kind_name: &str| {
        match source_field(from) {
            Some(parsed)
                if !parsed.meta.is_relation
                    && !parsed.meta.skip_db
                    && parsed.meta.transform_read.is_none()
                    && !parsed.meta.is_json_field
                    && !parsed.meta.is_date_field
                    && !parsed.meta.is_boolean_field
                    && parsed.meta.decimal.is_none()
                    && !parsed.meta.mssql_money
                    && parsed.meta.spatial.is_none() =>
            {
                Ok(())
            }
            _ => Err(syn::Error::new(
                span,
                format!(
                    "{kind_name} source `{from}` must be a persisted scalar field read as stored, so the join binds the stored value: no skip_db, read transform, json, date, boolean-field, decimal or spatial mapping"
                ),
            )),
        }
    };
    if !hidden.is_empty() {
        for column in source_columns {
            check_stored_source(column, first_span, option_name)?;
        }
    }
    for key in server_only_decls {
        check_stored_source(&key.from, key.span, "server_only_key")?;
    }
    for key in internal_decls {
        check_stored_source(&key.from, key.span, "internal_key")?;
    }
    let refuse = |message: String| Err(syn::Error::new(first_span, message));
    if mask
        .iter()
        .all(|kind| *kind == RelationKeyDisclosure::ServerOnly)
    {
        return refuse(
            "a server_only_key relation needs at least one public, GraphQL-readable key pair; server-only keys only narrow a complete-tuple join".to_owned(),
        );
    }
    // `internal_key`-only relations reach their own `emit_fk` refusal below.
    let has_server_only_decls = !server_only_decls.is_empty();
    if has_server_only_decls
        && !metadata.relation_multiple
        && metadata.relation_emit_foreign_key != Some(false)
    {
        return refuse(
            "to-one relations with server_only_key require `emit_fk = false`: a foreign key over a server-only key can reveal whether a target row exists".to_owned(),
        );
    }
    if has_server_only_decls
        && metadata.relation_multiple
        && metadata.relation_emit_foreign_key == Some(true)
    {
        return refuse(
            "relations with server_only_key cannot set `emit_fk = true`: a foreign key over a server-only key can reveal whether a target row exists".to_owned(),
        );
    }
    if metadata.relation_filter {
        let join_label = if internal_decls.is_empty() {
            "server-only"
        } else {
            "internal"
        };
        return refuse(format!(
            "{option_name} relations cannot declare `filter`: related-row filters would evaluate the {join_label} join from the parent's WhereInput"
        ));
    }
    if metadata.relation_order_aggregate.is_some() {
        let join_label = if internal_decls.is_empty() {
            "server-only"
        } else {
            "internal"
        };
        return refuse(format!(
            "{option_name} relations cannot declare `order_aggregate`: parent ordering would evaluate the {join_label} join"
        ));
    }
    if metadata.search_relation.is_some() {
        return refuse(format!(
            "{option_name} relations cannot declare graphql_orm(search_relation(...)): search documents are maintained outside request authorization"
        ));
    }
    if hidden.is_empty()
        && metadata
            .relation_propagate_change
            .as_deref()
            .is_some_and(|value| value != "none")
    {
        return refuse(format!(
            "{option_name} relations cannot propagate Changed events; generated propagation authorizes public subscribable keys only"
        ));
    }
    if metadata.relation_nested_create {
        return refuse(format!(
            "{option_name} relations cannot declare `nested_create`: nested creates bind keys from client input rather than server-side internal keys"
        ));
    }
    let emits_foreign_key = metadata
        .relation_emit_foreign_key
        .unwrap_or(!metadata.relation_multiple);
    if !internal_decls.is_empty() && emits_foreign_key {
        return Err(syn::Error::new(
            internal_decls[0].span,
            "internal_key relations require `emit_fk = false`: a database foreign key over an internal key lets write success or failure reveal whether matching rows exist",
        ));
    }
    Ok(mask)
}

/// The physical columns this entity certifies for server-only and internal
/// relation keys.
///
/// Eligibility belongs to the normalized physical column, not to one Rust
/// field: every field mapping the column is checked together, and the
/// effective primary key (the implicit `id` included) is excluded from
/// `server_only` and `internal_unreadable`. When the GraphQL object is not
/// generated by this derive, every mapping of a hidden column must also skip
/// its object getter.
pub(crate) fn relation_certified_columns(
    backend: BackendKind,
    table: &str,
    fields: &[ParsedField],
    require_object_skip: bool,
) -> RelationCertifiedColumns {
    let empty = RelationCertifiedColumns {
        server_only: Vec::new(),
        internal_unreadable: Vec::new(),
        internal_join: Vec::new(),
    };
    let persisted = || {
        fields
            .iter()
            .filter(|parsed| !parsed.meta.is_relation && !parsed.meta.skip_db)
    };
    // Resolve every mapping as the generated SQL does: quoting removed and
    // bare PostgreSQL names case-folded (qualified db_column names are
    // refused at compile time), so an alias that reaches the same column
    // through other spelling is found.
    let physical = |parsed: &ParsedField| {
        let rust_name = parsed
            .field
            .ident
            .as_ref()
            .expect("named struct field")
            .to_string();
        relation_column_identity(
            backend,
            parsed.meta.db_column.as_deref().unwrap_or(&rust_name),
            true,
        )
    };
    let same = |left: &str, right: &str| {
        if backend == BackendKind::Postgres {
            left == right
        } else {
            left.eq_ignore_ascii_case(right)
        }
    };
    let mut primary_keys = persisted()
        .filter(|parsed| parsed.meta.is_primary_key)
        .map(physical)
        .collect::<Vec<_>>();
    if primary_keys.is_empty() {
        primary_keys.push(relation_column_identity(
            backend,
            &implicit_id_db_column(fields).unwrap_or_else(|| "id".to_string()),
            true,
        ));
    }
    // Fail closed where names cannot be told apart reliably, or could meet
    // the by-match loader's own aliases: PostgreSQL truncates identifiers
    // past 63 bytes, catalogue collations decide non-ASCII equality, and
    // generated statements reserve the `__gom_` prefix.
    let reserved = |name: &str| {
        name.get(..6)
            .is_some_and(|prefix| prefix.eq_ignore_ascii_case("__gom_"))
    };
    let table_name = relation_column_identity(backend, table, true);
    if !table_name.is_ascii()
        || table_name.len() > 63
        || reserved(&table_name)
        || persisted()
            .map(physical)
            .any(|column| !column.is_ascii() || column.len() > 63 || reserved(&column))
    {
        return empty;
    }
    let mut server_only: Vec<String> = Vec::new();
    let mut internal_unreadable: Vec<String> = Vec::new();
    let mut internal_join: Vec<String> = Vec::new();
    for candidate in persisted() {
        let column = physical(candidate);
        if internal_join.iter().any(|known| same(known, &column)) {
            continue;
        }
        internal_join.push(column.clone());
        if primary_keys.iter().any(|key| same(key, &column)) {
            continue;
        }
        let is_server_only = persisted()
            .filter(|parsed| same(&physical(parsed), &column))
            .all(|parsed| {
                parsed.meta.is_private
                    && parsed.meta.graphql_server_only()
                    && (!require_object_skip || parsed.meta.graphql_object_skip)
            });
        if is_server_only {
            server_only.push(column.clone());
        }
        let is_internal_unreadable = persisted()
            .filter(|parsed| same(&physical(parsed), &column))
            .all(|parsed| {
                !parsed.meta.orm_readable()
                    && !parsed.meta.is_primary_key
                    && !parsed.meta.is_version
                    && parsed.meta.search.is_none()
                    && !parsed.meta.allow_search_document
                    && parsed.meta.search_json.is_empty()
                    && (!require_object_skip || parsed.meta.graphql_object_skip)
            });
        if is_internal_unreadable {
            internal_unreadable.push(column);
        }
    }
    RelationCertifiedColumns {
        server_only,
        internal_unreadable,
        internal_join,
    }
}

/// Refuse generated relation reads that disclose statically unreadable keys.
/// Validate local and self-target columns available in this derive's input AST.
/// `disclosures` classifies each key pair as public, `server_only_key`, or
/// `internal_key(side = ...)`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn validate_graphql_relation_keys(
    backend: BackendKind,
    entity: &syn::Ident,
    field: &Field,
    metadata: &FieldMetadata,
    fields: &[ParsedField],
    source_columns: &[String],
    target_columns: &[String],
    disclosures: &[RelationKeyDisclosure],
    certified: &RelationCertifiedColumns,
) -> syn::Result<()> {
    let propagates_up = metadata.relation_propagate_change.as_deref() == Some("up");
    if !metadata.graphql_readable() && !propagates_up {
        return Ok(());
    }
    let same = |left: &str, right: &str| {
        if backend == BackendKind::Postgres {
            left == right
        } else {
            left.eq_ignore_ascii_case(right)
        }
    };
    if !metadata.relation_hidden_source_keys.is_empty() {
        let mut seen = Vec::<String>::new();
        for target in target_columns {
            let name = relation_column_identity(backend, target, true);
            if seen.iter().any(|v| same(v, &name)) {
                return Err(syn::Error::new_spanned(
                    field,
                    "hidden_source_key requires distinct target columns",
                ));
            }
            seen.push(name);
        }
        let physical = |f: &ParsedField| {
            let rust = f.field.ident.as_ref().unwrap().to_string();
            relation_column_identity(backend, f.meta.db_column.as_deref().unwrap_or(&rust), true)
        };
        for (index, source) in source_columns.iter().enumerate() {
            let parsed = fields
                .iter()
                .find(|f| f.field.ident.as_ref().is_some_and(|id| id == source))
                .ok_or_else(|| {
                    syn::Error::new_spanned(field, "unknown hidden_source_key source")
                })?;
            let name = physical(parsed);
            let meta = &parsed.meta;
            if source_columns[..index].contains(source)
                || fields
                    .iter()
                    .filter(|f| !f.meta.is_relation && !f.meta.skip_db && same(&physical(f), &name))
                    .count()
                    != 1
                || !certified.internal_join.iter().any(|v| same(v, &name))
                || exact_key_kind(parsed) == 0
            {
                return Err(syn::Error::new_spanned(
                    field,
                    "hidden_source_key requires unique, identifier-safe, exact stored source columns",
                ));
            }
            if disclosures[index] == RelationKeyDisclosure::HiddenSource {
                use super::metadata::PredicateExposure;
                if !certified.internal_unreadable.iter().any(|v| same(v, &name))
                    || meta.read
                    || !meta.graphql_object_skip
                    || !meta.skip_input
                    || meta.input_only
                    || meta.subscribe
                    || meta.subscription_filterable
                    || meta.filter_exposure() == PredicateExposure::Public
                    || meta.order_exposure() == PredicateExposure::Public
                    || meta.sort_normalizer.is_some()
                {
                    return Err(syn::Error::new_spanned(
                        field,
                        "hidden_source_key source must be skipped with read = false, subscribe = false and no public input, filter, order, version, primary key or search exposure",
                    ));
                }
            } else if !meta.subscribe || meta.graphql_skip || meta.subscription_custom_resolver {
                return Err(syn::Error::new_spanned(
                    field,
                    "unmarked propagation sources must be readable and subscribable",
                ));
            }
        }
    }
    let public_sources = source_columns
        .iter()
        .zip(disclosures)
        .filter(|(_, disclosure)| {
            matches!(
                disclosure,
                RelationKeyDisclosure::Public
                    | RelationKeyDisclosure::Internal(InternalKeySide::Target)
            )
        })
        .map(|(column, _)| column.clone())
        .collect::<Vec<_>>();
    let public_targets = target_columns
        .iter()
        .zip(disclosures)
        .filter(|(_, disclosure)| {
            matches!(
                disclosure,
                RelationKeyDisclosure::Public | RelationKeyDisclosure::HiddenSource
            )
        })
        .map(|(column, _)| column.clone())
        .collect::<Vec<_>>();
    let check = |columns: &[String], side: &str, physical: bool| -> syn::Result<()> {
        for column in columns {
            let target_name = physical.then(|| relation_column_identity(backend, column, true));
            let mut matched = false;
            for key in fields.iter().filter(|parsed| {
                if physical && (parsed.meta.is_relation || parsed.meta.skip_db) {
                    return false;
                }
                parsed.field.ident.as_ref().is_some_and(|name| {
                    if let Some(target_name) = &target_name {
                        let rust_name = name.to_string();
                        let physical_name = parsed.meta.db_column.as_deref().unwrap_or(&rust_name);
                        let physical_name = relation_column_identity(backend, physical_name, false);
                        same(&physical_name, target_name)
                    } else {
                        name == column
                    }
                })
            }) {
                matched = true;
                if !key.meta.graphql_readable() {
                    let message = if metadata.graphql_readable() {
                        format!(
                            "readable relation uses unreadable {side} `{column}`; make the relation unreadable too with #[graphql_orm(read = false)], or {READABLE_COLUMN_HELP}"
                        )
                    } else {
                        format!(
                            "propagate_change relation uses unreadable {side} `{column}`; {READABLE_COLUMN_HELP}"
                        )
                    };
                    return Err(syn::Error::new_spanned(field, message));
                }
            }
            if physical && !matched {
                return Err(syn::Error::new_spanned(
                    field,
                    format!(
                        "cannot resolve {side} `{column}` to a declared database column; use its physical column name with matching SQL quoting"
                    ),
                ));
            }
        }
        Ok(())
    };
    check(&public_sources, "local key", false)?;
    for (column, _) in source_columns
        .iter()
        .zip(disclosures)
        .filter(|(_, disclosure)| {
            matches!(
                disclosure,
                RelationKeyDisclosure::Internal(InternalKeySide::Source | InternalKeySide::Both)
            )
        })
    {
        let physical_col = fields
            .iter()
            .find(|parsed| {
                parsed
                    .field
                    .ident
                    .as_ref()
                    .is_some_and(|name| name == column)
            })
            .map(|parsed| {
                let rust_name = parsed
                    .field
                    .ident
                    .as_ref()
                    .expect("named struct field")
                    .to_string();
                relation_column_identity(
                    backend,
                    parsed.meta.db_column.as_deref().unwrap_or(&rust_name),
                    true,
                )
            });
        let eligible = physical_col.as_deref().is_some_and(|physical_col| {
            certified
                .internal_unreadable
                .iter()
                .any(|known| same(known, physical_col))
        });
        if !eligible {
            return Err(syn::Error::new_spanned(
                field,
                format!(
                    "internal_key source `{column}` must stay off public projections and primary keys; every field mapping its physical column must be statically unreadable (#[graphql_orm(private)], #[graphql_orm(read = false)] or #[input_only]) and #[graphql(skip)] when the derive does not generate its object, without version or search exposure; an entity certifies no column when its table or any column name is non-ASCII, longer than 63 bytes or starts with `__gom_`"
                ),
            ));
        }
    }
    if let Some(condition) = &metadata.relation_source_condition {
        check(
            std::slice::from_ref(&condition.member),
            "source condition column",
            false,
        )?;
    }
    if metadata
        .relation_target
        .as_deref()
        .is_some_and(|target| entity == target || target == "Self")
    {
        check(&public_targets, "self-target key", true)?;
        if let Some(condition) = &metadata.relation_target_condition {
            check(
                std::slice::from_ref(&condition.member),
                "self-target condition column",
                true,
            )?;
        }
        for (column, disclosure) in target_columns
            .iter()
            .zip(disclosures)
            .filter(|(_, disclosure)| disclosure.is_non_public())
        {
            let target_name = relation_column_identity(backend, column, true);
            let declared = fields.iter().any(|parsed| {
                !parsed.meta.is_relation
                    && !parsed.meta.skip_db
                    && parsed.field.ident.as_ref().is_some_and(|name| {
                        let rust_name = name.to_string();
                        same(
                            &relation_column_identity(
                                backend,
                                parsed.meta.db_column.as_deref().unwrap_or(&rust_name),
                                true,
                            ),
                            &target_name,
                        )
                    })
            });
            if !declared {
                return Err(syn::Error::new_spanned(
                    field,
                    format!(
                        "cannot resolve self-target key `{column}` to a declared database column; use its physical column name with matching SQL quoting"
                    ),
                ));
            }
            match disclosure {
                RelationKeyDisclosure::ServerOnly => {
                    if !certified
                        .server_only
                        .iter()
                        .any(|known| same(known, &target_name))
                    {
                        return Err(syn::Error::new_spanned(
                            field,
                            format!(
                                "server_only_key target `{column}` must have no GraphQL surface; every field mapping the column must be #[graphql_orm(private)] and #[graphql(skip)] without filter, order, subscribe, input or primary-key exposure"
                            ),
                        ));
                    }
                }
                RelationKeyDisclosure::Internal(
                    InternalKeySide::Target | InternalKeySide::Both,
                ) => {
                    if !certified
                        .internal_unreadable
                        .iter()
                        .any(|known| same(known, &target_name))
                    {
                        return Err(syn::Error::new_spanned(
                            field,
                            format!(
                                "internal_key target `{column}` must stay off public projections and primary keys; every field mapping the column must be statically unreadable (#[graphql_orm(private)], #[graphql_orm(read = false)] or #[input_only]) and #[graphql(skip)] when the derive does not generate its object, without version or search exposure; an entity certifies no column when its table or any column name is non-ASCII, longer than 63 bytes or starts with `__gom_`"
                            ),
                        ));
                    }
                }
                RelationKeyDisclosure::Internal(InternalKeySide::Source) => {
                    if !certified
                        .internal_join
                        .iter()
                        .any(|known| same(known, &target_name))
                    {
                        return Err(syn::Error::new_spanned(
                            field,
                            format!(
                                "internal_key target `{column}` is not certified for server-side joins; a target certifies no column when its table or any column name is non-ASCII, longer than 63 bytes or starts with `__gom_`"
                            ),
                        ));
                    }
                }
                RelationKeyDisclosure::Public | RelationKeyDisclosure::HiddenSource => {}
            }
        }
    }
    Ok(())
}

/// Emit independent, cross-crate proofs for every physical target column read
/// by a public relation. Missing metadata and unknown columns fail closed.
pub(crate) fn graphql_relation_target_checks(
    backend: BackendKind,
    entity: &syn::Ident,
    field: &Field,
    metadata: &FieldMetadata,
    fields: &[ParsedField],
    target_columns: &[String],
    disclosures: &[RelationKeyDisclosure],
) -> syn::Result<proc_macro2::TokenStream> {
    let propagates_up = metadata.relation_propagate_change.as_deref() == Some("up");
    if !metadata.graphql_readable() && !propagates_up {
        return Ok(quote! {});
    }
    let target_name = metadata.relation_target.as_deref().unwrap_or("Unknown");
    let entity_name = entity.to_string();
    let target: syn::Type = syn::parse_str(if target_name == "Self" {
        &entity_name
    } else {
        target_name
    })
    .map_err(|error| {
        syn::Error::new(
            metadata
                .relation_target_span
                .unwrap_or_else(|| field.span()),
            format!("relation target must be a valid Rust type: {error}"),
        )
    })?;
    let relation = field
        .ident
        .as_ref()
        .ok_or_else(|| syn::Error::new_spanned(field, "relation requires a named field"))?
        .to_string();
    let case_sensitive = backend == BackendKind::Postgres;
    let mut propagation_checks = Vec::new();
    if !metadata.relation_hidden_source_keys.is_empty() {
        propagation_checks.push(quote! {
            const _: () = ::std::assert!(
                <#entity as ::graphql_orm::graphql::orm::GeneratedRelationReadability>::PROPAGATION_IDENTITY,
                "hidden_source_key requires readable, subscribable, exact stored source primary keys");
            const _: () = ::std::assert!(
                <#target as ::graphql_orm::graphql::orm::GeneratedRelationReadability>::PROPAGATION_IDENTITY,
                "hidden_source_key requires readable, subscribable, exact stored target primary keys");
        });
        let sources = metadata
            .relation_from_fields
            .as_deref()
            .unwrap_or(metadata.relation_from.as_slice());
        let source_condition = metadata
            .relation_source_condition
            .as_ref()
            .map(|c| &c.member);
        for (index, source) in sources.iter().chain(source_condition).enumerate() {
            let parsed = fields
                .iter()
                .find(|f| f.field.ident.as_ref().is_some_and(|id| id == source))
                .ok_or_else(|| syn::Error::new_spanned(field, "unknown propagation source"))?;
            let name = relation_column_identity(
                backend,
                parsed.meta.db_column.as_deref().unwrap_or(source),
                true,
            );
            if index == sources.len() && parsed.meta.transform_read.is_some() {
                return Err(syn::Error::new_spanned(
                    &parsed.field,
                    "hidden_source_key requires an untransformed source_condition field",
                ));
            }
            if disclosures.get(index) != Some(&RelationKeyDisclosure::HiddenSource) {
                propagation_checks.push(quote! {
                    const _: () = ::std::assert!(::graphql_orm::graphql::orm::generated_propagation_column(
                        <#entity as ::graphql_orm::graphql::orm::GeneratedRelationReadability>::PROPAGATION_COLUMNS,
                        #name, #case_sensitive, ::std::option::Option::None), "hidden_source_key requires readable, subscribable public source fields");
                });
            }
            if let Some(target_column) = target_columns.get(index) {
                let target_name = relation_column_identity(backend, target_column, true);
                let kind = exact_key_kind(parsed);
                propagation_checks.push(quote! {
                    const _: () = ::std::assert!(::graphql_orm::graphql::orm::generated_propagation_column(
                        <#target as ::graphql_orm::graphql::orm::GeneratedRelationReadability>::PROPAGATION_COLUMNS,
                        #target_name, #case_sensitive, ::std::option::Option::Some(#kind)), "hidden_source_key requires unique, readable and subscribable target columns of matching exact stored types");
                });
            }
        }
        if let Some(condition) = &metadata.relation_target_condition {
            let name = relation_column_identity(backend, &condition.member, true);
            propagation_checks.push(quote!{
                const _: () = ::std::assert!(::graphql_orm::graphql::orm::generated_propagation_column(
                    <#target as ::graphql_orm::graphql::orm::GeneratedRelationReadability>::PROPAGATION_COLUMNS,
                    #name, #case_sensitive, ::std::option::Option::None), "hidden_source_key requires a unique, readable and subscribable target condition");
            });
        }
    }
    let non_public_assertions = target_columns
        .iter()
        .zip(disclosures)
        .filter(|(_, disclosure)| disclosure.is_non_public())
        .map(|(column, disclosure)| {
            let identity = relation_column_identity(backend, column, true);
            match disclosure {
                RelationKeyDisclosure::ServerOnly => {
                    let message = format!(
                        "relation `{entity}.{relation}` declares server_only_key target `{target_name}.{column}`, which is not a server-only column; every target field mapping it must be #[graphql_orm(private)] with no filter, order, subscribe or input exposure, and #[graphql(skip)] when the target derive does not generate its object; it cannot be a primary-key column, and the target metadata must declare it; a target certifies no column when its table or any column name is non-ASCII, longer than 63 bytes or starts with `__gom_`"
                    );
                    quote! {
                        const _: () = assert!(
                            ::graphql_orm::graphql::orm::generated_relation_column_is_server_only(
                                <#target as ::graphql_orm::graphql::orm::GeneratedRelationReadability>::SERVER_ONLY_COLUMNS,
                                #identity,
                                #case_sensitive,
                            ),
                            concat!(#message),
                        );
                    }
                }
                RelationKeyDisclosure::Internal(InternalKeySide::Target | InternalKeySide::Both) => {
                    let message = format!(
                        "relation `{entity}.{relation}` declares internal_key target `{target_name}.{column}`, which is not an internal unreadable column; every target field mapping it must be statically unreadable (#[graphql_orm(private)], #[graphql_orm(read = false)] or #[input_only]) with #[graphql(skip)] when the target derive does not generate its object, and without primary-key, version or search exposure; a target certifies no column when its table or any column name is non-ASCII, longer than 63 bytes or starts with `__gom_`"
                    );
                    quote! {
                        const _: () = assert!(
                            ::graphql_orm::graphql::orm::generated_relation_column_is_internal_unreadable(
                                <#target as ::graphql_orm::graphql::orm::GeneratedRelationReadability>::INTERNAL_UNREADABLE_COLUMNS,
                                #identity,
                                #case_sensitive,
                            ),
                            concat!(#message),
                        );
                    }
                }
                RelationKeyDisclosure::Internal(InternalKeySide::Source) | RelationKeyDisclosure::HiddenSource => {
                    let message = format!(
                        "relation `{entity}.{relation}` declares internal_key(side = \"source\") target `{target_name}.{column}`, which is not a certified persisted column on `{target_name}`; target metadata must declare the physical column, and a target certifies no column when its table or any column name is non-ASCII, longer than 63 bytes or starts with `__gom_`"
                    );
                    quote! {
                        const _: () = assert!(
                            ::graphql_orm::graphql::orm::generated_relation_column_is_internal_join_target(
                                <#target as ::graphql_orm::graphql::orm::GeneratedRelationReadability>::INTERNAL_JOIN_COLUMNS,
                                #identity,
                                #case_sensitive,
                            ),
                            concat!(#message),
                        );
                    }
                }
                RelationKeyDisclosure::Public => quote! {},
            }
        })
        .collect::<Vec<_>>();
    let columns = target_columns
        .iter()
        .zip(disclosures)
        .filter(|(_, disclosure)| {
            matches!(
                disclosure,
                RelationKeyDisclosure::Public | RelationKeyDisclosure::HiddenSource
            )
        })
        .map(|(column, _)| (column, "key"))
        .chain(
            metadata
                .relation_target_condition
                .iter()
                .map(|condition| (&condition.member, "condition")),
        );
    let assertions = columns.map(|(column, role)| {
        let identity = relation_column_identity(backend, column, true);
        let message = if metadata.graphql_readable() {
            format!(
                "readable relation `{entity}.{relation}` uses unreadable or unresolved target {role} `{target_name}.{column}`; make the relation unreadable too with #[graphql_orm(read = false)], or declare the physical target column and {READABLE_COLUMN_HELP}"
            )
        } else {
            format!(
                "propagate_change relation `{entity}.{relation}` uses unreadable or unresolved target {role} `{target_name}.{column}`; declare the physical target column and {READABLE_COLUMN_HELP}"
            )
        };
        quote! {
            const _: () = assert!(
                ::graphql_orm::graphql::orm::generated_relation_column_is_readable(
                    <#target as ::graphql_orm::graphql::orm::GeneratedRelationReadability>::COLUMNS,
                    #identity,
                    #case_sensitive,
                ),
                concat!(#message),
            );
        }
    });
    Ok(quote! { #(#assertions)* #(#non_public_assertions)* #(#propagation_checks)* })
}

/// Whether any `#[graphql(...)]` attribute declares `complex`, wherever it
/// appears among the attribute's other options. Malformed `graphql` metadata is
/// an error rather than a silent "not complex".
pub(crate) fn has_graphql_complex(attrs: &[syn::Attribute]) -> syn::Result<bool> {
    let mut complex = false;
    for attr in attrs.iter().filter(|attr| attr.path().is_ident("graphql")) {
        attr.parse_nested_meta(|option| {
            if option.path.is_ident("complex") && !option.input.peek(syn::Token![=]) {
                complex = true;
            }
            skip_foreign_option(&option)
        })?;
    }
    Ok(complex)
}

/// Consume the value of an option this crate does not read from an attribute
/// that another crate owns (async-graphql, serde): `key = expression` or
/// `key(...)`. Leaving it unconsumed would stop `parse_nested_meta` before the
/// options that follow, so their order would decide whether they are seen.
pub(crate) fn skip_foreign_option(option: &syn::meta::ParseNestedMeta<'_>) -> syn::Result<()> {
    if option.input.peek(syn::Token![=]) {
        let _: syn::Expr = option.value()?.parse()?;
    } else if option.input.peek(syn::token::Paren) {
        let content;
        syn::parenthesized!(content in option.input);
        let _: proc_macro2::TokenStream = content.parse()?;
    }
    Ok(())
}
