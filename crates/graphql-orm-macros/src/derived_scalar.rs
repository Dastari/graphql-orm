//! Compile-time parser, portability validator, and code generator for
//! `#[graphql_orm(derived_scalar(...))]` declarations.
//!
//! A derived scalar defines a read-only, server-evaluated scalar over the
//! entity's own persisted columns and the bounded server clock `:now`. It
//! compiles one portable `CASE` AST into:
//! - dialect-safe parameterized SQL (SQLite, PostgreSQL, SQL Server) with bound
//!   parameters only and row-bound column qualification;
//! - exact SQL three-valued Rust evaluation on the entity struct (so GraphQL
//!   output fields, in-memory matchers, and keyset cursor values never drift
//!   from SQL);
//! - typed GraphQL filter inputs (`eq`, `ne`, `in_list`, `not_in`), ordering,
//!   and keyset cursor support with source-column field-policy authorization.

use crate::backend::BackendKind;
use crate::entity::{
    FieldMetadata, chrono_temporal_type, humanize_identifier, is_bool_type, is_string_type,
    option_inner_type, rust_ident_from_graphql_name, type_path_last_ident,
};
use crate::naming::{derived_field_name, selected_field_case_rule};
use convert_case::{Case, Casing};
use proc_macro2::{Span, TokenStream};
use quote::{format_ident, quote};
use std::collections::BTreeSet;
use syn::meta::ParseNestedMeta;
use syn::spanned::Spanned;

/// Canonical prefix distinguishing derived keyset columns from physical column
/// names in `AuthorizedKeysetEntity`.
pub(crate) const DERIVED_KEYSET_COLUMN_PREFIX: &str = "__gom_derived:";

/// Raw metadata parsed from `#[graphql_orm(derived_scalar(...))]`.
#[derive(Clone)]
pub(crate) struct DerivedScalarMetadata {
    pub(crate) name: String,
    pub(crate) name_span: Span,
    pub(crate) graphql_name: Option<String>,
    pub(crate) expression: String,
    pub(crate) expression_span: Span,
    pub(crate) enum_type: Option<syn::Path>,
    pub(crate) variants: Vec<syn::Ident>,
    pub(crate) filterable: bool,
    pub(crate) sortable: bool,
    pub(crate) read_policy: Option<String>,
    pub(crate) description: Option<String>,
}

/// Persisted column descriptor exposed by `entity.rs` / `operations.rs` for
/// resolving and type-checking a `derived_scalar` expression.
pub(crate) struct DerivedColumnInfo<'a> {
    pub(crate) rust_ident: &'a syn::Ident,
    pub(crate) rust_name: String,
    pub(crate) db_column: String,
    pub(crate) db_column_sql: String,
    pub(crate) graphql_name: String,
    pub(crate) is_optional: bool,
    pub(crate) kind: DerivedColumnKind,
    pub(crate) mssql_type: Option<String>,
    pub(crate) read_policy: Option<String>,
    pub(crate) classification: Option<String>,
    pub(crate) non_exportable: bool,
    pub(crate) sensitive: bool,
    pub(crate) graphql_readable: bool,
    pub(crate) is_relation: bool,
    pub(crate) skip_db: bool,
    pub(crate) transform_read: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DerivedColumnKind {
    Integer,
    DateText,
    ChronoUtc,
    TimeOffset,
    String,
    Bool,
    Unsupported,
}

/// Classify a struct field's Rust type + metadata for derived expression checks.
pub(crate) fn classify_column_kind(ty: &syn::Type, meta: &FieldMetadata) -> DerivedColumnKind {
    if meta.is_relation
        || meta.skip_db
        || meta.is_json_field
        || meta.spatial.is_some()
        || meta.decimal.is_some()
        || meta.mssql_money
    {
        return DerivedColumnKind::Unsupported;
    }
    let inner = option_inner_type(ty).unwrap_or(ty);
    if meta.time_offset_datetime {
        return DerivedColumnKind::TimeOffset;
    }
    if matches!(
        chrono_temporal_type(inner),
        Some("DATETIME2" | "DATETIMEOFFSET")
    ) {
        // Distinguish chrono::DateTime<Utc> from NaiveDateTime and FixedOffset.
        if let syn::Type::Path(path) = inner
            && let Some(seg) = path.path.segments.last()
            && seg.ident == "DateTime"
            && let syn::PathArguments::AngleBracketed(args) = &seg.arguments
            && let Some(syn::GenericArgument::Type(zone)) = args.args.first()
            && type_path_last_ident(zone).is_some_and(|z| z == "Utc")
        {
            return DerivedColumnKind::ChronoUtc;
        }
        return DerivedColumnKind::Unsupported;
    }
    if is_bool_type(inner) || meta.is_boolean_field {
        return DerivedColumnKind::Bool;
    }
    if is_string_type(inner) {
        if meta.is_date_field || meta.filterable.as_deref() == Some("date") {
            return DerivedColumnKind::DateText;
        }
        return DerivedColumnKind::String;
    }
    let type_name = quote! { #inner }.to_string().replace(' ', "");
    if matches!(
        type_name.as_str(),
        "i8" | "i16" | "i32" | "i64" | "isize" | "u8" | "u16" | "u32"
    ) {
        return DerivedColumnKind::Integer;
    }
    DerivedColumnKind::Unsupported
}

/// Parse `derived_scalar(...)` inside `#[graphql_orm(...)]`.
pub(crate) fn parse_derived_scalar_meta(
    meta: &ParseNestedMeta<'_>,
) -> syn::Result<DerivedScalarMetadata> {
    let mut name: Option<syn::LitStr> = None;
    let mut graphql_name: Option<String> = None;
    let mut expression: Option<syn::LitStr> = None;
    let mut enum_type: Option<syn::Path> = None;
    let mut variants: Vec<syn::Ident> = Vec::new();
    let mut variants_span: Option<Span> = None;
    let mut filterable = true;
    let mut sortable = true;
    let mut read_policy: Option<String> = None;
    let mut description: Option<String> = None;

    meta.parse_nested_meta(|option| {
        if option.path.is_ident("name") {
            let lit: syn::LitStr = option.value()?.parse()?;
            validate_derived_name(&lit.value(), lit.span())?;
            name = Some(lit);
        } else if option.path.is_ident("graphql_name") {
            let lit: syn::LitStr = option.value()?.parse()?;
            validate_derived_name(&lit.value(), lit.span())?;
            graphql_name = Some(lit.value());
        } else if option.path.is_ident("expression") {
            let lit: syn::LitStr = option.value()?.parse()?;
            expression = Some(lit);
        } else if option.path.is_ident("enum_type") {
            let lit: syn::LitStr = option.value()?.parse()?;
            let path = syn::parse_str::<syn::Path>(&lit.value()).map_err(|_| {
                syn::Error::new(
                    lit.span(),
                    "derived_scalar enum_type must be a Rust enum path",
                )
            })?;
            enum_type = Some(path);
        } else if option.path.is_ident("variants") {
            let value = option.value()?;
            let content;
            let bracket = syn::bracketed!(content in value);
            let parsed =
                syn::punctuated::Punctuated::<syn::Ident, syn::Token![,]>::parse_terminated(
                    &content,
                )?;
            if parsed.is_empty() {
                return Err(syn::Error::new(
                    bracket.span.join(),
                    "derived_scalar variants must contain at least one enum variant",
                ));
            }
            let mut seen = BTreeSet::new();
            for ident in parsed {
                if !seen.insert(ident.to_string()) {
                    return Err(syn::Error::new(
                        ident.span(),
                        format!("duplicate variant `{ident}` in derived_scalar variants"),
                    ));
                }
                variants.push(ident);
            }
            variants_span = Some(option.path.span());
        } else if option.path.is_ident("filterable") {
            if option.input.peek(syn::Token![=]) {
                let lit: syn::LitBool = option.value()?.parse()?;
                filterable = lit.value;
            } else {
                filterable = true;
            }
        } else if option.path.is_ident("sortable") {
            if option.input.peek(syn::Token![=]) {
                let lit: syn::LitBool = option.value()?.parse()?;
                sortable = lit.value;
            } else {
                sortable = true;
            }
        } else if option.path.is_ident("read_policy") {
            let lit: syn::LitStr = option.value()?.parse()?;
            let trimmed = lit.value().trim().to_owned();
            if trimmed.is_empty() {
                return Err(syn::Error::new(
                    lit.span(),
                    "derived_scalar read_policy must be non-empty",
                ));
            }
            read_policy = Some(trimmed);
        } else if option.path.is_ident("description") {
            let lit: syn::LitStr = option.value()?.parse()?;
            let text = lit.value();
            if text.trim().is_empty() || text.len() > 1024 || text.chars().any(char::is_control) {
                return Err(syn::Error::new(
                    lit.span(),
                    "derived_scalar description must be non-empty, <= 1024 bytes, and free of control characters",
                ));
            }
            description = Some(text);
        } else if option.path.is_ident("write")
            || option.path.is_ident("writable")
            || option.path.is_ident("input")
            || option.path.is_ident("input_only")
        {
            let enabled = if option.input.peek(syn::Token![=]) {
                let lit: syn::LitBool = option.value()?.parse()?;
                lit.value
            } else {
                true
            };
            if enabled {
                return Err(syn::Error::new(
                    option.path.span(),
                    "derived_scalar fields are read-only and cannot be writable or included in mutation inputs",
                ));
            }
        } else if option.path.is_ident("subscribe")
            || option.path.is_ident("subscription_filterable")
        {
            let enabled = if option.input.peek(syn::Token![=]) {
                let lit: syn::LitBool = option.value()?.parse()?;
                lit.value
            } else {
                true
            };
            if enabled {
                return Err(syn::Error::new(
                    option.path.span(),
                    "derived_scalar fields cannot subscribe as persisted scalars; use a host ComputedFieldTopic for invalidation",
                ));
            }
        } else {
            return Err(syn::Error::new(
                option.path.span(),
                "unsupported derived_scalar option; expected name, graphql_name, expression, enum_type, variants, filterable, sortable, read_policy, or description",
            ));
        }
        Ok(())
    })?;

    let name = name.ok_or_else(|| {
        syn::Error::new(
            meta.path.span(),
            "derived_scalar requires name = \"field_name\"",
        )
    })?;
    let expression = expression.ok_or_else(|| {
        syn::Error::new(
            meta.path.span(),
            "derived_scalar requires expression = \"CASE WHEN ... THEN ... ELSE ... END\"",
        )
    })?;
    if !variants.is_empty() && enum_type.is_none() {
        return Err(syn::Error::new(
            variants_span.unwrap_or_else(|| meta.path.span()),
            "derived_scalar variants requires enum_type = \"EnumType\"",
        ));
    }

    Ok(DerivedScalarMetadata {
        name: name.value(),
        name_span: name.span(),
        graphql_name,
        expression: expression.value(),
        expression_span: expression.span(),
        enum_type,
        variants,
        filterable,
        sortable,
        read_policy,
        description,
    })
}

fn validate_derived_name(value: &str, span: Span) -> syn::Result<()> {
    let mut chars = value.chars();
    let valid_start = chars
        .next()
        .is_some_and(|c| c == '_' || c.is_ascii_alphabetic());
    if !valid_start
        || !chars.all(|c| c == '_' || c.is_ascii_alphanumeric())
        || value.starts_with("__")
    {
        return Err(syn::Error::new(
            span,
            "derived_scalar name must be a non-reserved GraphQL identifier",
        ));
    }
    Ok(())
}

// ============================================================================
// Portable CASE Expression Lexer & Parser
// ============================================================================

#[derive(Clone, Debug, PartialEq, Eq)]
enum Token {
    Ident(String),
    StringLit(String),
    IntLit(i64),
    NowParam,
    LParen,
    RParen,
    Comma,
    Eq,
    Ne,
    Lt,
    Lte,
    Gt,
    Gte,
}

const FORBIDDEN_KEYWORDS: &[&str] = &[
    "SELECT",
    "FROM",
    "JOIN",
    "WHERE",
    "WITH",
    "UNION",
    "INTERSECT",
    "EXCEPT",
    "INSERT",
    "UPDATE",
    "DELETE",
    "DROP",
    "ALTER",
    "CREATE",
    "TABLE",
    "VALUES",
    "CURRENT_TIMESTAMP",
    "CURRENT_DATE",
    "CURRENT_TIME",
    "LOCALTIMESTAMP",
    "GETDATE",
    "GETUTCDATE",
    "SYSUTCDATETIME",
    "NOW",
    "DATETIME",
    "STRFTIME",
    "UNIXEPOCH",
    "CAST",
    "CONVERT",
    "COALESCE",
    "NULLIF",
    "ROWID",
    "_ROWID_",
    "OID",
];

fn lex_expression(input: &str, span: Span) -> syn::Result<Vec<Token>> {
    if input.trim().is_empty() || input.len() > 4096 || input.chars().any(char::is_control) {
        return Err(syn::Error::new(
            span,
            "derived_scalar expression must be a non-empty portable CASE expression without control characters",
        ));
    }
    let bytes = input.as_bytes();
    let mut i = 0usize;
    let mut tokens = Vec::new();
    while i < bytes.len() {
        let b = bytes[i];
        if b.is_ascii_whitespace() {
            i += 1;
            continue;
        }
        // Reject SQL comments and statement terminators.
        if b == b';'
            || (b == b'-' && bytes.get(i + 1) == Some(&b'-'))
            || (b == b'/' && bytes.get(i + 1) == Some(&b'*'))
            || (b == b'*' && bytes.get(i + 1) == Some(&b'/'))
        {
            return Err(syn::Error::new(
                span,
                "derived_scalar expression cannot contain SQL comments or statement separators",
            ));
        }
        // Reject raw backend placeholders and table qualification.
        if matches!(b, b'?' | b'$' | b'@' | b'.' | b'"' | b'[' | b']' | b'`') {
            return Err(syn::Error::new(
                span,
                "derived_scalar expression must be portable: use bare column names and :now (no raw placeholders, quoted dialects, or table qualifiers)",
            ));
        }
        if b == b':' {
            if bytes.get(i + 1) == Some(&b':') {
                return Err(syn::Error::new(
                    span,
                    "derived_scalar expression cannot use backend-specific :: type casts",
                ));
            }
            let start = i + 1;
            let mut end = start;
            while end < bytes.len() && (bytes[end].is_ascii_alphanumeric() || bytes[end] == b'_') {
                end += 1;
            }
            let name = &input[start..end];
            if name != "now" {
                return Err(syn::Error::new(
                    span,
                    format!(
                        "derived_scalar only supports the bounded server clock parameter :now (found `:{name}`)"
                    ),
                ));
            }
            tokens.push(Token::NowParam);
            i = end;
            continue;
        }
        if b == b'\'' {
            i += 1;
            let mut value = String::new();
            let mut closed = false;
            while i < bytes.len() {
                if bytes[i] == b'\'' {
                    if bytes.get(i + 1) == Some(&b'\'') {
                        value.push('\'');
                        i += 2;
                        continue;
                    }
                    i += 1;
                    closed = true;
                    break;
                }
                let ch = input[i..].chars().next().ok_or_else(|| {
                    syn::Error::new(span, "unterminated string literal in derived_scalar")
                })?;
                value.push(ch);
                i += ch.len_utf8();
            }
            if !closed {
                return Err(syn::Error::new(
                    span,
                    "unterminated string literal in derived_scalar expression",
                ));
            }
            tokens.push(Token::StringLit(value));
            continue;
        }
        if b == b'(' {
            tokens.push(Token::LParen);
            i += 1;
            continue;
        }
        if b == b')' {
            tokens.push(Token::RParen);
            i += 1;
            continue;
        }
        if b == b',' {
            tokens.push(Token::Comma);
            i += 1;
            continue;
        }
        if b == b'=' {
            tokens.push(Token::Eq);
            i += 1;
            continue;
        }
        if b == b'!' && bytes.get(i + 1) == Some(&b'=') {
            tokens.push(Token::Ne);
            i += 2;
            continue;
        }
        if b == b'<' {
            if bytes.get(i + 1) == Some(&b'=') {
                tokens.push(Token::Lte);
                i += 2;
            } else if bytes.get(i + 1) == Some(&b'>') {
                tokens.push(Token::Ne);
                i += 2;
            } else {
                tokens.push(Token::Lt);
                i += 1;
            }
            continue;
        }
        if b == b'>' {
            if bytes.get(i + 1) == Some(&b'=') {
                tokens.push(Token::Gte);
                i += 2;
            } else {
                tokens.push(Token::Gt);
                i += 1;
            }
            continue;
        }
        if b.is_ascii_digit() || (b == b'-' && bytes.get(i + 1).is_some_and(u8::is_ascii_digit)) {
            let start = i;
            if b == b'-' {
                i += 1;
            }
            while i < bytes.len() && bytes[i].is_ascii_digit() {
                i += 1;
            }
            let num: i64 = input[start..i].parse().map_err(|_| {
                syn::Error::new(
                    span,
                    format!(
                        "integer literal `{}` out of i64 range in derived_scalar",
                        &input[start..i]
                    ),
                )
            })?;
            tokens.push(Token::IntLit(num));
            continue;
        }
        if b.is_ascii_alphabetic() || b == b'_' {
            let start = i;
            while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                i += 1;
            }
            let word = &input[start..i];
            let upper = word.to_ascii_uppercase();
            if FORBIDDEN_KEYWORDS.contains(&upper.as_str()) {
                return Err(syn::Error::new(
                    span,
                    format!(
                        "non-portable SQL construct `{word}` is not allowed in derived_scalar expressions; use portable CASE comparisons over the entity's own columns and :now"
                    ),
                ));
            }
            // Reject any function call syntax `ident(...)` except SQL keywords
            // like `NOT (...)`, `AND (...)`, `OR (...)`, `IN (...)`.
            let mut look = i;
            while look < bytes.len() && bytes[look].is_ascii_whitespace() {
                look += 1;
            }
            if bytes.get(look) == Some(&b'(')
                && !matches!(upper.as_str(), "NOT" | "AND" | "OR" | "IN" | "WHEN")
            {
                return Err(syn::Error::new(
                    span,
                    format!(
                        "non-portable SQL function call `{word}(...)` is not allowed in derived_scalar expressions; use portable CASE comparisons over the entity's own columns and :now"
                    ),
                ));
            }
            tokens.push(Token::Ident(word.to_owned()));
            continue;
        }
        return Err(syn::Error::new(
            span,
            format!(
                "unsupported token `{}` in derived_scalar expression",
                input[i..].chars().next().unwrap_or('?')
            ),
        ));
    }
    Ok(tokens)
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum ParsedOutcome {
    Ident(String),
    StringLit(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum ParsedLiteral {
    String(String),
    Int(i64),
    Bool(bool),
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum ParsedOperand {
    Column(String),
    Clock,
    Literal(ParsedLiteral),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CompareOp {
    Eq,
    Ne,
    Lt,
    Lte,
    Gt,
    Gte,
}

impl CompareOp {
    fn sql(self) -> &'static str {
        match self {
            Self::Eq => "=",
            Self::Ne => "!=",
            Self::Lt => "<",
            Self::Lte => "<=",
            Self::Gt => ">",
            Self::Gte => ">=",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum ParsedBoolExpr {
    Or(Box<ParsedBoolExpr>, Box<ParsedBoolExpr>),
    And(Box<ParsedBoolExpr>, Box<ParsedBoolExpr>),
    Not(Box<ParsedBoolExpr>),
    IsNull(String, bool /* negated */),
    Compare {
        lhs: ParsedOperand,
        op: CompareOp,
        rhs: ParsedOperand,
    },
    InList {
        column: String,
        negated: bool,
        values: Vec<ParsedLiteral>,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct ParsedCaseExpr {
    branches: Vec<(ParsedBoolExpr, ParsedOutcome)>,
    else_outcome: ParsedOutcome,
}

struct Parser<'a> {
    tokens: &'a [Token],
    pos: usize,
    span: Span,
}

impl<'a> Parser<'a> {
    fn peek(&self) -> Option<&'a Token> {
        self.tokens.get(self.pos)
    }

    fn is_kw(&self, kw: &str) -> bool {
        matches!(self.peek(), Some(Token::Ident(w)) if w.eq_ignore_ascii_case(kw))
    }

    fn eat_kw(&mut self, kw: &str) -> bool {
        if self.is_kw(kw) {
            self.pos += 1;
            true
        } else {
            false
        }
    }

    fn expect_kw(&mut self, kw: &str) -> syn::Result<()> {
        if self.eat_kw(kw) {
            Ok(())
        } else {
            Err(syn::Error::new(
                self.span,
                format!("expected `{kw}` in derived_scalar CASE expression"),
            ))
        }
    }

    fn parse_case(&mut self) -> syn::Result<ParsedCaseExpr> {
        self.expect_kw("CASE")?;
        let mut branches = Vec::new();
        while self.eat_kw("WHEN") {
            let cond = self.parse_or()?;
            self.expect_kw("THEN")?;
            let outcome = self.parse_outcome()?;
            branches.push((cond, outcome));
        }
        if branches.is_empty() {
            return Err(syn::Error::new(
                self.span,
                "derived_scalar CASE expression requires at least one WHEN ... THEN ... branch",
            ));
        }
        if !self.eat_kw("ELSE") {
            return Err(syn::Error::new(
                self.span,
                "derived_scalar CASE expression requires an ELSE branch so every row has a non-null derived value",
            ));
        }
        let else_outcome = self.parse_outcome()?;
        self.expect_kw("END")?;
        if self.pos != self.tokens.len() {
            return Err(syn::Error::new(
                self.span,
                "unexpected trailing tokens after END in derived_scalar expression",
            ));
        }
        Ok(ParsedCaseExpr {
            branches,
            else_outcome,
        })
    }

    fn parse_outcome(&mut self) -> syn::Result<ParsedOutcome> {
        match self.peek() {
            Some(Token::Ident(ident)) => {
                if matches!(
                    ident.to_ascii_uppercase().as_str(),
                    "CASE" | "WHEN" | "THEN" | "ELSE" | "END" | "NULL"
                ) {
                    return Err(syn::Error::new(
                        self.span,
                        format!(
                            "invalid derived_scalar CASE outcome `{ident}`; expected an enum variant name or string literal"
                        ),
                    ));
                }
                self.pos += 1;
                Ok(ParsedOutcome::Ident(ident.clone()))
            }
            Some(Token::StringLit(lit)) => {
                self.pos += 1;
                Ok(ParsedOutcome::StringLit(lit.clone()))
            }
            _ => Err(syn::Error::new(
                self.span,
                "derived_scalar CASE outcome must be an enum variant name or string literal",
            )),
        }
    }

    fn parse_or(&mut self) -> syn::Result<ParsedBoolExpr> {
        let mut expr = self.parse_and()?;
        while self.eat_kw("OR") {
            let rhs = self.parse_and()?;
            expr = ParsedBoolExpr::Or(Box::new(expr), Box::new(rhs));
        }
        Ok(expr)
    }

    fn parse_and(&mut self) -> syn::Result<ParsedBoolExpr> {
        let mut expr = self.parse_not()?;
        while self.eat_kw("AND") {
            let rhs = self.parse_not()?;
            expr = ParsedBoolExpr::And(Box::new(expr), Box::new(rhs));
        }
        Ok(expr)
    }

    fn parse_not(&mut self) -> syn::Result<ParsedBoolExpr> {
        if self.eat_kw("NOT") {
            let inner = self.parse_not()?;
            return Ok(ParsedBoolExpr::Not(Box::new(inner)));
        }
        self.parse_primary()
    }

    fn parse_primary(&mut self) -> syn::Result<ParsedBoolExpr> {
        if matches!(self.peek(), Some(Token::LParen)) {
            self.pos += 1;
            let inner = self.parse_or()?;
            if !matches!(self.peek(), Some(Token::RParen)) {
                return Err(syn::Error::new(
                    self.span,
                    "unclosed parenthesis in derived_scalar expression",
                ));
            }
            self.pos += 1;
            return Ok(inner);
        }
        let lhs = self.parse_operand()?;
        if self.eat_kw("IS") {
            let negated = self.eat_kw("NOT");
            self.expect_kw("NULL")?;
            let ParsedOperand::Column(col) = lhs else {
                return Err(syn::Error::new(
                    self.span,
                    "IS [NOT] NULL in derived_scalar must test a persisted column",
                ));
            };
            return Ok(ParsedBoolExpr::IsNull(col, negated));
        }
        let not_in = if self.is_kw("NOT") {
            self.pos += 1;
            self.expect_kw("IN")?;
            Some(true)
        } else if self.eat_kw("IN") {
            Some(false)
        } else {
            None
        };
        if let Some(negated) = not_in {
            let ParsedOperand::Column(column) = lhs else {
                return Err(syn::Error::new(
                    self.span,
                    "IN / NOT IN in derived_scalar must test a persisted column",
                ));
            };
            if !matches!(self.peek(), Some(Token::LParen)) {
                return Err(syn::Error::new(
                    self.span,
                    "IN / NOT IN in derived_scalar requires a parenthesized literal list",
                ));
            }
            self.pos += 1;
            let mut values = Vec::new();
            loop {
                values.push(self.parse_literal()?);
                if matches!(self.peek(), Some(Token::Comma)) {
                    self.pos += 1;
                    continue;
                }
                break;
            }
            if !matches!(self.peek(), Some(Token::RParen)) {
                return Err(syn::Error::new(
                    self.span,
                    "unclosed IN (...) list in derived_scalar expression",
                ));
            }
            self.pos += 1;
            return Ok(ParsedBoolExpr::InList {
                column,
                negated,
                values,
            });
        }
        let op = match self.peek() {
            Some(Token::Eq) => CompareOp::Eq,
            Some(Token::Ne) => CompareOp::Ne,
            Some(Token::Lt) => CompareOp::Lt,
            Some(Token::Lte) => CompareOp::Lte,
            Some(Token::Gt) => CompareOp::Gt,
            Some(Token::Gte) => CompareOp::Gte,
            _ => {
                return Err(syn::Error::new(
                    self.span,
                    "expected comparison operator (=, !=, <, <=, >, >=), IS [NOT] NULL, or [NOT] IN in derived_scalar expression",
                ));
            }
        };
        self.pos += 1;
        let rhs = self.parse_operand()?;
        Ok(ParsedBoolExpr::Compare { lhs, op, rhs })
    }

    fn parse_operand(&mut self) -> syn::Result<ParsedOperand> {
        match self.peek() {
            Some(Token::NowParam) => {
                self.pos += 1;
                Ok(ParsedOperand::Clock)
            }
            Some(Token::StringLit(s)) => {
                self.pos += 1;
                Ok(ParsedOperand::Literal(ParsedLiteral::String(s.clone())))
            }
            Some(Token::IntLit(v)) => {
                self.pos += 1;
                Ok(ParsedOperand::Literal(ParsedLiteral::Int(*v)))
            }
            Some(Token::Ident(ident)) => {
                let upper = ident.to_ascii_uppercase();
                if upper == "TRUE" {
                    self.pos += 1;
                    return Ok(ParsedOperand::Literal(ParsedLiteral::Bool(true)));
                }
                if upper == "FALSE" {
                    self.pos += 1;
                    return Ok(ParsedOperand::Literal(ParsedLiteral::Bool(false)));
                }
                if matches!(
                    upper.as_str(),
                    "CASE"
                        | "WHEN"
                        | "THEN"
                        | "ELSE"
                        | "END"
                        | "AND"
                        | "OR"
                        | "NOT"
                        | "IS"
                        | "NULL"
                        | "IN"
                ) {
                    return Err(syn::Error::new(
                        self.span,
                        format!(
                            "unexpected SQL keyword `{ident}` where column or literal was expected"
                        ),
                    ));
                }
                self.pos += 1;
                Ok(ParsedOperand::Column(ident.clone()))
            }
            _ => Err(syn::Error::new(
                self.span,
                "expected column name, :now, or literal in derived_scalar expression",
            )),
        }
    }

    fn parse_literal(&mut self) -> syn::Result<ParsedLiteral> {
        match self.parse_operand()? {
            ParsedOperand::Literal(lit) => Ok(lit),
            _ => Err(syn::Error::new(
                self.span,
                "IN (...) list in derived_scalar accepts constant literals only",
            )),
        }
    }
}

// ============================================================================
// Resolved AST & Code Generation
// ============================================================================

#[derive(Clone, Debug)]
enum ResolvedOutcome {
    Enum { variant: syn::Ident, rank: i64 },
    String(String),
}

#[derive(Clone, Debug)]
enum ResolvedOperand {
    Column(usize),
    Clock(DerivedColumnKind, Option<String> /* mssql_type */),
    Literal(ParsedLiteral),
}

#[derive(Clone, Debug)]
enum ResolvedBoolExpr {
    Or(Box<ResolvedBoolExpr>, Box<ResolvedBoolExpr>),
    And(Box<ResolvedBoolExpr>, Box<ResolvedBoolExpr>),
    Not(Box<ResolvedBoolExpr>),
    IsNull {
        col: usize,
        negated: bool,
    },
    Compare {
        lhs: ResolvedOperand,
        op: CompareOp,
        rhs: ResolvedOperand,
    },
    InList {
        col: usize,
        negated: bool,
        values: Vec<ParsedLiteral>,
    },
}

/// Fully validated, typed derived scalar ready for macro code generation.
pub(crate) struct ResolvedDerivedScalar {
    pub(crate) rust_ident: syn::Ident,
    pub(crate) rust_name: String,
    pub(crate) graphql_name: String,
    pub(crate) keyset_column: String,
    pub(crate) filter_struct_name: syn::Ident,
    pub(crate) enum_type: Option<syn::Path>,
    /// Ordered variants (for enum-valued derived scalars); index is SQL rank.
    pub(crate) enum_variants: Vec<syn::Ident>,
    pub(crate) filterable: bool,
    pub(crate) sortable: bool,
    pub(crate) read_policy: Option<String>,
    pub(crate) description: String,
    pub(crate) name_span: Span,
    pub(crate) uses_clock: bool,
    pub(crate) referenced_column_indices: Vec<usize>,
    branches: Vec<(ResolvedBoolExpr, ResolvedOutcome)>,
    else_outcome: ResolvedOutcome,
}

impl ResolvedDerivedScalar {
    /// Rust output type tokens (`EnumPath` or `String`).
    pub(crate) fn output_type_tokens(&self) -> TokenStream {
        match &self.enum_type {
            Some(path) => quote! { #path },
            None => quote! { ::std::string::String },
        }
    }

    /// Name of the generated Rust evaluation method on the entity struct.
    pub(crate) fn eval_method_ident(&self) -> syn::Ident {
        format_ident!("eval_{}", self.rust_ident)
    }

    /// Name of the generated hidden SQL expression renderer method on the entity struct.
    pub(crate) fn sql_expr_method_ident(&self) -> syn::Ident {
        format_ident!("__gom_derived_sql_{}", self.rust_ident)
    }

    /// Name of the generated hidden keyset value extractor on the entity struct.
    pub(crate) fn keyset_value_method_ident(&self) -> syn::Ident {
        format_ident!("__gom_derived_keyset_value_{}", self.rust_ident)
    }

    /// All GraphQL field API names that must be authorized when filtering,
    /// ordering, or reading this derived scalar (itself + every source column).
    pub(crate) fn authorized_api_names(&self, columns: &[DerivedColumnInfo<'_>]) -> Vec<String> {
        let mut names = vec![self.graphql_name.clone()];
        for &idx in &self.referenced_column_indices {
            let api = &columns[idx].graphql_name;
            if !names.contains(api) {
                names.push(api.clone());
            }
        }
        names
    }
}

/// Parse, validate, and resolve all `derived_scalar(...)` declarations on an entity.
pub(crate) fn resolve_derived_scalars(
    struct_name: &syn::Ident,
    declarations: &[DerivedScalarMetadata],
    columns: &[DerivedColumnInfo<'_>],
    graphql_rename_fields: Option<&str>,
    serde_rename_all: Option<&str>,
) -> syn::Result<Vec<ResolvedDerivedScalar>> {
    let mut resolved = Vec::with_capacity(declarations.len());
    let mut seen_rust_names: BTreeSet<String> =
        columns.iter().map(|c| c.rust_name.clone()).collect();
    let mut seen_graphql_names: BTreeSet<String> =
        columns.iter().map(|c| c.graphql_name.clone()).collect();

    for decl in declarations {
        let rust_ident = rust_ident_from_graphql_name(&decl.name, decl.name_span)?;
        let rust_name = rust_ident.to_string();
        let graphql_name = decl.graphql_name.clone().unwrap_or_else(|| {
            derived_field_name(&rust_name, graphql_rename_fields, serde_rename_all)
        });
        if !seen_rust_names.insert(rust_name.clone()) {
            return Err(syn::Error::new(
                decl.name_span,
                format!(
                    "derived_scalar `{}` conflicts with an existing field or derived scalar",
                    decl.name
                ),
            ));
        }
        if !seen_graphql_names.insert(graphql_name.clone()) {
            return Err(syn::Error::new(
                decl.name_span,
                format!(
                    "derived_scalar GraphQL name `{graphql_name}` conflicts with an existing field or derived scalar"
                ),
            ));
        }

        let tokens = lex_expression(&decl.expression, decl.expression_span)?;
        let mut parser = Parser {
            tokens: &tokens,
            pos: 0,
            span: decl.expression_span,
        };
        let parsed = parser.parse_case()?;

        // Determine ordered enum variants (if enum-valued).
        let mut enum_variants = decl.variants.clone();
        let mut resolve_outcome = |outcome: &ParsedOutcome| -> syn::Result<ResolvedOutcome> {
            match (&decl.enum_type, outcome) {
                (Some(_), ParsedOutcome::Ident(name)) => {
                    if !decl.variants.is_empty() {
                        let Some(rank) = enum_variants.iter().position(|v| *v == name) else {
                            return Err(syn::Error::new(
                                decl.expression_span,
                                format!(
                                    "derived_scalar CASE outcome `{name}` is not listed in variants = [...]"
                                ),
                            ));
                        };
                        Ok(ResolvedOutcome::Enum {
                            variant: enum_variants[rank].clone(),
                            rank: rank as i64,
                        })
                    } else if let Some(rank) = enum_variants.iter().position(|v| *v == name) {
                        Ok(ResolvedOutcome::Enum {
                            variant: enum_variants[rank].clone(),
                            rank: rank as i64,
                        })
                    } else {
                        let ident = syn::Ident::new(name, decl.expression_span);
                        let rank = enum_variants.len() as i64;
                        enum_variants.push(ident.clone());
                        Ok(ResolvedOutcome::Enum {
                            variant: ident,
                            rank,
                        })
                    }
                }
                (Some(_), ParsedOutcome::StringLit(lit)) => Err(syn::Error::new(
                    decl.expression_span,
                    format!(
                        "derived_scalar with enum_type expects bare Rust variant names in THEN/ELSE (found string literal `'{lit}'`)"
                    ),
                )),
                (None, ParsedOutcome::StringLit(lit)) => Ok(ResolvedOutcome::String(lit.clone())),
                (None, ParsedOutcome::Ident(ident)) => Err(syn::Error::new(
                    decl.expression_span,
                    format!(
                        "derived_scalar without enum_type expects string literals in THEN/ELSE (found `{ident}`; add enum_type = \"...\" for enum variants)"
                    ),
                )),
            }
        };

        let mut referenced_cols = BTreeSet::new();
        let mut uses_clock = false;
        let mut resolved_branches = Vec::with_capacity(parsed.branches.len());
        for (cond, outcome) in &parsed.branches {
            let resolved_cond = resolve_bool_expr(
                cond,
                columns,
                decl.expression_span,
                &mut referenced_cols,
                &mut uses_clock,
            )?;
            let resolved_out = resolve_outcome(outcome)?;
            resolved_branches.push((resolved_cond, resolved_out));
        }
        let else_outcome = resolve_outcome(&parsed.else_outcome)?;

        let filter_struct_name = format_ident!(
            "{}{}Filter",
            struct_name,
            rust_name.to_case(Case::Pascal),
            span = decl.name_span
        );
        let description = decl
            .description
            .clone()
            .unwrap_or_else(|| format!("Server-derived {}", humanize_identifier(&rust_name)));
        let keyset_column = format!("{DERIVED_KEYSET_COLUMN_PREFIX}{rust_name}");

        resolved.push(ResolvedDerivedScalar {
            rust_ident,
            rust_name,
            graphql_name,
            keyset_column,
            filter_struct_name,
            enum_type: decl.enum_type.clone(),
            enum_variants,
            filterable: decl.filterable,
            sortable: decl.sortable,
            read_policy: decl.read_policy.clone(),
            description,
            name_span: decl.name_span,
            uses_clock,
            referenced_column_indices: referenced_cols.into_iter().collect(),
            branches: resolved_branches,
            else_outcome,
        });
    }

    Ok(resolved)
}

fn find_readable_column(
    name: &str,
    columns: &[DerivedColumnInfo<'_>],
    span: Span,
) -> syn::Result<usize> {
    let idx = columns
        .iter()
        .position(|c| c.rust_name == name)
        .or_else(|| columns.iter().position(|c| c.db_column == name))
        .ok_or_else(|| {
            syn::Error::new(
                span,
                format!("derived_scalar expression references unknown column `{name}`"),
            )
        })?;
    let col = &columns[idx];
    if col.is_relation || col.skip_db {
        return Err(syn::Error::new(
            span,
            format!(
                "derived_scalar expression can only read persisted scalar columns on the entity (found `{name}`)"
            ),
        ));
    }
    if col.transform_read {
        return Err(syn::Error::new(
            span,
            format!("derived_scalar expression cannot read column `{name}` with a read transform"),
        ));
    }
    if !col.graphql_readable {
        return Err(syn::Error::new(
            span,
            format!(
                "derived_scalar expression cannot read private or non-readable column `{name}` (would expose it as a filter/order oracle)"
            ),
        ));
    }
    Ok(idx)
}

fn resolve_bool_expr(
    expr: &ParsedBoolExpr,
    columns: &[DerivedColumnInfo<'_>],
    span: Span,
    referenced_cols: &mut BTreeSet<usize>,
    uses_clock: &mut bool,
) -> syn::Result<ResolvedBoolExpr> {
    match expr {
        ParsedBoolExpr::Or(a, b) => Ok(ResolvedBoolExpr::Or(
            Box::new(resolve_bool_expr(
                a,
                columns,
                span,
                referenced_cols,
                uses_clock,
            )?),
            Box::new(resolve_bool_expr(
                b,
                columns,
                span,
                referenced_cols,
                uses_clock,
            )?),
        )),
        ParsedBoolExpr::And(a, b) => Ok(ResolvedBoolExpr::And(
            Box::new(resolve_bool_expr(
                a,
                columns,
                span,
                referenced_cols,
                uses_clock,
            )?),
            Box::new(resolve_bool_expr(
                b,
                columns,
                span,
                referenced_cols,
                uses_clock,
            )?),
        )),
        ParsedBoolExpr::Not(inner) => Ok(ResolvedBoolExpr::Not(Box::new(resolve_bool_expr(
            inner,
            columns,
            span,
            referenced_cols,
            uses_clock,
        )?))),
        ParsedBoolExpr::IsNull(name, negated) => {
            let idx = find_readable_column(name, columns, span)?;
            referenced_cols.insert(idx);
            Ok(ResolvedBoolExpr::IsNull {
                col: idx,
                negated: *negated,
            })
        }
        ParsedBoolExpr::InList {
            column,
            negated,
            values,
        } => {
            let idx = find_readable_column(column, columns, span)?;
            let kind = columns[idx].kind;
            for lit in values {
                ensure_literal_matches_column(kind, lit, column, span)?;
            }
            referenced_cols.insert(idx);
            Ok(ResolvedBoolExpr::InList {
                col: idx,
                negated: *negated,
                values: values.clone(),
            })
        }
        ParsedBoolExpr::Compare { lhs, op, rhs } => match (lhs, rhs) {
            (ParsedOperand::Column(col_name), ParsedOperand::Clock) => {
                let idx = find_readable_column(col_name, columns, span)?;
                let col = &columns[idx];
                ensure_clock_compatible(col.kind, col_name, span)?;
                referenced_cols.insert(idx);
                *uses_clock = true;
                Ok(ResolvedBoolExpr::Compare {
                    lhs: ResolvedOperand::Column(idx),
                    op: *op,
                    rhs: ResolvedOperand::Clock(col.kind, col.mssql_type.clone()),
                })
            }
            (ParsedOperand::Clock, ParsedOperand::Column(col_name)) => {
                let idx = find_readable_column(col_name, columns, span)?;
                let col = &columns[idx];
                ensure_clock_compatible(col.kind, col_name, span)?;
                referenced_cols.insert(idx);
                *uses_clock = true;
                Ok(ResolvedBoolExpr::Compare {
                    lhs: ResolvedOperand::Clock(col.kind, col.mssql_type.clone()),
                    op: *op,
                    rhs: ResolvedOperand::Column(idx),
                })
            }
            (ParsedOperand::Column(col_name), ParsedOperand::Literal(lit)) => {
                let idx = find_readable_column(col_name, columns, span)?;
                ensure_literal_matches_column(columns[idx].kind, lit, col_name, span)?;
                referenced_cols.insert(idx);
                Ok(ResolvedBoolExpr::Compare {
                    lhs: ResolvedOperand::Column(idx),
                    op: *op,
                    rhs: ResolvedOperand::Literal(lit.clone()),
                })
            }
            (ParsedOperand::Literal(lit), ParsedOperand::Column(col_name)) => {
                let idx = find_readable_column(col_name, columns, span)?;
                ensure_literal_matches_column(columns[idx].kind, lit, col_name, span)?;
                referenced_cols.insert(idx);
                Ok(ResolvedBoolExpr::Compare {
                    lhs: ResolvedOperand::Literal(lit.clone()),
                    op: *op,
                    rhs: ResolvedOperand::Column(idx),
                })
            }
            (ParsedOperand::Column(a), ParsedOperand::Column(b)) => {
                let idx_a = find_readable_column(a, columns, span)?;
                let idx_b = find_readable_column(b, columns, span)?;
                if columns[idx_a].kind == DerivedColumnKind::Unsupported
                    || columns[idx_a].kind != columns[idx_b].kind
                {
                    return Err(syn::Error::new(
                        span,
                        format!(
                            "derived_scalar cannot compare columns `{a}` and `{b}` of different or unsupported scalar types"
                        ),
                    ));
                }
                referenced_cols.insert(idx_a);
                referenced_cols.insert(idx_b);
                Ok(ResolvedBoolExpr::Compare {
                    lhs: ResolvedOperand::Column(idx_a),
                    op: *op,
                    rhs: ResolvedOperand::Column(idx_b),
                })
            }
            _ => Err(syn::Error::new(
                span,
                "derived_scalar comparisons must reference at least one persisted column on the entity",
            )),
        },
    }
}

fn ensure_clock_compatible(kind: DerivedColumnKind, col_name: &str, span: Span) -> syn::Result<()> {
    match kind {
        DerivedColumnKind::Integer
        | DerivedColumnKind::DateText
        | DerivedColumnKind::ChronoUtc
        | DerivedColumnKind::TimeOffset => Ok(()),
        DerivedColumnKind::String => Err(syn::Error::new(
            span,
            format!(
                "comparing :now against String column `{col_name}` requires #[date_field] or #[filterable(type = \"date\")] (canonical UTC RFC 3339), or an integer epoch / DateTime<Utc> / OffsetDateTime column"
            ),
        )),
        _ => Err(syn::Error::new(
            span,
            format!("derived_scalar cannot compare :now against column `{col_name}` of this type"),
        )),
    }
}

fn parse_ascii_digits_u32(bytes: &[u8]) -> Option<u32> {
    let mut acc: u32 = 0;
    for &b in bytes {
        if !b.is_ascii_digit() {
            return None;
        }
        acc = acc.checked_mul(10)?.checked_add(u32::from(b - b'0'))?;
    }
    Some(acc)
}

fn is_leap_year(year: i32) -> bool {
    (year % 4 == 0 && year % 100 != 0) || year % 400 == 0
}

fn days_in_month(year: i32, month: u32) -> Option<u32> {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => Some(31),
        4 | 6 | 9 | 11 => Some(30),
        2 => Some(if is_leap_year(year) { 29 } else { 28 }),
        _ => None,
    }
}

/// Howard Hinnant's Gregorian civil-date to days-since-Unix-epoch conversion.
fn days_from_civil(year: i32, month: u32, day: u32) -> i64 {
    let y = i64::from(year) - i64::from(month <= 2);
    let era = y.div_euclid(400);
    let yoe = y - era * 400; // [0, 399]
    let m = i64::from(month);
    let doy = (153 * (m + if m > 2 { -3 } else { 9 }) + 2) / 5 + i64::from(day) - 1; // [0, 365]
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy; // [0, 146096]
    era * 146_097 + doe - 719_468
}

/// Howard Hinnant's days-since-Unix-epoch to Gregorian civil `(year, month, day)`.
fn civil_from_days(z: i64) -> (i32, u32, u32) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097; // [0, 146096]
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365; // [0, 399]
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100); // [0, 365]
    let mp = (5 * doy + 2) / 153; // [0, 11]
    let d = doy - (153 * mp + 2) / 5 + 1; // [1, 31]
    let m = mp + if mp < 10 { 3 } else { -9 }; // [1, 12]
    let year = y + i64::from(m <= 2);
    (year as i32, m as u32, d as u32)
}

/// Validate and canonicalize a `DateText` literal at macro-expansion time using
/// the exact same grammar as `graphql_orm::graphql::orm::__gom_parse_temporal_instant`.
///
/// Returns canonical UTC `YYYY-MM-DDTHH:MM:SS.ffffffZ` (microsecond precision,
/// truncated) or a static diagnostic explaining why the literal is invalid.
fn parse_temporal_literal_utc(text: &str) -> Result<String, &'static str> {
    let trimmed = text.trim_matches(|c: char| matches!(c, ' ' | '\t' | '\r' | '\n'));
    if trimmed.is_empty() {
        return Err("temporal literal cannot be empty");
    }
    if !trimmed.is_ascii() {
        return Err("temporal literal must be ASCII ISO-8601 / RFC 3339");
    }
    let bytes = trimmed.as_bytes();
    if bytes.len() == 10 {
        if bytes[4] != b'-' || bytes[7] != b'-' {
            return Err("expected YYYY-MM-DD date");
        }
        let year = parse_ascii_digits_u32(&bytes[0..4]).ok_or("invalid year in date literal")?;
        if !(1..=9999).contains(&year) {
            return Err("year must be in 0001..=9999");
        }
        let month = parse_ascii_digits_u32(&bytes[5..7]).ok_or("invalid month in date literal")?;
        let day = parse_ascii_digits_u32(&bytes[8..10]).ok_or("invalid day in date literal")?;
        let max_day = days_in_month(year as i32, month).ok_or("month must be in 01..=12")?;
        if day == 0 || day > max_day {
            return Err("calendar day is out of range for the given year and month");
        }
        return Ok(format!("{year:04}-{month:02}-{day:02}T00:00:00.000000Z"));
    }
    if bytes.len() < 19
        || bytes[4] != b'-'
        || bytes[7] != b'-'
        || !matches!(bytes[10], b'T' | b't' | b' ')
        || bytes[13] != b':'
        || bytes[16] != b':'
    {
        return Err(
            "expected YYYY-MM-DD or YYYY-MM-DD[T| ]HH:MM:SS[.frac][Z|UTC|±HH|±HHMM|±HH:MM]",
        );
    }
    let year = parse_ascii_digits_u32(&bytes[0..4]).ok_or("invalid year")?;
    if !(1..=9999).contains(&year) {
        return Err("year must be in 0001..=9999");
    }
    let month = parse_ascii_digits_u32(&bytes[5..7]).ok_or("invalid month")?;
    let day = parse_ascii_digits_u32(&bytes[8..10]).ok_or("invalid day")?;
    let max_day = days_in_month(year as i32, month).ok_or("month must be in 01..=12")?;
    if day == 0 || day > max_day {
        return Err("calendar day is out of range for the given year and month");
    }
    let hour = parse_ascii_digits_u32(&bytes[11..13]).ok_or("invalid hour")?;
    let minute = parse_ascii_digits_u32(&bytes[14..16]).ok_or("invalid minute")?;
    let second = parse_ascii_digits_u32(&bytes[17..19]).ok_or("invalid second")?;
    if hour > 23 || minute > 59 || second > 59 {
        return Err("time-of-day component is out of range");
    }

    let mut rest = &trimmed[19..];
    let micros: u32 = if let Some(after_dot) = rest.strip_prefix('.') {
        let flen = after_dot
            .as_bytes()
            .iter()
            .take_while(|b| b.is_ascii_digit())
            .count();
        if flen == 0 || flen > 9 {
            return Err("fractional seconds must have 1 to 9 ASCII digits");
        }
        let mut acc: u32 = 0;
        let frac_bytes = &after_dot.as_bytes()[..flen];
        for i in 0..6 {
            let digit = frac_bytes.get(i).map_or(0, |b| u32::from(b - b'0'));
            acc = acc * 10 + digit;
        }
        rest = &after_dot[flen..];
        acc
    } else {
        0
    };

    let offset_secs: i64 =
        if rest.is_empty() || rest.eq_ignore_ascii_case("z") || rest.eq_ignore_ascii_case(" utc") {
            0
        } else {
            let tz = rest.strip_prefix(' ').unwrap_or(rest);
            let tz_bytes = tz.as_bytes();
            let sign: i64 = match tz_bytes.first().copied() {
                Some(b'+') => 1,
                Some(b'-') => -1,
                _ => return Err("unrecognized timezone offset suffix"),
            };
            let digits = &tz_bytes[1..];
            let (oh, om) = match digits.len() {
                2 => (
                    parse_ascii_digits_u32(digits).ok_or("invalid offset hour")?,
                    0,
                ),
                4 => (
                    parse_ascii_digits_u32(&digits[0..2]).ok_or("invalid offset hour")?,
                    parse_ascii_digits_u32(&digits[2..4]).ok_or("invalid offset minute")?,
                ),
                5 if digits[2] == b':' => (
                    parse_ascii_digits_u32(&digits[0..2]).ok_or("invalid offset hour")?,
                    parse_ascii_digits_u32(&digits[3..5]).ok_or("invalid offset minute")?,
                ),
                8 if digits[2] == b':' && &digits[5..8] == b":00" => (
                    parse_ascii_digits_u32(&digits[0..2]).ok_or("invalid offset hour")?,
                    parse_ascii_digits_u32(&digits[3..5]).ok_or("invalid offset minute")?,
                ),
                _ => return Err("offset must be ±HH, ±HHMM, ±HH:MM, or ±HH:MM:00"),
            };
            if om > 59 || oh > 14 || (oh == 14 && om != 0) {
                return Err("timezone offset must be within -14:00..=+14:00");
            }
            sign * (i64::from(oh) * 3600 + i64::from(om) * 60)
        };

    let local_secs = days_from_civil(year as i32, month, day) * 86_400
        + i64::from(hour) * 3600
        + i64::from(minute) * 60
        + i64::from(second);
    let utc_secs = local_secs - offset_secs;
    let utc_days = utc_secs.div_euclid(86_400);
    let secs_of_day = utc_secs.rem_euclid(86_400) as u32;
    let (uy, um, ud) = civil_from_days(utc_days);
    if !(1..=9999).contains(&uy) {
        return Err("UTC instant lies outside portable years 0001..=9999");
    }
    let uh = secs_of_day / 3600;
    let umin = (secs_of_day % 3600) / 60;
    let usec = secs_of_day % 60;
    Ok(format!(
        "{uy:04}-{um:02}-{ud:02}T{uh:02}:{umin:02}:{usec:02}.{micros:06}Z"
    ))
}

fn ensure_literal_matches_column(
    kind: DerivedColumnKind,
    lit: &ParsedLiteral,
    col_name: &str,
    span: Span,
) -> syn::Result<()> {
    let ok = matches!(
        (kind, lit),
        (DerivedColumnKind::Integer, ParsedLiteral::Int(_))
            | (
                DerivedColumnKind::String | DerivedColumnKind::DateText,
                ParsedLiteral::String(_)
            )
            | (DerivedColumnKind::Bool, ParsedLiteral::Bool(_))
    );
    if !ok {
        return Err(syn::Error::new(
            span,
            format!("derived_scalar literal does not match the scalar type of column `{col_name}`"),
        ));
    }
    if let (DerivedColumnKind::DateText, ParsedLiteral::String(raw)) = (kind, lit)
        && let Err(reason) = parse_temporal_literal_utc(raw)
    {
        return Err(syn::Error::new(
            span,
            format!(
                "derived_scalar temporal literal `{raw}` for date column `{col_name}` is invalid: {reason}"
            ),
        ));
    }
    Ok(())
}

// ============================================================================
// Token Emission (Filter Struct, SQL Renderer, Rust Evaluator, Object Getter)
// ============================================================================

fn bool_expr_bind_count(expr: &ResolvedBoolExpr) -> usize {
    match expr {
        ResolvedBoolExpr::Or(a, b) | ResolvedBoolExpr::And(a, b) => {
            bool_expr_bind_count(a).saturating_add(bool_expr_bind_count(b))
        }
        ResolvedBoolExpr::Not(inner) => bool_expr_bind_count(inner),
        ResolvedBoolExpr::IsNull { .. } => 0,
        ResolvedBoolExpr::InList { values, .. } => values.len(),
        ResolvedBoolExpr::Compare { lhs, rhs, .. } => {
            let count_op = |op: &ResolvedOperand| match op {
                ResolvedOperand::Column(_) => 0usize,
                ResolvedOperand::Clock(_, _) | ResolvedOperand::Literal(_) => 1usize,
            };
            count_op(lhs).saturating_add(count_op(rhs))
        }
    }
}

impl ResolvedDerivedScalar {
    /// Total bound SQL parameters emitted by one evaluation of this CASE expression.
    pub(crate) fn sql_bind_count(&self) -> usize {
        let branches: usize = self
            .branches
            .iter()
            .map(|(cond, _)| bool_expr_bind_count(cond).saturating_add(1))
            .sum();
        branches.saturating_add(1)
    }
}

/// Generate the typed GraphQL filter InputObject struct for a filterable
/// derived scalar (`eq`, `ne`, `in_list`, `not_in`).
pub(crate) fn emit_filter_struct(
    derived: &ResolvedDerivedScalar,
    backend: BackendKind,
) -> TokenStream {
    if !derived.filterable {
        return quote! {};
    }
    let filter_name = &derived.filter_struct_name;
    let filter_name_str = filter_name.to_string();
    let field_case_rule = selected_field_case_rule();
    let value_ty = derived.output_type_tokens();
    let expr_bind_count = derived.sql_bind_count();
    let backend_dialect = match backend {
        BackendKind::Sqlite => quote! { ::graphql_orm::graphql::orm::DatabaseBackend::Sqlite },
        BackendKind::Postgres => quote! { ::graphql_orm::graphql::orm::DatabaseBackend::Postgres },
        BackendKind::Mssql => quote! { ::graphql_orm::graphql::orm::DatabaseBackend::Mssql },
    };
    let doc = format!(
        "Typed equality and set filter for the server-derived `{}` scalar.",
        derived.graphql_name
    );

    let to_sql_value_expr = match &derived.enum_type {
        Some(enum_path) => {
            let arms = derived
                .enum_variants
                .iter()
                .enumerate()
                .map(|(rank, variant)| {
                    let rank_i64 = rank as i64;
                    quote! { #enum_path::#variant => ::graphql_orm::graphql::orm::SqlValue::Int(#rank_i64) }
                });
            quote! {
                #[allow(unreachable_patterns)]
                match value {
                    #(#arms,)*
                    _ => ::graphql_orm::graphql::orm::SqlValue::Int(-1),
                }
            }
        }
        None => quote! { ::graphql_orm::graphql::orm::SqlValue::String(value.clone()) },
    };

    let filter_struct = crate::input_object::input_object(quote! {
        #[doc = #doc]
        #[derive(Default, Clone, Debug)]
        #[graphql(name = #filter_name_str, rename_fields = #field_case_rule)]
        pub struct #filter_name {
            pub eq: ::core::option::Option<#value_ty>,
            pub ne: ::core::option::Option<#value_ty>,
            pub in_list: ::core::option::Option<::std::vec::Vec<#value_ty>>,
            pub not_in: ::core::option::Option<::std::vec::Vec<#value_ty>>,
        }
    });
    quote! {
        #filter_struct

        impl #filter_name {
            /// Validate operand list bounds and dialect parameter limits.
            pub fn validate(&self) -> ::graphql_orm::Result<()> {
                ::graphql_orm::graphql::orm::__gom_validate_derived_filter_bounds(
                    #backend_dialect,
                    #expr_bind_count,
                    self.eq.is_some(),
                    self.ne.is_some(),
                    self.in_list.as_deref().map(<[_]>::len),
                    self.not_in.as_deref().map(<[_]>::len),
                )
            }

            #[doc(hidden)]
            #[allow(clippy::ptr_arg)]
            pub fn __gom_to_sql_value(value: &#value_ty) -> ::graphql_orm::graphql::orm::SqlValue {
                #to_sql_value_expr
            }

            #[doc(hidden)]
            #[allow(clippy::ptr_arg)]
            pub fn __gom_matches_value(&self, actual: &#value_ty) -> bool {
                if let ::core::option::Option::Some(ref expected) = self.eq
                    && actual != expected
                {
                    return false;
                }
                if let ::core::option::Option::Some(ref excluded) = self.ne
                    && actual == excluded
                {
                    return false;
                }
                if let ::core::option::Option::Some(ref list) = self.in_list
                    && !list.iter().any(|item| item == actual)
                {
                    return false;
                }
                if let ::core::option::Option::Some(ref list) = self.not_in
                    && list.iter().any(|item| item == actual)
                {
                    return false;
                }
                true
            }
        }
    }
}

/// Emit `impl #struct_name` helper methods for a derived scalar:
/// - `pub fn eval_<field>(&self, [clock: PolicyClock]) -> <OutputType>`
/// - `#[doc(hidden)] pub fn __gom_derived_sql_<field>(backend, row, clock) -> (String, Vec<SqlValue>)`
/// - `#[doc(hidden)] pub fn __gom_derived_keyset_value_<field>(&self, clock) -> KeysetValue`
pub(crate) fn emit_entity_methods(
    derived: &ResolvedDerivedScalar,
    columns: &[DerivedColumnInfo<'_>],
    backend: BackendKind,
) -> TokenStream {
    let eval_ident = derived.eval_method_ident();
    let sql_ident = derived.sql_expr_method_ident();
    let keyset_ident = derived.keyset_value_method_ident();
    let out_ty = derived.output_type_tokens();
    let eval_doc = format!(
        "Evaluate the server-derived `{}` scalar in Rust using the exact same CASE logic as generated SQL.",
        derived.graphql_name
    );

    // 1. Rust evaluator body
    let eval_sig = if derived.uses_clock {
        quote! { pub fn #eval_ident(&self, clock: ::graphql_orm::graphql::orm::PolicyClock) -> #out_ty }
    } else {
        quote! { pub fn #eval_ident(&self) -> #out_ty }
    };
    let mut rust_branches = Vec::new();
    for (cond, outcome) in &derived.branches {
        let cond_tokens = emit_rust_bool_expr(cond, columns);
        let out_tokens = emit_rust_outcome(outcome, &derived.enum_type);
        rust_branches.push(quote! {
            if (#cond_tokens) == ::core::option::Option::Some(true) {
                return #out_tokens;
            }
        });
    }
    let else_tokens = emit_rust_outcome(&derived.else_outcome, &derived.enum_type);

    // 2. SQL renderer body (dialect-aware, row-bound, 100% bound parameters!)
    let mut sql_stmts = Vec::new();
    let wrap_string_output = derived.enum_type.is_none();
    if wrap_string_output {
        sql_stmts.push(quote! { __gom_sql.push('('); });
    }
    sql_stmts.push(quote! { __gom_sql.push_str("(CASE"); });
    for (cond, outcome) in &derived.branches {
        sql_stmts.push(quote! { __gom_sql.push_str(" WHEN "); });
        sql_stmts.push(emit_sql_bool_expr(cond, columns, backend));
        sql_stmts.push(quote! { __gom_sql.push_str(" THEN "); });
        sql_stmts.push(emit_sql_outcome(outcome));
    }
    sql_stmts.push(quote! { __gom_sql.push_str(" ELSE "); });
    sql_stmts.push(emit_sql_outcome(&derived.else_outcome));
    sql_stmts.push(quote! { __gom_sql.push_str(" END)"); });
    if wrap_string_output {
        let collation_suffix = match backend {
            BackendKind::Sqlite => " COLLATE BINARY)",
            BackendKind::Postgres => " COLLATE pg_catalog.\"C\")",
            BackendKind::Mssql => " COLLATE Latin1_General_100_BIN2)",
        };
        sql_stmts.push(quote! { __gom_sql.push_str(#collation_suffix); });
    }

    // 3. Keyset value extractor
    let keyset_body = {
        let evaluated = if derived.uses_clock {
            quote! {
                let clock = clock.ok_or_else(|| {
                    ::graphql_orm::graphql::errors::OrmPublicError::new(
                        ::graphql_orm::graphql::errors::OrmErrorCode::AuthorizationMisconfigured,
                    ).into_graphql_error()
                })?;
                self.#eval_ident(clock)
            }
        } else {
            quote! {
                let _ = clock;
                self.#eval_ident()
            }
        };
        match &derived.enum_type {
            Some(enum_path) => {
                let arms = derived.enum_variants.iter().enumerate().map(|(rank, v)| {
                    let rank_i64 = rank as i64;
                    quote! { #enum_path::#v => ::graphql_orm::graphql::pagination::KeysetValue::Int(#rank_i64) }
                });
                quote! {
                    let value = { #evaluated };
                    #[allow(unreachable_patterns)]
                    ::core::result::Result::Ok(match value {
                        #(#arms,)*
                        _ => ::graphql_orm::graphql::pagination::KeysetValue::Int(-1),
                    })
                }
            }
            None => quote! {
                let value = { #evaluated };
                ::core::result::Result::Ok(::graphql_orm::graphql::pagination::KeysetValue::String(value))
            },
        }
    };

    let clock_binding = if derived.uses_clock {
        quote! {
            let __gom_clock = clock.expect("clock-dependent derived scalar requires PolicyClock");
        }
    } else {
        quote! { let _ = clock; }
    };

    quote! {
        #[doc = #eval_doc]
        #[allow(clippy::unnecessary_cast)]
        #eval_sig {
            #(#rust_branches)*
            #else_tokens
        }

        #[doc(hidden)]
        pub fn #sql_ident(
            backend: ::graphql_orm::graphql::orm::DatabaseBackend,
            row: ::core::option::Option<&str>,
            clock: ::core::option::Option<::graphql_orm::graphql::orm::PolicyClock>,
        ) -> (::std::string::String, ::std::vec::Vec<::graphql_orm::graphql::orm::SqlValue>) {
            use ::graphql_orm::graphql::orm::SqlDialect;
            #clock_binding
            let mut __gom_sql = ::std::string::String::new();
            let mut __gom_values = ::std::vec::Vec::new();
            #(#sql_stmts)*
            (__gom_sql, __gom_values)
        }

        #[doc(hidden)]
        pub fn #keyset_ident(
            &self,
            clock: ::core::option::Option<::graphql_orm::graphql::orm::PolicyClock>,
        ) -> ::graphql_orm::async_graphql::Result<::graphql_orm::graphql::pagination::KeysetValue> {
            #keyset_body
        }
    }
}

/// Emit a static `scalar_object::Field` descriptor for a derived scalar.
pub(crate) fn emit_scalar_object_field(
    derived: &ResolvedDerivedScalar,
    columns: &[DerivedColumnInfo<'_>],
    entity_name_lit: &str,
) -> crate::scalar_object::Field {
    let graphql_name = derived.graphql_name.clone();
    let description = derived.description.clone();
    let out_ty = derived.output_type_tokens();
    let eval_ident = derived.eval_method_ident();
    let self_policy = match &derived.read_policy {
        Some(key) => quote! { ::core::option::Option::Some(#key) },
        None => quote! { ::core::option::Option::None },
    };
    let sources: Vec<(String, TokenStream)> = derived
        .referenced_column_indices
        .iter()
        .map(|&idx| {
            let src_api = columns[idx].graphql_name.clone();
            let src_policy = match &columns[idx].read_policy {
                Some(key) => quote! { ::core::option::Option::Some(#key) },
                None => quote! { ::core::option::Option::None },
            };
            (src_api, src_policy)
        })
        .collect();
    let read_this = if derived.uses_clock {
        quote! {
            let __gom_clock = ::graphql_orm::graphql::orm::require_policy_clock(ctx)?;
            ::core::result::Result::Ok(
                ::graphql_orm::graphql::wrapper_object::ScalarValue::Owned(
                    ::std::boxed::Box::new(this.#eval_ident(__gom_clock)),
                ),
            )
        }
    } else {
        quote! {
            ::core::result::Result::Ok(
                ::graphql_orm::graphql::wrapper_object::ScalarValue::Owned(
                    ::std::boxed::Box::new(this.#eval_ident()),
                ),
            )
        }
    };

    crate::scalar_object::Field {
        name: graphql_name.clone(),
        description,
        output_type: out_ty,
        read_this,
        auth: crate::scalar_object::FieldAuth::DerivedScalar {
            entity: quote! { #entity_name_lit },
            field: graphql_name,
            key: self_policy,
            sources,
        },
    }
}

/// Emit the GraphQL object getter method for a derived scalar.
pub(crate) fn emit_object_getter(
    derived: &ResolvedDerivedScalar,
    columns: &[DerivedColumnInfo<'_>],
    entity_name_lit: &str,
    backend_marker: &TokenStream,
) -> TokenStream {
    let getter = &derived.rust_ident;
    let graphql_name = &derived.graphql_name;
    let description = &derived.description;
    let out_ty = derived.output_type_tokens();
    let eval_ident = derived.eval_method_ident();
    let self_policy = match &derived.read_policy {
        Some(key) => quote! { ::core::option::Option::Some(#key) },
        None => quote! { ::core::option::Option::None },
    };
    let source_checks = derived.referenced_column_indices.iter().map(|&idx| {
        let src_api = &columns[idx].graphql_name;
        let src_policy = match &columns[idx].read_policy {
            Some(key) => quote! { ::core::option::Option::Some(#key) },
            None => quote! { ::core::option::Option::None },
        };
        quote! {
            db.ensure_readable_field(
                ctx,
                #entity_name_lit,
                #src_api,
                #src_policy,
                ::core::option::Option::Some(self as &(dyn ::std::any::Any + Send + Sync)),
            ).await
            .map_err(::graphql_orm::graphql::errors::graphql_error_from_callback)?;
        }
    });
    let eval_call = if derived.uses_clock {
        quote! {
            let __gom_clock = ::graphql_orm::graphql::orm::require_policy_clock(ctx)?;
            ::core::result::Result::Ok(self.#eval_ident(__gom_clock))
        }
    } else {
        quote! {
            ::core::result::Result::Ok(self.#eval_ident())
        }
    };

    quote! {
        #[doc = #description]
        #[graphql(name = #graphql_name)]
        async fn #getter(
            &self,
            ctx: &::graphql_orm::async_graphql::Context<'_>,
        ) -> ::graphql_orm::async_graphql::Result<#out_ty> {
            if ctx.query_env.operation.node.ty
                == ::graphql_orm::async_graphql::parser::types::OperationType::Subscription
            {
                return ::core::result::Result::Err(::graphql_orm::async_graphql::Error::new(::std::format!(
                    "Field {}.{} is not available in subscriptions",
                    #entity_name_lit,
                    #graphql_name,
                )));
            }
            let db = ::graphql_orm::db::request_record_database::<_, #backend_marker>(ctx, self)?;
            db.ensure_readable_field(
                ctx,
                #entity_name_lit,
                #graphql_name,
                #self_policy,
                ::core::option::Option::Some(self as &(dyn ::std::any::Any + Send + Sync)),
            ).await
            .map_err(::graphql_orm::graphql::errors::graphql_error_from_callback)?;
            #(#source_checks)*
            #eval_call
        }
    }
}

fn emit_rust_outcome(outcome: &ResolvedOutcome, enum_type: &Option<syn::Path>) -> TokenStream {
    match (outcome, enum_type) {
        (ResolvedOutcome::Enum { variant, .. }, Some(path)) => quote! { #path::#variant },
        (ResolvedOutcome::String(s), None) => quote! { ::std::string::String::from(#s) },
        _ => unreachable!("outcome matches enum_type during resolution"),
    }
}

fn emit_sql_outcome(outcome: &ResolvedOutcome) -> TokenStream {
    match outcome {
        ResolvedOutcome::Enum { rank, .. } => quote! {
            let __gom_ph = backend.placeholder(__gom_values.len() + 1);
            __gom_sql.push_str(&__gom_ph);
            __gom_values.push(::graphql_orm::graphql::orm::SqlValue::Int(#rank));
        },
        ResolvedOutcome::String(s) => quote! {
            let __gom_ph = backend.placeholder(__gom_values.len() + 1);
            __gom_sql.push_str(&__gom_ph);
            __gom_values.push(::graphql_orm::graphql::orm::SqlValue::String(::std::string::String::from(#s)));
        },
    }
}

fn emit_sql_col(col: &DerivedColumnInfo<'_>) -> TokenStream {
    let col_sql = &col.db_column_sql;
    quote! {
        match row {
            ::core::option::Option::Some(__gom_row) => {
                __gom_sql.push_str(&backend.row_bound_filter_column(__gom_row, #col_sql));
            }
            ::core::option::Option::None => {
                __gom_sql.push_str(#col_sql);
            }
        }
    }
}

fn comparison_kind(
    lhs: &ResolvedOperand,
    rhs: &ResolvedOperand,
    columns: &[DerivedColumnInfo<'_>],
) -> DerivedColumnKind {
    match (lhs, rhs) {
        (ResolvedOperand::Column(idx), _) | (_, ResolvedOperand::Column(idx)) => columns[*idx].kind,
        _ => DerivedColumnKind::Unsupported,
    }
}

fn emit_sql_literal(lit: &ParsedLiteral, backend: BackendKind, temporal: bool) -> TokenStream {
    match lit {
        ParsedLiteral::Int(v) => quote! {
            let __gom_ph = backend.placeholder(__gom_values.len() + 1);
            __gom_sql.push_str(&__gom_ph);
            __gom_values.push(::graphql_orm::graphql::orm::SqlValue::Int(#v));
        },
        ParsedLiteral::String(s) => {
            if temporal {
                let canonical = parse_temporal_literal_utc(s)
                    .expect("temporal literal validated during resolution");
                quote! {
                    let __gom_ph = backend.placeholder(__gom_values.len() + 1);
                    __gom_sql.push_str(&__gom_ph);
                    __gom_values.push(::graphql_orm::graphql::orm::SqlValue::temporal_text(::std::string::String::from(#canonical)));
                }
            } else {
                quote! {
                    let __gom_ph = backend.placeholder(__gom_values.len() + 1);
                    __gom_sql.push_str(&__gom_ph);
                    __gom_values.push(::graphql_orm::graphql::orm::SqlValue::String(::std::string::String::from(#s)));
                }
            }
        }
        ParsedLiteral::Bool(b) => {
            let val = if matches!(backend, BackendKind::Postgres | BackendKind::Mssql) {
                quote! { ::graphql_orm::graphql::orm::SqlValue::Bool(#b) }
            } else {
                let i = if *b { 1i64 } else { 0i64 };
                quote! { ::graphql_orm::graphql::orm::SqlValue::Int(#i) }
            };
            quote! {
                let __gom_ph = backend.placeholder(__gom_values.len() + 1);
                __gom_sql.push_str(&__gom_ph);
                __gom_values.push(#val);
            }
        }
    }
}

fn emit_sql_clock(
    kind: DerivedColumnKind,
    mssql_type: Option<&str>,
    backend: BackendKind,
) -> TokenStream {
    let base_val = match kind {
        DerivedColumnKind::Integer => quote! { __gom_clock.to_sql_int() },
        DerivedColumnKind::DateText | DerivedColumnKind::ChronoUtc => {
            quote! { __gom_clock.to_sql_temporal_text() }
        }
        DerivedColumnKind::TimeOffset => {
            if backend == BackendKind::Sqlite {
                // SQLite stores temporal columns as normalized canonical UTC text.
                quote! { __gom_clock.to_sql_temporal_text() }
            } else {
                quote! { __gom_clock.to_sql_offset_datetime() }
            }
        }
        _ => unreachable!("clock compatibility checked during resolution"),
    };
    let typed_val = match mssql_type {
        Some(sql_type) if matches!(sql_type, "TINYINT" | "SMALLINT" | "INT") => {
            quote! { (#base_val).with_mssql_type(#sql_type) }
        }
        _ => base_val,
    };
    quote! {
        let __gom_ph = backend.placeholder(__gom_values.len() + 1);
        __gom_sql.push_str(&__gom_ph);
        __gom_values.push(#typed_val);
    }
}

fn emit_sql_operand(
    op: &ResolvedOperand,
    columns: &[DerivedColumnInfo<'_>],
    backend: BackendKind,
    temporal: bool,
) -> TokenStream {
    match op {
        ResolvedOperand::Column(idx) => emit_sql_col(&columns[*idx]),
        ResolvedOperand::Clock(kind, mssql_type) => {
            emit_sql_clock(*kind, mssql_type.as_deref(), backend)
        }
        ResolvedOperand::Literal(lit) => emit_sql_literal(lit, backend, temporal),
    }
}

/// Wrap a String operand so SQL equality and ordering match Rust's exact
/// UTF-8 byte / Unicode code-point comparison on every backend (disabling
/// SQL Server's case-insensitive collation and ANSI trailing-space padding,
/// PostgreSQL's locale collation, and any SQLite column collation).
fn emit_sql_exact_string_operand(
    op: &ResolvedOperand,
    columns: &[DerivedColumnInfo<'_>],
    backend: BackendKind,
    ordering: bool,
) -> TokenStream {
    let inner = emit_sql_operand(op, columns, backend, false);
    match backend {
        BackendKind::Sqlite => quote! {
            __gom_sql.push('(');
            #inner
            __gom_sql.push_str(" COLLATE BINARY)");
        },
        BackendKind::Postgres => quote! {
            __gom_sql.push_str("((");
            #inner
            __gom_sql.push_str(") COLLATE pg_catalog.\"C\")");
        },
        BackendKind::Mssql => {
            // SQL Server pads trailing spaces even under BIN2. Append N'.' for
            // equality/set checks and NCHAR(0) for ordering (U+0000 < U+0020 so
            // `'a' < 'a '` holds). CASE preserves SQL NULL / UNKNOWN under NOT.
            let suffix = if ordering { " + NCHAR(0)" } else { " + N'.'" };
            match op {
                ResolvedOperand::Column(idx) => {
                    let col_check = emit_sql_col(&columns[*idx]);
                    let col_val = emit_sql_col(&columns[*idx]);
                    quote! {
                        __gom_sql.push_str("((CASE WHEN ");
                        #col_check
                        __gom_sql.push_str(" IS NOT NULL THEN CONVERT(nvarchar(max), ");
                        #col_val
                        __gom_sql.push(')');
                        __gom_sql.push_str(#suffix);
                        __gom_sql.push_str(" END) COLLATE Latin1_General_100_BIN2)");
                    }
                }
                _ => quote! {
                    __gom_sql.push_str("((CONVERT(nvarchar(max), ");
                    #inner
                    __gom_sql.push(')');
                    __gom_sql.push_str(#suffix);
                    __gom_sql.push_str(") COLLATE Latin1_General_100_BIN2)");
                },
            }
        }
    }
}

/// Wrap a temporal operand (`DateText`, `ChronoUtc`, `TimeOffset`) so SQL
/// compares UTC instants at microsecond precision across ISO-8601 spellings and
/// typed columns, treating offset-less text as UTC regardless of PostgreSQL
/// session `TimeZone` and yielding `NULL` for unparseable stored text instead
/// of raising a cast error.
fn emit_sql_temporal_operand(
    op: &ResolvedOperand,
    columns: &[DerivedColumnInfo<'_>],
    backend: BackendKind,
) -> TokenStream {
    if let ResolvedOperand::Column(idx) = op {
        let col = &columns[*idx];
        let col_sql = &col.db_column_sql;
        let helper = if col.kind == DerivedColumnKind::DateText {
            quote! { ::graphql_orm::graphql::orm::__gom_sql_temporal_text_expr }
        } else {
            quote! { ::graphql_orm::graphql::orm::__gom_sql_temporal_typed_expr }
        };
        return quote! {
            {
                let __gom_col = match row {
                    ::core::option::Option::Some(__gom_row) => {
                        backend.row_bound_filter_column(__gom_row, #col_sql)
                    }
                    ::core::option::Option::None => ::std::string::String::from(#col_sql),
                };
                __gom_sql.push_str(&#helper(backend, &__gom_col));
            }
        };
    }
    let inner = emit_sql_operand(op, columns, backend, true);
    match backend {
        BackendKind::Sqlite => quote! {
            __gom_sql.push('(');
            #inner
            __gom_sql.push_str(" COLLATE BINARY)");
        },
        BackendKind::Postgres => quote! {
            __gom_sql.push('(');
            #inner
            __gom_sql.push_str(")::pg_catalog.timestamptz");
        },
        BackendKind::Mssql => quote! {
            __gom_sql.push_str("CAST(");
            #inner
            __gom_sql.push_str(" AS DATETIMEOFFSET(6))");
        },
    }
}

fn emit_sql_bool_expr(
    expr: &ResolvedBoolExpr,
    columns: &[DerivedColumnInfo<'_>],
    backend: BackendKind,
) -> TokenStream {
    match expr {
        ResolvedBoolExpr::Or(a, b) => {
            let ta = emit_sql_bool_expr(a, columns, backend);
            let tb = emit_sql_bool_expr(b, columns, backend);
            quote! {
                __gom_sql.push('(');
                #ta
                __gom_sql.push_str(" OR ");
                #tb
                __gom_sql.push(')');
            }
        }
        ResolvedBoolExpr::And(a, b) => {
            let ta = emit_sql_bool_expr(a, columns, backend);
            let tb = emit_sql_bool_expr(b, columns, backend);
            quote! {
                __gom_sql.push('(');
                #ta
                __gom_sql.push_str(" AND ");
                #tb
                __gom_sql.push(')');
            }
        }
        ResolvedBoolExpr::Not(inner) => {
            let ti = emit_sql_bool_expr(inner, columns, backend);
            quote! {
                __gom_sql.push_str("(NOT (");
                #ti
                __gom_sql.push_str("))");
            }
        }
        ResolvedBoolExpr::IsNull { col, negated } => {
            let col_tokens = emit_sql_col(&columns[*col]);
            let suffix = if *negated { " IS NOT NULL" } else { " IS NULL" };
            quote! {
                #col_tokens
                __gom_sql.push_str(#suffix);
            }
        }
        ResolvedBoolExpr::Compare { lhs, op, rhs } => {
            let kind = comparison_kind(lhs, rhs, columns);
            let (tl, tr) = match kind {
                DerivedColumnKind::String => {
                    let ordering = matches!(
                        op,
                        CompareOp::Lt | CompareOp::Lte | CompareOp::Gt | CompareOp::Gte
                    );
                    (
                        emit_sql_exact_string_operand(lhs, columns, backend, ordering),
                        emit_sql_exact_string_operand(rhs, columns, backend, ordering),
                    )
                }
                DerivedColumnKind::DateText
                | DerivedColumnKind::ChronoUtc
                | DerivedColumnKind::TimeOffset => (
                    emit_sql_temporal_operand(lhs, columns, backend),
                    emit_sql_temporal_operand(rhs, columns, backend),
                ),
                _ => (
                    emit_sql_operand(lhs, columns, backend, false),
                    emit_sql_operand(rhs, columns, backend, false),
                ),
            };
            let op_sql = format!(" {} ", op.sql());
            quote! {
                #tl
                __gom_sql.push_str(#op_sql);
                #tr
            }
        }
        ResolvedBoolExpr::InList {
            col,
            negated,
            values,
        } => {
            let kind = columns[*col].kind;
            let col_op = ResolvedOperand::Column(*col);
            let col_tokens = match kind {
                DerivedColumnKind::String => {
                    emit_sql_exact_string_operand(&col_op, columns, backend, false)
                }
                DerivedColumnKind::DateText
                | DerivedColumnKind::ChronoUtc
                | DerivedColumnKind::TimeOffset => {
                    emit_sql_temporal_operand(&col_op, columns, backend)
                }
                _ => emit_sql_col(&columns[*col]),
            };
            let kw = if *negated { " NOT IN (" } else { " IN (" };
            let mut item_stmts = Vec::new();
            for (idx, lit) in values.iter().enumerate() {
                if idx > 0 {
                    item_stmts.push(quote! { __gom_sql.push_str(", "); });
                }
                let lit_op = ResolvedOperand::Literal(lit.clone());
                let item = match kind {
                    DerivedColumnKind::String => {
                        emit_sql_exact_string_operand(&lit_op, columns, backend, false)
                    }
                    DerivedColumnKind::DateText
                    | DerivedColumnKind::ChronoUtc
                    | DerivedColumnKind::TimeOffset => {
                        emit_sql_temporal_operand(&lit_op, columns, backend)
                    }
                    _ => emit_sql_literal(lit, backend, false),
                };
                item_stmts.push(item);
            }
            quote! {
                #col_tokens
                __gom_sql.push_str(#kw);
                #(#item_stmts)*
                __gom_sql.push(')');
            }
        }
    }
}

fn emit_rust_bool_expr(expr: &ResolvedBoolExpr, columns: &[DerivedColumnInfo<'_>]) -> TokenStream {
    match expr {
        ResolvedBoolExpr::Or(a, b) => {
            let ta = emit_rust_bool_expr(a, columns);
            let tb = emit_rust_bool_expr(b, columns);
            quote! { ::graphql_orm::graphql::orm::__gom_sql_or(#ta, #tb) }
        }
        ResolvedBoolExpr::And(a, b) => {
            let ta = emit_rust_bool_expr(a, columns);
            let tb = emit_rust_bool_expr(b, columns);
            quote! { ::graphql_orm::graphql::orm::__gom_sql_and(#ta, #tb) }
        }
        ResolvedBoolExpr::Not(inner) => {
            let ti = emit_rust_bool_expr(inner, columns);
            quote! { ::graphql_orm::graphql::orm::__gom_sql_not(#ti) }
        }
        ResolvedBoolExpr::IsNull { col, negated } => {
            let col_info = &columns[*col];
            let field = col_info.rust_ident;
            if col_info.is_optional {
                if *negated {
                    quote! { ::core::option::Option::Some(self.#field.is_some()) }
                } else {
                    quote! { ::core::option::Option::Some(self.#field.is_none()) }
                }
            } else {
                let res = *negated;
                quote! { ::core::option::Option::Some(#res) }
            }
        }
        ResolvedBoolExpr::InList {
            col,
            negated,
            values,
        } => {
            let col_info = &columns[*col];
            let field = col_info.rust_ident;
            if col_info.kind == DerivedColumnKind::DateText {
                let col_instant = if col_info.is_optional {
                    quote! {
                        self.#field
                            .as_deref()
                            .and_then(::graphql_orm::graphql::orm::__gom_parse_temporal_instant)
                    }
                } else {
                    quote! {
                        ::graphql_orm::graphql::orm::__gom_parse_temporal_instant(self.#field.as_str())
                    }
                };
                let checks = values.iter().map(|lit| {
                    let lit_expr = emit_rust_literal_value(lit, col_info.kind);
                    quote! {
                        ::graphql_orm::graphql::orm::__gom_parse_temporal_instant(#lit_expr)
                            .is_some_and(|__gom_lit| __gom_v == __gom_lit)
                    }
                });
                let combined = if *negated {
                    quote! { !(false #(|| (#checks))*) }
                } else {
                    quote! { false #(|| (#checks))* }
                };
                return quote! { (#col_instant).map(|__gom_v| #combined) };
            }
            let checks = values.iter().map(|lit| {
                let lit_expr = emit_rust_literal_value(lit, col_info.kind);
                match col_info.kind {
                    DerivedColumnKind::Integer => quote! { (*__gom_v as i64) == #lit_expr },
                    DerivedColumnKind::String => quote! { __gom_v.as_str() == #lit_expr },
                    DerivedColumnKind::Bool => quote! { *__gom_v == #lit_expr },
                    _ => quote! { false },
                }
            });
            let combined = if *negated {
                quote! { !(false #(|| (#checks))*) }
            } else {
                quote! { false #(|| (#checks))* }
            };
            if col_info.is_optional {
                quote! { self.#field.as_ref().map(|__gom_v| #combined) }
            } else {
                quote! { ::core::option::Option::Some({ let __gom_v = &self.#field; #combined }) }
            }
        }
        ResolvedBoolExpr::Compare { lhs, op, rhs } => {
            let cmp_op = match op {
                CompareOp::Eq => quote! { == },
                CompareOp::Ne => quote! { != },
                CompareOp::Lt => quote! { < },
                CompareOp::Lte => quote! { <= },
                CompareOp::Gt => quote! { > },
                CompareOp::Gte => quote! { >= },
            };
            let cmp_kind = comparison_kind(lhs, rhs, columns);
            let lhs_opt = emit_rust_operand_opt(lhs, columns, cmp_kind);
            let rhs_opt = emit_rust_operand_opt(rhs, columns, cmp_kind);
            quote! {
                match (#lhs_opt, #rhs_opt) {
                    (::core::option::Option::Some(__gom_l), ::core::option::Option::Some(__gom_r)) => {
                        ::core::option::Option::Some(__gom_l #cmp_op __gom_r)
                    }
                    _ => ::core::option::Option::None,
                }
            }
        }
    }
}

fn emit_rust_operand_opt(
    operand: &ResolvedOperand,
    columns: &[DerivedColumnInfo<'_>],
    cmp_kind: DerivedColumnKind,
) -> TokenStream {
    match operand {
        ResolvedOperand::Column(idx) => {
            let col = &columns[*idx];
            let field = col.rust_ident;
            if col.kind == DerivedColumnKind::DateText {
                return if col.is_optional {
                    quote! {
                        self.#field
                            .as_deref()
                            .and_then(::graphql_orm::graphql::orm::__gom_parse_temporal_instant)
                    }
                } else {
                    quote! {
                        ::graphql_orm::graphql::orm::__gom_parse_temporal_instant(self.#field.as_str())
                    }
                };
            }
            let convert = match col.kind {
                DerivedColumnKind::Integer => quote! { *__gom_v as i64 },
                DerivedColumnKind::String => quote! { __gom_v.clone() },
                DerivedColumnKind::Bool => quote! { *__gom_v },
                DerivedColumnKind::ChronoUtc => {
                    quote! { ::graphql_orm::graphql::orm::__gom_truncate_chrono_utc_micros(*__gom_v) }
                }
                DerivedColumnKind::TimeOffset => {
                    quote! { ::graphql_orm::graphql::orm::__gom_truncate_offset_datetime_micros(*__gom_v) }
                }
                DerivedColumnKind::DateText | DerivedColumnKind::Unsupported => unreachable!(),
            };
            if col.is_optional {
                quote! { self.#field.as_ref().map(|__gom_v| #convert) }
            } else {
                quote! { ::core::option::Option::Some({ let __gom_v = &self.#field; #convert }) }
            }
        }
        ResolvedOperand::Clock(kind, _) => match kind {
            DerivedColumnKind::Integer => {
                quote! { ::core::option::Option::Some(clock.unix_seconds()) }
            }
            DerivedColumnKind::DateText => {
                quote! { ::core::option::Option::Some(clock) }
            }
            DerivedColumnKind::ChronoUtc => {
                quote! { ::core::option::Option::Some(clock.to_chrono_utc()) }
            }
            DerivedColumnKind::TimeOffset => {
                quote! { ::core::option::Option::Some(clock.to_offset_datetime()) }
            }
            _ => unreachable!(),
        },
        ResolvedOperand::Literal(lit) => match lit {
            ParsedLiteral::Int(v) => quote! { ::core::option::Option::Some(#v) },
            ParsedLiteral::String(s) => {
                if cmp_kind == DerivedColumnKind::DateText {
                    quote! { ::graphql_orm::graphql::orm::__gom_parse_temporal_instant(#s) }
                } else {
                    quote! { ::core::option::Option::Some(::std::string::String::from(#s)) }
                }
            }
            ParsedLiteral::Bool(b) => quote! { ::core::option::Option::Some(#b) },
        },
    }
}

fn emit_rust_literal_value(lit: &ParsedLiteral, _kind: DerivedColumnKind) -> TokenStream {
    match lit {
        ParsedLiteral::Int(v) => quote! { #v },
        ParsedLiteral::String(s) => quote! { #s },
        ParsedLiteral::Bool(b) => quote! { #b },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(expr: &str) -> syn::Result<ParsedCaseExpr> {
        let tokens = lex_expression(expr, Span::call_site())?;
        let mut parser = Parser {
            tokens: &tokens,
            pos: 0,
            span: Span::call_site(),
        };
        parser.parse_case()
    }

    #[test]
    fn parses_delivery_window_case_expression() {
        let parsed = parse(
            "CASE WHEN cancelled_at IS NOT NULL THEN Cancelled WHEN expires_at <= :now THEN Expired ELSE Open END",
        )
        .unwrap();
        assert_eq!(parsed.branches.len(), 2);
        assert_eq!(parsed.else_outcome, ParsedOutcome::Ident("Open".into()));
    }

    #[test]
    fn rejects_non_portable_expressions() {
        for bad in [
            "CASE WHEN expires_at <= NOW() THEN Expired ELSE Open END",
            "CASE WHEN expires_at <= CURRENT_TIMESTAMP THEN Expired ELSE Open END",
            "CASE WHEN expires_at <= GETUTCDATE() THEN Expired ELSE Open END",
            "CASE WHEN expires_at <= datetime('now') THEN Expired ELSE Open END",
            "CASE WHEN expires_at <= ? THEN Expired ELSE Open END",
            "CASE WHEN expires_at <= $1 THEN Expired ELSE Open END",
            "CASE WHEN expires_at <= @p1 THEN Expired ELSE Open END",
            "CASE WHEN expires_at <= :other THEN Expired ELSE Open END",
            "CASE WHEN other.expires_at <= :now THEN Expired ELSE Open END",
            "CASE WHEN expires_at <= :now THEN Expired ELSE Open END; DROP TABLE t",
            "CASE WHEN expires_at <= :now /* comment */ THEN Expired ELSE Open END",
            "CASE WHEN EXISTS (SELECT 1 FROM t) THEN Expired ELSE Open END",
            "CASE WHEN expires_at <= :now THEN Expired END",
        ] {
            assert!(
                parse(bad).is_err(),
                "expected non-portable expression to be rejected: {bad}"
            );
        }
    }

    #[test]
    fn validates_and_canonicalizes_date_text_literals() {
        assert_eq!(
            parse_temporal_literal_utc("2023-11-14").unwrap(),
            "2023-11-14T00:00:00.000000Z"
        );
        assert_eq!(
            parse_temporal_literal_utc("2023-11-14 22:15:00+00").unwrap(),
            "2023-11-14T22:15:00.000000Z"
        );
        assert_eq!(
            parse_temporal_literal_utc("2023-11-14T23:15:00.000450999+0100").unwrap(),
            "2023-11-14T22:15:00.000450Z"
        );
        assert_eq!(
            parse_temporal_literal_utc("2023-11-14 16:45:00-05:30").unwrap(),
            "2023-11-14T22:15:00.000000Z"
        );
        assert_eq!(
            parse_temporal_literal_utc("2024-02-29").unwrap(),
            "2024-02-29T00:00:00.000000Z"
        );
        for bad in [
            "",
            "not-a-date",
            "2023-02-29",
            "2023-02-30",
            "2023-11-14T25:00:00Z",
            "2023-11-14T22:15:00+14:01",
            "0001-01-01T00:00:00+05:00",
        ] {
            assert!(
                parse_temporal_literal_utc(bad).is_err(),
                "expected invalid temporal literal to be rejected: {bad}"
            );
        }
    }
}
