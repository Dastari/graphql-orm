//! Fixed nesting limits for client requests, checked with iterative scans in
//! addition to the limits inside the pinned parsers.

use std::collections::BTreeMap;

use hive_router::graphql_tools::parser::query::{
    Definition, Document, OperationDefinition, Selection, SelectionSet, Text,
};

/// Most arrays and objects that may be open at once in request JSON, counting
/// the request object itself. Stays below the JSON parser's own limit, so the
/// router's check decides.
const MAX_JSON_NESTING: usize = 200;

/// Most selection sets that may enclose a selection once fragment spreads are
/// followed. A larger configured `max_depth` raises it.
const MAX_DOCUMENT_NESTING: usize = 256;

/// Client-facing message for a document beyond [`MAX_DOCUMENT_NESTING`].
pub(crate) const DOCUMENT_LIMIT_MESSAGE: &str = "GraphQL operation exceeds the nesting limit";

/// Whether `json` stays within [`MAX_JSON_NESTING`].
///
/// This is not a validator. It tracks strings and brackets the same way a
/// parser does up to the first syntax error, and no parser reads past that.
pub(crate) fn json_within_limit(json: &[u8]) -> bool {
    let mut open = 0_usize;
    let mut in_string = false;
    let mut escaped = false;
    for byte in json {
        if in_string {
            match byte {
                _ if escaped => escaped = false,
                b'\\' => escaped = true,
                b'"' => in_string = false,
                _ => {}
            }
            continue;
        }
        match byte {
            b'"' => in_string = true,
            b'[' | b'{' => {
                open += 1;
                if open > MAX_JSON_NESTING {
                    return false;
                }
            }
            b']' | b'}' => open = open.saturating_sub(1),
            _ => {}
        }
    }
    true
}

/// Whether the JSON parameters of a GraphQL GET request stay within
/// [`MAX_JSON_NESTING`].
pub(crate) fn query_parameters_within_limit(query: &str) -> bool {
    url::form_urlencoded::parse(query.as_bytes())
        .filter(|(name, _)| matches!(name.as_ref(), "variables" | "extensions"))
        .all(|(_, value)| json_within_limit(value.as_bytes()))
}

/// One operation, or every fragment definition that shares a name.
#[derive(Default)]
struct Body {
    /// Deepest selection set written in the body itself.
    own: usize,
    /// Spread fragments, with the number of selection sets around each spread.
    spreads: Vec<(usize, usize)>,
}

/// Whether every definition of `document` stays within the document limit
/// after its fragment spreads are followed.
///
/// `max_depth` is the configured field depth, which this limit never undercuts.
/// Spread cycles are invalid GraphQL and get a conservative bound: the sum of
/// the bodies involved. A short cycle still reaches GraphQL validation, which
/// reports it.
pub(crate) fn document_within_limit<'a, T: Text<'a>>(
    document: &Document<'a, T>,
    max_depth: usize,
) -> bool {
    let maximum = MAX_DOCUMENT_NESTING.max(max_depth);
    let mut names = BTreeMap::new();
    for definition in &document.definitions {
        if let Definition::Fragment(fragment) = definition {
            let next = names.len();
            names.entry(fragment.name.as_ref()).or_insert(next);
        }
    }
    let mut bodies = Vec::new();
    bodies.resize_with(names.len(), Body::default);
    for definition in &document.definitions {
        match definition {
            Definition::Fragment(fragment) => {
                measure(
                    &fragment.selection_set,
                    &names,
                    &mut bodies[names[fragment.name.as_ref()]],
                );
            }
            Definition::Operation(operation) => {
                let set = match operation {
                    OperationDefinition::Query(query) => &query.selection_set,
                    OperationDefinition::Mutation(mutation) => &mutation.selection_set,
                    OperationDefinition::Subscription(subscription) => &subscription.selection_set,
                    OperationDefinition::SelectionSet(set) => set,
                };
                let mut body = Body::default();
                measure(set, &names, &mut body);
                bodies.push(body);
            }
        }
    }

    // Resolve each body after everything it spreads. `waiting` counts a body's
    // unresolved spreads and `users` is the reverse of `spreads`.
    let mut waiting = bodies
        .iter()
        .map(|body| body.spreads.len())
        .collect::<Vec<_>>();
    let mut total = bodies.iter().map(|body| body.own).collect::<Vec<_>>();
    let mut users = vec![Vec::new(); bodies.len()];
    for (user, body) in bodies.iter().enumerate() {
        for &(target, around) in &body.spreads {
            users[target].push((user, around));
        }
    }
    let mut ready = (0..bodies.len())
        .filter(|&index| waiting[index] == 0)
        .collect::<Vec<_>>();
    let mut deepest = 0;
    let mut resolved = 0;
    while let Some(index) = ready.pop() {
        resolved += 1;
        deepest = deepest.max(total[index]);
        if deepest > maximum {
            return false;
        }
        for &(user, around) in &users[index] {
            total[user] = total[user].max(around + total[index]);
            waiting[user] -= 1;
            if waiting[user] == 0 {
                ready.push(user);
            }
        }
    }
    if resolved == bodies.len() {
        return true;
    }
    let cyclic = bodies
        .iter()
        .zip(&waiting)
        .filter(|(_, waiting)| **waiting > 0)
        .map(|(body, _)| body.own)
        .sum::<usize>();
    cyclic + deepest <= maximum
}

fn measure<'a, T: Text<'a>>(
    root: &SelectionSet<'a, T>,
    names: &BTreeMap<&str, usize>,
    body: &mut Body,
) {
    let mut stack = vec![(root, 1_usize)];
    while let Some((set, level)) = stack.pop() {
        body.own = body.own.max(level);
        for selection in &set.items {
            match selection {
                Selection::Field(field) => {
                    if !field.selection_set.items.is_empty() {
                        stack.push((&field.selection_set, level + 1));
                    }
                }
                Selection::InlineFragment(fragment) => {
                    stack.push((&fragment.selection_set, level + 1));
                }
                Selection::FragmentSpread(spread) => {
                    if let Some(&target) = names.get(spread.fragment_name.as_ref()) {
                        body.spreads.push((target, level));
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hive_router::graphql_tools::parser::parse_query;

    fn arrays(count: usize) -> String {
        format!("{}{}", "[".repeat(count), "]".repeat(count))
    }

    fn within(query: &str, max_depth: usize) -> bool {
        document_within_limit(
            &parse_query::<String>(query).unwrap().into_static(),
            max_depth,
        )
    }

    /// `links` fragments, each spread by the previous one.
    fn chain(links: usize) -> String {
        let mut query = String::from("query { ...F1 }");
        for index in 1..links {
            query.push_str(&format!(
                " fragment F{index} on Query {{ ...F{} }}",
                index + 1
            ));
        }
        query.push_str(&format!(" fragment F{links} on Query {{ value }}"));
        query
    }

    #[test]
    fn json_limit_counts_open_arrays_and_objects() {
        assert!(json_within_limit(b""));
        assert!(json_within_limit(arrays(MAX_JSON_NESTING).as_bytes()));
        assert!(!json_within_limit(arrays(MAX_JSON_NESTING + 1).as_bytes()));
        assert!(!json_within_limit(
            r#"{"a":"#.repeat(MAX_JSON_NESTING + 1).as_bytes()
        ));
        // Closed siblings do not accumulate.
        assert!(json_within_limit("[],".repeat(10_000).as_bytes()));
    }

    #[test]
    fn json_limit_ignores_brackets_inside_strings() {
        let brackets = "[{".repeat(MAX_JSON_NESTING);
        assert!(json_within_limit(format!(r#"["{brackets}"]"#).as_bytes()));
        assert!(json_within_limit(
            format!(r#"["\"{brackets}\\\""]"#).as_bytes()
        ));
        // An escaped backslash does not extend the string.
        assert!(!json_within_limit(
            format!(r#"["\\",{}]"#, arrays(MAX_JSON_NESTING)).as_bytes()
        ));
    }

    #[test]
    fn query_parameter_limit_reads_decoded_json_parameters() {
        let over = arrays(MAX_JSON_NESTING + 1);
        let encoded = over.replace('[', "%5B").replace(']', "%5D");
        for name in ["variables", "extensions", "%76ariables"] {
            for value in [&over, &encoded] {
                assert!(!query_parameters_within_limit(&format!(
                    "query=%7Bvalue%7D&{name}={value}"
                )));
            }
        }
        assert!(query_parameters_within_limit(&format!("other={over}")));
        assert!(query_parameters_within_limit(
            "query=%7Bvalue%7D&variables=%7B%22a%22:[1]%7D"
        ));
    }

    #[test]
    fn document_limit_follows_fragment_spreads() {
        // The operation is one level and each fragment adds one.
        assert!(within(&chain(MAX_DOCUMENT_NESTING - 1), 20));
        assert!(!within(&chain(MAX_DOCUMENT_NESTING), 20));
        // Levels around a spread count as well.
        let inner = chain(MAX_DOCUMENT_NESTING - 2);
        assert!(within(&inner.replacen("...F1", "a { ...F1 }", 1), 20));
        assert!(!within(
            &inner.replacen("...F1", "a { ... { ...F1 } }", 1),
            20
        ));
        // A larger configured depth raises the limit.
        assert!(within(&chain(MAX_DOCUMENT_NESTING), 1_000));
        assert!(!within(&chain(1_000), 1_000));
    }

    #[test]
    fn document_limit_covers_unused_and_repeated_definitions() {
        let unused = chain(MAX_DOCUMENT_NESTING + 1).replacen("query { ...F1 }", "{ value }", 1);
        assert!(!within(&unused, 20));
        // A repeated name takes the deepest of its definitions.
        let repeated = format!(
            "{} fragment F1 on Query {{ value }}",
            chain(MAX_DOCUMENT_NESTING)
        );
        assert!(!within(&repeated, 20));
        // Reuse of one fragment is breadth, not depth.
        let reused = format!(
            "query {{ {} }} fragment F on Query {{ value }}",
            "...F ".repeat(1_000)
        );
        assert!(within(&reused, 20));
        assert!(within("{ ...Missing }", 20));
    }

    #[test]
    fn document_limit_is_conservative_for_spread_cycles() {
        assert!(within(
            "{ ...A } fragment A on Query { ...B } fragment B on Query { ...A }",
            20
        ));
        let links = MAX_DOCUMENT_NESTING + 1;
        let cycle = chain(links).replace("{ value }", "{ ...F1 }");
        assert!(!within(&cycle, 20));
    }
}
