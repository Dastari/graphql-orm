use std::collections::BTreeSet;

use super::{
    AI_CONTROL_PLANE_ROOT_TYPES, ai_control_plane_root_fields, document_invokes_control_plane,
    is_ai_control_plane_root_field,
};

/// Reviewed async-graphql output types that are not AI root operations.
const NON_ROOT_OBJECT_TYPES: &[&str] = &[
    "AiAttachmentUploadTicket",
    "AiSessionExecutionSelection",
    // Test-only placeholder roots.
    "DerivationQuery",
    "Query",
];

fn sources(directory: &std::path::Path, files: &mut Vec<(String, String)>) {
    for entry in std::fs::read_dir(directory).expect("source directory") {
        let path = entry.expect("source entry").path();
        if path.is_dir() {
            sources(&path, files);
        } else if path.extension().is_some_and(|extension| extension == "rs") {
            // This module's own tests hold scanner fixtures, not roots.
            if path.ends_with(std::path::Path::new("control_plane").join("tests.rs")) {
                continue;
            }
            let source = std::fs::read_to_string(&path).expect("source file");
            files.push((path.display().to_string(), source));
        }
    }
}

fn tokens(line: &str) -> impl Iterator<Item = &str> {
    line.split(|character: char| !(character.is_ascii_alphanumeric() || character == '_'))
        .filter(|token| !token.is_empty())
}

/// Returns the target type of every impl annotated with an async-graphql
/// object or subscription attribute, in any attribute form.
fn graphql_object_impls(source: &str) -> Vec<String> {
    let mut targets = Vec::new();
    let mut attribute_depth = 0_i32;
    let mut annotated = false;
    for line in source.lines() {
        let trimmed = line.trim();
        if attribute_depth > 0 || trimmed.starts_with("#[") {
            if tokens(trimmed).any(|token| {
                matches!(
                    token,
                    "Object" | "Subscription" | "MergedObject" | "MergedSubscription"
                )
            }) {
                annotated = true;
            }
            attribute_depth +=
                trimmed.matches('[').count() as i32 - trimmed.matches(']').count() as i32;
            continue;
        }
        if trimmed.is_empty() || trimmed.starts_with("//") {
            continue;
        }
        if annotated && let Some(rest) = trimmed.strip_prefix("impl") {
            let rest = rest.trim_start();
            let rest = if rest.starts_with('<') {
                rest.split_once('>')
                    .map_or("", |(_, rest)| rest.trim_start())
            } else {
                rest
            };
            if let Some(name) = tokens(rest).next() {
                targets.push(name.to_owned());
            }
        }
        annotated = false;
    }
    targets
}

fn declared_root_types(source: &str) -> Vec<String> {
    source
        .lines()
        .filter_map(|line| {
            let mut words = tokens(line.trim());
            let mut previous = "";
            for word in words.by_ref() {
                if matches!(previous, "struct" | "enum" | "union" | "type") {
                    return (word.starts_with("Ai") && word.ends_with("Root"))
                        .then(|| word.to_owned());
                }
                previous = word;
            }
            None
        })
        .collect()
}

#[test]
fn derived_root_fields_cover_every_composable_root_type() {
    let mut files = Vec::new();
    sources(
        std::path::Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/src")),
        &mut files,
    );
    let derived = AI_CONTROL_PLANE_ROOT_TYPES
        .iter()
        .map(|name| (*name).to_owned())
        .collect::<BTreeSet<_>>();

    // Every GraphQL object or subscription impl is either a derived
    // control-plane root or a reviewed non-root output type.
    let objects = files
        .iter()
        .flat_map(|(_, source)| graphql_object_impls(source))
        .collect::<BTreeSet<_>>();
    let unclassified = objects
        .iter()
        .filter(|name| !derived.contains(*name) && !NON_ROOT_OBJECT_TYPES.contains(&name.as_str()))
        .collect::<Vec<_>>();
    assert!(
        unclassified.is_empty(),
        "classify these GraphQL object types as control-plane roots or non-root outputs: {unclassified:?}"
    );
    for root in &derived {
        assert!(objects.contains(root), "{root} has no GraphQL object impl");
    }

    // Every declared `Ai*Root` type, in any declaration form, is derived.
    let declared = files
        .iter()
        .flat_map(|(_, source)| declared_root_types(source))
        .collect::<BTreeSet<_>>();
    assert_eq!(declared, derived);

    let fields = ai_control_plane_root_fields();
    assert!(!fields.is_empty());
    for field in &fields {
        assert!(is_ai_control_plane_root_field(field), "{field}");
    }
}

#[test]
fn drift_scanners_read_every_declaration_form() {
    let source = r#"
        #[cfg_attr(
            graphql_case_pascal,
            Object(rename_fields = "PascalCase")
        )]
        #[cfg_attr(not(graphql_case_pascal), Object)]
        impl AiFirstRoot {}
        #[async_graphql::Subscription]
        impl<T: Send> AiSecondQuery<T> {}
        #[derive(Clone, SimpleObject)]
        struct NotAnImpl;
        #[derive(InputObject)]
        impl NotAnObject {}
        pub struct AiBracedRoot { inner: u8 }
        pub(crate) struct AiGenericRoot<T>(T);
        struct AiUnitRoot;
    "#;
    assert_eq!(
        graphql_object_impls(source),
        ["AiFirstRoot", "AiSecondQuery"]
    );
    assert_eq!(
        declared_root_types(source),
        ["AiBracedRoot", "AiGenericRoot", "AiUnitRoot"]
    );
}

#[test]
fn tool_documents_refuse_control_plane_fields_at_any_depth() {
    for document in [
        "query S { ai { aiSessions { id } } }",
        "query S { ai { ...Nested } } fragment Nested on Ai { decideAiApproval }",
        "query S { records { ... on Record { owner { AiSessions { id } } } } }",
        "query S { _service { sdl } }",
        "query S { _entities(representations: []) { __typename } }",
        "query S { records { nested { _entities(representations: []) { __typename } } } }",
        "query S { records { __type(name: \"Record\") { name } } }",
        "query S { ...Missing }",
    ] {
        assert!(document_invokes_control_plane(document), "{document}");
    }
    assert!(!document_invokes_control_plane(
        "query S { records { id __typename ...Fields } } fragment Fields on Record { subject }"
    ));
}
