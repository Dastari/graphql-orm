//! Echoed model identifier validation for HTTP provider responses.

/// Whether the model a provider names in its response is the model requested.
///
/// Providers answer a request for a model alias with the dated snapshot the
/// alias resolves to. This accepts the requested identifier itself, the
/// requested identifier followed by `-YYYYMMDD` or `-YYYY-MM-DD`, and, for a
/// request ending in `-latest`, the part before `-latest` followed by such a
/// date. Every other answer is refused, including another model that shares a
/// prefix, so a response can never be attributed to a different family.
/// Budgets, pricing and usage stay keyed by the requested identifier.
pub(crate) fn echoed_model_matches(requested: &str, echoed: &str) -> bool {
    fn is_snapshot_date(value: &str) -> bool {
        let bytes = value.as_bytes();
        match bytes.len() {
            8 => bytes.iter().all(u8::is_ascii_digit),
            10 => bytes.iter().enumerate().all(|(index, byte)| {
                if index == 4 || index == 7 {
                    *byte == b'-'
                } else {
                    byte.is_ascii_digit()
                }
            }),
            _ => false,
        }
    }
    let dated = |base: &str| {
        !base.is_empty()
            && echoed
                .strip_prefix(base)
                .and_then(|rest| rest.strip_prefix('-'))
                .is_some_and(is_snapshot_date)
    };
    !requested.is_empty()
        && (echoed == requested
            || dated(requested)
            || requested.strip_suffix("-latest").is_some_and(dated))
}
