use crate::graphql::orm::core::{
    SearchFieldModel, SearchIndexModel, SearchIndexStrategy, SearchJsonPathModel,
    SearchRelationFieldModel, SearchWeight,
};
use crate::graphql::orm::dialect::DatabaseBackend;
use crate::graphql::orm::owned_schema::{IndexPredicateModel, OwnedTableModel};

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum StructuralSqlToken {
    Ident(String),
    String(String),
    Number(String),
    LeftParen,
    RightParen,
    LeftBracket,
    RightBracket,
    Comma,
    Equals,
    DoubleColon,
    Semicolon,
}

pub(super) fn tokenize_structural_sql(sql: &str) -> Option<Vec<StructuralSqlToken>> {
    let mut chars = sql.char_indices().peekable();
    let mut tokens = Vec::new();
    while let Some((_, character)) = chars.next() {
        if character.is_whitespace() {
            continue;
        }
        let token = match character {
            '(' => StructuralSqlToken::LeftParen,
            ')' => StructuralSqlToken::RightParen,
            '[' => StructuralSqlToken::LeftBracket,
            ']' => StructuralSqlToken::RightBracket,
            ',' => StructuralSqlToken::Comma,
            '=' => StructuralSqlToken::Equals,
            ';' => StructuralSqlToken::Semicolon,
            ':' => {
                chars.next_if(|(_, next)| *next == ':')?;
                StructuralSqlToken::DoubleColon
            }
            '\'' => {
                let mut value = String::new();
                loop {
                    let (_, next) = chars.next()?;
                    if next == '\'' {
                        if chars.next_if(|(_, escaped)| *escaped == '\'').is_some() {
                            value.push('\'');
                        } else {
                            break;
                        }
                    } else {
                        value.push(next);
                    }
                }
                StructuralSqlToken::String(value)
            }
            '"' => {
                let mut value = String::new();
                loop {
                    let (_, next) = chars.next()?;
                    if next == '"' {
                        if chars.next_if(|(_, escaped)| *escaped == '"').is_some() {
                            value.push('"');
                        } else {
                            break;
                        }
                    } else {
                        value.push(next);
                    }
                }
                StructuralSqlToken::Ident(value)
            }
            first if first.is_ascii_alphabetic() || first == '_' => {
                let mut value = first.to_string();
                while let Some((_, next)) = chars.peek() {
                    if next.is_ascii_alphanumeric() || *next == '_' {
                        value.push(*next);
                        chars.next();
                    } else {
                        break;
                    }
                }
                StructuralSqlToken::Ident(value)
            }
            first if first.is_ascii_digit() => {
                let mut value = first.to_string();
                while let Some((_, next)) = chars.peek() {
                    if next.is_ascii_digit() {
                        value.push(*next);
                        chars.next();
                    } else {
                        break;
                    }
                }
                StructuralSqlToken::Number(value)
            }
            _ => return None,
        };
        tokens.push(token);
    }
    Some(tokens)
}

pub(super) fn structural_ident(token: Option<&StructuralSqlToken>, expected: &str) -> bool {
    matches!(token, Some(StructuralSqlToken::Ident(value)) if value.eq_ignore_ascii_case(expected))
}

fn strip_redundant_outer_parentheses(mut tokens: &[StructuralSqlToken]) -> &[StructuralSqlToken] {
    loop {
        if tokens.first() != Some(&StructuralSqlToken::LeftParen)
            || tokens.last() != Some(&StructuralSqlToken::RightParen)
        {
            return tokens;
        }
        let mut depth = 0usize;
        let mut encloses_all = true;
        for (index, token) in tokens.iter().enumerate() {
            match token {
                StructuralSqlToken::LeftParen => depth += 1,
                StructuralSqlToken::RightParen => {
                    depth = depth.checked_sub(1).unwrap_or(usize::MAX);
                    if depth == 0 && index + 1 != tokens.len() {
                        encloses_all = false;
                        break;
                    }
                }
                _ => {}
            }
        }
        if !encloses_all || depth != 0 {
            return tokens;
        }
        tokens = &tokens[1..tokens.len() - 1];
    }
}

fn parse_structural_string_value(
    tokens: &[StructuralSqlToken],
    offset: &mut usize,
) -> Option<String> {
    let StructuralSqlToken::String(value) = tokens.get(*offset)? else {
        return None;
    };
    *offset += 1;
    if tokens.get(*offset) == Some(&StructuralSqlToken::DoubleColon) {
        *offset += 1;
        if !structural_ident(tokens.get(*offset), "text") {
            return None;
        }
        *offset += 1;
    }
    Some(value.clone())
}

pub(in crate::graphql::orm) fn parse_closed_set_index_predicate(
    backend: DatabaseBackend,
    expression: &str,
) -> Option<IndexPredicateModel> {
    let tokens = tokenize_structural_sql(expression)?;
    let tokens = strip_redundant_outer_parentheses(&tokens);
    let StructuralSqlToken::Ident(column) = tokens.first()? else {
        return None;
    };
    if column.is_empty() {
        return None;
    }
    if tokens.len() == 4
        && structural_ident(tokens.get(1), "is")
        && structural_ident(tokens.get(2), "not")
        && structural_ident(tokens.get(3), "null")
    {
        return Some(IndexPredicateModel {
            column: column.clone(),
            values: Vec::new(),
        });
    }
    // PostgreSQL folds a one-element IN list to equality in the catalog.
    if backend == DatabaseBackend::Postgres
        && let [
            _,
            StructuralSqlToken::Equals,
            StructuralSqlToken::String(value),
            StructuralSqlToken::DoubleColon,
            cast,
        ] = tokens
        && structural_ident(Some(cast), "text")
    {
        return Some(IndexPredicateModel {
            column: column.clone(),
            values: vec![value.clone()],
        });
    }
    let mut offset = 1;
    let is_in = structural_ident(tokens.get(offset), "in");
    if is_in {
        offset += 1;
    } else {
        if tokens.get(offset) != Some(&StructuralSqlToken::Equals)
            || !structural_ident(tokens.get(offset + 1), "any")
        {
            return None;
        }
        offset += 2;
    }
    if tokens.get(offset) != Some(&StructuralSqlToken::LeftParen) {
        return None;
    }
    offset += 1;
    let is_array = !is_in && structural_ident(tokens.get(offset), "array");
    if !is_in {
        if !is_array || tokens.get(offset + 1) != Some(&StructuralSqlToken::LeftBracket) {
            return None;
        }
        offset += 2;
    }
    let mut values = Vec::new();
    loop {
        values.push(parse_structural_string_value(tokens, &mut offset)?);
        if tokens.get(offset) == Some(&StructuralSqlToken::Comma) {
            offset += 1;
            continue;
        }
        break;
    }
    if is_array {
        if tokens.get(offset) != Some(&StructuralSqlToken::RightBracket) {
            return None;
        }
        offset += 1;
        if tokens.get(offset) == Some(&StructuralSqlToken::DoubleColon) {
            offset += 1;
            if !structural_ident(tokens.get(offset), "text")
                || tokens.get(offset + 1) != Some(&StructuralSqlToken::LeftBracket)
                || tokens.get(offset + 2) != Some(&StructuralSqlToken::RightBracket)
            {
                return None;
            }
            offset += 3;
        }
    }
    if tokens.get(offset) != Some(&StructuralSqlToken::RightParen) || offset + 1 != tokens.len() {
        return None;
    }
    values.sort();
    values.dedup();
    Some(IndexPredicateModel {
        column: column.clone(),
        values,
    })
}

#[cfg(test)]
#[test]
fn parses_non_null_index_predicate_without_accepting_other_conditions() {
    for expression in [r#""ref" IS NOT NULL"#, "(ref IS NOT NULL)"] {
        let predicate =
            parse_closed_set_index_predicate(DatabaseBackend::Sqlite, expression).unwrap();
        assert_eq!(predicate.column, "ref");
        assert!(predicate.values.is_empty());
    }
    assert!(parse_closed_set_index_predicate(DatabaseBackend::Sqlite, "ref IS NULL").is_none());
    assert!(
        parse_closed_set_index_predicate(
            DatabaseBackend::Sqlite,
            "ref IS NOT NULL OR id IS NOT NULL"
        )
        .is_none()
    );
}

fn parse_search_weight(value: &str) -> SearchWeight {
    match value {
        "A" => SearchWeight::A,
        "B" => SearchWeight::B,
        "C" => SearchWeight::C,
        _ => SearchWeight::D,
    }
}

fn parse_search_strategy(value: &str) -> SearchIndexStrategy {
    match value {
        "postgres_tsvector" => SearchIndexStrategy::PostgresTsvector,
        "sqlite_fts5" => SearchIndexStrategy::SqliteFts5,
        "mysql_fulltext" => SearchIndexStrategy::MysqlFullText,
        "mssql_fulltext" => SearchIndexStrategy::MssqlFullText,
        _ => SearchIndexStrategy::FallbackTable,
    }
}

pub(super) fn parse_search_index_config(config_json: &str) -> Option<SearchIndexModel> {
    let value = serde_json::from_str::<serde_json::Value>(config_json).ok()?;
    let fields = value
        .get("fields")
        .and_then(|value| value.as_array())
        .map(|fields| {
            fields
                .iter()
                .filter_map(|field| {
                    Some(SearchFieldModel {
                        field_name: field.get("field")?.as_str()?.to_string(),
                        column_name: field.get("column")?.as_str()?.to_string(),
                        weight: parse_search_weight(
                            field
                                .get("weight")
                                .and_then(|value| value.as_str())
                                .unwrap_or("D"),
                        ),
                        alias: field
                            .get("alias")
                            .and_then(|value| value.as_str())
                            .map(str::to_string),
                        policy: field
                            .get("policy")
                            .and_then(|value| value.as_str())
                            .map(str::to_string),
                    })
                })
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    let relations = value
        .get("relations")
        .and_then(|value| value.as_array())
        .map(|relations| {
            relations
                .iter()
                .filter_map(|relation| {
                    Some(SearchRelationFieldModel {
                        relation_field: relation.get("relation")?.as_str()?.to_string(),
                        target_type: relation.get("target")?.as_str()?.to_string(),
                        fields: relation
                            .get("fields")
                            .and_then(|value| value.as_array())
                            .map(|fields| {
                                fields
                                    .iter()
                                    .filter_map(|field| field.as_str().map(str::to_string))
                                    .collect()
                            })
                            .unwrap_or_default(),
                        weight: parse_search_weight(
                            relation
                                .get("weight")
                                .and_then(|value| value.as_str())
                                .unwrap_or("D"),
                        ),
                        max_items: relation
                            .get("max_items")
                            .and_then(|value| value.as_u64())
                            .unwrap_or(100) as usize,
                        policy: relation
                            .get("policy")
                            .and_then(|value| value.as_str())
                            .map(str::to_string),
                    })
                })
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    let json_paths = value
        .get("json_paths")
        .and_then(|value| value.as_array())
        .map(|json_paths| {
            json_paths
                .iter()
                .filter_map(|json_path| {
                    Some(SearchJsonPathModel {
                        field_name: json_path.get("field")?.as_str()?.to_string(),
                        column_name: json_path.get("column")?.as_str()?.to_string(),
                        path: json_path.get("path")?.as_str()?.to_string(),
                        weight: parse_search_weight(
                            json_path
                                .get("weight")
                                .and_then(|value| value.as_str())
                                .unwrap_or("D"),
                        ),
                        policy: json_path
                            .get("policy")
                            .and_then(|value| value.as_str())
                            .map(str::to_string),
                    })
                })
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    Some(SearchIndexModel {
        name: value.get("name")?.as_str()?.to_string(),
        table_name: value.get("table")?.as_str()?.to_string(),
        entity_name: value.get("entity")?.as_str()?.to_string(),
        primary_key: value.get("primary_key")?.as_str()?.to_string(),
        strategy: parse_search_strategy(value.get("strategy")?.as_str()?),
        language: value
            .get("language")
            .and_then(|value| value.as_str())
            .unwrap_or("english")
            .to_string(),
        tokenizer: value
            .get("tokenizer")
            .and_then(|value| value.as_str())
            .unwrap_or("unicode61")
            .to_string(),
        min_token_len: value
            .get("min_token_len")
            .and_then(|value| value.as_u64())
            .unwrap_or(2) as usize,
        fallback_enabled: value
            .get("fallback_enabled")
            .and_then(|value| value.as_bool())
            .unwrap_or(true),
        fields,
        json_paths,
        relations,
        readiness_tracked: value.get("readiness").is_some(),
    })
}

pub(super) fn attach_search_indexes(
    tables: &mut [OwnedTableModel],
    search_indexes: Vec<SearchIndexModel>,
) {
    for search_index in search_indexes {
        if let Some(table) = tables
            .iter_mut()
            .find(|table| table.table_name == search_index.table_name)
        {
            table.search_indexes.push(search_index);
        }
    }
}
