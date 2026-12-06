use convert_case::{Case, Casing};

use crate::entity::FieldMetadata;

#[derive(Clone, Copy)]
pub(crate) enum GraphqlNameCase {
    Camel,
    Pascal,
    Snake,
    ScreamingSnake,
    Lower,
    Upper,
    Kebab,
    ScreamingKebab,
}

impl GraphqlNameCase {
    fn from_rule(rule: &str) -> Option<Self> {
        match rule {
            "camelCase" => Some(Self::Camel),
            "PascalCase" => Some(Self::Pascal),
            "snake_case" => Some(Self::Snake),
            "SCREAMING_SNAKE_CASE" => Some(Self::ScreamingSnake),
            "lowercase" => Some(Self::Lower),
            "UPPERCASE" => Some(Self::Upper),
            "kebab-case" => Some(Self::Kebab),
            "SCREAMING-KEBAB-CASE" => Some(Self::ScreamingKebab),
            _ => None,
        }
    }
}

pub(crate) fn selected_resolver_case() -> GraphqlNameCase {
    if cfg!(graphql_orm_resolver_case = "pascal") {
        GraphqlNameCase::Pascal
    } else if cfg!(graphql_orm_resolver_case = "snake") {
        GraphqlNameCase::Snake
    } else if cfg!(graphql_orm_resolver_case = "screaming_snake") {
        GraphqlNameCase::ScreamingSnake
    } else if cfg!(graphql_orm_resolver_case = "lower") {
        GraphqlNameCase::Lower
    } else if cfg!(graphql_orm_resolver_case = "upper") {
        GraphqlNameCase::Upper
    } else {
        GraphqlNameCase::Camel
    }
}

pub(crate) fn selected_field_case() -> GraphqlNameCase {
    if cfg!(graphql_orm_field_case = "pascal") {
        GraphqlNameCase::Pascal
    } else if cfg!(graphql_orm_field_case = "snake") {
        GraphqlNameCase::Snake
    } else if cfg!(graphql_orm_field_case = "screaming_snake") {
        GraphqlNameCase::ScreamingSnake
    } else if cfg!(graphql_orm_field_case = "lower") {
        GraphqlNameCase::Lower
    } else if cfg!(graphql_orm_field_case = "upper") {
        GraphqlNameCase::Upper
    } else {
        GraphqlNameCase::Camel
    }
}

pub(crate) fn selected_argument_case() -> GraphqlNameCase {
    if cfg!(graphql_orm_argument_case = "pascal") {
        GraphqlNameCase::Pascal
    } else if cfg!(graphql_orm_argument_case = "snake") {
        GraphqlNameCase::Snake
    } else if cfg!(graphql_orm_argument_case = "screaming_snake") {
        GraphqlNameCase::ScreamingSnake
    } else if cfg!(graphql_orm_argument_case = "lower") {
        GraphqlNameCase::Lower
    } else if cfg!(graphql_orm_argument_case = "upper") {
        GraphqlNameCase::Upper
    } else {
        GraphqlNameCase::Camel
    }
}

pub(crate) fn selected_field_case_rule() -> &'static str {
    if cfg!(graphql_orm_field_case = "pascal") {
        "PascalCase"
    } else if cfg!(graphql_orm_field_case = "snake") {
        "snake_case"
    } else if cfg!(graphql_orm_field_case = "screaming_snake") {
        "SCREAMING_SNAKE_CASE"
    } else if cfg!(graphql_orm_field_case = "lower") {
        "lowercase"
    } else if cfg!(graphql_orm_field_case = "upper") {
        "UPPERCASE"
    } else {
        "camelCase"
    }
}

pub(crate) fn apply_graphql_case(name: &str, case: GraphqlNameCase) -> String {
    match case {
        GraphqlNameCase::Camel => name.to_case(Case::Camel),
        GraphqlNameCase::Pascal => name.to_case(Case::Pascal),
        GraphqlNameCase::Snake => name.to_case(Case::Snake),
        GraphqlNameCase::ScreamingSnake => name.to_case(Case::UpperSnake),
        GraphqlNameCase::Lower => name.to_case(Case::Flat),
        GraphqlNameCase::Upper => name.to_case(Case::UpperFlat),
        GraphqlNameCase::Kebab => name.to_case(Case::Kebab),
        GraphqlNameCase::ScreamingKebab => name.to_case(Case::UpperKebab),
    }
}

/// The GraphQL name `async-graphql-derive` gives a handwritten resolver,
/// type, field, or argument under its `rename_fields`/`rename_args` rule
/// (`camelCase` by default).
///
/// `convert_case` disagrees with `async-graphql-derive` where digits meet
/// letters (`s3bucket` becomes `s3Bucket` in `async-graphql-derive` and
/// `s3bucket` in `convert_case`), on trailing digits in snake case
/// (`fooBar3` -> `foo_bar_3`), and on acronym runs (`fooBAR` -> `fooBAR`).
/// Keep these exact rules locally so generated metadata always matches the
/// served schema without depending on the unmaintained `Inflector` crate.
/// An unknown rule is left to `async-graphql` to reject.
pub(crate) fn async_graphql_rename(name: &str, rule: Option<&str>) -> String {
    match rule.unwrap_or("camelCase") {
        "lowercase" => name.to_lowercase(),
        "UPPERCASE" => name.to_uppercase(),
        "PascalCase" => async_graphql_camel_like(name, true),
        "camelCase" => async_graphql_camel_like(name, false),
        "snake_case" => async_graphql_snake_like(name, false),
        "SCREAMING_SNAKE_CASE" => async_graphql_snake_like(name, true),
        _ => name.to_owned(),
    }
}

fn async_graphql_camel_like(input: &str, pascal: bool) -> String {
    let trimmed = input.trim_end_matches(|ch: char| !ch.is_alphanumeric());
    let mut new_word = pascal;
    let mut last_char = ' ';
    let mut found_real_char = false;
    let mut result = String::with_capacity(trimmed.len());
    for ch in trimmed.chars() {
        if !ch.is_alphanumeric() {
            if found_real_char {
                new_word = true;
            }
            continue;
        }
        found_real_char = true;
        if ch.is_numeric() {
            new_word = true;
            result.push(ch);
        } else if new_word || (last_char.is_lowercase() && ch.is_uppercase() && last_char != ' ') {
            new_word = false;
            result.push(ch.to_ascii_uppercase());
        } else {
            last_char = ch;
            result.push(ch.to_ascii_lowercase());
        }
    }
    result
}

fn async_graphql_snake_like(input: &str, screaming: bool) -> String {
    let trimmed = input.trim_end_matches(|ch: char| !ch.is_alphanumeric());
    let mut first_character = true;
    let mut result = String::with_capacity(trimmed.len() + 4);
    for (byte_index, ch) in trimmed.char_indices() {
        if !ch.is_alphanumeric() {
            if !first_character {
                first_character = true;
                result.push('_');
            }
            continue;
        }
        let needs_separator = !first_character
            && ch == ch.to_ascii_uppercase()
            && if input.is_ascii() {
                let bytes = input.as_bytes();
                bytes
                    .get(byte_index + 1)
                    .is_some_and(u8::is_ascii_lowercase)
                    || byte_index
                        .checked_sub(1)
                        .and_then(|idx| bytes.get(idx))
                        .is_some_and(u8::is_ascii_lowercase)
            } else {
                input
                    .chars()
                    .nth(byte_index + 1)
                    .is_some_and(char::is_lowercase)
                    || byte_index
                        .checked_sub(1)
                        .and_then(|idx| input.chars().nth(idx))
                        .is_some_and(char::is_lowercase)
            };
        first_character = false;
        if needs_separator {
            result.push('_');
        }
        result.push(if screaming {
            ch.to_ascii_uppercase()
        } else {
            ch.to_ascii_lowercase()
        });
    }
    result
}

pub(crate) fn apply_rename_rule(name: &str, rule: &str) -> String {
    GraphqlNameCase::from_rule(rule)
        .map(|case| apply_graphql_case(name, case))
        .unwrap_or_else(|| name.to_string())
}

/// Apply Serde's exact field-renaming rules (`#[serde(rename_all = "...")]` /
/// `#[serde(rename_all(serialize = "..."))]`) so sensitive-field JSON redaction
/// matches the keys emitted by `serde::Serialize`.
pub(crate) fn serde_apply_rename_rule(field: &str, rule: &str) -> Option<String> {
    fn to_pascal_case(field: &str) -> String {
        let mut pascal = String::new();
        let mut capitalize = true;
        for ch in field.chars() {
            if ch == '_' {
                capitalize = true;
            } else if capitalize {
                pascal.push(ch.to_ascii_uppercase());
                capitalize = false;
            } else {
                pascal.push(ch);
            }
        }
        pascal
    }

    match rule {
        // serde leaves field names unchanged for `lowercase` and uses ASCII
        // uppercasing for `UPPERCASE`; matching it exactly keeps non-ASCII
        // sensitive field names redacted under the key serde actually emits.
        "lowercase" => Some(field.to_owned()),
        "UPPERCASE" => Some(field.to_ascii_uppercase()),
        "PascalCase" => Some(to_pascal_case(field)),
        "camelCase" => {
            let pascal = to_pascal_case(field);
            if pascal.is_empty() {
                Some(pascal)
            } else {
                let mut chars = pascal.chars();
                let first = chars.next().expect("non-empty").to_ascii_lowercase();
                let mut out = String::with_capacity(pascal.len());
                out.push(first);
                out.push_str(chars.as_str());
                Some(out)
            }
        }
        "snake_case" => Some(field.to_owned()),
        "SCREAMING_SNAKE_CASE" => Some(field.to_ascii_uppercase()),
        "kebab-case" => Some(field.replace('_', "-")),
        "SCREAMING-KEBAB-CASE" => Some(field.to_ascii_uppercase().replace('_', "-")),
        _ => None,
    }
}

pub(crate) fn graphql_field_name(
    meta: &FieldMetadata,
    rust_name: &str,
    graphql_rename_fields: Option<&str>,
    serde_rename_all: Option<&str>,
) -> String {
    if let Some(graphql_name) = &meta.graphql_name {
        graphql_name.clone()
    } else if let Some(rule) = graphql_rename_fields {
        apply_rename_rule(rust_name, rule)
    } else if cfg!(any(
        graphql_orm_field_case = "pascal",
        graphql_orm_field_case = "snake",
        graphql_orm_field_case = "screaming_snake",
        graphql_orm_field_case = "lower",
        graphql_orm_field_case = "upper"
    )) {
        apply_graphql_case(rust_name, selected_field_case())
    } else if let Some(serde_name) = &meta.serde_name {
        serde_name.clone()
    } else if let Some(rule) = serde_rename_all {
        apply_rename_rule(rust_name, rule)
    } else {
        apply_graphql_case(rust_name, GraphqlNameCase::Camel)
    }
}

/// The GraphQL name a generated object gives a field that declares none: the
/// rule [`graphql_field_name`] applies to an entity field without `name` or
/// serde rename, so a handwritten field of that object is named like its
/// generated neighbours.
pub(crate) fn derived_field_name(
    rust_name: &str,
    graphql_rename_fields: Option<&str>,
    serde_rename_all: Option<&str>,
) -> String {
    graphql_field_name(
        &FieldMetadata::default(),
        rust_name,
        graphql_rename_fields,
        serde_rename_all,
    )
}

#[cfg(test)]
mod tests {
    use super::{async_graphql_rename, serde_apply_rename_rule};

    #[test]
    fn async_graphql_rename_matches_async_graphql_derive_rules() {
        // Every expected value below was verified byte-for-byte against
        // `Inflector 0.11.4` (the crate `async-graphql-derive 7.2.1` uses).
        // Tuple: (input, camelCase, PascalCase, snake_case, SCREAMING_SNAKE_CASE)
        let cases = [
            ("", "", "", "", ""),
            ("_", "", "", "", ""),
            ("___", "", "", "", ""),
            ("a", "a", "A", "a", "A"),
            ("A", "a", "A", "a", "A"),
            ("1", "1", "1", "1", "1"),
            ("id", "id", "Id", "id", "ID"),
            ("ID", "id", "Id", "id", "ID"),
            ("user_id", "userId", "UserId", "user_id", "USER_ID"),
            (
                "UserProfile",
                "userProfile",
                "UserProfile",
                "user_profile",
                "USER_PROFILE",
            ),
            (
                "userProfile",
                "userProfile",
                "UserProfile",
                "user_profile",
                "USER_PROFILE",
            ),
            (
                "USER_PROFILE",
                "userProfile",
                "UserProfile",
                "user_profile",
                "USER_PROFILE",
            ),
            // Digit-to-letter and letter-to-digit boundaries (#576)
            ("s3bucket", "s3Bucket", "S3Bucket", "s_3bucket", "S_3BUCKET"),
            (
                "s3bucket_status",
                "s3BucketStatus",
                "S3BucketStatus",
                "s_3bucket_status",
                "S_3BUCKET_STATUS",
            ),
            (
                "http2_status",
                "http2Status",
                "Http2Status",
                "http_2_status",
                "HTTP_2_STATUS",
            ),
            (
                "get_url_v2",
                "getUrlV2",
                "GetUrlV2",
                "get_url_v_2",
                "GET_URL_V_2",
            ),
            ("x_y_z1", "xYZ1", "XYZ1", "x_y_z_1", "X_Y_Z_1"),
            (
                "item9_count_10x",
                "item9Count10X",
                "Item9Count10X",
                "item_9_count_1_0x",
                "ITEM_9_COUNT_1_0X",
            ),
            (
                "max_v2items",
                "maxV2Items",
                "MaxV2Items",
                "max_v_2items",
                "MAX_V_2ITEMS",
            ),
            (
                "page2_size",
                "page2Size",
                "Page2Size",
                "page_2_size",
                "PAGE_2_SIZE",
            ),
            (
                "stream_id2",
                "streamId2",
                "StreamId2",
                "stream_id_2",
                "STREAM_ID_2",
            ),
            // Acronyms, trailing digits, separators, and non-ASCII
            ("fooBar3", "fooBar3", "FooBar3", "foo_bar_3", "FOO_BAR_3"),
            ("FooBar3", "fooBar3", "FooBar3", "foo_bar_3", "FOO_BAR_3"),
            ("fooBAR", "fooBAR", "FooBAR", "foo_bar", "FOO_BAR"),
            ("FOO_BAR", "fooBar", "FooBar", "foo_bar", "FOO_BAR"),
            (
                "HTTPFooBar",
                "httpfooBar",
                "HttpfooBar",
                "http_foo_bar",
                "HTTP_FOO_BAR",
            ),
            (
                "HTTP_Foo_bar",
                "httpFooBar",
                "HttpFooBar",
                "http_foo_bar",
                "HTTP_FOO_BAR",
            ),
            (
                "XMLHttpRequest",
                "xmlhttpRequest",
                "XmlhttpRequest",
                "xml_http_request",
                "XML_HTTP_REQUEST",
            ),
            (
                "__leading__and__trailing__",
                "leadingAndTrailing",
                "LeadingAndTrailing",
                "leading_and_trailing",
                "LEADING_AND_TRAILING",
            ),
            (
                "foo-bar baz",
                "fooBarBaz",
                "FooBarBaz",
                "foo_bar_baz",
                "FOO_BAR_BAZ",
            ),
            ("a1b2c3", "a1B2C3", "A1B2C3", "a_1b_2c_3", "A_1B_2C_3"),
            ("A1B2C3", "a1B2C3", "A1B2C3", "a1b2c3", "A1B2C3"),
            (
                "v2Beta1Release",
                "v2Beta1Release",
                "V2Beta1Release",
                "v_2_beta_1_release",
                "V_2_BETA_1_RELEASE",
            ),
            (
                "get2FAStatus",
                "get2FAStatus",
                "Get2FAStatus",
                "get_2fa_status",
                "GET_2FA_STATUS",
            ),
            ("éBar", "éBar", "ébar", "é_bar", "é_BAR"),
            (
                "clé_secrète",
                "cléSecrète",
                "CléSecrète",
                "cl_é_secr_ète",
                "CL_é_SECR_èTE",
            ),
            (
                "___abc___123___xyz___",
                "abc123Xyz",
                "Abc123Xyz",
                "abc_123_xyz",
                "ABC_123_XYZ",
            ),
        ];

        for (input, camel, pascal, snake, screaming) in cases {
            assert_eq!(async_graphql_rename(input, None), camel, "default: {input}");
            assert_eq!(
                async_graphql_rename(input, Some("camelCase")),
                camel,
                "camelCase: {input}"
            );
            assert_eq!(
                async_graphql_rename(input, Some("PascalCase")),
                pascal,
                "PascalCase: {input}"
            );
            assert_eq!(
                async_graphql_rename(input, Some("snake_case")),
                snake,
                "snake_case: {input}"
            );
            assert_eq!(
                async_graphql_rename(input, Some("SCREAMING_SNAKE_CASE")),
                screaming,
                "SCREAMING_SNAKE_CASE: {input}"
            );
            assert_eq!(
                async_graphql_rename(input, Some("lowercase")),
                input.to_lowercase(),
                "lowercase: {input}"
            );
            assert_eq!(
                async_graphql_rename(input, Some("UPPERCASE")),
                input.to_uppercase(),
                "UPPERCASE: {input}"
            );
            assert_eq!(
                async_graphql_rename(input, Some("unknown")),
                input,
                "unknown: {input}"
            );
        }
    }

    #[test]
    fn serde_apply_rename_rule_matches_serde_field_rules() {
        assert_eq!(
            serde_apply_rename_rule("secret_token", "lowercase").as_deref(),
            Some("secret_token")
        );
        assert_eq!(
            serde_apply_rename_rule("secret_token", "UPPERCASE").as_deref(),
            Some("SECRET_TOKEN")
        );
        assert_eq!(
            serde_apply_rename_rule("clé_secrète", "UPPERCASE").as_deref(),
            Some("CLé_SECRèTE")
        );
        assert_eq!(
            serde_apply_rename_rule("clé_secrète", "lowercase").as_deref(),
            Some("clé_secrète")
        );
        assert_eq!(
            serde_apply_rename_rule("secret_token", "PascalCase").as_deref(),
            Some("SecretToken")
        );
        assert_eq!(
            serde_apply_rename_rule("secret_token", "camelCase").as_deref(),
            Some("secretToken")
        );
        assert_eq!(
            serde_apply_rename_rule("secret_token", "snake_case").as_deref(),
            Some("secret_token")
        );
        assert_eq!(
            serde_apply_rename_rule("secret_token", "SCREAMING_SNAKE_CASE").as_deref(),
            Some("SECRET_TOKEN")
        );
        assert_eq!(
            serde_apply_rename_rule("secret_token", "kebab-case").as_deref(),
            Some("secret-token")
        );
        assert_eq!(
            serde_apply_rename_rule("secret_token", "SCREAMING-KEBAB-CASE").as_deref(),
            Some("SECRET-TOKEN")
        );
        assert_eq!(serde_apply_rename_rule("secret_token", "unknown"), None);
    }
}
