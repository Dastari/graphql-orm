//! Fixed nesting limits for client request JSON, checked with iterative scans
//! in addition to the limits inside the pinned parsers.

/// Most arrays and objects that may be open at once in request JSON, counting
/// the request object itself. Stays below the JSON parser's own limit, so the
/// router's check decides.
const MAX_JSON_NESTING: usize = 200;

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

#[cfg(test)]
mod tests {
    use super::*;

    fn arrays(count: usize) -> String {
        format!("{}{}", "[".repeat(count), "]".repeat(count))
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
}
