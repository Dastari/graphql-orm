//! Federation SDL that agrees with a catalogue's scope matching (#207).
//!
//! Generated root fields carry their fixed scope requirements as Federation
//! `@requiresScopes` (`@federation__requiresScopes` on subscriptions). A
//! Federation router enforces those directives by comparing scope strings
//! itself, so under host scope matching it would refuse callers the host
//! admits. [`federation_sdl_with_scope_matching`] therefore replaces them on
//! every host-matched root field with `@federation__authenticated`: the router
//! still refuses an unauthenticated caller, and the serving host decides the
//! scopes.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::ops::Range;

use async_graphql::parser::{
    Pos, Positioned, parse_schema,
    types::{ConstDirective, FieldDefinition, ServiceDocument, TypeKind, TypeSystemDefinition},
};

use crate::graphql::orm::{GraphqlOperationCatalog, GraphqlOperationKind};

/// The authentication directive added to a host-matched root field.
const AUTHENTICATED: &str = "federation__authenticated";

/// Its definition, as async-graphql exports it.
const AUTHENTICATED_DEFINITION: &str =
    "directive @federation__authenticated on FIELD_DEFINITION | OBJECT | INTERFACE | ENUM";

/// Why [`federation_sdl_with_scope_matching`] refused to export an SDL.
///
/// The SDL is never returned partially rewritten: a refusal means it must not
/// be published for a host-matched catalogue.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FederationSdlError {
    reason: String,
}

impl FederationSdlError {
    fn new(reason: impl Into<String>) -> Self {
        Self {
            reason: reason.into(),
        }
    }

    /// Returns the reason.
    pub fn reason(&self) -> &str {
        &self.reason
    }
}

impl fmt::Display for FederationSdlError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "federation SDL cannot be exported for host scope matching: {}",
            self.reason
        )
    }
}

impl std::error::Error for FederationSdlError {}

/// Returns `federation_sdl` as it must be published for `catalog`'s scope
/// matching.
///
/// For an exact catalogue, and for one without a host-matched operation, the
/// SDL is returned unchanged. Under
/// [`GraphqlScopeMatchingMode::HostCustom`](crate::graphql::orm::GraphqlScopeMatchingMode::HostCustom),
/// every exposed root field whose catalogue operation is host-matched
/// ([`GraphqlResolverOperationDescriptor::scope_matching`](crate::graphql::orm::GraphqlResolverOperationDescriptor::scope_matching))
/// loses its `@requiresScopes` and `@federation__requiresScopes` directives
/// and carries `@federation__authenticated` instead. Its protocol descriptor
/// already describes the requirement as subgraph-owned policy, so:
///
/// - a router, `graphql-orm-router` or any Federation v2 router, still
///   refuses an unauthenticated caller of the field before any subgraph
///   request;
/// - an authenticated caller reaches the subgraph, where the host matcher
///   decides the declared scopes, and the generated guards refuse a caller
///   it does not admit.
///
/// Without this export a router keeps enforcing the generated
/// `@requiresScopes` with its own (exact by default) matching, and refuses
/// callers that only the host matcher admits. That fails closed but makes
/// host-matched operations unreachable through the router.
///
/// Only root fields that the catalogue describes are changed. Fields of
/// object types, entity types and handwritten roots keep their directives:
/// a router keeps matching those exactly. For several root sets, apply each
/// catalogue in turn to the same SDL.
///
/// ```no_run
/// # use graphql_orm::graphql::federation::federation_sdl_with_scope_matching;
/// # fn export(
/// #     schema_sdl: String,
/// #     db: &graphql_orm::db::Database,
/// #     catalog: &graphql_orm::graphql::orm::GraphqlOperationCatalog,
/// # ) -> Result<String, Box<dyn std::error::Error>> {
/// // schema_sdl = schema.sdl_with_options(SDLExportOptions::new().federation())
/// let catalog = catalog.clone().with_scope_matching(db.scope_matching_mode());
/// let published = federation_sdl_with_scope_matching(&schema_sdl, &catalog)?;
/// # Ok(published) }
/// ```
///
/// # Errors
///
/// Returns an error when the SDL does not parse, or when a host-matched root
/// field cannot be rewritten exactly; the SDL must then not be published.
pub fn federation_sdl_with_scope_matching(
    federation_sdl: &str,
    catalog: &GraphqlOperationCatalog,
) -> Result<String, FederationSdlError> {
    let host_matched = host_matched_roots(catalog);
    if host_matched.is_empty() {
        return Ok(federation_sdl.to_owned());
    }
    let document = parse(federation_sdl)?;
    let lines = LineIndex::new(federation_sdl);
    let roots = root_type_names(&document);
    let mut edits = Vec::<(Range<usize>, &'static str)>::new();
    let mut adds_authenticated = false;
    for (field, _) in host_matched_fields(&document, &roots, &host_matched) {
        let directives = &field.node.directives;
        let authenticated = directives
            .iter()
            .any(|directive| is_authenticated(&directive.node));
        let scoped = directives
            .iter()
            .filter(|directive| is_requires_scopes(&directive.node))
            .collect::<Vec<_>>();
        for (index, directive) in scoped.iter().enumerate() {
            let span = directive_span(federation_sdl, &lines, directive.pos)?;
            if index == 0 && !authenticated {
                edits.push((span, "@federation__authenticated"));
                adds_authenticated = true;
            } else {
                edits.push((with_leading_space(federation_sdl, span), ""));
            }
        }
        if scoped.is_empty() && !authenticated {
            let end = field_end(federation_sdl, &lines, &field.node)?;
            edits.push((end..end, " @federation__authenticated"));
            adds_authenticated = true;
        }
    }
    edits.sort_by_key(|(span, _)| std::cmp::Reverse(span.start));
    let mut published = federation_sdl.to_owned();
    for (span, replacement) in edits {
        published.replace_range(span, replacement);
    }
    if adds_authenticated && !defines_directive(&document, AUTHENTICATED) {
        if !published.ends_with('\n') {
            published.push('\n');
        }
        published.push_str(AUTHENTICATED_DEFINITION);
        published.push('\n');
    }
    verify(&published, &host_matched)?;
    Ok(published)
}

type RootField<'a> = (GraphqlOperationKind, &'a str);

fn host_matched_roots(catalog: &GraphqlOperationCatalog) -> BTreeSet<RootField<'static>> {
    catalog
        .exposed_operations()
        .filter(|operation| !operation.scope_matching().is_exact())
        .map(|operation| (operation.kind(), operation.field_name()))
        .collect()
}

fn parse(sdl: &str) -> Result<ServiceDocument, FederationSdlError> {
    parse_schema(sdl)
        .map_err(|error| FederationSdlError::new(format!("SDL does not parse: {error}")))
}

/// Root type names: the schema definition's, else the Federation defaults.
fn root_type_names(document: &ServiceDocument) -> BTreeMap<String, GraphqlOperationKind> {
    let mut names = [
        (GraphqlOperationKind::Query, "Query".to_owned()),
        (GraphqlOperationKind::Mutation, "Mutation".to_owned()),
        (
            GraphqlOperationKind::Subscription,
            "Subscription".to_owned(),
        ),
    ];
    for definition in &document.definitions {
        let TypeSystemDefinition::Schema(schema) = definition else {
            continue;
        };
        for (kind, root) in [
            (GraphqlOperationKind::Query, &schema.node.query),
            (GraphqlOperationKind::Mutation, &schema.node.mutation),
            (
                GraphqlOperationKind::Subscription,
                &schema.node.subscription,
            ),
        ] {
            if let Some(root) = root {
                for (named, name) in &mut names {
                    if *named == kind {
                        *name = root.node.to_string();
                    }
                }
            }
        }
    }
    names.into_iter().map(|(kind, name)| (name, kind)).collect()
}

/// Every host-matched root field definition, including those of `extend type`.
fn host_matched_fields<'d>(
    document: &'d ServiceDocument,
    roots: &BTreeMap<String, GraphqlOperationKind>,
    host_matched: &BTreeSet<RootField<'_>>,
) -> Vec<(&'d Positioned<FieldDefinition>, GraphqlOperationKind)> {
    let mut fields = Vec::new();
    for definition in &document.definitions {
        let TypeSystemDefinition::Type(definition) = definition else {
            continue;
        };
        let Some(kind) = roots.get(definition.node.name.node.as_str()) else {
            continue;
        };
        let TypeKind::Object(object) = &definition.node.kind else {
            continue;
        };
        for field in &object.fields {
            if host_matched.contains(&(*kind, field.node.name.node.as_str())) {
                fields.push((field, *kind));
            }
        }
    }
    fields
}

fn is_authenticated(directive: &ConstDirective) -> bool {
    matches!(
        directive.name.node.as_str(),
        "authenticated" | AUTHENTICATED
    )
}

fn is_requires_scopes(directive: &ConstDirective) -> bool {
    matches!(
        directive.name.node.as_str(),
        "requiresScopes" | "federation__requiresScopes"
    )
}

fn defines_directive(document: &ServiceDocument, name: &str) -> bool {
    document.definitions.iter().any(|definition| {
        matches!(definition, TypeSystemDefinition::Directive(directive)
            if directive.node.name.node.as_str() == name)
    })
}

/// The rewritten SDL must parse, and no host-matched root field may keep a
/// scope directive or lack authentication.
fn verify(sdl: &str, host_matched: &BTreeSet<RootField<'_>>) -> Result<(), FederationSdlError> {
    let document = parse(sdl)?;
    let roots = root_type_names(&document);
    for (field, kind) in host_matched_fields(&document, &roots, host_matched) {
        let directives = &field.node.directives;
        if directives
            .iter()
            .any(|directive| is_requires_scopes(&directive.node))
            || !directives
                .iter()
                .any(|directive| is_authenticated(&directive.node))
        {
            return Err(FederationSdlError::new(format!(
                "{kind:?} field `{}` could not be rewritten",
                field.node.name.node
            )));
        }
    }
    Ok(())
}

/// Byte offsets of each line start, for the parser's one-based positions.
struct LineIndex {
    starts: Vec<usize>,
}

impl LineIndex {
    fn new(sdl: &str) -> Self {
        let mut starts = vec![0];
        starts.extend(
            sdl.bytes()
                .enumerate()
                .filter(|(_, byte)| *byte == b'\n')
                .map(|(index, _)| index + 1),
        );
        Self { starts }
    }

    /// The byte offset of `pos`, whose column counts characters.
    fn offset(&self, sdl: &str, pos: Pos) -> Result<usize, FederationSdlError> {
        let unmapped = || FederationSdlError::new(format!("position {pos} is outside the SDL"));
        let start = *self
            .starts
            .get(pos.line.checked_sub(1).ok_or_else(unmapped)?)
            .ok_or_else(unmapped)?;
        let line = sdl[start..].split('\n').next().unwrap_or_default();
        if line.contains('\r') {
            return Err(FederationSdlError::new(
                "carriage returns are not supported in a rewritten line",
            ));
        }
        line.char_indices()
            .map(|(offset, _)| offset)
            .chain(std::iter::once(line.len()))
            .nth(pos.column.checked_sub(1).ok_or_else(unmapped)?)
            .map(|offset| start + offset)
            .ok_or_else(unmapped)
    }
}

/// The span of the directive starting at `pos`: `@`, its name and its
/// arguments.
fn directive_span(
    sdl: &str,
    lines: &LineIndex,
    pos: Pos,
) -> Result<Range<usize>, FederationSdlError> {
    let start = lines.offset(sdl, pos)?;
    let bytes = sdl.as_bytes();
    if bytes.get(start) != Some(&b'@') {
        return Err(FederationSdlError::new(format!(
            "no directive starts at {pos}"
        )));
    }
    let mut end = start + 1;
    while bytes
        .get(end)
        .is_some_and(|byte| byte.is_ascii_alphanumeric() || *byte == b'_')
    {
        end += 1;
    }
    let arguments = skip_ignored(bytes, end);
    if bytes.get(arguments) == Some(&b'(') {
        end = balanced_end(bytes, arguments)
            .ok_or_else(|| FederationSdlError::new(format!("unbalanced directive at {pos}")))?;
    }
    Ok(start..end)
}

/// Extends `span` over one preceding space, so a removal leaves none behind.
fn with_leading_space(sdl: &str, span: Range<usize>) -> Range<usize> {
    if span.start > 0 && sdl.as_bytes()[span.start - 1] == b' ' {
        span.start - 1..span.end
    } else {
        span
    }
}

/// The end of a field definition: its last directive, else its type.
fn field_end(
    sdl: &str,
    lines: &LineIndex,
    field: &FieldDefinition,
) -> Result<usize, FederationSdlError> {
    if let Some(last) = field.directives.last() {
        return Ok(directive_span(sdl, lines, last.pos)?.end);
    }
    let start = lines.offset(sdl, field.ty.pos)?;
    let ty = field.ty.node.to_string();
    if sdl[start..].starts_with(&ty) {
        Ok(start + ty.len())
    } else {
        Err(FederationSdlError::new(format!(
            "the type of field `{}` is not written as `{ty}`",
            field.name.node
        )))
    }
}

/// Skips GraphQL ignored tokens: whitespace, commas, the BOM and comments.
fn skip_ignored(bytes: &[u8], mut index: usize) -> usize {
    loop {
        match bytes.get(index) {
            Some(b' ' | b'\t' | b'\n' | b'\r' | b',') => index += 1,
            Some(0xEF) if bytes.get(index..index + 3) == Some(&[0xEF, 0xBB, 0xBF]) => index += 3,
            Some(b'#') => {
                while bytes.get(index).is_some_and(|byte| *byte != b'\n') {
                    index += 1;
                }
            }
            _ => return index,
        }
    }
}

/// The end of the parenthesised arguments opening at `open`, skipping
/// strings, block strings and comments.
fn balanced_end(bytes: &[u8], open: usize) -> Option<usize> {
    let mut depth = 0_usize;
    let mut index = open;
    while let Some(byte) = bytes.get(index) {
        match byte {
            b'"' if bytes.get(index..index + 3) == Some(b"\"\"\"") => {
                index += 3;
                loop {
                    match bytes.get(index)? {
                        b'\\' if bytes.get(index + 1..index + 4) == Some(b"\"\"\"") => index += 4,
                        b'"' if bytes.get(index..index + 3) == Some(b"\"\"\"") => {
                            index += 3;
                            break;
                        }
                        _ => index += 1,
                    }
                }
                continue;
            }
            b'"' => {
                index += 1;
                loop {
                    match bytes.get(index)? {
                        b'\\' => index += 2,
                        b'"' => {
                            index += 1;
                            break;
                        }
                        _ => index += 1,
                    }
                }
                continue;
            }
            b'#' => {
                while bytes.get(index).is_some_and(|byte| *byte != b'\n') {
                    index += 1;
                }
                continue;
            }
            b'(' => depth += 1,
            b')' => {
                depth = depth.checked_sub(1)?;
                if depth == 0 {
                    return Some(index + 1);
                }
            }
            _ => {}
        }
        index += 1;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::graphql::orm::{
        GeneratedGraphqlOperationCategory, GeneratedGraphqlOperationDescriptor,
        GraphqlAuthorizationRequirement, GraphqlAuthorizationScopeSet, GraphqlScopeMatchingMode,
    };

    fn catalog(mode: GraphqlScopeMatchingMode) -> GraphqlOperationCatalog {
        static GENERATED: std::sync::OnceLock<Box<[GeneratedGraphqlOperationDescriptor]>> =
            std::sync::OnceLock::new();
        let generated = GENERATED.get_or_init(|| {
            let descriptor = |kind, category, field_name, authorization| {
                GeneratedGraphqlOperationDescriptor::generated_with_authorization(
                    "example::Record",
                    "Record",
                    "records",
                    "sqlite",
                    kind,
                    category,
                    field_name,
                    Vec::new(),
                    "Option<Record>",
                    "Record",
                    "record-shape-v1",
                    authorization,
                )
            };
            let scoped = || GraphqlAuthorizationRequirement::AnyScopes {
                alternatives: vec![
                    GraphqlAuthorizationScopeSet::new(["org.read"]),
                    GraphqlAuthorizationScopeSet::new(["org.write", "org.a)b\"c"]),
                ],
            };
            vec![
                descriptor(
                    GraphqlOperationKind::Query,
                    GeneratedGraphqlOperationCategory::SingleRead,
                    "record",
                    scoped(),
                ),
                descriptor(
                    GraphqlOperationKind::Query,
                    GeneratedGraphqlOperationCategory::List,
                    "records",
                    scoped(),
                ),
                descriptor(
                    GraphqlOperationKind::Query,
                    GeneratedGraphqlOperationCategory::Search,
                    "templated",
                    GraphqlAuthorizationRequirement::AllScopes {
                        scopes: vec!["org.{id}.read".to_owned()],
                    },
                ),
                descriptor(
                    GraphqlOperationKind::Query,
                    GeneratedGraphqlOperationCategory::Aggregate,
                    "open",
                    GraphqlAuthorizationRequirement::Public,
                ),
                descriptor(
                    GraphqlOperationKind::Mutation,
                    GeneratedGraphqlOperationCategory::Create,
                    "createRecord",
                    GraphqlAuthorizationRequirement::AllScopes {
                        scopes: vec!["org.write".to_owned()],
                    },
                ),
                descriptor(
                    GraphqlOperationKind::Subscription,
                    GeneratedGraphqlOperationCategory::Subscription,
                    "recordChanged",
                    scoped(),
                ),
            ]
            .into_boxed_slice()
        });
        GraphqlOperationCatalog::compose([(generated.as_ref(), true, true)])
            .with_scope_matching(mode)
    }

    const SDL: &str = r#"type Query {
	record(id: String!): Record @requiresScopes(scopes: [["org.read"], ["org.write", "org.a)b\"c"]])
	records: [Record!]! @federation__authenticated @requiresScopes(scopes: [["org.read"], ["org.write", "org.a)b\"c"]])
	templated(id: String!): Record
	open: Int! @requiresScopes(scopes: [["kept.exactly"]])
	"""
	A handwritten root the catalogue does not describe.
	"""
	handwritten: Int! @requiresScopes(scopes: [["kept.exactly"]])
}

type Record @key(fields: "id") {
	id: String!
	secret: String @requiresScopes(scopes: [["kept.nested"]])
}

type Mutation {
	createRecord(input: String!): Record! @requiresScopes(scopes: [["org.write"]])
}

type Subscription {
	recordChanged: Record! @federation__requiresScopes(scopes: [["org.read"], ["org.write", "org.a)b\"c"]])
}

directive @federation__requiresScopes(scopes: [[String!]!]!) on FIELD_DEFINITION
extend schema @link(
	url: "https://specs.apollo.dev/federation/v2.5",
	import: ["@key", "@requiresScopes"]
)
"#;

    #[test]
    fn exact_catalogues_keep_the_sdl_byte_for_byte() {
        let exact = catalog(GraphqlScopeMatchingMode::Exact);
        assert_eq!(
            federation_sdl_with_scope_matching(SDL, &exact).unwrap(),
            SDL
        );
        // Not even parsed: an exact catalogue changes nothing.
        assert_eq!(
            federation_sdl_with_scope_matching("not graphql {", &exact).unwrap(),
            "not graphql {"
        );
    }

    #[test]
    fn host_matched_root_scopes_become_authentication() {
        let host = catalog(GraphqlScopeMatchingMode::HostCustom);
        let published = federation_sdl_with_scope_matching(SDL, &host).unwrap();
        let expected = SDL
            .replace(
                r#"Record @requiresScopes(scopes: [["org.read"], ["org.write", "org.a)b\"c"]])"#,
                "Record @federation__authenticated",
            )
            .replace(
                r#"[Record!]! @federation__authenticated @requiresScopes(scopes: [["org.read"], ["org.write", "org.a)b\"c"]])"#,
                "[Record!]! @federation__authenticated",
            )
            .replace(
                "templated(id: String!): Record\n",
                "templated(id: String!): Record @federation__authenticated\n",
            )
            .replace(
                r#"Record! @requiresScopes(scopes: [["org.write"]])"#,
                "Record! @federation__authenticated",
            )
            .replace(
                r#"Record! @federation__requiresScopes(scopes: [["org.read"], ["org.write", "org.a)b\"c"]])"#,
                "Record! @federation__authenticated",
            )
            + AUTHENTICATED_DEFINITION
            + "\n";
        assert_eq!(published, expected);
        // Undescribed, public and nested fields keep their directives.
        assert_eq!(published.matches("kept.exactly").count(), 2);
        assert!(published.contains("kept.nested"));
        // Applying it again changes nothing.
        assert_eq!(
            federation_sdl_with_scope_matching(&published, &host).unwrap(),
            published
        );
    }

    #[test]
    fn schema_definitions_name_the_root_types() {
        let host = catalog(GraphqlScopeMatchingMode::HostCustom);
        let sdl = "schema { query: Root }\n\
                   directive @federation__authenticated on FIELD_DEFINITION | OBJECT | INTERFACE | ENUM\n\
                   type Root { record: Int @requiresScopes(scopes: [[\"org.read\"]]) }\n\
                   type Query { record: Int @requiresScopes(scopes: [[\"org.read\"]]) }\n";
        let published = federation_sdl_with_scope_matching(sdl, &host).unwrap();
        assert!(published.contains("type Root { record: Int @federation__authenticated }"));
        assert!(published.contains("type Query { record: Int @requiresScopes"));
        assert_eq!(
            published
                .matches("directive @federation__authenticated")
                .count(),
            1
        );
    }

    #[test]
    fn unparseable_sdl_is_refused_under_host_matching() {
        let host = catalog(GraphqlScopeMatchingMode::HostCustom);
        let error = federation_sdl_with_scope_matching("type Query {", &host).unwrap_err();
        assert!(error.to_string().contains("does not parse"), "{error}");
    }

    #[test]
    fn directive_spans_skip_strings_and_comments() {
        let sdl = "@a(x: \"(\" # )\n, y: \"\"\"a\\\"\"\")\"\"\") tail";
        let lines = LineIndex::new(sdl);
        let span = directive_span(sdl, &lines, Pos { line: 1, column: 1 }).unwrap();
        assert_eq!(&sdl[span.end..], " tail");
        let bare = "@b next";
        let span = directive_span(bare, &LineIndex::new(bare), Pos { line: 1, column: 1 }).unwrap();
        assert_eq!(&bare[span], "@b");
        assert!(directive_span("@c(", &LineIndex::new("@c("), Pos { line: 1, column: 1 }).is_err());
        // Character columns, not byte columns.
        let wide = "\"é\" @d";
        assert_eq!(
            LineIndex::new(wide)
                .offset(wide, Pos { line: 1, column: 5 })
                .unwrap(),
            wide.find('@').unwrap()
        );
    }
}
