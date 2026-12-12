//! Inline ID-read and ungrouped-count planning examples.

use std::collections::BTreeSet;

use serde_json::json;

use super::arguments::insert_broker_argument;
use super::description::AiCapabilityDescribedOperation;
use crate::{AiCapabilityKind, AiGraphqlQueryCapability, AiToolCatalog};

// Prove the advertised ID read fits the exact registered compiler contract
// without supplying filters, relationship selections or cursors.
pub(super) fn inline_id_read_summary(
    capability: &AiGraphqlQueryCapability,
) -> Option<serde_json::Value> {
    let mut summary = capability.capability_signature().ok()?.summary();
    let mut ids = summary["select"]
        .as_str()?
        .split(", ")
        .filter(|path| path.eq_ignore_ascii_case("id"));
    let id = ids.next()?;
    if ids.next().is_some() || !summary["maximumItems"].is_object() {
        return None;
    }
    let recipe = json!({"selections": [id], "maximumItems": 1});
    let mut plan = recipe.clone();
    plan["arguments"] = json!({});
    plan["relationshipArguments"] = json!({});
    plan["relationshipMaximumItems"] = json!({});
    if capability.supports_continuation() {
        capability.compile_compact_page(plan, None).ok()?;
        summary["continuation"] = json!(true);
    } else {
        capability.compile_compact(plan).ok()?;
    }
    summary["idRead"] = recipe;
    Some(summary)
}

// Resolve the exact public spelling in the registered, export-filtered
// schema. The same dotted path parser and compiler are used by execute.
pub(super) fn ungrouped_count_example(
    operation: &AiCapabilityDescribedOperation,
    catalog: &AiToolCatalog,
) -> Option<serde_json::Value> {
    use serde_json::Value;

    fn member<'a>(properties: &'a Value, key: &str) -> Option<(&'a str, &'a Value)> {
        let mut matches = properties
            .as_object()?
            .iter()
            .filter(|(name, _)| name.eq_ignore_ascii_case(key));
        let (name, schema) = matches.next()?;
        matches.next().is_none().then_some((name.as_str(), schema))
    }

    if operation.capability_kind() != AiCapabilityKind::GeneratedQuery {
        return None;
    }
    let capability = catalog
        .exact_query_capability(
            operation.capability_id(),
            operation.capability_fingerprint(),
        )
        .ok()?;
    if !capability.is_aggregate() {
        return None;
    }

    let (metrics_name, metrics) = member(
        capability
            .compact_argument_schema()
            .pointer("/properties/arguments/properties")?,
        "metrics",
    )?;
    let (operator_name, operator) = member(metrics.pointer("/items/properties")?, "operator")?;
    let count = operator["enum"]
        .as_array()?
        .iter()
        .find(|value| **value == "COUNT")?;
    let path = format!("{metrics_name}.0.{operator_name}");
    let mut arguments = json!({});
    insert_broker_argument(&mut arguments, &path, count.clone(), &mut BTreeSet::new()).ok()?;
    catalog
        .compile_query_capability(
            capability.id(),
            capability.fingerprint(),
            json!({
                "arguments": arguments,
                "selections": [],
                "maximumItems": 1,
                "relationshipArguments": {},
                "relationshipMaximumItems": {},
            }),
        )
        .ok()?;
    Some(json!({
        "arguments": [{"name": path, "value": count}],
        "selections": [],
        "maximumItems": 1,
    }))
}
