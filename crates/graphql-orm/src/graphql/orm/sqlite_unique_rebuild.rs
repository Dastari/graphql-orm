//! Conservative live-DDL rebuilds. No model-only DDL fallback.
use super::{
    DatabaseBackend, SQLITE_TABLE_REBUILD_PREFIX, SQLITE_TEXT_PRIMARY_KEY_REBUILD_PREFIX,
    SQLITE_UNIQUE_REBUILD_PREFIX, unique_identifier,
};
use crate::sqlx::{self, Row};
use std::collections::BTreeSet;
use std::ops::Range;

#[path = "sqlite_column_drop.rs"]
pub(crate) mod column_drop;

type Keys = Vec<Vec<String>>;
pub(crate) struct Directive {
    pub(crate) table: String,
    before: Keys,
    after: Keys,
    mixed: bool,
    ddl: Option<(String, String)>,
    pub(crate) tighten_text_primary_key: bool,
}
pub(crate) fn unsupported() -> sqlx::Error {
    sqlx::Error::Protocol(
        "UnsupportedCapability: SQLite live rebuild cannot preserve this physical schema".into(),
    )
}
pub(crate) fn directive(sql: &str) -> Option<Result<Directive, sqlx::Error>> {
    let sql = sql.trim();
    let sql = sql.strip_suffix(';').unwrap_or(sql).trim_end();
    let tighten_text_primary_key = sql.starts_with(SQLITE_TEXT_PRIMARY_KEY_REBUILD_PREFIX);
    if let Some(body) = sql
        .strip_prefix(SQLITE_TABLE_REBUILD_PREFIX)
        .or_else(|| sql.strip_prefix(SQLITE_TEXT_PRIMARY_KEY_REBUILD_PREFIX))
    {
        return Some((|| {
            let body = body.strip_suffix("')").ok_or_else(unsupported)?;
            let (table, before, after): (String, String, String) =
                serde_json::from_str(&body.replace("''", "'")).map_err(|_| unsupported())?;
            Ok(Directive {
                table,
                before: vec![],
                after: vec![],
                mixed: false,
                ddl: Some((before, after)),
                tighten_text_primary_key,
            })
        })());
    }
    let body = sql.strip_prefix(SQLITE_UNIQUE_REBUILD_PREFIX)?;
    Some((|| {
        let body = body.strip_suffix("')").ok_or_else(unsupported)?;
        let (table, before, after, mixed) =
            serde_json::from_str(&body.replace("''", "'")).map_err(|_| unsupported())?;
        Ok(Directive {
            table,
            before,
            after,
            mixed,
            ddl: None,
            tighten_text_primary_key: false,
        })
    })())
}
#[derive(Clone)]
pub(super) struct Token {
    pub(super) span: Range<usize>,
    pub(super) ident: Option<String>,
    pub(super) quoted: bool,
}
impl Token {
    pub(super) fn keyword(&self, word: &str) -> bool {
        !self.quoted
            && self
                .ident
                .as_deref()
                .is_some_and(|s| s.eq_ignore_ascii_case(word))
    }
}
// Token offsets retain the original bytes, including comments and expressions.
// Only identifiers and balanced delimiter boundaries are interpreted.
pub(super) fn tokens(sql: &str) -> Result<Vec<Token>, sqlx::Error> {
    let b = sql.as_bytes();
    let mut i = 0;
    let mut out = Vec::new();
    while i < b.len() {
        if b[i].is_ascii_whitespace() {
            i += 1;
            continue;
        }
        if b[i..].starts_with(b"--") {
            while i < b.len() && b[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        if b[i..].starts_with(b"/*") {
            i += 2;
            while i + 1 < b.len() && &b[i..i + 2] != b"*/" {
                i += 1;
            }
            if i + 1 >= b.len() {
                return Err(unsupported());
            }
            i += 2;
            continue;
        }
        let start = i;
        let mut quoted = false;
        let mut ident = None;
        if matches!(b[i], b'\'' | b'"' | b'`' | b'[') {
            let open = b[i];
            let close = if open == b'[' { b']' } else { open };
            i += 1;
            loop {
                if i >= b.len() {
                    return Err(unsupported());
                }
                if b[i] == close {
                    i += 1;
                    if close != b']' && i < b.len() && b[i] == close {
                        i += 1;
                        continue;
                    }
                    break;
                }
                i += 1;
            }
            if open != b'\'' {
                ident = Some(unique_identifier(&sql[start..i]).0);
                quoted = true;
            }
        } else if b[i].is_ascii_alphabetic() || b[i] == b'_' || b[i] >= 128 {
            i += 1;
            while i < b.len()
                && (b[i].is_ascii_alphanumeric() || matches!(b[i], b'_' | b'$') || b[i] >= 128)
            {
                i += 1;
            }
            ident = Some(sql[start..i].to_string());
        } else {
            i += 1;
        }
        out.push(Token {
            span: start..i,
            ident,
            quoted,
        });
    }
    Ok(out)
}
pub(super) fn punctuation(sql: &str, t: &Token, value: &str) -> bool {
    t.ident.is_none() && &sql[t.span.clone()] == value
}

#[cfg(feature = "sqlite")]
pub(in crate::graphql::orm) fn index_filter(sql: &str) -> Option<&str> {
    let ts = tokens(sql).ok()?;
    let mut depth = 0usize;
    for (offset, token) in ts.iter().enumerate() {
        if punctuation(sql, token, "(") {
            depth += 1;
        } else if punctuation(sql, token, ")") {
            depth = depth.checked_sub(1)?;
            if depth == 0 {
                let suffix = ts.get(offset + 1..)?;
                return match suffix {
                    [keyword, _, ..] if keyword.keyword("where") => {
                        Some(sql[keyword.span.end..].trim())
                    }
                    _ => None,
                };
            }
        }
    }
    None
}

#[cfg(all(test, feature = "sqlite"))]
#[test]
fn index_filter_finds_top_level_where() {
    for (sql, expected) in [
        (
            "CREATE INDEX idx ON items (key /* ) WHERE fake */) -- WHERE fake\nWHERE key > 0",
            Some("key > 0"),
        ),
        (
            "CREATE INDEX idx ON items ((lower(key)))\nwhere ((key IS NOT NULL))  ",
            Some("((key IS NOT NULL))"),
        ),
        (
            r#"CREATE INDEX "WHERE)" ON items (coalesce("key)", 'WHERE (''x'))
               WHERE "key)" IN ('WHERE (', ')')"#,
            Some(r#""key)" IN ('WHERE (', ')')"#),
        ),
        (
            "CREATE INDEX idx ON items (key) WHERE/* leading */ key IN ('x') -- trailing",
            Some("/* leading */ key IN ('x') -- trailing"),
        ),
        (
            r#"CREATE INDEX "WHERE" ON items (coalesce([WHERE(], 'WHERE )')) -- WHERE fake"#,
            None,
        ),
    ] {
        assert_eq!(index_filter(sql), expected, "{sql}");
    }
}

fn key(sql: &str, ts: &[Token]) -> Result<Option<Vec<String>>, sqlx::Error> {
    let start = if ts.first().is_some_and(|t| t.keyword("constraint")) {
        2
    } else {
        0
    };
    if !ts.get(start).is_some_and(|t| t.keyword("unique")) {
        return Ok(None);
    }
    if !ts.get(start + 1).is_some_and(|t| punctuation(sql, t, "(")) {
        return Err(unsupported());
    }
    let mut columns = Vec::new();
    let mut i = start + 2;
    loop {
        columns.push(
            ts.get(i)
                .and_then(|t| t.ident.as_ref())
                .ok_or_else(unsupported)?
                .to_ascii_lowercase(),
        );
        i += 1;
        if ts.get(i).is_some_and(|t| t.keyword("collate")) {
            i += 1;
            if ts.get(i).and_then(|t| t.ident.as_ref()).is_none() {
                return Err(unsupported());
            }
            i += 1;
        }
        if ts
            .get(i)
            .is_some_and(|t| t.keyword("asc") || t.keyword("desc"))
        {
            i += 1;
        }
        let t = ts.get(i).ok_or_else(unsupported)?;
        if punctuation(sql, t, ")") {
            break;
        }
        if !punctuation(sql, t, ",") {
            return Err(unsupported());
        }
        i += 1;
    }
    // Only ordinary column-list UNIQUE constraints, optionally ON CONFLICT.
    let tail = &ts[i + 1..];
    if !(tail.is_empty()
        || (tail.len() == 3
            && tail[0].keyword("on")
            && tail[1].keyword("conflict")
            && ["rollback", "abort", "fail", "ignore", "replace"]
                .iter()
                .any(|w| tail[2].keyword(w))))
    {
        return Err(unsupported());
    }
    Ok(Some(columns))
}
fn rewrite(sql: &str, temporary: &str, before: &Keys, after: &Keys) -> Result<String, sqlx::Error> {
    let ts = tokens(sql)?;
    if ts.len() < 5 || !ts[0].keyword("create") || !ts[1].keyword("table") {
        return Err(unsupported());
    }
    let name = if ts.get(2).is_some_and(|t| t.keyword("if")) {
        if !ts.get(3).is_some_and(|t| t.keyword("not"))
            || !ts.get(4).is_some_and(|t| t.keyword("exists"))
        {
            return Err(unsupported());
        }
        5
    } else {
        2
    };
    if ts.get(name).and_then(|t| t.ident.as_ref()).is_none()
        || !ts.get(name + 1).is_some_and(|t| punctuation(sql, t, "("))
    {
        return Err(unsupported());
    }
    let open = name + 1;
    let mut depth = 1;
    let mut begin = open + 1;
    let mut byte_begin = ts[open].span.end;
    let mut parts = Vec::new();
    let mut found = BTreeSet::new();
    let mut closing = None;
    for i in open + 1..ts.len() {
        if punctuation(sql, &ts[i], "(") {
            depth += 1;
        }
        if punctuation(sql, &ts[i], ")") {
            depth -= 1;
        }
        if depth == 0 || (depth == 1 && punctuation(sql, &ts[i], ",")) {
            if begin == i {
                return Err(unsupported());
            }
            let columns = key(sql, &ts[begin..i])?;
            if let Some(ref columns) = columns
                && columns.len() > 1
            {
                found.insert(columns.clone());
            }
            let removed = columns
                .as_ref()
                .is_some_and(|k| before.contains(k) && !after.contains(k));
            if !removed {
                parts.push(sql[byte_begin..ts[i].span.start].to_string());
            }
            if depth == 0 {
                closing = Some(i);
                break;
            }
            begin = i + 1;
            byte_begin = ts[i].span.end;
        }
    }
    let close = closing.ok_or_else(unsupported)?;
    let mut tail = &ts[close + 1..];
    if tail.last().is_some_and(|t| punctuation(sql, t, ";")) {
        tail = &tail[..tail.len() - 1];
    }
    if !(tail.is_empty() || (tail.len() == 1 && tail[0].keyword("strict"))) {
        return Err(unsupported());
    }
    // A missing physical UNIQUE is allowed only when the PK subsumed it (the
    // planner filters that case). Otherwise refuse stale/ambiguous evidence.
    if before.iter().any(|k| !found.contains(k)) {
        return Err(unsupported());
    }
    for columns in after.iter().filter(|key| !before.contains(key)) {
        if columns.len() < 2 {
            return Err(unsupported());
        }
        parts.push(format!(
            " UNIQUE ({})",
            columns
                .iter()
                .map(|s| DatabaseBackend::Sqlite.delimit_raw_identifier(s))
                .collect::<Vec<_>>()
                .join(", ")
        ));
    }
    Ok(format!(
        "CREATE TABLE main.{} ({}){}",
        DatabaseBackend::Sqlite.delimit_raw_identifier(temporary),
        parts.join(","),
        sql[ts[close].span.start..]
            .strip_prefix(')')
            .ok_or_else(unsupported)?
    ))
}

// Split only at top-level commas. The live clause bytes remain authoritative.
fn clauses(sql: &str) -> Result<(Vec<String>, String), sqlx::Error> {
    let ts = tokens(sql)?;
    if ts.len() < 4 || !ts[0].keyword("create") || !ts[1].keyword("table") {
        return Err(unsupported());
    }
    let open = ts
        .iter()
        .position(|t| punctuation(sql, t, "("))
        .ok_or_else(unsupported)?;
    let mut depth = 1;
    let mut begin = ts[open].span.end;
    let mut parts = Vec::new();
    for t in &ts[open + 1..] {
        if punctuation(sql, t, "(") {
            depth += 1;
        }
        if punctuation(sql, t, ")") {
            depth -= 1;
        }
        if depth == 0 || (depth == 1 && punctuation(sql, t, ",")) {
            parts.push(sql[begin..t.span.start].to_string());
            begin = t.span.end;
            if depth == 0 {
                return Ok((parts, sql[t.span.end..].to_string()));
            }
        }
    }
    Err(unsupported())
}
fn is_named_table_constraint(sql: &str, ts: &[Token]) -> bool {
    ts.first().is_some_and(|t| t.keyword("constraint"))
        && ts.get(1).and_then(|t| t.ident.as_ref()).is_some()
        && match ts.get(2) {
            Some(t) if t.keyword("check") || t.keyword("unique") => {
                ts.get(3).is_some_and(|open| punctuation(sql, open, "("))
            }
            Some(t) if t.keyword("foreign") || t.keyword("primary") => {
                ts.get(3).is_some_and(|key| key.keyword("key"))
                    && ts.get(4).is_some_and(|open| punctuation(sql, open, "("))
            }
            _ => false,
        }
}

fn signature(sql: &str) -> Result<Vec<String>, sqlx::Error> {
    let ts = tokens(sql)?;
    let named_constraint = is_named_table_constraint(sql, &ts);
    Ok(ts
        .iter()
        .enumerate()
        .map(|(index, t)| {
            if named_constraint && index == 1 {
                // In `CONSTRAINT <name> CHECK|UNIQUE|FOREIGN KEY|PRIMARY KEY (...)`,
                // `<name>` is always a constraint identifier, never an expression
                // literal. Normalize unquoted vs delimited forms while keeping
                // exact case and special-character semantics intact.
                let ident = t.ident.as_deref().unwrap_or("");
                return DatabaseBackend::Sqlite.delimit_raw_identifier(ident);
            }
            // SQLite accepts double-quoted string literals in some expression
            // contexts. Never fold their bytes as if proven identifiers.
            if t.quoted {
                return sql[t.span.clone()].to_string();
            }
            t.ident
                .as_ref()
                .map(|s| s.to_ascii_lowercase())
                .unwrap_or_else(|| sql[t.span.clone()].to_string())
        })
        .collect())
}
fn column_names(sql: &str) -> Result<BTreeSet<String>, sqlx::Error> {
    let (parts, _) = clauses(sql)?;
    let mut names = BTreeSet::new();
    for part in parts {
        let ts = tokens(&part)?;
        let first = ts.first().ok_or_else(unsupported)?;
        if !["constraint", "primary", "unique", "check", "foreign"]
            .iter()
            .any(|s| first.keyword(s))
        {
            names.insert(
                first
                    .ident
                    .as_ref()
                    .ok_or_else(unsupported)?
                    .to_ascii_lowercase(),
            );
        }
    }
    Ok(names)
}
fn primary_clauses(sql: &str) -> Result<BTreeSet<Vec<String>>, sqlx::Error> {
    clauses(sql)?
        .0
        .iter()
        .map(|part| signature(part))
        .collect::<Result<Vec<_>, _>>()
        .map(|parts| {
            parts
                .into_iter()
                .filter(|ts| ts.iter().any(|t| t == "primary"))
                .collect()
        })
}
fn is_table_constraint_start(ts: &[Token]) -> bool {
    ts.first().is_some_and(|first| {
        ["constraint", "primary", "unique", "check", "foreign"]
            .iter()
            .any(|word| first.keyword(word))
    })
}

fn is_synthetic_unnamed_check_name(name: &str) -> bool {
    name.strip_prefix("__sqlite_unnamed_check_")
        .is_some_and(|suffix| !suffix.is_empty() && suffix.bytes().all(|b| b.is_ascii_digit()))
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct CheckSignature {
    name: Option<String>,
    synthetic_unnamed: bool,
    expr_sig: Vec<String>,
}

impl CheckSignature {
    fn matches_live(&self, live: &CheckSignature) -> bool {
        if self.expr_sig != live.expr_sig {
            return false;
        }
        self.name == live.name || (self.synthetic_unnamed && live.name.is_none())
    }
}

fn parse_check_clause(sql: &str) -> Result<Option<CheckSignature>, sqlx::Error> {
    let ts = tokens(sql)?;
    let (name, check_index) = if ts.first().is_some_and(|t| t.keyword("constraint"))
        && let Some(ident) = ts.get(1).and_then(|t| t.ident.as_ref())
        && ts.get(2).is_some_and(|t| t.keyword("check"))
    {
        (Some(ident.clone()), 2usize)
    } else if ts.first().is_some_and(|t| t.keyword("check")) {
        (None, 0usize)
    } else {
        return Ok(None);
    };
    if !ts
        .get(check_index + 1)
        .is_some_and(|t| punctuation(sql, t, "("))
    {
        return Err(unsupported());
    }
    let mut depth = 1usize;
    let mut close = None;
    for (idx, t) in ts.iter().enumerate().skip(check_index + 2) {
        if punctuation(sql, t, "(") {
            depth += 1;
        } else if punctuation(sql, t, ")") {
            depth -= 1;
            if depth == 0 {
                close = Some(idx);
                break;
            }
        }
    }
    let Some(close) = close else {
        return Err(unsupported());
    };
    if close + 1 != ts.len() {
        return Err(unsupported());
    }
    let expr_sig = signature(&sql[ts[check_index].span.start..ts[close].span.end])?;
    let synthetic_unnamed = name.as_deref().is_some_and(is_synthetic_unnamed_check_name);
    Ok(Some(CheckSignature {
        name,
        synthetic_unnamed,
        expr_sig,
    }))
}

fn inline_check_spans(clause: &str) -> Result<Vec<Range<usize>>, sqlx::Error> {
    let ts = tokens(clause)?;
    if ts.is_empty() || is_table_constraint_start(&ts) {
        return Ok(Vec::new());
    }
    let mut spans = Vec::new();
    let mut depth = 0usize;
    let mut i = 1usize; // ts[0] is the column name.
    while i < ts.len() {
        if punctuation(clause, &ts[i], "(") {
            depth += 1;
            i += 1;
            continue;
        }
        if punctuation(clause, &ts[i], ")") {
            depth = depth.checked_sub(1).ok_or_else(unsupported)?;
            i += 1;
            continue;
        }
        if depth == 0 && ts[i].keyword("check") {
            if !ts.get(i + 1).is_some_and(|t| punctuation(clause, t, "(")) {
                return Err(unsupported());
            }
            let mut expr_depth = 1usize;
            let mut close = None;
            for (j, t) in ts.iter().enumerate().skip(i + 2) {
                if punctuation(clause, t, "(") {
                    expr_depth += 1;
                } else if punctuation(clause, t, ")") {
                    expr_depth -= 1;
                    if expr_depth == 0 {
                        close = Some(j);
                        break;
                    }
                }
            }
            let close = close.ok_or_else(unsupported)?;
            let start_tok =
                if i >= 3 && ts[i - 2].keyword("constraint") && ts[i - 1].ident.is_some() {
                    i - 2
                } else {
                    i
                };
            spans.push(ts[start_tok].span.start..ts[close].span.end);
            i = close + 1;
            continue;
        }
        i += 1;
    }
    if depth != 0 {
        return Err(unsupported());
    }
    Ok(spans)
}

fn remove_span(clause: &str, span: Range<usize>) -> String {
    let before = &clause[..span.start];
    let after = &clause[span.end..];
    let before_ends_ws = before
        .as_bytes()
        .last()
        .is_some_and(u8::is_ascii_whitespace);
    let after_starts_ws = after
        .as_bytes()
        .first()
        .is_some_and(u8::is_ascii_whitespace);
    let after_is_empty = after.trim().is_empty();

    if after_is_empty {
        // Trim only horizontal spaces/tabs immediately before the removed span;
        // never trim newlines (which may terminate a `--` line comment).
        let trimmed_before = before.trim_end_matches([' ', '\t']);
        format!("{trimmed_before}{after}")
    } else if before_ends_ws && after_starts_ws {
        let trimmed_after = after.trim_start_matches([' ', '\t']);
        format!("{before}{trimmed_after}")
    } else if !before_ends_ws && !after_starts_ws && !before.is_empty() {
        format!("{before} {after}")
    } else {
        format!("{before}{after}")
    }
}

fn remove_spans(clause: &str, spans: &[Range<usize>]) -> String {
    let mut out = clause.to_string();
    for span in spans.iter().rev() {
        out = remove_span(&out, span.clone());
    }
    out
}

enum LiveCheckMatch {
    TableClause(usize),
    Inline {
        clause_index: usize,
        span: Range<usize>,
    },
}

fn find_live_check_matches(
    live: &[String],
    target: &CheckSignature,
) -> Result<Vec<LiveCheckMatch>, sqlx::Error> {
    let mut matches = Vec::new();
    for (clause_index, clause) in live.iter().enumerate() {
        if let Some(live_check) = parse_check_clause(clause)? {
            if target.matches_live(&live_check) {
                matches.push(LiveCheckMatch::TableClause(clause_index));
            }
            continue;
        }
        for span in inline_check_spans(clause)? {
            let Some(live_check) = parse_check_clause(&clause[span.clone()])? else {
                return Err(unsupported());
            };
            if target.matches_live(&live_check) {
                matches.push(LiveCheckMatch::Inline { clause_index, span });
            }
        }
    }
    Ok(matches)
}

fn rewrite_table(
    sql: &str,
    temporary: &str,
    old: &str,
    new: &str,
    empty_primary_change: bool,
) -> Result<String, sqlx::Error> {
    // First validate the live CREATE shape/tail using the established parser.
    rewrite(sql, temporary, &vec![], &vec![])?;
    let (mut live, tail) = clauses(sql)?;
    let (old_clauses, _) = clauses(old)?;
    let (new, _) = clauses(new)?;
    let old = old_clauses
        .iter()
        .map(|s| signature(s))
        .collect::<Result<Vec<_>, _>>()?;
    let new_signatures = new
        .iter()
        .map(|s| signature(s))
        .collect::<Result<Vec<_>, _>>()?;
    let primary_members = old
        .iter()
        .filter(|s| s.iter().any(|t| t == "primary"))
        .flatten()
        .cloned()
        .collect::<BTreeSet<_>>();

    // Partition `old` clauses into retained CHECKs, removed CHECKs, and other
    // removed clauses so inline CHECKs are stripped before column matching and
    // retained inline CHECKs on altered columns are preserved faithfully.
    let mut retained_checks = Vec::new();
    let mut removed_checks = Vec::new();
    let mut removed_other = Vec::new();
    for (raw, sig) in old_clauses.iter().zip(&old) {
        if sig.is_empty() {
            return Err(unsupported());
        }
        if new_signatures.contains(sig) {
            if let Some(check) = parse_check_clause(raw)? {
                retained_checks.push(check);
            }
            continue;
        }
        // Changing primary keys could change SQLite's rowid alias contract.
        if (!empty_primary_change
            && (primary_members.contains(&sig[0]) || sig.iter().any(|s| s == "primary")))
            || sig.iter().any(|s| s == "autoincrement")
        {
            return Err(unsupported());
        }
        if let Some(check) = parse_check_clause(raw)? {
            removed_checks.push(check);
        } else {
            removed_other.push(sig);
        }
    }

    // Phase 1: Strip or remove matched CHECK constraints (table-level or inline).
    for removed_check in &removed_checks {
        let mut matches = find_live_check_matches(&live, removed_check)?;
        if matches.len() != 1 {
            return Err(unsupported());
        }
        match matches.pop().expect("single match checked above") {
            LiveCheckMatch::TableClause(index) => {
                live.remove(index);
            }
            LiveCheckMatch::Inline { clause_index, span } => {
                live[clause_index] = remove_span(&live[clause_index], span);
            }
        }
    }

    // Phase 2: Replace or remove columns and non-CHECK table constraints.
    let mut replaced = BTreeSet::new();
    for removed in removed_other {
        let column =
            !["constraint", "primary", "unique", "check", "foreign"].contains(&removed[0].as_str());
        if column {
            let replacement = new_signatures
                .iter()
                .position(|s| s.first() == removed.first());
            let mut matches: Vec<(usize, Vec<String>)> = Vec::new();
            for (i, clause) in live.iter().enumerate() {
                if signature(clause).ok().as_ref() == Some(removed) {
                    matches.push((i, Vec::new()));
                    continue;
                }
                // Only column replacements (never drops) may carry retained inline
                // CHECK constraints, and every inline CHECK on the column must be
                // proven 1-to-1 with a retained check in `old`/`new`.
                if replacement.is_some() {
                    let spans = inline_check_spans(clause)?;
                    if !spans.is_empty() {
                        let base = remove_spans(clause, &spans);
                        if signature(&base).ok().as_ref() == Some(removed) {
                            let mut preserved = Vec::with_capacity(spans.len());
                            let mut all_retained = true;
                            for span in &spans {
                                let Some(live_check) = parse_check_clause(&clause[span.clone()])?
                                else {
                                    return Err(unsupported());
                                };
                                let matching_retained = retained_checks
                                    .iter()
                                    .filter(|retained| retained.matches_live(&live_check))
                                    .collect::<Vec<_>>();
                                if matching_retained.len() != 1
                                    || find_live_check_matches(&live, matching_retained[0])?.len()
                                        != 1
                                {
                                    all_retained = false;
                                    break;
                                }
                                preserved.push(clause[span.clone()].to_string());
                            }
                            if all_retained {
                                matches.push((i, preserved));
                            }
                        }
                    }
                }
            }
            if matches.len() != 1 {
                return Err(unsupported());
            }
            let (match_index, preserved_checks) =
                matches.pop().expect("single match checked above");
            if let Some(replacement) = replacement {
                live[match_index] = if preserved_checks.is_empty() {
                    new[replacement].clone()
                } else {
                    format!(
                        "{} {}",
                        new[replacement].trim_end_matches([' ', '\t']),
                        preserved_checks.join(" ")
                    )
                };
                replaced.insert(replacement);
            } else {
                live.remove(match_index);
                if live
                    .iter()
                    .any(|s| signature(s).map_or(true, |ts| ts.contains(&removed[0])))
                {
                    return Err(unsupported());
                }
            }
        } else {
            let matches = live
                .iter()
                .enumerate()
                .filter_map(|(i, s)| (signature(s).ok().as_ref() == Some(removed)).then_some(i))
                .collect::<Vec<_>>();
            if matches.len() != 1 {
                return Err(unsupported());
            }
            live.remove(matches[0]);
        }
    }

    // Phase 3: Add new columns and constraints from `new`.
    for (i, (part, sig)) in new.iter().zip(&new_signatures).enumerate() {
        if sig.is_empty() {
            return Err(unsupported());
        }
        if !old.contains(sig) && !replaced.contains(&i) {
            if (!empty_primary_change && sig.iter().any(|s| s == "primary"))
                || sig.iter().any(|s| s == "autoincrement")
            {
                return Err(unsupported());
            }
            let column =
                !["constraint", "primary", "unique", "check", "foreign"].contains(&sig[0].as_str());
            if column {
                live.insert(0, part.clone());
            } else {
                live.push(part.clone());
            }
        }
    }
    Ok(format!(
        "CREATE TABLE main.{} ({}){}",
        DatabaseBackend::Sqlite.delimit_raw_identifier(temporary),
        live.join(","),
        tail
    ))
}

// The first token is a column identifier. Keep the quoting and case of
// everything else, especially strings that can appear in default expressions.
fn column_clause_signature(sql: &str) -> Result<Vec<String>, sqlx::Error> {
    let mut sig = signature(sql)?;
    let name = tokens(sql)?
        .into_iter()
        .next()
        .and_then(|token| token.ident)
        .ok_or_else(unsupported)?;
    sig[0] = name.to_ascii_lowercase();
    Ok(sig)
}

async fn rewrite_text_primary_key(
    conn: &mut sqlx::SqliteConnection,
    table: &str,
    temporary: &str,
    sql: &str,
    old: &str,
    new: &str,
) -> Result<String, sqlx::Error> {
    // Reuse the live CREATE validation and retain all untouched clause bytes.
    rewrite(sql, temporary, &vec![], &vec![])?;
    let (mut live, tail) = clauses(sql)?;
    let (old, _) = clauses(old)?;
    let (new, _) = clauses(new)?;
    if old.len() != new.len() || !tail.trim().is_empty() {
        return Err(unsupported());
    }

    let mut key = None;
    for (before, after) in old
        .iter()
        .zip(&new)
        .filter(|(before, after)| before != after)
    {
        let before = column_clause_signature(before)?;
        let after_sig = column_clause_signature(after)?;
        match (before.as_slice(), after_sig.as_slice()) {
            ([name, ty, primary, pk], [_, _, not, null, _, _])
                if ty == "text"
                    && primary == "primary"
                    && pk == "key"
                    && not == "not"
                    && null == "null"
                    && before[..2] == after_sig[..2]
                    && before[2..] == after_sig[4..]
                    && key.is_none() =>
            {
                key = Some(name.clone());
            }
            ([_, _, not, null, default, _, ..], [_, _, _, _])
                if before[..4] == after_sig
                    && not == "not"
                    && null == "null"
                    && default == "default" => {}
            _ => return Err(unsupported()),
        }
        let mut matches = live.iter_mut().filter(|part| {
            column_clause_signature(part).is_ok_and(|signature| signature == before)
        });
        let matching = matches.next().ok_or_else(unsupported)?;
        if matches.next().is_some() {
            return Err(unsupported());
        }
        *matching = after.clone();
    }
    let key = key.ok_or_else(unsupported)?;
    let columns: Vec<(String, String, i64, i64)> = sqlx::query_as(
        r#"SELECT name, type, "notnull", pk FROM pragma_table_xinfo(?, 'main') WHERE pk > 0"#,
    )
    .bind(table)
    .fetch_all(&mut *conn)
    .await?;
    let [(name, ty, 0, 1)] = columns.as_slice() else {
        return Err(unsupported());
    };
    if !name.eq_ignore_ascii_case(&key) || !ty.eq_ignore_ascii_case("TEXT") {
        return Err(unsupported());
    }
    let quote = |s: &str| DatabaseBackend::Sqlite.delimit_raw_identifier(s);
    let has_null_key: bool = sqlx::query_scalar(&format!(
        "SELECT EXISTS(SELECT 1 FROM main.{} WHERE {} IS NULL)",
        quote(table),
        quote(name),
    ))
    .fetch_one(&mut *conn)
    .await?;
    if has_null_key {
        return Err(sqlx::Error::Protocol(
            "SQLite primary-key tightening refused: existing rows have null keys".into(),
        ));
    }
    Ok(format!(
        "CREATE TABLE main.{} ({})",
        quote(temporary),
        live.join(",")
    ))
}

/// The foreign keys of one table that an earlier directive of the same plan
/// rebuilds, as they will be once that rebuild has run.
pub(crate) struct ScheduledForeignKeys {
    /// Table the earlier directive rebuilds.
    table: String,
    /// Referenced table and referenced columns of each foreign key the
    /// rebuilt table declares. A key that names no columns references the
    /// primary key and is not listed.
    references: Vec<(String, Vec<String>)>,
}

/// Referenced columns of every foreign key that references `table`: those the
/// catalog holds now, except that a table in `scheduled` contributes the keys
/// it will have after its own, earlier rebuild.
async fn incoming_key_columns(
    conn: &mut sqlx::SqliteConnection,
    table: &str,
    scheduled: &[ScheduledForeignKeys],
) -> Result<Vec<Vec<String>>, sqlx::Error> {
    let rows = sqlx::query(r#"SELECT m.name AS child, f.id AS id, f."to" AS target_column FROM main.sqlite_master m JOIN pragma_foreign_key_list(m.name, 'main') f WHERE m.type='table' AND f."table"=? COLLATE NOCASE ORDER BY m.name,f.id,f.seq"#).bind(table).fetch_all(&mut *conn).await?;
    let mut groups = std::collections::BTreeMap::<(String, i64), Vec<String>>::new();
    for row in rows {
        let child: String = row.try_get("child")?;
        if scheduled.iter().any(|entry| entry.table == child) {
            continue;
        }
        if let Some(column) = row.try_get::<Option<String>, _>("target_column")? {
            groups
                .entry((child, row.try_get("id")?))
                .or_default()
                .push(column);
        }
    }
    let mut keys = groups.into_values().collect::<Vec<_>>();
    // The last directive for a table decides its final shape.
    for (index, entry) in scheduled.iter().enumerate() {
        if scheduled[index + 1..]
            .iter()
            .any(|later| later.table == entry.table)
        {
            continue;
        }
        keys.extend(
            entry
                .references
                .iter()
                .filter(|(parent, _)| parent.eq_ignore_ascii_case(table))
                .map(|(_, columns)| columns.clone()),
        );
    }
    Ok(keys)
}

// Incoming FKs may belong to tables excluded by managed-table-only planning.
// Removing their only referenced key cannot preserve that enforcement contract.
//
// An FK that an earlier directive of the same plan removes does not count:
// `scheduled` carries that table's keys as its rebuild leaves them. The
// rebuild itself checks the catalog again, with nothing excused, immediately
// before it replaces the table (see `Prepared::apply`), so the removal is
// proven inside the migration transaction rather than assumed from the plan.
async fn incoming_keys_preserved(
    conn: &mut sqlx::SqliteConnection,
    table: &str,
    before: &Keys,
    after: &Keys,
    scheduled: &[ScheduledForeignKeys],
) -> Result<(), sqlx::Error> {
    let members = |key: &[String]| {
        key.iter()
            .map(|s| s.to_ascii_lowercase())
            .collect::<BTreeSet<_>>()
    };
    let removed = before
        .iter()
        .filter(|k| !after.contains(k))
        .map(|k| members(k))
        .collect::<Vec<_>>();
    if removed.is_empty() {
        return Ok(());
    }
    let primary: Vec<String> =
        sqlx::query_scalar("SELECT name FROM pragma_table_info(?, 'main') WHERE pk>0 ORDER BY pk")
            .bind(table)
            .fetch_all(&mut *conn)
            .await?;
    let primary = primary
        .into_iter()
        .map(|s| s.to_ascii_lowercase())
        .collect::<Vec<_>>();
    for columns in incoming_key_columns(conn, table, scheduled).await? {
        let columns = columns
            .iter()
            .map(|s| s.to_ascii_lowercase())
            .collect::<Vec<_>>();
        // The ORM FK contract requires an exact ordered key, even where
        // SQLite itself accepts a permuted index. Do not create a schema
        // that this workspace's introspection/validation cannot represent.
        if removed.contains(&members(&columns)) && columns != primary && !after.contains(&columns) {
            return Err(unsupported());
        }
    }
    Ok(())
}

// Incoming-key preservation is a pure catalog/schema invariant. Foreign-key
// row integrity is verified once inside the migration transaction via
// `verify_foreign_keys` (scoped to affected tables, with fail-closed unscoped
// fallback for unrecognized SQL) rather than per rebuilt table in `prepare_all`.

#[cfg(test)]
tokio::task_local! {
    pub(crate) static RECORDED_FK_CHECKS: std::cell::RefCell<Vec<String>>;
}

/// Post-DDL foreign-key verification scope for a SQLite migration executed
/// while `PRAGMA foreign_keys = OFF` is active.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ForeignKeyCheckScope {
    /// Every statement executed under `PRAGMA foreign_keys = OFF` has
    /// statically known table impact. Each entry is a lowercased table name.
    Scoped(BTreeSet<String>),
    /// At least one unrecognized or arbitrary SQL statement executed under
    /// `PRAGMA foreign_keys = OFF`; fail closed with an unscoped
    /// `PRAGMA main.foreign_key_check`.
    Unscoped,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum NonDirectiveStatementKind {
    NoForeignKeyImpact,
    MutatesTable(String),
    DropsIndex(String),
    Unknown,
}

fn strip_single_statement_tail<'a>(sql: &str, ts: &'a [Token]) -> Option<&'a [Token]> {
    let body = if ts.last().is_some_and(|t| punctuation(sql, t, ";")) {
        &ts[..ts.len() - 1]
    } else {
        ts
    };
    if body.iter().any(|t| punctuation(sql, t, ";")) {
        return None;
    }
    Some(body)
}

fn parse_main_qualified_ident(sql: &str, ts: &[Token], pos: usize) -> Option<(String, usize)> {
    if ts.get(pos).is_some_and(|t| t.keyword("main"))
        && ts.get(pos + 1).is_some_and(|t| punctuation(sql, t, "."))
    {
        let name = ts.get(pos + 2)?.ident.clone()?;
        return Some((name, pos + 3));
    }
    if ts.get(pos + 1).is_some_and(|t| punctuation(sql, t, ".")) {
        // Any schema qualifier other than `main` (e.g. `temp.` or attached DB)
        // fails closed to unscoped foreign_key_check.
        return None;
    }
    let name = ts.get(pos)?.ident.clone()?;
    Some((name, pos + 1))
}

fn is_single_create_trigger(sql: &str, ts: &[Token]) -> bool {
    if ts.len() < 6 || !ts[0].keyword("create") || !ts[1].keyword("trigger") {
        return false;
    }
    let mut pos = 2;
    if ts.get(pos).is_some_and(|t| t.keyword("if")) {
        if !ts.get(pos + 1).is_some_and(|t| t.keyword("not"))
            || !ts.get(pos + 2).is_some_and(|t| t.keyword("exists"))
        {
            return false;
        }
        pos += 3;
    }
    let Some((_, next)) = parse_main_qualified_ident(sql, ts, pos) else {
        return false;
    };
    let mut begin_index = None;
    for (idx, token) in ts.iter().enumerate().skip(next) {
        if punctuation(sql, token, ";") {
            return false;
        }
        if token.keyword("begin") {
            begin_index = Some(idx);
            break;
        }
    }
    let Some(begin_index) = begin_index else {
        return false;
    };
    let mut case_depth = 0usize;
    let mut end_index = None;
    for (idx, token) in ts.iter().enumerate().skip(begin_index + 1) {
        if token.keyword("case") {
            case_depth += 1;
        } else if token.keyword("end") {
            if case_depth > 0 {
                case_depth -= 1;
            } else {
                end_index = Some(idx);
                break;
            }
        }
    }
    let Some(end_index) = end_index else {
        return false;
    };
    let rest = &ts[end_index + 1..];
    rest.is_empty() || (rest.len() == 1 && punctuation(sql, &rest[0], ";"))
}

fn classify_non_directive_statement(sql: &str) -> NonDirectiveStatementKind {
    let trimmed = sql.trim();
    if trimmed.is_empty()
        || trimmed == "PRAGMA foreign_keys = OFF"
        || trimmed == "PRAGMA foreign_keys = ON"
    {
        return NonDirectiveStatementKind::NoForeignKeyImpact;
    }
    let Ok(ts) = tokens(trimmed) else {
        return NonDirectiveStatementKind::Unknown;
    };
    if ts.is_empty() {
        return NonDirectiveStatementKind::NoForeignKeyImpact;
    }
    if ts[0].keyword("create") && ts.get(1).is_some_and(|t| t.keyword("trigger")) {
        return if is_single_create_trigger(trimmed, &ts) {
            NonDirectiveStatementKind::NoForeignKeyImpact
        } else {
            NonDirectiveStatementKind::Unknown
        };
    }
    let Some(body) = strip_single_statement_tail(trimmed, &ts) else {
        return NonDirectiveStatementKind::Unknown;
    };
    if body.is_empty() {
        return NonDirectiveStatementKind::NoForeignKeyImpact;
    }

    // ALTER TABLE [main.]<table> ADD [COLUMN] ...
    if body[0].keyword("alter") && body.get(1).is_some_and(|t| t.keyword("table")) {
        if let Some((table, next)) = parse_main_qualified_ident(trimmed, body, 2)
            && body.get(next).is_some_and(|t| t.keyword("add"))
            && body.len() > next + 1
        {
            return NonDirectiveStatementKind::MutatesTable(table);
        }
        return NonDirectiveStatementKind::Unknown;
    }

    // CREATE [UNIQUE] INDEX [IF NOT EXISTS] [main.]<idx> ON <table> (...)
    // Adding a UNIQUE index can activate a previously unenforceable foreign
    // key targeting `<table>`, so treat `CREATE UNIQUE INDEX` as mutating
    // `<table>` (bringing `<table>` and its incoming-FK children into scope).
    if body[0].keyword("create") {
        let is_unique = body.get(1).is_some_and(|t| t.keyword("unique"));
        let mut pos = if is_unique { 2 } else { 1 };
        if body.get(pos).is_some_and(|t| t.keyword("index")) {
            pos += 1;
            if body.get(pos).is_some_and(|t| t.keyword("if")) {
                if !body.get(pos + 1).is_some_and(|t| t.keyword("not"))
                    || !body.get(pos + 2).is_some_and(|t| t.keyword("exists"))
                {
                    return NonDirectiveStatementKind::Unknown;
                }
                pos += 3;
            }
            if let Some((_, next)) = parse_main_qualified_ident(trimmed, body, pos)
                && body.get(next).is_some_and(|t| t.keyword("on"))
                && let Some(table) = body.get(next + 1).and_then(|t| t.ident.as_ref())
                && body
                    .get(next + 2)
                    .is_some_and(|t| punctuation(trimmed, t, "("))
            {
                return if is_unique {
                    NonDirectiveStatementKind::MutatesTable(table.clone())
                } else {
                    NonDirectiveStatementKind::NoForeignKeyImpact
                };
            }
            return NonDirectiveStatementKind::Unknown;
        }
        // CREATE TABLE [IF NOT EXISTS] [main.]<table> (...)
        // Explicitly rejects CREATE TEMP TABLE, CREATE VIRTUAL TABLE, and CREATE TABLE ... AS SELECT.
        if body.get(1).is_some_and(|t| t.keyword("table")) {
            let mut pos = 2;
            if body.get(pos).is_some_and(|t| t.keyword("if")) {
                if !body.get(pos + 1).is_some_and(|t| t.keyword("not"))
                    || !body.get(pos + 2).is_some_and(|t| t.keyword("exists"))
                {
                    return NonDirectiveStatementKind::Unknown;
                }
                pos += 3;
            }
            if let Some((table, next)) = parse_main_qualified_ident(trimmed, body, pos)
                && body.get(next).is_some_and(|t| punctuation(trimmed, t, "("))
            {
                return NonDirectiveStatementKind::MutatesTable(table);
            }
            return NonDirectiveStatementKind::Unknown;
        }
        return NonDirectiveStatementKind::Unknown;
    }

    // DROP INDEX / DROP TABLE / DROP TRIGGER
    if body[0].keyword("drop") {
        let Some(kind) = body.get(1) else {
            return NonDirectiveStatementKind::Unknown;
        };
        let mut pos = 2;
        if body.get(pos).is_some_and(|t| t.keyword("if")) {
            if !body.get(pos + 1).is_some_and(|t| t.keyword("exists")) {
                return NonDirectiveStatementKind::Unknown;
            }
            pos += 2;
        }
        let Some((name, end)) = parse_main_qualified_ident(trimmed, body, pos) else {
            return NonDirectiveStatementKind::Unknown;
        };
        if end != body.len() {
            return NonDirectiveStatementKind::Unknown;
        }
        if kind.keyword("index") {
            return NonDirectiveStatementKind::DropsIndex(name);
        }
        if kind.keyword("table") {
            return NonDirectiveStatementKind::MutatesTable(name);
        }
        if kind.keyword("trigger") {
            return NonDirectiveStatementKind::NoForeignKeyImpact;
        }
    }

    NonDirectiveStatementKind::Unknown
}

fn is_sqlite_internal_table(name: &str) -> bool {
    name.as_bytes()
        .get(..7)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case(b"sqlite_"))
}

async fn main_user_tables(
    conn: &mut sqlx::SqliteConnection,
) -> Result<std::collections::BTreeMap<String, String>, sqlx::Error> {
    let names: Vec<String> = sqlx::query_scalar(
        "SELECT name FROM pragma_table_list WHERE schema = 'main' AND type = 'table'",
    )
    .fetch_all(&mut *conn)
    .await?;
    let mut map = std::collections::BTreeMap::new();
    for name in names {
        if !is_sqlite_internal_table(&name) {
            map.insert(name.to_ascii_lowercase(), name);
        }
    }
    Ok(map)
}

async fn incoming_fk_child_tables(
    conn: &mut sqlx::SqliteConnection,
    target_tables_lower: &BTreeSet<String>,
) -> Result<BTreeSet<String>, sqlx::Error> {
    if target_tables_lower.is_empty() {
        return Ok(BTreeSet::new());
    }
    let rows: Vec<(String, String)> = sqlx::query_as(
        r#"SELECT DISTINCT t.name, f."table"
           FROM pragma_table_list t
           JOIN pragma_foreign_key_list(t.name, 'main') f
           WHERE t.schema = 'main' AND t.type = 'table'"#,
    )
    .fetch_all(&mut *conn)
    .await?;
    let mut children = BTreeSet::new();
    for (child, parent) in rows {
        if !is_sqlite_internal_table(&child)
            && target_tables_lower.contains(&parent.to_ascii_lowercase())
        {
            children.insert(child.to_ascii_lowercase());
        }
    }
    Ok(children)
}

/// Classify a migration's statements before executing DDL under
/// `PRAGMA foreign_keys = OFF`, returning both the verification scope and the
/// pre-DDL set of `main` child tables declaring incoming FKs to any mutated
/// table.
pub(crate) async fn plan_foreign_key_check_scope<S: AsRef<str>>(
    conn: &mut sqlx::SqliteConnection,
    statements: &[S],
    unique_rebuilds: &std::collections::BTreeMap<usize, Prepared>,
    column_drop_table: Option<&str>,
) -> Result<(ForeignKeyCheckScope, BTreeSet<String>), sqlx::Error> {
    let mut mutated_tables_lower = BTreeSet::new();
    for (index, statement) in statements.iter().enumerate() {
        if let Some(table) = column_drop_table {
            mutated_tables_lower.insert(table.to_ascii_lowercase());
            continue;
        }
        if let Some(rebuild) = unique_rebuilds.get(&index) {
            mutated_tables_lower.insert(rebuild.table.to_ascii_lowercase());
            continue;
        }
        match classify_non_directive_statement(statement.as_ref()) {
            NonDirectiveStatementKind::NoForeignKeyImpact => {}
            NonDirectiveStatementKind::MutatesTable(table) => {
                mutated_tables_lower.insert(table.to_ascii_lowercase());
            }
            NonDirectiveStatementKind::DropsIndex(index_name) => {
                let owner: Option<String> = sqlx::query_scalar(
                    "SELECT tbl_name FROM main.sqlite_master WHERE type = 'index' AND name = ? COLLATE NOCASE",
                )
                .bind(&index_name)
                .fetch_optional(&mut *conn)
                .await?;
                if let Some(table) = owner {
                    mutated_tables_lower.insert(table.to_ascii_lowercase());
                }
            }
            NonDirectiveStatementKind::Unknown => {
                return Ok((ForeignKeyCheckScope::Unscoped, BTreeSet::new()));
            }
        }
    }
    let pre_incoming = incoming_fk_child_tables(conn, &mutated_tables_lower).await?;
    Ok((
        ForeignKeyCheckScope::Scoped(mutated_tables_lower),
        pre_incoming,
    ))
}

async fn execute_foreign_key_check(
    conn: &mut sqlx::SqliteConnection,
    table: Option<&str>,
) -> Result<bool, sqlx::Error> {
    let sql = match table {
        Some(name) => format!(
            "PRAGMA main.foreign_key_check({})",
            DatabaseBackend::Sqlite.delimit_raw_identifier(name)
        ),
        None => "PRAGMA main.foreign_key_check".to_string(),
    };
    #[cfg(test)]
    {
        let _ = RECORDED_FK_CHECKS.try_with(|checks| checks.borrow_mut().push(sql.clone()));
    }
    Ok(sqlx::query(&sql)
        .persistent(false)
        .fetch_optional(&mut *conn)
        .await?
        .is_some())
}

/// Verify foreign-key integrity post-DDL inside the migration transaction.
///
/// For `Scoped(mutated_tables)`, checks `PRAGMA main.foreign_key_check(<quoted>)`
/// once for every live `main` table in
/// `mutated_tables ∪ pre_incoming_children ∪ post_incoming_children`
/// (deduplicated case-insensitively and properly double-quote escaped).
/// For `Unscoped`, fails closed with unscoped `PRAGMA main.foreign_key_check`.
pub(crate) async fn verify_foreign_keys(
    conn: &mut sqlx::SqliteConnection,
    scope: &ForeignKeyCheckScope,
    pre_incoming_children_lower: &BTreeSet<String>,
    version: &str,
) -> Result<(), sqlx::Error> {
    let failed = || {
        sqlx::Error::Protocol(format!(
            "SQLite foreign_key_check failed after controlled rebuild during migration {version}"
        ))
    };
    match scope {
        ForeignKeyCheckScope::Unscoped => {
            if execute_foreign_key_check(conn, None).await? {
                return Err(failed());
            }
        }
        ForeignKeyCheckScope::Scoped(mutated_tables_lower) => {
            if mutated_tables_lower.is_empty() && pre_incoming_children_lower.is_empty() {
                return Ok(());
            }
            let live_tables = main_user_tables(conn).await?;
            let post_incoming = incoming_fk_child_tables(conn, mutated_tables_lower).await?;
            let mut to_check = BTreeSet::new();
            for key in mutated_tables_lower
                .iter()
                .chain(pre_incoming_children_lower.iter())
                .chain(post_incoming.iter())
            {
                if live_tables.contains_key(key) {
                    to_check.insert(key.clone());
                }
            }
            for key in to_check {
                let exact_name = &live_tables[&key];
                if execute_foreign_key_check(conn, Some(exact_name)).await? {
                    return Err(failed());
                }
            }
        }
    }
    Ok(())
}

pub(crate) struct Prepared {
    table: String,
    temporary: String,
    source_sql: String,
    source_columns: Vec<String>,
    create: String,
    writable: Vec<String>,
    all: Vec<String>,
    rowid: String,
    schema_objects: Vec<String>,
    /// Composite unique keys before the rebuild.
    before: Keys,
    expected: Keys,
    sequence: Option<Option<i64>>,
    tighten_text_primary_key: bool,
    is_table_ddl_rebuild: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SqliteAffinity {
    Integer,
    Text,
    Blob,
    Real,
    Numeric,
}

/// SQLite Datatypes §3.1 column affinity from declared column type.
fn sqlite_column_affinity(declared: &str) -> SqliteAffinity {
    let upper = declared.to_ascii_uppercase();
    if upper.contains("INT") {
        SqliteAffinity::Integer
    } else if upper.contains("CHAR") || upper.contains("CLOB") || upper.contains("TEXT") {
        SqliteAffinity::Text
    } else if upper.is_empty() || upper.contains("BLOB") {
        SqliteAffinity::Blob
    } else if upper.contains("REAL") || upper.contains("FLOA") || upper.contains("DOUB") {
        SqliteAffinity::Real
    } else {
        SqliteAffinity::Numeric
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct CatalogColumnInfo {
    declared_type: String,
    pk: i64,
    hidden: i64,
}

async fn read_catalog_columns(
    conn: &mut sqlx::SqliteConnection,
    table: &str,
) -> Result<std::collections::BTreeMap<String, CatalogColumnInfo>, sqlx::Error> {
    let rows = sqlx::query(
        "SELECT name, type, pk, hidden FROM pragma_table_xinfo(?, 'main') ORDER BY cid",
    )
    .bind(table)
    .fetch_all(&mut *conn)
    .await?;
    let mut columns = std::collections::BTreeMap::new();
    for row in rows {
        let name: String = row.try_get("name")?;
        let declared_type: String = row.try_get("type")?;
        let pk: i64 = row.try_get("pk")?;
        let hidden: i64 = row.try_get("hidden")?;
        columns.insert(
            name.to_ascii_lowercase(),
            CatalogColumnInfo {
                declared_type,
                pk,
                hidden,
            },
        );
    }
    Ok(columns)
}

fn is_eligible_integer_to_real_column(
    name: &str,
    old: &CatalogColumnInfo,
    new: &CatalogColumnInfo,
) -> bool {
    if old.pk != 0
        || new.pk != 0
        || old.hidden != 0
        || new.hidden != 0
        || ["rowid", "_rowid_", "oid"]
            .iter()
            .any(|alias| name.eq_ignore_ascii_case(alias))
    {
        return false;
    }
    sqlite_column_affinity(&old.declared_type) == SqliteAffinity::Integer
        && sqlite_column_affinity(&new.declared_type) == SqliteAffinity::Real
}
pub(crate) async fn preflight<S: AsRef<str>>(
    pool: &sqlx::SqlitePool,
    statements: &[S],
) -> Result<(), sqlx::Error> {
    if !statements.iter().any(|s| directive(s.as_ref()).is_some()) {
        return Ok(());
    }
    // Preparing a rebuild reads the catalog, then compiles the replacement table inside a
    // savepoint. That writes, so it needs the write lock from the start although nothing is kept.
    let mut lease =
        crate::graphql::orm::sqlite_write_lease::SqliteWriteLease::acquire(pool).await?;
    let mut tx = lease.begin().await?;
    let prepared = prepare_all(&mut tx, statements, false).await.map(drop);
    let rolled_back = tx.rollback().await;
    lease.finish(rolled_back.is_ok()).await;
    prepared.and(rolled_back)
}

fn alter_table_add_column_target(sql: &str) -> Option<String> {
    let ts = tokens(sql).ok()?;
    if ts.len() >= 5
        && ts[0].keyword("alter")
        && ts[1].keyword("table")
        && ts[3].keyword("add")
        && ts[4].keyword("column")
    {
        return ts[2].ident.clone();
    }
    if ts.len() >= 7
        && ts[0].keyword("alter")
        && ts[1].keyword("table")
        && ts[2].keyword("main")
        && punctuation(sql, &ts[3], ".")
        && ts[5].keyword("add")
        && ts[6].keyword("column")
    {
        return ts[4].ident.clone();
    }
    None
}

/// Prepare every directive in `statements`, keyed by statement index, before
/// the executor runs any migration statement.
///
/// Callers must invoke `prepare_all` inside an enclosing transaction that is
/// rolled back on error.
///
/// Directives are prepared in plan order against the schema as it is now,
/// except that any `ALTER TABLE <table> ADD COLUMN ...` statements preceding a
/// composite-unique rebuild on that same table are staged inside a rolled-back
/// savepoint so the rebuild inspects the exact post-`ADD COLUMN` table shape.
/// Each directive also learns the foreign keys that the tables rebuilt by
/// earlier directives will be left with, so a plan that removes a child's
/// foreign key and then the parent key it referenced is not refused for a
/// constraint the plan itself removes first.
pub(crate) async fn prepare_all<S: AsRef<str>>(
    conn: &mut sqlx::SqliteConnection,
    statements: &[S],
    owned: bool,
) -> Result<std::collections::BTreeMap<usize, Prepared>, sqlx::Error> {
    let mut composite_unique_directives = std::collections::BTreeMap::<String, usize>::new();
    for (index, statement) in statements.iter().enumerate() {
        if let Some(Ok(input)) = directive(statement.as_ref())
            && input.ddl.is_none()
            && !input.mixed
        {
            composite_unique_directives.insert(input.table.to_ascii_lowercase(), index);
        }
    }
    let stage_add_columns = !composite_unique_directives.is_empty()
        && statements.iter().enumerate().any(|(index, statement)| {
            alter_table_add_column_target(statement.as_ref()).is_some_and(|target| {
                composite_unique_directives
                    .get(&target.to_ascii_lowercase())
                    .is_some_and(|&directive_index| index < directive_index)
            })
        });
    if stage_add_columns {
        sqlx::query("SAVEPOINT graphql_orm_prepare_all")
            .execute(&mut *conn)
            .await?;
    }
    let result = async {
        let mut prepared = std::collections::BTreeMap::new();
        let mut scheduled = Vec::new();
        for (index, statement) in statements.iter().enumerate() {
            if stage_add_columns
                && let Some(target) = alter_table_add_column_target(statement.as_ref())
                && composite_unique_directives
                    .get(&target.to_ascii_lowercase())
                    .is_some_and(|&directive_index| index < directive_index)
            {
                if unique_identifier(&target).1 {
                    return Err(unsupported());
                }
                let temp_shadow: i64 = sqlx::query_scalar(
                    "SELECT COUNT(*) FROM temp.sqlite_master WHERE name=? COLLATE NOCASE",
                )
                .bind(&target)
                .fetch_one(&mut *conn)
                .await?;
                if temp_shadow != 0 {
                    return Err(unsupported());
                }
                let table_info: Option<(String, i64)> = sqlx::query_as(
                    "SELECT type, wr FROM pragma_table_list() WHERE schema='main' AND name=? COLLATE NOCASE",
                )
                .bind(&target)
                .fetch_optional(&mut *conn)
                .await?;
                if !matches!(table_info, Some((ref kind, 0)) if kind == "table") {
                    return Err(unsupported());
                }
                sqlx::query(statement.as_ref()).execute(&mut *conn).await?;
                continue;
            }
            if let Some(input) = directive(statement.as_ref()) {
                let input = input?;
                if input.tighten_text_primary_key && !owned {
                    return Err(unsupported());
                }
                let scoped = input.tighten_text_primary_key;
                let rebuild = prepare_scheduled(conn, input, &scheduled)
                    .await
                    .map_err(|error| if scoped { error } else { unsupported() })?;
                scheduled.push(rebuild.scheduled_foreign_keys(conn).await?);
                prepared.insert(index, rebuild);
            }
        }
        Ok(prepared)
    }
    .await;
    if stage_add_columns {
        match sqlx::query("ROLLBACK TO graphql_orm_prepare_all")
            .execute(&mut *conn)
            .await
        {
            Ok(_) => {
                let release = sqlx::query("RELEASE graphql_orm_prepare_all")
                    .execute(&mut *conn)
                    .await;
                if result.is_ok() {
                    release?;
                }
            }
            Err(rollback_err) => {
                if result.is_ok() {
                    return Err(rollback_err);
                }
            }
        }
    }
    result
}

/// Prepare one directive on its own, against the schema as it is now.
#[cfg(test)]
pub(crate) async fn prepare(
    conn: &mut sqlx::SqliteConnection,
    input: Directive,
) -> Result<Prepared, sqlx::Error> {
    prepare_scheduled(conn, input, &[]).await
}

async fn prepare_scheduled(
    conn: &mut sqlx::SqliteConnection,
    input: Directive,
    scheduled: &[ScheduledForeignKeys],
) -> Result<Prepared, sqlx::Error> {
    let Directive {
        table,
        mut before,
        mut after,
        mixed,
        ddl,
        tighten_text_primary_key,
    } = input;
    if mixed || unique_identifier(&table).1 {
        return Err(unsupported());
    }
    let table_info: Option<(String, i64)> =
        sqlx::query_as("SELECT type, wr FROM pragma_table_list() WHERE schema='main' AND name=?")
            .bind(&table)
            .fetch_optional(&mut *conn)
            .await?;
    if !matches!(table_info,Some((ref kind,0)) if kind=="table") {
        return Err(unsupported());
    }
    let views: i64 = sqlx::query_scalar("SELECT (SELECT COUNT(*) FROM main.sqlite_master WHERE type='view') + (SELECT COUNT(*) FROM temp.sqlite_master WHERE type IN ('view','trigger'))")
        .fetch_one(&mut *conn)
        .await?;
    if views != 0 {
        return Err(unsupported());
    }
    let sql: String =
        sqlx::query_scalar("SELECT sql FROM main.sqlite_master WHERE type='table' AND name=?")
            .bind(&table)
            .fetch_one(&mut *conn)
            .await?;
    let temporary = format!("__graphql_orm_{table}_new");
    let collision: i64 = sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM main.sqlite_master WHERE name=? COLLATE NOCASE UNION ALL SELECT COUNT(*) FROM temp.sqlite_master WHERE name=? COLLATE NOCASE OR name=? COLLATE NOCASE").bind(&temporary).bind(&temporary).bind(&table).fetch_all(&mut *conn).await?.into_iter().sum();
    if collision != 0 {
        return Err(unsupported());
    }
    let create = if let Some((old, new)) = &ddl {
        before = physical_keys(conn, &table).await?.into_iter().collect();
        after = before.clone();
        let primary_change = primary_clauses(old)? != primary_clauses(new)?;
        if tighten_text_primary_key {
            rewrite_text_primary_key(conn, &table, &temporary, &sql, old, new).await?
        } else {
            if primary_change {
                // Empty is evidence about live data, never an inference from the
                // model or a reserved name. Recheck inside the apply transaction.
                let populated: bool = sqlx::query_scalar(&format!(
                    "SELECT EXISTS(SELECT 1 FROM main.{})",
                    DatabaseBackend::Sqlite.delimit_raw_identifier(&table)
                ))
                .fetch_one(&mut *conn)
                .await?;
                let incoming: i64 = sqlx::query_scalar(r#"SELECT COUNT(*) FROM main.sqlite_master m JOIN pragma_foreign_key_list(m.name, 'main') f WHERE m.type='table' AND f."table"=? COLLATE NOCASE"#).bind(&table).fetch_one(&mut *conn).await?;
                if populated
                    || incoming != 0
                    || tokens(&sql)?.iter().any(|t| t.keyword("autoincrement"))
                {
                    return Err(unsupported());
                }
            }
            rewrite_table(&sql, &temporary, old, new, primary_change)?
        }
    } else {
        rewrite(&sql, &temporary, &before, &after)?
    };
    if let Some((old, new)) = &ddl {
        let unique_clauses = |sql: &str| -> Result<BTreeSet<Vec<String>>, sqlx::Error> {
            clauses(sql)?
                .0
                .iter()
                .map(|s| signature(s))
                .collect::<Result<Vec<_>, _>>()
                .map(|parts| {
                    parts
                        .into_iter()
                        .filter(|ts| ts.iter().any(|t| t == "unique"))
                        .collect()
                })
        };
        if unique_clauses(old)? != unique_clauses(new)? {
            let incoming: i64 = sqlx::query_scalar(r#"SELECT COUNT(*) FROM main.sqlite_master m JOIN pragma_foreign_key_list(m.name, 'main') f WHERE m.type='table' AND f."table"=? COLLATE NOCASE"#).bind(&table).fetch_one(&mut *conn).await?;
            if incoming != 0 {
                return Err(unsupported());
            }
        }
    }
    incoming_keys_preserved(conn, &table, &before, &after, scheduled).await?;
    sqlx::query(&format!("EXPLAIN {create}"))
        .fetch_all(&mut *conn)
        .await
        .map_err(|_| unsupported())?;
    let columns =
        sqlx::query("SELECT name, hidden FROM pragma_table_xinfo(?, 'main') ORDER BY cid")
            .bind(&table)
            .fetch_all(&mut *conn)
            .await?;
    let mut all = Vec::new();
    let mut writable = Vec::new();
    for column in columns {
        let name: String = column.try_get("name")?;
        match column.try_get::<i64, _>("hidden")? {
            0 => writable.push(name.clone()),
            2 | 3 => {}
            _ => return Err(unsupported()),
        }
        all.push(name);
    }
    // A dropped alias still shadows the source rowid during SELECT.
    let source_columns = all.clone();
    if let Some((old, new)) = &ddl {
        let old_columns = column_names(old)?;
        let new_columns = column_names(new)?;
        let removed = old_columns.difference(&new_columns).collect::<Vec<_>>();
        if !removed.is_empty() {
            let dependent_objects: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM main.sqlite_master WHERE tbl_name=? AND type IN ('index','trigger') AND sql IS NOT NULL").bind(&table).fetch_one(&mut *conn).await?;
            let incoming: i64 = sqlx::query_scalar(r#"SELECT COUNT(*) FROM main.sqlite_master m JOIN pragma_foreign_key_list(m.name, 'main') f WHERE m.type='table' AND f."table"=? COLLATE NOCASE"#).bind(&table).fetch_one(&mut *conn).await?;
            if dependent_objects != 0 || incoming != 0 {
                return Err(unsupported());
            }
            writable.retain(|c| !removed.contains(&&c.to_ascii_lowercase()));
            all.retain(|c| !removed.contains(&&c.to_ascii_lowercase()));
        }
    }
    if after
        .iter()
        .flatten()
        .any(|key| !all.iter().any(|column| column.eq_ignore_ascii_case(key)))
    {
        return Err(unsupported());
    }
    let target_columns = ddl
        .as_ref()
        .map(|(_, new)| column_names(new))
        .transpose()?
        .unwrap_or_default();
    let rowid = ["rowid", "_rowid_", "oid"]
        .into_iter()
        .find(|name| {
            !source_columns.iter().any(|c| c.eq_ignore_ascii_case(name))
                && !target_columns.contains(*name)
        })
        .ok_or_else(unsupported)?
        .to_string();
    let schema_objects = sqlx::query_scalar("SELECT sql FROM main.sqlite_master WHERE tbl_name=? AND type IN ('index','trigger') AND sql IS NOT NULL ORDER BY type,name").bind(&table).fetch_all(&mut *conn).await?;
    let sequence = if tokens(&sql)?.iter().any(|t| t.keyword("autoincrement")) {
        Some(
            sqlx::query_scalar("SELECT seq FROM main.sqlite_sequence WHERE name=?")
                .bind(&table)
                .fetch_optional(&mut *conn)
                .await?,
        )
    } else {
        None
    };
    if physical_keys(conn, &table).await? != before.iter().cloned().collect() {
        return Err(unsupported());
    }
    Ok(Prepared {
        table,
        temporary,
        source_sql: sql,
        source_columns,
        create,
        writable,
        all,
        rowid,
        schema_objects,
        before,
        expected: after,
        sequence,
        tighten_text_primary_key,
        is_table_ddl_rebuild: ddl.is_some() && !tighten_text_primary_key,
    })
}
async fn physical_keys(
    conn: &mut sqlx::SqliteConnection,
    table: &str,
) -> Result<BTreeSet<Vec<String>>, sqlx::Error> {
    let exists: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM main.sqlite_master WHERE type='table' AND name=?)",
    )
    .bind(table)
    .fetch_one(&mut *conn)
    .await?;
    if !exists {
        return Err(unsupported());
    }
    let names: Vec<String> =
        sqlx::query_scalar("SELECT name FROM pragma_index_list(?, 'main') WHERE origin='u'")
            .bind(table)
            .fetch_all(&mut *conn)
            .await?;
    let mut keys = BTreeSet::new();
    for name in names {
        let columns: Vec<String> =
            sqlx::query_scalar("SELECT name FROM pragma_index_info(?, 'main') ORDER BY seqno")
                .bind(name)
                .fetch_all(&mut *conn)
                .await?;
        if columns.len() > 1 {
            keys.insert(
                columns
                    .into_iter()
                    .map(|s| s.to_ascii_lowercase())
                    .collect(),
            );
        }
    }
    Ok(keys)
}
// SQLite's rename can rewrite references to the temporary name in other
// schema objects. Compare their catalog definitions under the write lock.
pub(crate) async fn other_schema_objects(
    conn: &mut sqlx::SqliteConnection,
    table: &str,
) -> Result<Vec<(String, String, String, String)>, sqlx::Error> {
    sqlx::query_as(
        "SELECT type, name, tbl_name, sql FROM main.sqlite_schema
         WHERE tbl_name <> ? AND sql IS NOT NULL ORDER BY type, name",
    )
    .bind(table)
    .fetch_all(conn)
    .await
}

impl Prepared {
    /// The foreign keys this table will declare once it is rebuilt.
    ///
    /// SQLite reports them from the rebuilt table's own definition: the table
    /// is created under its temporary name inside a savepoint that is rolled
    /// back, so nothing is left behind.
    async fn scheduled_foreign_keys(
        &self,
        conn: &mut sqlx::SqliteConnection,
    ) -> Result<ScheduledForeignKeys, sqlx::Error> {
        sqlx::query("SAVEPOINT graphql_orm_scheduled_rebuild")
            .execute(&mut *conn)
            .await?;
        let read = async {
            sqlx::query(&self.create).execute(&mut *conn).await?;
            sqlx::query(
                r#"SELECT "table" AS parent, id, "to" AS target_column FROM pragma_foreign_key_list(?, 'main') ORDER BY id, seq"#,
            )
            .bind(&self.temporary)
            .fetch_all(&mut *conn)
            .await
        }
        .await;
        sqlx::query("ROLLBACK TO graphql_orm_scheduled_rebuild")
            .execute(&mut *conn)
            .await?;
        sqlx::query("RELEASE graphql_orm_scheduled_rebuild")
            .execute(&mut *conn)
            .await?;
        let mut groups = std::collections::BTreeMap::<i64, (String, Vec<String>)>::new();
        for row in read? {
            if let Some(column) = row.try_get::<Option<String>, _>("target_column")? {
                let parent: String = row.try_get("parent")?;
                groups
                    .entry(row.try_get("id")?)
                    .or_insert_with(|| (parent, Vec::new()))
                    .1
                    .push(column);
            }
        }
        Ok(ScheduledForeignKeys {
            table: self.table.clone(),
            references: groups.into_values().collect(),
        })
    }

    pub(crate) async fn apply(self, conn: &mut sqlx::SqliteConnection) -> Result<(), sqlx::Error> {
        let quote = |s: &str| DatabaseBackend::Sqlite.delimit_raw_identifier(s);
        // Preparation may have excused a foreign key that an earlier directive
        // was due to remove. That directive has run by now, so nothing is
        // excused here: the catalog must show that no remaining foreign key
        // references a key this rebuild removes.
        incoming_keys_preserved(conn, &self.table, &self.before, &self.expected, &[]).await?;
        // Fail closed if the live table shape differs from the shape inspected
        // during preparation (for example, an unstaged `ALTER TABLE` ran before
        // this rebuild directive), so a rebuild can never silently drop columns.
        let live_sql: Option<String> =
            sqlx::query_scalar("SELECT sql FROM main.sqlite_master WHERE type='table' AND name=?")
                .bind(&self.table)
                .fetch_optional(&mut *conn)
                .await?;
        if live_sql.as_deref() != Some(self.source_sql.as_str()) {
            return Err(unsupported());
        }
        let live_columns: Vec<String> =
            sqlx::query_scalar("SELECT name FROM pragma_table_xinfo(?, 'main') ORDER BY cid")
                .bind(&self.table)
                .fetch_all(&mut *conn)
                .await?;
        if live_columns != self.source_columns {
            return Err(unsupported());
        }
        let table = format!("main.{}", quote(&self.table));
        let temporary = format!("main.{}", quote(&self.temporary));
        let columns = std::iter::once(quote(&self.rowid))
            .chain(self.writable.iter().map(|s| quote(s)))
            .collect::<Vec<_>>()
            .join(", ");
        let preserved_catalog = if self.tighten_text_primary_key {
            let foreign_keys: i64 = sqlx::query_scalar("PRAGMA foreign_keys")
                .fetch_one(&mut *conn)
                .await?;
            if foreign_keys != 0 {
                return Err(unsupported());
            }
            Some(other_schema_objects(conn, &self.table).await?)
        } else {
            None
        };
        sqlx::query(&self.create).execute(&mut *conn).await?;
        sqlx::query(&format!(
            "INSERT INTO {temporary} ({columns}) SELECT {columns} FROM {table}"
        ))
        .execute(&mut *conn)
        .await?;
        let widened_columns: Vec<&str> = if self.is_table_ddl_rebuild {
            let old_info = read_catalog_columns(conn, &self.table).await?;
            let new_info = read_catalog_columns(conn, &self.temporary).await?;
            let mut widened = Vec::new();
            for col in &self.all {
                let key = col.to_ascii_lowercase();
                let (Some(old_col), Some(new_col)) = (old_info.get(&key), new_info.get(&key))
                else {
                    return Err(unsupported());
                };
                if is_eligible_integer_to_real_column(col, old_col, new_col) {
                    widened.push(col.as_str());
                }
            }
            widened
        } else {
            Vec::new()
        };
        // Generated values and SQLite storage classes must also remain exact;
        // binary comparison avoids column collations masking a changed value.
        // For non-PK columns explicitly widened from integer affinity to real
        // affinity, keep rowid + all non-widened columns under the symmetric
        // EXCEPT check (proving exact rowid set equality) and verify widened
        // columns row-by-row against the exact safe-integer range [-2^53, 2^53].
        let values = std::iter::once(quote(&self.rowid))
            .chain(
                self.all
                    .iter()
                    .filter(|c| !widened_columns.contains(&c.as_str()))
                    .flat_map(|c| {
                        [
                            format!("typeof({})", quote(c)),
                            format!("{} COLLATE BINARY", quote(c)),
                            format!("CAST({} AS BLOB)", quote(c)),
                        ]
                    }),
            )
            .collect::<Vec<_>>()
            .join(", ");
        for (left, right) in [(&table, &temporary), (&temporary, &table)] {
            let mismatch: bool = sqlx::query_scalar(&format!(
                "SELECT EXISTS(SELECT {values} FROM {left} EXCEPT SELECT {values} FROM {right})"
            ))
            .fetch_one(&mut *conn)
            .await?;
            if mismatch {
                return Err(unsupported());
            }
        }
        if !widened_columns.is_empty() {
            let rowid = quote(&self.rowid);
            let mismatch_predicates = widened_columns
                .iter()
                .map(|c| {
                    let col = quote(c);
                    let old = format!(r#""__graphql_orm_old".{col}"#);
                    let new = format!(r#""__graphql_orm_new".{col}"#);
                    format!(
                        "((\
                            typeof({old}) IS typeof({new}) \
                            AND ({old} COLLATE BINARY) IS ({new} COLLATE BINARY) \
                            AND CAST({old} AS BLOB) IS CAST({new} AS BLOB)\
                        ) OR (\
                            typeof({old}) = 'integer' \
                            AND typeof({new}) = 'real' \
                            AND {old} BETWEEN -9007199254740992 AND 9007199254740992 \
                            AND CAST({new} AS INTEGER) = {old} \
                            AND {new} = {old}\
                        )) IS NOT 1"
                    )
                })
                .collect::<Vec<_>>()
                .join(" OR ");
            let widened_mismatch: bool = sqlx::query_scalar(&format!(
                "SELECT EXISTS(\
                    SELECT 1 FROM {table} AS \"__graphql_orm_old\" \
                    JOIN {temporary} AS \"__graphql_orm_new\" \
                    ON \"__graphql_orm_old\".{rowid} = \"__graphql_orm_new\".{rowid} \
                    WHERE {mismatch_predicates}\
                )"
            ))
            .fetch_one(&mut *conn)
            .await?;
            if widened_mismatch {
                return Err(unsupported());
            }
        }
        sqlx::query(&format!("DROP TABLE {table}"))
            .execute(&mut *conn)
            .await?;
        sqlx::query(&format!(
            "ALTER TABLE {temporary} RENAME TO {}",
            quote(&self.table)
        ))
        .execute(&mut *conn)
        .await?;
        if let Some(sequence) = self.sequence {
            sqlx::query("DELETE FROM main.sqlite_sequence WHERE name=?")
                .bind(&self.table)
                .execute(&mut *conn)
                .await?;
            if let Some(sequence) = sequence {
                sqlx::query("INSERT INTO main.sqlite_sequence(name,seq) VALUES (?,?)")
                    .bind(&self.table)
                    .bind(sequence)
                    .execute(&mut *conn)
                    .await?;
            }
        }
        for sql in &self.schema_objects {
            sqlx::query(sql).execute(&mut *conn).await?;
        }
        if let Some(expected) = preserved_catalog {
            let rebuilt_sql: String = sqlx::query_scalar(
                "SELECT sql FROM main.sqlite_schema WHERE type='table' AND name=?",
            )
            .bind(&self.table)
            .fetch_one(&mut *conn)
            .await?;
            let restored_objects: Vec<String> = sqlx::query_scalar(
                "SELECT sql FROM main.sqlite_schema
                 WHERE tbl_name=? AND type IN ('index','trigger') AND sql IS NOT NULL
                 ORDER BY type,name",
            )
            .bind(&self.table)
            .fetch_all(&mut *conn)
            .await?;
            if clauses(&rebuilt_sql)? != clauses(&self.create)?
                || restored_objects != self.schema_objects
                || other_schema_objects(conn, &self.table).await? != expected
            {
                return Err(unsupported());
            }
        }
        if physical_keys(conn, &self.table).await? != self.expected.into_iter().collect() {
            return Err(unsupported());
        }
        Ok(())
    }
}

#[cfg(test)]
mod recovery_tests {
    use super::*;

    #[test]
    fn double_quoted_expression_bytes_and_primary_keys_are_not_normalized_away() {
        assert_ne!(
            signature(r#"a TEXT DEFAULT "Secret""#).unwrap(),
            signature(r#"a TEXT DEFAULT "secret""#).unwrap()
        );
        assert!(
            rewrite_table(
                "CREATE TABLE probe(id INTEGER, PRIMARY KEY(id))",
                "temporary",
                "CREATE TABLE probe(id INTEGER, PRIMARY KEY(id))",
                "CREATE TABLE probe(id TEXT, PRIMARY KEY(id))",
                false
            )
            .is_err()
        );
    }

    #[test]
    fn named_constraint_signatures_match_unquoted_and_quoted_without_weakening_guards() {
        // Legacy unquoted vs synthesized double-quoted CHECK / FOREIGN KEY / UNIQUE constraints match.
        assert_eq!(
            signature("CONSTRAINT graphql_orm_check_events_kind_one_of CHECK (kind IN ('A', 'B'))")
                .unwrap(),
            signature(
                r#"CONSTRAINT "graphql_orm_check_events_kind_one_of" CHECK (kind IN ('A', 'B'))"#
            )
            .unwrap()
        );
        assert_eq!(
            signature(
                "CONSTRAINT fk_orders_user_id_users_id FOREIGN KEY (user_id) REFERENCES users(id) ON DELETE RESTRICT"
            )
            .unwrap(),
            signature(
                r#"CONSTRAINT "fk_orders_user_id_users_id" FOREIGN KEY (user_id) REFERENCES users(id) ON DELETE RESTRICT"#
            )
            .unwrap()
        );
        assert_eq!(
            signature("CONSTRAINT legacy_uq UNIQUE (a, b)").unwrap(),
            signature(r#"CONSTRAINT "legacy_uq" UNIQUE (a, b)"#).unwrap()
        );
        assert_eq!(
            signature("CONSTRAINT MyCheck CHECK (kind IN ('A', 'B'))").unwrap(),
            signature(r#"CONSTRAINT "MyCheck" CHECK (kind IN ('A', 'B'))"#).unwrap()
        );

        // Case differences, special-character differences, and quoted literals inside CHECK remain distinct.
        assert_ne!(
            signature(r#"CONSTRAINT "MyCheck" CHECK (kind IN ('A', 'B'))"#).unwrap(),
            signature(r#"CONSTRAINT "mycheck" CHECK (kind IN ('A', 'B'))"#).unwrap()
        );
        assert_ne!(
            signature(r#"CONSTRAINT "my check" CHECK (a > 0)"#).unwrap(),
            signature(r#"CONSTRAINT "my_check" CHECK (a > 0)"#).unwrap()
        );
        assert_ne!(
            signature(r#"CONSTRAINT c1 CHECK (kind = "Secret")"#).unwrap(),
            signature(r#"CONSTRAINT "c1" CHECK (kind = "secret")"#).unwrap()
        );

        // rewrite_table replaces unquoted named UNIQUE/CHECK while preserving an unmodeled user constraint.
        let rewritten = rewrite_table(
            "CREATE TABLE events (id TEXT NOT NULL PRIMARY KEY, kind TEXT NOT NULL, CONSTRAINT graphql_orm_check_events_kind_one_of CHECK (kind IN ('A', 'B')), CONSTRAINT user_extra CHECK (length(id) > 0), CONSTRAINT legacy_uq UNIQUE (id, kind))",
            "__graphql_orm_events_new",
            r#"CREATE TABLE events (id TEXT NOT NULL PRIMARY KEY, kind TEXT NOT NULL, CONSTRAINT "graphql_orm_check_events_kind_one_of" CHECK (kind IN ('A', 'B')), CONSTRAINT "legacy_uq" UNIQUE (id, kind))"#,
            r#"CREATE TABLE events (id TEXT NOT NULL PRIMARY KEY, kind TEXT NOT NULL, CONSTRAINT "graphql_orm_check_events_kind_one_of" CHECK (kind IN ('A', 'B', 'C')))"#,
            false,
        )
        .expect("unquoted named CHECK and UNIQUE should match synthesized quoted old DDL");
        assert!(rewritten.contains("CONSTRAINT user_extra CHECK (length(id) > 0)"));
        assert!(rewritten.contains("CHECK (kind IN ('A', 'B', 'C'))"));
        assert!(!rewritten.contains("legacy_uq"));

        // Mismatched or differently cased constraint names still fail closed.
        assert!(
            rewrite_table(
                "CREATE TABLE events (id TEXT NOT NULL PRIMARY KEY, kind TEXT NOT NULL, CONSTRAINT custom_name CHECK (kind IN ('A', 'B')))",
                "__graphql_orm_events_new",
                r#"CREATE TABLE events (id TEXT NOT NULL PRIMARY KEY, kind TEXT NOT NULL, CONSTRAINT "graphql_orm_check_events_kind_one_of" CHECK (kind IN ('A', 'B')))"#,
                r#"CREATE TABLE events (id TEXT NOT NULL PRIMARY KEY, kind TEXT NOT NULL, CONSTRAINT "graphql_orm_check_events_kind_one_of" CHECK (kind IN ('A', 'B', 'C')))"#,
                false,
            )
            .is_err()
        );
        assert!(
            rewrite_table(
                r#"CREATE TABLE events (id TEXT NOT NULL PRIMARY KEY, kind TEXT NOT NULL, CONSTRAINT "MyCheck" CHECK (kind IN ('A', 'B')))"#,
                "__graphql_orm_events_new",
                r#"CREATE TABLE events (id TEXT NOT NULL PRIMARY KEY, kind TEXT NOT NULL, CONSTRAINT "mycheck" CHECK (kind IN ('A', 'B')))"#,
                r#"CREATE TABLE events (id TEXT NOT NULL PRIMARY KEY, kind TEXT NOT NULL, CONSTRAINT "mycheck" CHECK (kind IN ('A', 'B', 'C')))"#,
                false,
            )
            .is_err()
        );
    }

    #[test]
    fn inline_column_check_constraints_rewrite_and_fail_closed_strictly() {
        // 1. SetCheckConstraints + AlterColumn with unnamed inline column CHECKs.
        let rewritten = rewrite_table(
            "CREATE TABLE items (id TEXT PRIMARY KEY NOT NULL, status TEXT NOT NULL CHECK (status IN ('A', 'B')), version INTEGER NOT NULL CHECK (version >= 0))",
            "__graphql_orm_items_new",
            r#"CREATE TABLE items (id TEXT NOT NULL PRIMARY KEY, status TEXT NOT NULL, version INTEGER NOT NULL, CONSTRAINT "__sqlite_unnamed_check_0" CHECK (status IN ('A', 'B')), CONSTRAINT "__sqlite_unnamed_check_1" CHECK (version >= 0))"#,
            r#"CREATE TABLE items (id TEXT NOT NULL PRIMARY KEY, status TEXT NOT NULL, version INTEGER NOT NULL DEFAULT 0, CONSTRAINT "graphql_orm_check_items_status_one_of" CHECK (status IN ('A', 'B', 'C')), CONSTRAINT "graphql_orm_check_items_version_non_negative" CHECK (version >= 0))"#,
            false,
        )
        .expect("inline unnamed CHECKs should be stripped and replaced");
        assert!(
            rewritten.contains("id TEXT PRIMARY KEY NOT NULL"),
            "{rewritten}"
        );
        assert!(rewritten.contains("status TEXT NOT NULL,"), "{rewritten}");
        assert!(
            rewritten.contains("version INTEGER NOT NULL DEFAULT 0,"),
            "{rewritten}"
        );
        assert!(
            rewritten.contains(
                r#"CONSTRAINT "graphql_orm_check_items_status_one_of" CHECK (status IN ('A', 'B', 'C'))"#
            ),
            "{rewritten}"
        );
        assert!(
            rewritten.contains(
                r#"CONSTRAINT "graphql_orm_check_items_version_non_negative" CHECK (version >= 0)"#
            ),
            "{rewritten}"
        );

        // 2. Named inline CHECK, multiple inline CHECKs on one column, nested parens,
        //    escaped quotes, bracket/backtick identifiers, and comments inside CHECK.
        let complex = rewrite_table(
            r#"CREATE TABLE items (id TEXT PRIMARY KEY NOT NULL, note TEXT COLLATE NOCASE CONSTRAINT ck_note CHECK (note NOT IN ('CHECK (x)', 'DEFAULT 0', 'a, b', 'it''s (nested)') AND [note] <> `note` /* ) CHECK (fake) */ -- )
            ) CHECK (length(note) > 0) DEFAULT 'ok')"#,
            "__graphql_orm_items_new",
            r#"CREATE TABLE items (id TEXT NOT NULL PRIMARY KEY, note TEXT DEFAULT 'ok', CONSTRAINT "ck_note" CHECK (note NOT IN ('CHECK (x)', 'DEFAULT 0', 'a, b', 'it''s (nested)') AND [note] <> `note` /* ) CHECK (fake) */ -- )
            ), CONSTRAINT "__sqlite_unnamed_check_1" CHECK (length(note) > 0))"#,
            r#"CREATE TABLE items (id TEXT NOT NULL PRIMARY KEY, note TEXT DEFAULT 'ok', CONSTRAINT "ck_note_v2" CHECK (length(note) >= 2))"#,
            false,
        )
        .expect("named and complex inline CHECKs should strip cleanly while preserving COLLATE/DEFAULT");
        assert!(complex.contains("COLLATE NOCASE"), "{complex}");
        assert!(complex.contains("DEFAULT 'ok'"), "{complex}");
        assert!(!complex.contains("ck_note "), "{complex}");
        assert!(
            complex.contains(r#"CONSTRAINT "ck_note_v2" CHECK (length(note) >= 2)"#),
            "{complex}"
        );

        // 3. AlterColumn-only preserves a retained inline CHECK (named and unnamed).
        let retained = rewrite_table(
            "CREATE TABLE items (id TEXT PRIMARY KEY NOT NULL, version INTEGER NOT NULL CONSTRAINT ck_pos CHECK (version >= 0))",
            "__graphql_orm_items_new",
            r#"CREATE TABLE items (id TEXT NOT NULL PRIMARY KEY, version INTEGER NOT NULL, CONSTRAINT "ck_pos" CHECK (version >= 0))"#,
            r#"CREATE TABLE items (id TEXT NOT NULL PRIMARY KEY, version INTEGER NOT NULL DEFAULT 0, CONSTRAINT "ck_pos" CHECK (version >= 0))"#,
            false,
        )
        .expect("AlterColumn with retained inline CHECK should preserve the CHECK");
        assert!(
            retained.contains(
                "version INTEGER NOT NULL DEFAULT 0 CONSTRAINT ck_pos CHECK (version >= 0)"
            ),
            "{retained}"
        );

        // 4. Fail-closed: unmodeled inline CHECK on an altered column must NOT be silently dropped.
        assert!(
            rewrite_table(
                "CREATE TABLE items (id TEXT PRIMARY KEY NOT NULL, version INTEGER NOT NULL CHECK (version >= 0))",
                "__graphql_orm_items_new",
                "CREATE TABLE items (id TEXT NOT NULL PRIMARY KEY, version INTEGER NOT NULL)",
                "CREATE TABLE items (id TEXT NOT NULL PRIMARY KEY, version INTEGER NOT NULL DEFAULT 0)",
                false,
            )
            .is_err(),
            "unmodeled inline CHECK on an altered column must fail closed"
        );

        // 5. Fail-closed: dropping a column that still carries an unremoved inline CHECK.
        assert!(
            rewrite_table(
                "CREATE TABLE items (id TEXT PRIMARY KEY NOT NULL, legacy TEXT NOT NULL CHECK (legacy <> ''))",
                "__graphql_orm_items_new",
                r#"CREATE TABLE items (id TEXT NOT NULL PRIMARY KEY, legacy TEXT NOT NULL, CONSTRAINT "__sqlite_unnamed_check_0" CHECK (legacy <> ''))"#,
                r#"CREATE TABLE items (id TEXT NOT NULL PRIMARY KEY, CONSTRAINT "__sqlite_unnamed_check_0" CHECK (legacy <> ''))"#,
                false,
            )
            .is_err(),
            "dropping a column with an unremoved inline CHECK must fail closed"
        );

        // 6. Fail-closed: unmodeled GENERATED ALWAYS AS on altered column still fails closed.
        assert!(
            rewrite_table(
                "CREATE TABLE items (id TEXT PRIMARY KEY NOT NULL, v INTEGER GENERATED ALWAYS AS (1) STORED CHECK (v >= 0))",
                "__graphql_orm_items_new",
                r#"CREATE TABLE items (id TEXT NOT NULL PRIMARY KEY, v INTEGER, CONSTRAINT "__sqlite_unnamed_check_0" CHECK (v >= 0))"#,
                "CREATE TABLE items (id TEXT NOT NULL PRIMARY KEY, v INTEGER DEFAULT 0)",
                false,
            )
            .is_err(),
            "unmodeled GENERATED ALWAYS AS on altered column must fail closed"
        );

        // 7. Fail-closed: mismatched named vs unnamed inline CHECK.
        assert!(
            rewrite_table(
                "CREATE TABLE items (id TEXT PRIMARY KEY NOT NULL, version INTEGER NOT NULL CONSTRAINT ck_real CHECK (version >= 0))",
                "__graphql_orm_items_new",
                r#"CREATE TABLE items (id TEXT NOT NULL PRIMARY KEY, version INTEGER NOT NULL, CONSTRAINT "__sqlite_unnamed_check_0" CHECK (version >= 0))"#,
                "CREATE TABLE items (id TEXT NOT NULL PRIMARY KEY, version INTEGER NOT NULL)",
                false,
            )
            .is_err(),
            "synthetic unnamed CHECK must not strip a differently named inline CHECK"
        );
        assert!(
            rewrite_table(
                "CREATE TABLE items (id TEXT PRIMARY KEY NOT NULL, version INTEGER NOT NULL CHECK (version >= 0))",
                "__graphql_orm_items_new",
                r#"CREATE TABLE items (id TEXT NOT NULL PRIMARY KEY, version INTEGER NOT NULL, CONSTRAINT "ck_wrong" CHECK (version >= 0))"#,
                "CREATE TABLE items (id TEXT NOT NULL PRIMARY KEY, version INTEGER NOT NULL)",
                false,
            )
            .is_err(),
            "explicitly named CHECK must not strip an unnamed inline CHECK"
        );

        // 8. Fail-closed: ambiguous duplicate inline CHECKs.
        assert!(
            rewrite_table(
                "CREATE TABLE items (id TEXT PRIMARY KEY NOT NULL, version INTEGER NOT NULL CHECK (version >= 0) CHECK (version >= 0))",
                "__graphql_orm_items_new",
                r#"CREATE TABLE items (id TEXT NOT NULL PRIMARY KEY, version INTEGER NOT NULL, CONSTRAINT "__sqlite_unnamed_check_0" CHECK (version >= 0))"#,
                "CREATE TABLE items (id TEXT NOT NULL PRIMARY KEY, version INTEGER NOT NULL)",
                false,
            )
            .is_err(),
            "ambiguous duplicate inline CHECKs must fail closed"
        );
    }

    #[tokio::test]
    async fn live_rebuild_preserves_a_literal_delimited_dotted_column() -> Result<(), sqlx::Error> {
        let mut connection =
            <sqlx::SqliteConnection as sqlx::Connection>::connect("sqlite::memory:").await?;
        let column = r#""""a.b""""#;
        sqlx::query(&format!(
            "CREATE TABLE probe (id INTEGER PRIMARY KEY, {column} TEXT)"
        ))
        .execute(&mut connection)
        .await?;
        sqlx::query("INSERT INTO probe VALUES (1, 'kept')")
            .execute(&mut connection)
            .await?;
        let input = Directive {
            table: "probe".into(),
            before: vec![],
            after: vec![vec!["id".into(), r#""a.b""#.into()]],
            mixed: false,
            ddl: None,
            tighten_text_primary_key: false,
        };
        prepare(&mut connection, input)
            .await?
            .apply(&mut connection)
            .await?;
        let stored: String = sqlx::query_scalar(&format!("SELECT {column} FROM probe"))
            .fetch_one(&mut connection)
            .await?;
        assert_eq!(stored, "kept");
        Ok(())
    }

    #[tokio::test]
    async fn cancelled_live_column_rebuild_rolls_back_and_retries() -> Result<(), sqlx::Error> {
        for new in [
            "CREATE TABLE probe(id INTEGER PRIMARY KEY AUTOINCREMENT,a TEXT,g TEXT GENERATED ALWAYS AS (a || '!') STORED)",
            "CREATE TABLE probe(id INTEGER PRIMARY KEY AUTOINCREMENT,a TEXT NOT NULL,g TEXT GENERATED ALWAYS AS (a || '!') STORED, CHECK(a IS NOT NULL))",
            "CREATE TABLE probe(id INTEGER PRIMARY KEY AUTOINCREMENT,a TEXT NOT NULL,g TEXT GENERATED ALWAYS AS (a || '!') STORED, FOREIGN KEY(a) REFERENCES parent(id))",
        ] {
            let pool = sqlx::sqlite::SqlitePoolOptions::new()
                .max_connections(1)
                .connect("sqlite::memory:")
                .await?;
            sqlx::query("CREATE TABLE parent(id TEXT PRIMARY KEY)")
                .execute(&pool)
                .await?;
            sqlx::query("INSERT INTO parent VALUES ('kept')")
                .execute(&pool)
                .await?;
            let old = "CREATE TABLE probe(id INTEGER PRIMARY KEY AUTOINCREMENT,a TEXT NOT NULL,g TEXT GENERATED ALWAYS AS (a || '!') STORED)";
            for sql in [
                old,
                "INSERT INTO probe(id,a) VALUES (99,'kept'),(999,'deleted')",
                "DELETE FROM probe WHERE id=999",
            ] {
                sqlx::query(sql).execute(&pool).await?;
            }
            let input = move || Directive {
                table: "probe".into(),
                before: vec![],
                after: vec![],
                mixed: false,
                ddl: Some((old.into(), new.into())),
                tighten_text_primary_key: false,
            };
            let (ready, applied) = tokio::sync::oneshot::channel();
            let task_pool = pool.clone();
            let task = tokio::spawn(async move {
                let mut tx = task_pool.begin().await.unwrap();
                prepare(&mut tx, input())
                    .await
                    .unwrap()
                    .apply(&mut tx)
                    .await
                    .unwrap();
                ready.send(()).unwrap();
                std::future::pending::<()>().await;
            });
            applied.await.unwrap();
            task.abort();
            assert!(task.await.unwrap_err().is_cancelled());
            let sql: String =
                sqlx::query_scalar("SELECT sql FROM sqlite_master WHERE name='probe'")
                    .fetch_one(&pool)
                    .await?;
            assert_eq!(sql, old);
            let row: (i64, String, String) = sqlx::query_as("SELECT rowid,a,g FROM probe")
                .fetch_one(&pool)
                .await?;
            assert_eq!(row, (99, "kept".into(), "kept!".into()));
            let seq: i64 = sqlx::query_scalar("SELECT seq FROM sqlite_sequence WHERE name='probe'")
                .fetch_one(&pool)
                .await?;
            assert_eq!(seq, 999);
            let leftovers: i64 = sqlx::query_scalar(
                "SELECT COUNT(*) FROM sqlite_master WHERE name='__graphql_orm_probe_new'",
            )
            .fetch_one(&pool)
            .await?;
            assert_eq!(leftovers, 0);
            let mut tx = pool.begin().await?;
            prepare(&mut tx, input()).await?.apply(&mut tx).await?;
            tx.commit().await?;
        }
        Ok(())
    }

    #[tokio::test]
    async fn apply_fails_closed_if_live_table_shape_changes_after_prepare()
    -> Result<(), sqlx::Error> {
        let pool = sqlx::sqlite::SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await?;
        sqlx::query(
            "CREATE TABLE probe(id TEXT PRIMARY KEY NOT NULL, a TEXT NOT NULL, b TEXT NOT NULL)",
        )
        .execute(&pool)
        .await?;
        sqlx::query("INSERT INTO probe (id, a, b) VALUES ('1', 'x', 'y')")
            .execute(&pool)
            .await?;

        let input = Directive {
            table: "probe".into(),
            before: vec![],
            after: vec![vec!["a".into(), "b".into()]],
            mixed: false,
            ddl: None,
            tighten_text_primary_key: false,
        };

        let mut tx = pool.begin().await?;
        let prepared = prepare(&mut tx, input).await?;
        // Simulate an unstaged ALTER TABLE ADD COLUMN running between prepare and apply.
        sqlx::query("ALTER TABLE probe ADD COLUMN unstaged TEXT NOT NULL DEFAULT 'keep'")
            .execute(&mut *tx)
            .await?;
        let err = prepared
            .apply(&mut tx)
            .await
            .expect_err("apply must fail closed when live columns differ from prepared shape");
        assert!(
            err.to_string().contains("UnsupportedCapability"),
            "expected UnsupportedCapability, got: {err}"
        );
        // The unstaged column must still exist (never silently dropped by a rebuild).
        let cols: Vec<String> =
            sqlx::query_scalar("SELECT name FROM pragma_table_xinfo('probe', 'main') ORDER BY cid")
                .fetch_all(&mut *tx)
                .await?;
        assert_eq!(cols, vec!["id", "a", "b", "unstaged"]);
        tx.rollback().await?;
        Ok(())
    }

    #[test]
    fn sqlite_affinity_and_widening_eligibility_enforce_scope_boundaries() {
        assert_eq!(sqlite_column_affinity("INTEGER"), SqliteAffinity::Integer);
        assert_eq!(sqlite_column_affinity("bigint"), SqliteAffinity::Integer);
        assert_eq!(sqlite_column_affinity("INT2"), SqliteAffinity::Integer);
        assert_eq!(sqlite_column_affinity("REAL"), SqliteAffinity::Real);
        assert_eq!(
            sqlite_column_affinity("DOUBLE PRECISION"),
            SqliteAffinity::Real
        );
        assert_eq!(sqlite_column_affinity("float"), SqliteAffinity::Real);
        assert_eq!(sqlite_column_affinity("TEXT"), SqliteAffinity::Text);
        assert_eq!(sqlite_column_affinity("VARCHAR(64)"), SqliteAffinity::Text);
        assert_eq!(sqlite_column_affinity("BLOB"), SqliteAffinity::Blob);
        assert_eq!(sqlite_column_affinity(""), SqliteAffinity::Blob);
        assert_eq!(sqlite_column_affinity("NUMERIC"), SqliteAffinity::Numeric);
        assert_eq!(
            sqlite_column_affinity("DECIMAL(10,2)"),
            SqliteAffinity::Numeric
        );

        let col = |declared_type: &str, pk: i64, hidden: i64| CatalogColumnInfo {
            declared_type: declared_type.into(),
            pk,
            hidden,
        };

        assert!(is_eligible_integer_to_real_column(
            "amount",
            &col("INTEGER", 0, 0),
            &col("REAL", 0, 0),
        ));
        assert!(is_eligible_integer_to_real_column(
            "amount",
            &col("BIGINT", 0, 0),
            &col("DOUBLE PRECISION", 0, 0),
        ));
        // Primary keys (including INTEGER PRIMARY KEY rowid aliases) are excluded.
        assert!(!is_eligible_integer_to_real_column(
            "id",
            &col("INTEGER", 1, 0),
            &col("REAL", 1, 0),
        ));
        assert!(!is_eligible_integer_to_real_column(
            "id",
            &col("INTEGER", 1, 0),
            &col("REAL", 0, 0),
        ));
        assert!(!is_eligible_integer_to_real_column(
            "id",
            &col("INTEGER", 0, 0),
            &col("REAL", 1, 0),
        ));
        // Generated / hidden columns and rowid-alias names are excluded.
        assert!(!is_eligible_integer_to_real_column(
            "gen",
            &col("INTEGER", 0, 3),
            &col("REAL", 0, 3),
        ));
        for alias in ["rowid", "_rowid_", "oid", "ROWID"] {
            assert!(!is_eligible_integer_to_real_column(
                alias,
                &col("INTEGER", 0, 0),
                &col("REAL", 0, 0),
            ));
        }
        // Reverse and non-(INTEGER -> REAL) transitions are excluded.
        assert!(!is_eligible_integer_to_real_column(
            "amount",
            &col("REAL", 0, 0),
            &col("INTEGER", 0, 0),
        ));
        assert!(!is_eligible_integer_to_real_column(
            "amount",
            &col("TEXT", 0, 0),
            &col("REAL", 0, 0),
        ));
        assert!(!is_eligible_integer_to_real_column(
            "amount",
            &col("NUMERIC", 0, 0),
            &col("REAL", 0, 0),
        ));
        assert!(!is_eligible_integer_to_real_column(
            "amount",
            &col("INTEGER", 0, 0),
            &col("INTEGER", 0, 0),
        ));
    }

    #[tokio::test]
    async fn cancelled_integer_to_real_rebuild_rolls_back_and_retries() -> Result<(), sqlx::Error> {
        let pool = sqlx::sqlite::SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await?;
        let old =
            "CREATE TABLE probe(id INTEGER PRIMARY KEY AUTOINCREMENT, amount INTEGER NOT NULL)";
        let new = "CREATE TABLE probe(id INTEGER PRIMARY KEY AUTOINCREMENT, amount REAL NOT NULL)";
        for sql in [
            old,
            "INSERT INTO probe(id, amount) VALUES (99, 42), (999, 9007199254740992)",
            "DELETE FROM probe WHERE id = 999",
        ] {
            sqlx::query(sql).execute(&pool).await?;
        }
        let input = move || Directive {
            table: "probe".into(),
            before: vec![],
            after: vec![],
            mixed: false,
            ddl: Some((old.into(), new.into())),
            tighten_text_primary_key: false,
        };

        let (ready, applied) = tokio::sync::oneshot::channel();
        let task_pool = pool.clone();
        let task = tokio::spawn(async move {
            let mut tx = task_pool.begin().await.unwrap();
            prepare(&mut tx, input())
                .await
                .unwrap()
                .apply(&mut tx)
                .await
                .unwrap();
            ready.send(()).unwrap();
            std::future::pending::<()>().await;
        });
        applied.await.unwrap();
        task.abort();
        assert!(task.await.unwrap_err().is_cancelled());

        let sql: String = sqlx::query_scalar("SELECT sql FROM sqlite_master WHERE name = 'probe'")
            .fetch_one(&pool)
            .await?;
        assert_eq!(sql, old);
        let row: (i64, String, i64) =
            sqlx::query_as("SELECT rowid, typeof(amount), amount FROM probe")
                .fetch_one(&pool)
                .await?;
        assert_eq!(row, (99, "integer".into(), 42));
        let seq: i64 = sqlx::query_scalar("SELECT seq FROM sqlite_sequence WHERE name = 'probe'")
            .fetch_one(&pool)
            .await?;
        assert_eq!(seq, 999);
        let leftovers: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM sqlite_master WHERE name = '__graphql_orm_probe_new'",
        )
        .fetch_one(&pool)
        .await?;
        assert_eq!(leftovers, 0);

        let mut tx = pool.begin().await?;
        prepare(&mut tx, input()).await?.apply(&mut tx).await?;
        tx.commit().await?;

        let migrated: (i64, String, f64) =
            sqlx::query_as("SELECT rowid, typeof(amount), amount FROM probe")
                .fetch_one(&pool)
                .await?;
        assert_eq!(migrated, (99, "real".into(), 42.0_f64));
        Ok(())
    }

    #[test]
    fn statement_fk_scope_classifier_handles_ddl_and_fails_closed_on_raw_or_smuggled_sql() {
        assert_eq!(
            classify_non_directive_statement(""),
            NonDirectiveStatementKind::NoForeignKeyImpact
        );
        assert_eq!(
            classify_non_directive_statement("-- pure comment"),
            NonDirectiveStatementKind::NoForeignKeyImpact
        );
        assert_eq!(
            classify_non_directive_statement("PRAGMA foreign_keys = OFF"),
            NonDirectiveStatementKind::NoForeignKeyImpact
        );
        assert_eq!(
            classify_non_directive_statement("PRAGMA foreign_keys = ON"),
            NonDirectiveStatementKind::NoForeignKeyImpact
        );
        assert_eq!(
            classify_non_directive_statement("ALTER TABLE items ADD COLUMN note TEXT"),
            NonDirectiveStatementKind::MutatesTable("items".into())
        );
        assert_eq!(
            classify_non_directive_statement(
                r#"ALTER TABLE main."Parent ""A""" ADD COLUMN ref_id TEXT REFERENCES other(id);"#
            ),
            NonDirectiveStatementKind::MutatesTable(r#"Parent "A""#.into())
        );
        assert_eq!(
            classify_non_directive_statement(
                "CREATE TABLE IF NOT EXISTS main.fresh (id TEXT PRIMARY KEY)"
            ),
            NonDirectiveStatementKind::MutatesTable("fresh".into())
        );
        assert_eq!(
            classify_non_directive_statement("DROP TABLE IF EXISTS main.legacy"),
            NonDirectiveStatementKind::MutatesTable("legacy".into())
        );
        assert_eq!(
            classify_non_directive_statement(
                "CREATE UNIQUE INDEX IF NOT EXISTS idx_a ON items (a, b)"
            ),
            NonDirectiveStatementKind::MutatesTable("items".into())
        );
        assert_eq!(
            classify_non_directive_statement(
                "CREATE INDEX IF NOT EXISTS idx_plain ON items (a, b)"
            ),
            NonDirectiveStatementKind::NoForeignKeyImpact
        );
        assert_eq!(
            classify_non_directive_statement("DROP INDEX IF EXISTS main.idx_a"),
            NonDirectiveStatementKind::DropsIndex("idx_a".into())
        );
        assert_eq!(
            classify_non_directive_statement(
                "CREATE TRIGGER tr_ao BEFORE UPDATE ON items BEGIN SELECT CASE WHEN 1 THEN RAISE(ABORT, 'x') END; END;"
            ),
            NonDirectiveStatementKind::NoForeignKeyImpact
        );
        assert_eq!(
            classify_non_directive_statement("DROP TRIGGER IF EXISTS tr_ao"),
            NonDirectiveStatementKind::NoForeignKeyImpact
        );

        // Fail-closed cases: raw DML, multi-statement smuggling, temp/attached
        // schemas, CREATE TABLE AS SELECT, ALTER TABLE RENAME/DROP, arbitrary PRAGMA.
        for unknown in [
            "DELETE FROM items WHERE id = '1'",
            "UPDATE items SET a = 'x'",
            "INSERT INTO items VALUES ('1')",
            "PRAGMA writable_schema = ON",
            "pragma foreign_keys = off",
            "ALTER TABLE items RENAME TO items_old",
            "ALTER TABLE items DROP COLUMN a",
            "ALTER TABLE temp.items ADD COLUMN x TEXT",
            "CREATE TEMP TABLE scratch (id TEXT)",
            "CREATE VIRTUAL TABLE fts USING fts5(body)",
            "CREATE TABLE copy AS SELECT * FROM items",
            "ALTER TABLE items ADD COLUMN x TEXT; DELETE FROM other",
            "CREATE TRIGGER tr BEFORE UPDATE ON items BEGIN SELECT 1; END; DELETE FROM other",
            "DROP TABLE temp.scratch",
        ] {
            assert_eq!(
                classify_non_directive_statement(unknown),
                NonDirectiveStatementKind::Unknown,
                "expected Unknown for: {unknown}"
            );
        }
    }

    #[tokio::test]
    async fn n_table_rebuild_executes_single_scoped_fk_pass_not_2n_unscoped_scans()
    -> Result<(), Box<dyn std::error::Error>> {
        use crate::{
            db::Database,
            graphql::orm::{
                ApplyOptions, Migration, MigrationRunner, PlanOptions, SqliteBackend,
                introspect_sqlite_schema,
            },
        };

        let db = Database::<SqliteBackend>::connect_sqlite_with_options(
            "sqlite::memory:",
            crate::db::ConnectionOptions::default().max_connections(1),
        )
        .await?;
        for sql in [
            "CREATE TABLE t1 (id TEXT PRIMARY KEY NOT NULL, a TEXT NOT NULL, b TEXT NOT NULL)",
            "CREATE TABLE t2 (id TEXT PRIMARY KEY NOT NULL, a TEXT NOT NULL, b TEXT NOT NULL)",
            "CREATE TABLE t3 (id TEXT PRIMARY KEY NOT NULL, a TEXT NOT NULL, b TEXT NOT NULL)",
            "CREATE TABLE t4 (id TEXT PRIMARY KEY NOT NULL, a TEXT NOT NULL, b TEXT NOT NULL)",
            "CREATE TABLE t5 (id TEXT PRIMARY KEY NOT NULL, a TEXT NOT NULL, b TEXT NOT NULL)",
            "CREATE TABLE child_of_t1 (id TEXT PRIMARY KEY NOT NULL, t1_id TEXT NOT NULL REFERENCES t1(id))",
            r#"CREATE TABLE "Child ""T3""" (id TEXT PRIMARY KEY NOT NULL, t3_id TEXT NOT NULL REFERENCES T3(id))"#,
            "CREATE TABLE unrelated_a (id TEXT PRIMARY KEY NOT NULL)",
            "CREATE TABLE unrelated_b (id TEXT PRIMARY KEY NOT NULL, a_id TEXT NOT NULL REFERENCES unrelated_a(id))",
            "CREATE TABLE unrelated_c (id TEXT PRIMARY KEY NOT NULL)",
            "INSERT INTO t1 VALUES ('1','a','b')",
            "INSERT INTO t2 VALUES ('2','a','b')",
            "INSERT INTO t3 VALUES ('3','a','b')",
            "INSERT INTO t4 VALUES ('4','a','b')",
            "INSERT INTO t5 VALUES ('5','a','b')",
            "INSERT INTO child_of_t1 VALUES ('c1','1')",
            r#"INSERT INTO "Child ""T3""" VALUES ('c3','3')"#,
            "INSERT INTO unrelated_a VALUES ('ua1')",
            "INSERT INTO unrelated_b VALUES ('ub1','ua1')",
        ] {
            sqlx::query(sql).execute(db.pool()).await?;
        }

        let current = introspect_sqlite_schema(db.pool()).await?;
        let mut target = current.clone();
        target
            .tables
            .retain(|t| matches!(t.table_name.as_str(), "t1" | "t2" | "t3" | "t4" | "t5"));
        for table in &mut target.tables {
            table
                .composite_unique_indexes
                .push(vec!["a".into(), "b".into()]);
        }
        let plan = db.schema().plan_migration_with_options(
            "five-table-rebuild",
            "rebuild five tables",
            &current,
            &target,
            PlanOptions::managed_tables_only(),
        )?;
        assert_eq!(
            plan.statements
                .iter()
                .filter(|sql| directive(sql).is_some())
                .count(),
            5
        );

        // 1. Standalone preflight must run ZERO PRAGMA foreign_key_check scans.
        let preflight_checks = RECORDED_FK_CHECKS
            .scope(std::cell::RefCell::new(Vec::new()), async {
                preflight(db.pool(), &plan.statements).await?;
                Ok::<_, sqlx::Error>(RECORDED_FK_CHECKS.with(|c| c.borrow().clone()))
            })
            .await?;
        assert!(
            preflight_checks.is_empty(),
            "preflight must not execute FK data scans, got: {preflight_checks:?}"
        );

        // 2. Full apply_migration (preflight + prepare_all + apply + post-DDL)
        //    must run ZERO unscoped scans and check each affected table AT MOST ONCE
        //    (5 rebuilt tables + 2 incoming child tables = 7 scoped checks; 0 unrelated).
        let apply_checks = RECORDED_FK_CHECKS
            .scope(std::cell::RefCell::new(Vec::new()), async {
                db.schema()
                    .apply_migration(
                        &plan,
                        ApplyOptions {
                            allow_destructive: true,
                            ..Default::default()
                        },
                    )
                    .await?;
                Ok::<_, sqlx::Error>(RECORDED_FK_CHECKS.with(|c| c.borrow().clone()))
            })
            .await?;
        assert_eq!(
            apply_checks,
            vec![
                r#"PRAGMA main.foreign_key_check("Child ""T3""")"#,
                r#"PRAGMA main.foreign_key_check("child_of_t1")"#,
                r#"PRAGMA main.foreign_key_check("t1")"#,
                r#"PRAGMA main.foreign_key_check("t2")"#,
                r#"PRAGMA main.foreign_key_check("t3")"#,
                r#"PRAGMA main.foreign_key_check("t4")"#,
                r#"PRAGMA main.foreign_key_check("t5")"#,
            ],
            "expected exactly one scoped check per affected table and zero unrelated/unscoped checks"
        );

        // 3. Raw SQL under PRAGMA foreign_keys = OFF must fail closed with
        //    exactly ONE unscoped `PRAGMA main.foreign_key_check`.
        let raw_checks = RECORDED_FK_CHECKS
            .scope(std::cell::RefCell::new(Vec::new()), async {
                db.apply_migrations(&[Migration {
                    version: "raw-sql-fallback",
                    description: "raw DML under FK off",
                    statements: &[
                        "PRAGMA foreign_keys = OFF",
                        "UPDATE unrelated_c SET id = id",
                        "PRAGMA foreign_keys = ON",
                    ],
                }])
                .await?;
                Ok::<_, sqlx::Error>(RECORDED_FK_CHECKS.with(|c| c.borrow().clone()))
            })
            .await?;
        assert_eq!(raw_checks, vec!["PRAGMA main.foreign_key_check"]);

        Ok(())
    }
}
