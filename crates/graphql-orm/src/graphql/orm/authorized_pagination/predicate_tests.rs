use super::super::*;
use super::budget::*;
use super::policy_sql::*;
use super::predicate::*;
use super::relation_filter::*;
use super::row_sql::*;
use std::any::TypeId;

fn cost_of(clause: &str) -> Cost {
    Cost::of(DatabaseBackend::Sqlite, clause).unwrap()
}

/// A policy over trusted clauses that are not read as hand-written SQL.
fn raw_policy(expression: &FilterExpression) -> Policy {
    match expression {
        FilterExpression::Raw { clause, values }
        | FilterExpression::TrustedFragment { clause, values } => Policy::Sql {
            sql: RowBoundSql::sql(clause.as_str()),
            values: values.clone(),
        },
        FilterExpression::And(children) => Policy::And(children.iter().map(raw_policy).collect()),
        FilterExpression::Or(children) => Policy::Or(children.iter().map(raw_policy).collect()),
    }
}

#[test]
fn generated_policy_drops_comparison_type_hints() {
    let policy = RowBoundFilter::new(|row| {
        (
            vec![
                format!("{row}.[code] = @P1"),
                format!("{row}.[ordinal] = @P2"),
            ],
            vec![
                SqlValue::String("item-42".into()),
                SqlValue::Int(42).with_mssql_type("SMALLINT"),
            ],
        )
    })
    .policy(DatabaseBackend::Mssql)
    .unwrap();
    assert_eq!(
        policy.flatten().1,
        vec![SqlValue::String("item-42".into()), SqlValue::Int(42)]
    );
}

const BACKENDS: [DatabaseBackend; 3] = [
    DatabaseBackend::Sqlite,
    DatabaseBackend::Postgres,
    DatabaseBackend::Mssql,
];

#[test]
fn over_budget_compact_closure_keeps_original_sql_and_binds() {
    let original_sql = "(CASE WHEN ? = 1 THEN 1 WHEN ? <> 1 THEN 0 END) = 1";
    let original_binds = vec![SqlValue::Int(1); 2];
    let compact_sql = RowBoundSql::sql("(SELECT ?)");
    let compact_binds = vec![SqlValue::Int(1)];
    let parentheses = MAX_EXPRESSION_DEPTH as usize;
    let over_budget = compact_sql.wrapped(&"(".repeat(parentheses), &")".repeat(parentheses));
    let render = |predicate: ReadPredicate| {
        let (sql, binds) = raw_policy(&predicate.root_expression()).flatten();
        (sql.bind(READ_PREDICATE_ROW), binds)
    };
    for backend in BACKENDS {
        let legacy = ReadPredicate::fragment(
            TypeId::of::<()>(),
            backend,
            None,
            RowBoundSql::sql(original_sql),
            original_binds.clone(),
            1,
        )
        .unwrap();
        let compact = legacy
            .clone()
            .with_compact_closure(compact_sql.clone(), compact_binds.clone());
        assert_eq!(
            render(compact),
            ("(SELECT ?) = 1".to_owned(), compact_binds.clone())
        );
        let fallback = legacy.with_compact_closure(over_budget.clone(), compact_binds.clone());
        assert_eq!(
            render(fallback),
            (original_sql.to_owned(), original_binds.clone())
        );
    }
}

/// The public code of a refusal.
fn code(error: &async_graphql::Error) -> String {
    error
        .extensions
        .as_ref()
        .and_then(|extensions| extensions.get("code"))
        .map(ToString::to_string)
        .unwrap_or_default()
}

#[test]
fn hand_written_qualifiers_become_row_references() {
    use DatabaseBackend::{Mssql, Postgres, Sqlite};
    // The clause bound to the row `R`, and whether every column in it
    // is written through the qualifier.
    let bind = |backend, clause: &str| {
        handwritten_sql(backend, clause, clause.matches('?').count())
            .map(|(sql, bound)| (sql.bind("R"), bound))
    };
    for backend in BACKENDS {
        // Only the bare word before a dot is the qualifier, matched
        // without ASCII case: not text in a string.
        assert_eq!(
            bind(
                backend,
                "__gom_self.a = ? AND __GOM_SELF . b <> '__gom_self.c' AND __gom_self.d IS NOT NULL"
            ),
            Ok((
                "R.a = ? AND R . b <> '__gom_self.c' AND R.d IS NOT NULL".to_owned(),
                true
            )),
            "{backend:?}"
        );
        // A physical column named like the qualifier keeps its name.
        assert_eq!(
            bind(backend, "__gom_self.__gom_self = 1"),
            Ok(("R.__gom_self = 1".to_owned(), true)),
            "{backend:?}"
        );
        // The expression forms a single-row test is written with.
        for clause in [
            "__gom_self.a IN (?, ?) OR NOT (__gom_self.b BETWEEN 1 AND 2.5)",
            "LOWER(__gom_self.a) LIKE ? ESCAPE '\\' AND __gom_self.b IS NULL",
            "CASE WHEN __gom_self.a > 0 THEN 1 ELSE 0 END = 1",
            // Constants that need no row, and numbers with no whole part.
            "__gom_self.expires_at > CURRENT_TIMESTAMP AND __gom_self.a > .5",
            "__gom_self.a IN (?, ?) AND __gom_self.b IN (LOWER(?), 'x')",
            "CAST(__gom_self.a AS INTEGER) = 1 AND COALESCE(__gom_self.b, 0) = 0",
            "1 = 1",
        ] {
            assert_eq!(
                bind(backend, clause).map(|(_, bound)| bound),
                Ok(true),
                "{backend:?}: {clause}"
            );
        }
        // A column not written through the qualifier leaves the clause
        // unbound: bare, delimited, or qualified by anything else.
        for clause in [
            "a = 1",
            "__gom_self.a = b",
            "\"a\" = 1",
            "t.a = 1",
            "sources.a = __gom_self.a",
            "t.__gom_self = 1",
            "__gom_self.a = 1 AND x.y.z = 2",
        ] {
            assert_eq!(
                bind(backend, clause).map(|(_, bound)| bound),
                Ok(false),
                "{backend:?}: {clause}"
            );
        }
        // Refused whatever the context.
        for (clause, refusal) in [
            // A subquery, or an alias of its own: the reviewer's probes.
            (
                "EXISTS (SELECT 1 FROM lookup AS '__gom_row_1' WHERE '__gom_row_1'.id = __gom_self.id)",
                PolicySqlRefusal::Keyword,
            ),
            (
                "EXISTS (SELECT 1 FROM lookup AS sources WHERE sources.id = __gom_self.id)",
                PolicySqlRefusal::Keyword,
            ),
            ("__gom_self.a IN (select 1)", PolicySqlRefusal::Keyword),
            ("__gom_self.a IS DISTINCT FROM 1", PolicySqlRefusal::Keyword),
            ("__gom_self.a = 1 JOIN t", PolicySqlRefusal::Keyword),
            ("WITH c AS (x) y", PolicySqlRefusal::Keyword),
            ("__gom_self.a = 1 UNION x", PolicySqlRefusal::Keyword),
            ("__gom_self.a = 1 INTERSECT x", PolicySqlRefusal::Keyword),
            ("__gom_self.a = 1 EXCEPT x", PolicySqlRefusal::Keyword),
            ("__gom_self.a = (VALUES (1))", PolicySqlRefusal::Keyword),
            ("__gom_self.a = (TABLE t)", PolicySqlRefusal::Keyword),
            // A clause that would close its own group, or the group it
            // is composed into, or end the statement.
            ("__gom_self.a = 1) OR (1 = 1", PolicySqlRefusal::Unbalanced),
            ("__gom_self.a = 1)", PolicySqlRefusal::Unbalanced),
            ("(__gom_self.a = 1", PolicySqlRefusal::Unbalanced),
            ("__gom_self.a = 1; x", PolicySqlRefusal::Unbalanced),
            // A string where an identifier stands.
            ("'__gom_row_1'.a = 1", PolicySqlRefusal::StringIdentifier),
            ("__gom_self.'a' = 1", PolicySqlRefusal::StringIdentifier),
            // Whitespace only the database would read as such.
            (
                "\u{feff}__gom_self.a = 1",
                PolicySqlRefusal::HiddenWhitespace,
            ),
            ("__gom_self.a\u{a0}= 1", PolicySqlRefusal::HiddenWhitespace),
            (
                "__gom_self.a = 1 AND\u{2003}b = 2",
                PolicySqlRefusal::HiddenWhitespace,
            ),
            // Comments, closed or not.
            ("__gom_self.a = 1 /* it's */", PolicySqlRefusal::Comment),
            (
                "__gom_self.a = 1 -- it's\n AND __gom_self.b = 2",
                PolicySqlRefusal::Comment,
            ),
            ("__gom_self.a = 1 -- to the end", PolicySqlRefusal::Comment),
            ("__gom_self.a = 1 /* open", PolicySqlRefusal::Comment),
            // String continuation.
            (
                "__gom_self.a = 'x' 'y'",
                PolicySqlRefusal::StringContinuation,
            ),
            (
                "__gom_self.a = 'x'\n  'y'",
                PolicySqlRefusal::StringContinuation,
            ),
            // Delimited spellings of generated names.
            ("\"__gom_self\".a = 1", PolicySqlRefusal::ReservedName),
            ("\"__GOM_ROW_1\".a = 1", PolicySqlRefusal::ReservedName),
            (
                "\"__gom_closure_2_t\".a = 1",
                PolicySqlRefusal::ReservedName,
            ),
            // The qualifier with no column after it.
            ("__gom_self = 1", PolicySqlRefusal::AmbiguousRow),
            ("f(__gom_self)", PolicySqlRefusal::AmbiguousRow),
            // Unreadable SQL.
            ("__gom_self.a = 'open", PolicySqlRefusal::Unreadable),
            ("__gom_self.a = \"open", PolicySqlRefusal::Unreadable),
        ] {
            assert_eq!(bind(backend, clause), Err(refusal), "{backend:?}: {clause}");
        }
        // Keywords inside a string are text.
        assert_eq!(
            bind(backend, "__gom_self.a = 'SELECT x FROM y -- z'").map(|(_, bound)| bound),
            Ok(true),
            "{backend:?}"
        );
    }
    // A word is a keyword only where its dialect reads it as one, in
    // the position it reads it as one. Anywhere else it could name a
    // column, so it leaves the clause unbound.
    for (backends, clause, bound) in [
        // `UNKNOWN` is a PostgreSQL truth value after `IS [NOT]` only.
        (
            &BACKENDS[..],
            "__gom_self.active = 1 AND unknown = 0",
            false,
        ),
        (&[Postgres][..], "(__gom_self.a = 1) IS NOT UNKNOWN", true),
        (&[Postgres], "(__gom_self.a = 1) IS UNKNOWN", true),
        (&[Sqlite, Mssql], "(__gom_self.a = 1) IS UNKNOWN", false),
        // Operators where no operand precedes them.
        (&BACKENDS, "like = 1", false),
        (&BACKENDS, "__gom_self.a = end", false),
        (&BACKENDS, "__gom_self.a = 1 AND escape = 2", false),
        (&BACKENDS, "between > 1", false),
        (&BACKENDS, "NOT glob", false),
        // Operators of another dialect.
        (
            &[Postgres],
            "__gom_self.a ILIKE ? AND __gom_self.b SIMILAR TO 'x'",
            true,
        ),
        (&[Sqlite, Mssql], "__gom_self.a ILIKE ?", false),
        (&[Sqlite, Mssql], "__gom_self.b SIMILAR TO 'x'", false),
        (
            &[Sqlite],
            "__gom_self.a GLOB ? OR __gom_self.b NOT REGEXP 'x'",
            true,
        ),
        (&[Postgres, Mssql], "__gom_self.a GLOB ?", false),
        (
            &[Sqlite, Postgres],
            "__gom_self.a ISNULL OR __gom_self.b NOTNULL",
            true,
        ),
        (&[Mssql], "__gom_self.a NOTNULL", false),
        // Quantifiers and casts are calls, never bare words.
        (&BACKENDS, "__gom_self.a = ANY (?)", true),
        (&BACKENDS, "__gom_self.a = any", false),
        (&BACKENDS, "cast = 1", false),
        // The last part of a qualified name is an identifier, whatever
        // it spells: an operator may follow it, and no number starts
        // after it.
        (&[Sqlite], "__gom_self.glob GLOB ?", true),
        (
            &BACKENDS,
            "__gom_self.like = ? AND __gom_self.in IN (1) AND __gom_self.not LIKE ?",
            true,
        ),
        (
            &BACKENDS,
            "__gom_self.between BETWEEN 1 AND 2 AND __gom_self.escape NOT IN (3)",
            true,
        ),
        (&BACKENDS, "__gom_self.like.5 > 1", false),
        (&BACKENDS, "__gom_self.a > t.between.5", false),
        // The ordinary positions.
        (
            &BACKENDS,
            "__gom_self.a NOT LIKE ? ESCAPE '!' AND __gom_self.b NOT IN (1, 2) \
             AND __gom_self.c NOT BETWEEN 1 AND 2 AND (__gom_self.d) IN (3)",
            true,
        ),
        (
            &BACKENDS,
            "CASE WHEN __gom_self.a IS NOT NULL THEN __gom_self.b ELSE 0 END IN (1) \
             AND 'x' LIKE ? AND ? BETWEEN 1 AND 2",
            true,
        ),
        // A number may start with its dot after a keyword or operator.
        (&BACKENDS, "__gom_self.score BETWEEN .5 AND .8", true),
        (
            &BACKENDS,
            "__gom_self.score IN (.5, -.25) OR __gom_self.score > .1",
            true,
        ),
        (
            &BACKENDS,
            "CASE WHEN __gom_self.a > 0 THEN .5 ELSE .25 END > __gom_self.b",
            true,
        ),
        // Not after a name, and not across whitespace.
        (&BACKENDS, "__gom_self.score > t.5", false),
        (&BACKENDS, "__gom_self.score BETWEEN . 5 AND 1", false),
    ] {
        for backend in backends {
            assert_eq!(
                bind(*backend, clause).map(|(_, bound)| bound),
                Ok(bound),
                "{backend:?}: {clause}"
            );
        }
    }
    // Placeholders: only the anonymous `?`, one per bind value.
    for backend in BACKENDS {
        for clause in [
            "__gom_self.owner_id = ?1",
            "__gom_self.owner_id = $1",
            "__gom_self.owner_id = @p1",
            "__gom_self.owner_id = @P2 AND __gom_self.a = ?",
        ] {
            assert_eq!(
                handwritten_sql(backend, clause, 1).map(|_| ()),
                Err(PolicySqlRefusal::NamedPlaceholder),
                "{backend:?}: {clause}"
            );
        }
        // More placeholders than values, and fewer.
        for (clause, binds) in [
            ("__gom_self.owner_id = ?", 0),
            ("__gom_self.owner_id = ? AND __gom_self.a = ?", 1),
            ("__gom_self.owner_id = 1", 1),
            ("__gom_self.owner_id = ?", 2),
        ] {
            assert_eq!(
                handwritten_sql(backend, clause, binds).map(|_| ()),
                Err(PolicySqlRefusal::PlaceholderCount),
                "{backend:?}: {clause} with {binds}"
            );
        }
        // A `?` in a string or a delimited name is not a placeholder.
        assert_eq!(
            handwritten_sql(backend, "__gom_self.a = '?' AND __gom_self.\"b?\" = ?", 1)
                .map(|(sql, bound)| (sql.bind("R"), bound)),
            Ok(("R.a = '?' AND R.\"b?\" = ?".to_owned(), true)),
            "{backend:?}"
        );
    }
    // A filter's conditions share one flat bind list: its total must
    // match before the list is divided among them.
    for backend in BACKENDS {
        let conditions = [
            "__gom_self.tenant_id = ?".to_owned(),
            "__gom_self.owner_id = ? AND __gom_self.note <> '?' AND \"a?\" IS NULL".to_owned(),
        ];
        assert_eq!(
            ensure_bind_count(backend, &conditions, 2),
            Ok(()),
            "{backend:?}"
        );
        for binds in [0, 1, 3] {
            assert_eq!(
                ensure_bind_count(backend, &conditions, binds),
                Err(PolicySqlRefusal::PlaceholderCount),
                "{backend:?}: {binds}"
            );
        }
        assert_eq!(
            ensure_bind_count(backend, &["a = 'open".to_owned()], 0),
            Err(PolicySqlRefusal::Unreadable),
            "{backend:?}"
        );
    }
    // Named parameters and variables, as each dialect spells them.
    for (backend, clause) in [
        (Sqlite, "__gom_self.owner_id = :owner"),
        (Sqlite, "__gom_self.owner_id = @owner"),
        (Sqlite, "__gom_self.owner_id = $owner"),
        (Mssql, "__gom_self.owner_id = @owner"),
        (Mssql, "__gom_self.owner_id = @@spid"),
        (Postgres, "__gom_self.owner_id = $owner"),
    ] {
        assert_eq!(
            handwritten_sql(backend, clause, 0).map(|_| ()),
            Err(PolicySqlRefusal::NamedPlaceholder),
            "{backend:?}: {clause}"
        );
    }
    // Non-ASCII text in a string is text.
    assert_eq!(
        bind(Sqlite, "__gom_self.a = '\u{feff}\u{a0}'").map(|(_, bound)| bound),
        Ok(true)
    );
    // `TRUE` and `FALSE` are literals where the dialect has them; on
    // SQL Server they would be column names.
    for (backend, bound) in [(Sqlite, true), (Postgres, true), (Mssql, false)] {
        assert_eq!(
            bind(backend, "__gom_self.a = TRUE OR __gom_self.b = false").map(|(_, b)| b),
            Ok(bound),
            "{backend:?}"
        );
    }
    // Scalar constants, per dialect.
    for (backend, clause, bound) in [
        (Mssql, "__gom_self.a = CURRENT_USER", true),
        (Postgres, "__gom_self.a < LOCALTIMESTAMP", true),
        (Sqlite, "__gom_self.a = CURRENT_USER", false),
        (Mssql, "__gom_self.a < CURRENT_DATE", false),
        (Sqlite, "__gom_self.a < CURRENT_DATE", true),
    ] {
        assert_eq!(
            bind(backend, clause).map(|(_, b)| b),
            Ok(bound),
            "{backend:?}: {clause}"
        );
    }
    // A fraction needs a number, not a name, before its dot.
    assert_eq!(
        bind(Postgres, "__gom_self.a > f(1).5").map(|(_, b)| b),
        Ok(false)
    );
    // SQL Server `#` names; PostgreSQL unmatched subscripts.
    for clause in ["#t.a = 1", "__gom_self.a = #b"] {
        assert_eq!(
            bind(Mssql, clause),
            Err(PolicySqlRefusal::TemporaryName),
            "{clause}"
        );
    }
    for clause in [
        "__gom_self.t[1 = 1",
        "__gom_self.t 1] = 1",
        "(__gom_self.t[1) ]",
    ] {
        assert_eq!(
            bind(Postgres, clause),
            Err(PolicySqlRefusal::Unbalanced),
            "{clause}"
        );
    }
    // SQLite: `IN` over a table or a table-valued function.
    for clause in [
        "__gom_self.a IN t",
        "__gom_self.a NOT IN main.t",
        "__gom_self.a IN (json_each(?))",
        "__gom_self.a IN (generate_series(1, 9))",
    ] {
        assert_eq!(
            bind(Sqlite, clause),
            Err(PolicySqlRefusal::TableOperand),
            "{clause}"
        );
    }
    // PostgreSQL: `U&` strings and identifiers, and an unclosed dollar
    // quote; dollar-quoted and escape strings are text, an array
    // subscript is code.
    for clause in ["__gom_self.a = U&'\\0061'", "u&\"\\0061\" = 1"] {
        assert_eq!(
            bind(Postgres, clause),
            Err(PolicySqlRefusal::UnicodeEscape),
            "{clause}"
        );
    }
    assert_eq!(
        bind(Postgres, "__gom_self.a = $q$ open"),
        Err(PolicySqlRefusal::Unreadable)
    );
    assert_eq!(
        bind(
            Postgres,
            "__gom_self.a = $q$ __gom_self.b $q$ AND __gom_self.c = E'\\'__gom_self.d' AND __gom_self.tags[1] = __gom_self.i::text"
        ),
        Ok((
            "R.a = $q$ __gom_self.b $q$ AND R.c = E'\\'__gom_self.d' AND R.tags[1] = R.i::text"
                .to_owned(),
            true
        ))
    );
    // SQL Server and SQLite: brackets delimit a name.
    for backend in [Mssql, Sqlite] {
        assert_eq!(
            bind(backend, "__gom_self.[j] = 1 AND [k] = 2"),
            Ok(("R.[j] = 1 AND [k] = 2".to_owned(), false)),
            "{backend:?}"
        );
        assert_eq!(
            bind(backend, "[__gom_row_1].j = 1"),
            Err(PolicySqlRefusal::ReservedName),
            "{backend:?}"
        );
    }
    assert_eq!(
        bind(
            Mssql,
            "__gom_self.a = N'__gom_self.b' AND __gom_self.b = N'x'"
        ),
        Ok(("R.a = N'__gom_self.b' AND R.b = N'x'".to_owned(), true))
    );
    // SQLite: backticks delimit a name, a named parameter is a word,
    // and the implicit row id columns are refused however written.
    assert_eq!(
        bind(Sqlite, "__gom_self.a = 1 AND `b` = 1"),
        Ok(("R.a = 1 AND `b` = 1".to_owned(), false))
    );
    for clause in [
        "rowid = 1",
        "__gom_self.ROWID = 1",
        "__gom_self._rowid_ = 1",
        "__gom_self.\"oid\" = 1",
        "[oid] = 1",
    ] {
        assert_eq!(
            bind(Sqlite, clause),
            Err(PolicySqlRefusal::ImplicitRowid),
            "{clause}"
        );
    }
    // Elsewhere those are ordinary column names.
    assert_eq!(
        bind(Postgres, "__gom_self.oid = 1").map(|(_, bound)| bound),
        Ok(true)
    );
    // Every refusal is AUTHORIZATION_MISCONFIGURED.
    let error = async_graphql::Error::from(PolicySqlRefusal::Keyword);
    assert_eq!(code(&error), "\"AUTHORIZATION_MISCONFIGURED\"");
}

#[test]
fn the_bind_splitter_fails_closed() {
    use super::super::query::{
        checked_filter_expression, ensure_composable_sql, split_filter_binds,
    };
    let conditions = [
        "tenant_id = ?".to_owned(),
        "owner_id = ? AND note <> '?' AND \"a?\" IS NULL".to_owned(),
    ];
    let ints = |values: &[i64]| {
        values
            .iter()
            .copied()
            .map(SqlValue::Int)
            .collect::<Vec<_>>()
    };
    let refused =
        |error: sqlx::Error| code(&crate::graphql::errors::graphql_error_from_sqlx(error));
    for backend in BACKENDS {
        // Each condition takes exactly its own values.
        assert_eq!(
            split_filter_binds(backend, &conditions, &ints(&[7, 42])).unwrap(),
            Some(FilterExpression::And(vec![
                FilterExpression::Raw {
                    clause: conditions[0].clone(),
                    values: ints(&[7]),
                },
                FilterExpression::Raw {
                    clause: conditions[1].clone(),
                    values: ints(&[42]),
                },
            ])),
            "{backend:?}"
        );
        assert_eq!(split_filter_binds(backend, &[], &[]).unwrap(), None);
        // A surplus, a deficit, and values with no condition at all:
        // nothing is divided, dropped or moved.
        for (conditions, values) in [
            (&conditions[..], ints(&[7, 7, 42])),
            (&conditions[..], ints(&[7])),
            (&conditions[..], ints(&[])),
            (&[][..], ints(&[1])),
        ] {
            assert_eq!(
                refused(split_filter_binds(backend, conditions, &values).unwrap_err()),
                "\"AUTHORIZATION_MISCONFIGURED\"",
                "{backend:?}: {values:?}"
            );
        }
    }
    // Placeholders a statement does not number itself cannot be
    // composed with a policy. PostgreSQL and SQL Server renumber every
    // `$N` and `@pN`, as generated filters write them; SQLite sends the
    // text as written.
    use DatabaseBackend::{Mssql, Postgres, Sqlite};
    for (backend, clause, composable) in [
        (Sqlite, "status = ?", true),
        (Sqlite, "status = ?1", false),
        (Sqlite, "status = ?1 OR previous = ?1", false),
        (Sqlite, "status = :status", false),
        (Sqlite, "status = @status", false),
        (Sqlite, "status = $status", false),
        (Sqlite, "status = $1", false),
        (Sqlite, "status = '?1' AND \":name\" = ?", true),
        (Postgres, "status = $1 AND other = $2", true),
        (Postgres, "status = ? AND other @> ?", true),
        (Postgres, "status = $name", false),
        (Mssql, "[status] = @P1 AND [other] = @p2", true),
        (Mssql, "[status] = @status", false),
        (Mssql, "[label]]?] = ?", true),
    ] {
        assert_eq!(
            ensure_composable_sql(backend, clause).is_ok(),
            composable,
            "{backend:?}: {clause}"
        );
    }
    assert_eq!(
        refused(ensure_composable_sql(Sqlite, "status = ?1").unwrap_err()),
        "\"AUTHORIZATION_MISCONFIGURED\""
    );
    // The default adapter counts with the dialect of the checked call,
    // not the build's default backend: `]]` is an escaped bracket in a
    // SQL Server name, and SQLite closes the name at its first `]`.
    struct Labelled;
    impl DatabaseFilter for Labelled {
        fn to_sql_conditions(&self) -> (Vec<String>, Vec<SqlValue>) {
            (vec!["[label]]?] = ?".to_owned()], vec![SqlValue::Int(1)])
        }
        fn is_empty(&self) -> bool {
            false
        }
    }
    assert_eq!(
        checked_filter_expression(Mssql, || Labelled.to_filter_expression()).unwrap(),
        Some(FilterExpression::Raw {
            clause: "[label]]?] = ?".to_owned(),
            values: ints(&[1]),
        })
    );
    assert_eq!(
        refused(checked_filter_expression(Sqlite, || Labelled.to_filter_expression()).unwrap_err()),
        "\"AUTHORIZATION_MISCONFIGURED\""
    );
    // A filter that returns an expression of its own is returned as is.
    let own = Some(FilterExpression::trusted_fragment("1 = 1", Vec::new()));
    assert_eq!(
        checked_filter_expression(Mssql, || own.clone()).unwrap(),
        own
    );
    // A filter that panics leaves no dialect behind on the thread.
    assert!(super::super::query::checked_adapter_is_idle());
    let panicked = std::panic::catch_unwind(|| {
        checked_filter_expression(Mssql, || panic!("a host filter panicked"))
    });
    assert!(panicked.is_err());
    assert!(super::super::query::checked_adapter_is_idle());
    // SQL Server `@@name` system functions are not parameters.
    assert!(ensure_composable_sql(Mssql, "[id] = @@SPID AND @@ROWCOUNT > 0").is_ok());
    assert!(ensure_composable_sql(Mssql, "[id] = @spid").is_err());
}

#[test]
fn a_filter_expression_override_is_checked_beside_a_policy() {
    use super::super::query::composed_filter_expression;
    /// A host filter that returns an expression of its own.
    struct Override(&'static str, Vec<SqlValue>);
    impl DatabaseFilter for Override {
        fn to_sql_conditions(&self) -> (Vec<String>, Vec<SqlValue>) {
            (Vec::new(), Vec::new())
        }
        fn is_empty(&self) -> bool {
            false
        }
        fn to_filter_expression(&self) -> Option<FilterExpression> {
            Some(FilterExpression::Raw {
                clause: self.0.to_owned(),
                values: self.1.clone(),
            })
        }
    }
    type Backend = crate::graphql::orm::DefaultBackend;
    let ints = |values: &[i64]| {
        values
            .iter()
            .copied()
            .map(SqlValue::Int)
            .collect::<Vec<_>>()
    };
    let composed = |clause, values: &[i64], policed| {
        composed_filter_expression::<_, Backend>(&Override(clause, ints(values)), policed)
            .map_err(|error| code(&crate::graphql::errors::graphql_error_from_sqlx(error)))
    };
    // Beside a policy every leaf holds exactly its own values: a
    // surplus would shift the policy's binds, a deficit takes them.
    for values in [&[1, 99][..], &[]] {
        assert_eq!(
            composed("score >= ?", values, true),
            Err("\"AUTHORIZATION_MISCONFIGURED\"".to_owned()),
            "{values:?}"
        );
    }
    assert_eq!(
        composed("score >= ?", &[1], true),
        Ok(Some(FilterExpression::Raw {
            clause: "score >= ?".to_owned(),
            values: ints(&[1]),
        }))
    );
    // With no policy the filter's expression is passed through.
    assert!(composed("score >= ?", &[1, 99], false).is_ok());
}

#[test]
fn generated_names_are_exactly_the_reserved_ones() {
    for name in [
        "__gom_self",
        "__gom_row_1",
        "__gom_row_27",
        "__gom_visibility_3",
        "__gom_closure_1",
        "__gom_closure_2_t",
        "__gom_closure_2_h64",
        "__gom_closure_10_anything",
    ] {
        assert!(generated_name(name), "{name}");
        assert_eq!(
            code(&ensure_table_name(DatabaseBackend::Sqlite, name).unwrap_err()),
            "\"AUTHORIZATION_MISCONFIGURED\"",
            "{name}"
        );
    }
    for name in [
        "__gom_orders",
        "__gom_",
        "__gom_row_",
        "__gom_row_x",
        "__gom_row_1_x",
        "__gom_rows_1",
        "__gom_closure_",
        "__gom_closure_x",
        "__gom_closure_1_",
        "__gom_self_service",
        "gom_row_1",
    ] {
        assert!(!generated_name(name), "{name}");
        assert!(
            ensure_table_name(DatabaseBackend::Sqlite, name).is_ok(),
            "{name}"
        );
    }
    // The table's own name decides, in any case, delimited or not.
    for backend in BACKENDS {
        assert!(ensure_table_name(backend, "main.\"__GOM_Row_1\"").is_err());
        assert!(ensure_table_name(backend, "__gom_row_1.orders").is_ok());
    }
}

#[test]
fn aliases_avoid_every_name_in_scope() {
    use DatabaseBackend::{Mssql, Postgres, Sqlite};
    let scope = |backend, sql: &str| Scope::of(backend, sql).unwrap();
    assert_eq!(scope(Sqlite, "x = 1").level(ROW_ALIASES), 1);
    assert_eq!(scope(Sqlite, "x = 1").level(CLOSURE_ALIASES), 1);
    // An alias already rendered inside, of either row family.
    assert_eq!(scope(Sqlite, "FROM t AS __gom_row_1").level(ROW_ALIASES), 2);
    assert_eq!(
        scope(Sqlite, "FROM t AS __gom_visibility_1").level(ROW_ALIASES),
        2
    );
    // Tables named like an alias, bare or delimited, in any case.
    assert_eq!(
        scope(
            Sqlite,
            "FROM \"__GOM_ROW_1\" JOIN [__gom_row_2] JOIN `__gom_visibility_3`"
        )
        .level(ROW_ALIASES),
        4
    );
    assert_eq!(
        scope(Mssql, "FROM [__gom_row_1] JOIN \"__gom_row_2\"").level(ROW_ALIASES),
        3
    );
    // A table with the exact name of a closure's common table
    // expression, and names derived from a level.
    for backend in [Sqlite, Postgres, Mssql] {
        assert_eq!(
            scope(backend, "FROM \"__gom_closure_1\"").level(CLOSURE_ALIASES),
            2,
            "{backend:?}"
        );
        assert_eq!(
            scope(
                backend,
                "FROM __gom_closure_1_t JOIN \"__gom_closure_2_h7\""
            )
            .level(CLOSURE_ALIASES),
            3,
            "{backend:?}"
        );
        // A longer number is another level.
        assert_eq!(
            scope(backend, "FROM __gom_closure_10").level(CLOSURE_ALIASES),
            1,
            "{backend:?}"
        );
        // Strings and comments name nothing.
        assert_eq!(
            scope(backend, "'__gom_closure_1' /* __gom_closure_1 */").level(CLOSURE_ALIASES),
            1,
            "{backend:?}"
        );
    }
    // The tables the caller knows to be visible.
    assert_eq!(
        scope(Sqlite, "FROM t AS __gom_row_2")
            .table(Sqlite, "main.__GOM_row_1")
            .level(ROW_ALIASES),
        3
    );
    assert_eq!(
        scope(Mssql, "x = 1")
            .table(Mssql, "[dbo].[__gom_closure_1]")
            .level(CLOSURE_ALIASES),
        2
    );
    // SQL that cannot be read with certainty allocates nothing.
    assert!(Scope::of(Sqlite, "x = 'open").is_err());
}

#[test]
fn a_count_ordering_allocates_both_of_its_aliases() {
    use DatabaseBackend::Sqlite;
    let policy = |clause: &str, unbound: bool| ReadPredicate {
        entity: TypeId::of::<()>(),
        backend: Sqlite,
        table: Some("targets"),
        policy: Policy::Sql {
            sql: handwritten_sql(Sqlite, clause, 0).unwrap().0,
            values: Vec::new(),
        },
        unbound,
        column_tests_only: false,
        cost: Cost::default(),
        negation: Negation::Sql,
        logic: None,
        original_sites: false,
    };
    let count = |source: &str, target: &str, policy: Option<&ReadPredicate>| {
        relation_count_sql(Sqlite, source, target, &[("s", "id")], policy).map(|(sql, _)| sql)
    };
    let flag = policy("__gom_self.flag = 1", false);
    assert_eq!(
        count("sources", "targets", Some(&flag)).unwrap(),
        "(SELECT COUNT(*) FROM (SELECT * FROM targets AS __gom_row_1 WHERE \
         __gom_row_1.flag = 1) AS __gom_visibility_1 WHERE __gom_visibility_1.s = sources.id)"
    );
    assert_eq!(
        count("sources", "targets", None).unwrap(),
        "(SELECT COUNT(*) FROM targets AS __gom_visibility_1 WHERE __gom_visibility_1.s = sources.id)"
    );
    // A table once named like the fixed alias is an ordinary table now.
    assert_eq!(
        count("__graphql_orm_order_relation", "targets", None).unwrap(),
        "(SELECT COUNT(*) FROM targets AS __gom_visibility_1 WHERE \
         __gom_visibility_1.s = __graphql_orm_order_relation.id)"
    );
    // A source or target table named like a row alias never reaches the
    // statement: SQLite would fall back to it for a column the counted
    // table lacks.
    for table in [
        "__gom_row_1",
        "main.\"__GOM_ROW_1\"",
        "[__gom_visibility_1]",
    ] {
        for result in [
            count(table, "targets", Some(&flag)),
            count(table, "targets", None),
            count("sources", table, None),
        ] {
            assert_eq!(
                code(&result.unwrap_err()),
                "\"AUTHORIZATION_MISCONFIGURED\"",
                "{table}"
            );
        }
    }
    // A name inside the policy that an alias would collide with moves
    // both aliases.
    let nested = ReadPredicate {
        policy: Policy::sql(
            "EXISTS (SELECT 1 FROM (SELECT * FROM o AS __gom_row_1 WHERE 1 = 1) AS \
             __gom_visibility_1 WHERE 1 = 1)",
        ),
        ..policy("1 = 1", false)
    };
    assert!(
        count("sources", "targets", Some(&nested))
            .unwrap()
            .starts_with("(SELECT COUNT(*) FROM (SELECT * FROM targets AS __gom_row_2 WHERE ")
    );
    assert!(
        count("sources", "targets", Some(&nested))
            .unwrap()
            .ends_with(" AS __gom_visibility_2 WHERE __gom_visibility_2.s = sources.id)")
    );
    // A policy with a column that is not written through the row is
    // refused: the count evaluates it in a correlated subquery.
    assert_eq!(
        code(&count("sources", "targets", Some(&policy("flag = 1", true))).unwrap_err()),
        "\"AUTHORIZATION_MISCONFIGURED\""
    );
}

#[test]
fn negation_refuses_empty_inner_shapes() {
    for expression in [
        FilterExpression::And(vec![]),
        FilterExpression::trusted_fragment("", vec![]),
        FilterExpression::Or(vec![FilterExpression::trusted_fragment("", vec![])]),
    ] {
        let predicate = ReadPredicate {
            entity: TypeId::of::<()>(),
            backend: DatabaseBackend::Sqlite,
            table: None,
            policy: raw_policy(&expression),
            unbound: false,
            column_tests_only: false,
            cost: Cost::default(),
            negation: Negation::Sql,
            logic: None,
            original_sites: false,
        };
        assert!(predicate.not().is_err());
    }
}

fn sqlite_fragment(clause: &str, values: Vec<SqlValue>) -> ReadPredicate {
    ReadPredicate {
        entity: TypeId::of::<()>(),
        backend: DatabaseBackend::Sqlite,
        table: None,
        policy: Policy::Sql {
            sql: RowBoundSql::sql(clause),
            values,
        },
        unbound: false,
        column_tests_only: false,
        cost: Cost::of(DatabaseBackend::Sqlite, clause).unwrap(),
        negation: Negation::Sql,
        logic: None,
        original_sites: false,
    }
}

#[test]
fn folds_stay_flat_and_deep_trees_are_refused_within_a_small_stack() {
    // Build, render, format, clone, compare and drop on an explicit 2 MiB
    // stack, the size of a default tokio worker or test thread.
    std::thread::Builder::new()
        .stack_size(2 << 20)
        .spawn(|| {
            let render = |predicate: &ReadPredicate| {
                render_filter_expression(
                    DatabaseBackend::Sqlite,
                    &predicate.root_expression(),
                    &mut 1,
                    &mut Vec::new(),
                )
            };
            let leaf = || sqlite_fragment("x = ?", vec![SqlValue::Int(1)]);
            // A 50,000-term `or` fold is one node, rendered in chunks.
            let mut wide = leaf();
            for _ in 0..50_000 {
                wide = wide.or(leaf()).unwrap();
            }
            assert!(matches!(&wide.policy, Policy::Or(children) if children.len() == 50_001));
            let clause = render(&wide);
            assert_eq!(wide.cost.depth, cost_of(&clause).depth);
            assert_eq!(wide.cost.units, cost_of(&clause).units);
            assert_eq!(
                wide.cost.depth,
                1 + super::super::query::filter_chain_levels(50_001)
            );
            assert!(!format!("{wide:?}").is_empty());
            let copy = wide.clone();
            assert!(copy.root_expression() == wide.root_expression());
            drop((copy, wide));
            // An alternating `and`/`or` chain is refused at the depth
            // limit; the deepest that builds is measured exactly.
            let (mut deepest, mut levels) = (leaf(), 0);
            loop {
                let next = if levels % 2 == 0 {
                    deepest.clone().and(leaf())
                } else {
                    deepest.clone().or(leaf())
                };
                match next {
                    Ok(next) => {
                        deepest = next;
                        levels += 1;
                    }
                    Err(_) => break,
                }
            }
            assert_eq!(levels, READ_PREDICATE_MAX_EXPRESSION_DEPTH);
            let clause = render(&deepest);
            assert_eq!(cost_of(&clause).depth, READ_PREDICATE_MAX_EXPRESSION_DEPTH);
            assert_eq!(deepest.cost.depth, cost_of(&clause).depth);
            assert!(!format!("{deepest:?}").is_empty());
            let copy = deepest.clone();
            assert!(copy.root_expression() == deepest.root_expression());
            drop((copy, deepest));
            // `not` swaps a predicate with its negation, so a `not` chain
            // of any length alternates between two renderings and never
            // deepens.
            let mut negated = leaf();
            for step in 1..=1_000 {
                negated = negated.not().unwrap();
                let clause = render(&negated);
                assert_eq!(
                    clause,
                    if step % 2 == 0 {
                        "x = ?"
                    } else {
                        "NOT (x = ?)"
                    }
                );
                assert_eq!(negated.cost.depth, cost_of(&clause).depth);
            }
        })
        .unwrap()
        .join()
        .unwrap();
}

#[test]
fn fold_byte_estimates_never_undercount_the_render() {
    let render = |predicate: &ReadPredicate| {
        render_filter_expression(
            DatabaseBackend::Sqlite,
            &predicate.root_expression(),
            &mut 1,
            &mut Vec::new(),
        )
    };
    for and in [true, false] {
        let leaf = || sqlite_fragment("x IS NULL", Vec::new());
        let step = |fold: ReadPredicate| {
            if and {
                fold.and(leaf())
            } else {
                fold.or(leaf())
            }
        };
        let mut fold = leaf();
        let mut terms = 1;
        // Grow without copying until close to the budget, checking the
        // estimate on the way, then step carefully up to the refusal.
        while fold.cost.bytes + 64 < READ_PREDICATE_MAX_RENDERED_BYTES {
            fold = step(fold).unwrap();
            terms += 1;
            if terms % 9_973 == 0 {
                assert!(fold.cost.bytes >= render(&fold).len(), "{terms}");
            }
        }
        while let Ok(next) = step(fold.clone()) {
            fold = next;
        }
        // The last fold that builds renders within the budget.
        let clause = render(&fold);
        assert!(fold.cost.bytes >= clause.len());
        assert!(
            clause.len() <= READ_PREDICATE_MAX_RENDERED_BYTES,
            "{}",
            clause.len()
        );
        assert!(
            clause.len() > READ_PREDICATE_MAX_RENDERED_BYTES * 9 / 10,
            "{}",
            clause.len()
        );
    }
}

#[test]
fn relation_policy_sql_is_budgeted_per_statement() {
    let fragment = "x".repeat(READ_PREDICATE_MAX_STATEMENT_RELATION_BYTES / 3);
    let mut budget = RelationFilterBudget::new();
    for _ in 0..3 {
        budget
            .charge::<crate::graphql::orm::DefaultBackend>(&fragment)
            .unwrap();
    }
    assert!(
        budget
            .charge::<crate::graphql::orm::DefaultBackend>(&fragment)
            .is_err()
    );
    let mut nodes = RelationFilterBudget::new();
    assert_eq!((0..200).filter(|_| nodes.take_node()).count(), 128);
}

#[test]
fn composition_cost_counts_subqueries_closures_and_placeholders() {
    // Parentheses in quoted names and plain groups are not subqueries.
    let clause = "EXISTS (SELECT 1 FROM (SELECT * FROM [a(b] WHERE (x = ?)) AS \"(SELECT\" \
                  WHERE 'it''s (SELECT' = (SELECT 2))";
    let cost = cost_of(clause);
    assert_eq!(cost.nesting, 2);
    // Three parentheses deep; SQL Server units 11 + 11 + 1.
    assert_eq!((cost.depth, cost.units), (3, 23));
    assert_eq!(cost_of("NOT (NOT (x)) AND KNOT (y)").units, 4);
    assert_eq!(cost.closures, 0);
    assert_eq!(cost.bytes, clause.len() + 6);
    assert_eq!(cost_of("(WITH c AS (SELECT 1) SELECT 1)").nesting, 2);
    // Closure nesting: the distinct levels that open a closure. A name
    // that opens none, bare or delimited, is not one.
    assert_eq!(cost_of("__gom_closure_2_l0 __gom_closure_1").closures, 0);
    assert_eq!(
        cost_of(
            "(WITH RECURSIVE __gom_closure_3 (p) AS (SELECT (WITH RECURSIVE __gom_closure_2 (p) \
             AS (SELECT 1 FROM \"__gom_closure_1\") SELECT 1)) SELECT 1) AND \
             (WITH RECURSIVE __gom_closure_2 (p) AS (SELECT 1) SELECT 1)"
        )
        .closures,
        2
    );
    // A relation's truth for a closure counts like its `EXISTS`: one
    // relation, nested as deep.
    let truth = cost_of(
        "COALESCE((SELECT MAX(__gom_visibility_2.__gom_truth) FROM (SELECT COALESCE((SELECT \
         MAX(__gom_visibility_1.__gom_truth) FROM (SELECT 2 AS __gom_truth FROM t AS \
         __gom_row_1 WHERE __gom_row_1.k = __gom_row_2.k) AS __gom_visibility_1), 0) AS \
         __gom_truth FROM t AS __gom_row_2 WHERE __gom_row_2.k = s.k) AS __gom_visibility_2), \
         CASE WHEN s.k IS NOT NULL THEN 0 ELSE 1 END) + (SELECT MAX(x.y) FROM x)",
    );
    assert_eq!((truth.relations, truth.exists, truth.nesting), (2, 2, 4));
    let exists = cost_of(
        "EXISTS (SELECT 1 FROM (SELECT * FROM t AS __gom_row_2 WHERE EXISTS (SELECT 1 FROM \
         (SELECT * FROM t AS __gom_row_1 WHERE 1 = 1) AS __gom_visibility_1 WHERE \
         __gom_visibility_1.k = __gom_row_2.k)) AS __gom_visibility_2 WHERE \
         __gom_visibility_2.k = s.k)",
    );
    assert_eq!(
        (truth.relations, truth.exists, truth.nesting),
        (exists.relations, exists.exists, exists.nesting)
    );
    // Closure instances: one per CTE opening or SQL Server walk alias,
    // not per reference.
    let cte = cost_of("(WITH RECURSIVE __gom_closure_1 (__gom_p0) AS (SELECT 1) SELECT 1)");
    assert_eq!(cte.instances, 1);
    let walk = cost_of(
        "(SELECT 1 FROM (SELECT 1) AS __gom_closure_2_g OUTER APPLY (SELECT 1 WHERE \
         __gom_closure_2_g.__gom_p0 = 1) AS __gom_closure_2_r) AS __gom_closure_1_g",
    );
    assert_eq!(walk.instances, 2);
    assert_eq!(
        walk.relation_weight(DatabaseBackend::Mssql),
        2 * READ_PREDICATE_MSSQL_CLOSURE_RELATION_WEIGHT
    );
    assert_eq!(
        cte.relation_weight(DatabaseBackend::Postgres),
        READ_PREDICATE_CLOSURE_RELATION_WEIGHT
    );
    // Only SQL Server has a nesting budget; the others refuse by size.
    let deep = Cost {
        nesting: READ_PREDICATE_MSSQL_MAX_NESTING + 1,
        ..Cost::default()
    };
    assert!(deep.check(DatabaseBackend::Mssql).is_err());
    assert!(deep.check(DatabaseBackend::Postgres).is_ok());
    let weighted = Cost {
        units: READ_PREDICATE_MSSQL_MAX_NESTING_UNITS + 1,
        ..Cost::default()
    };
    assert!(weighted.check(DatabaseBackend::Mssql).is_err());
    assert!(weighted.check(DatabaseBackend::Sqlite).is_ok());
    let nested = Cost {
        depth: READ_PREDICATE_MAX_EXPRESSION_DEPTH + 1,
        ..Cost::default()
    };
    assert!(nested.check(DatabaseBackend::Postgres).is_err());
    let large = Cost {
        bytes: READ_PREDICATE_MAX_RENDERED_BYTES + 1,
        ..Cost::default()
    };
    assert!(large.check(DatabaseBackend::Sqlite).is_err());
    assert!(reserve(READ_PREDICATE_MAX_RENDERED_BYTES / 4, 4, 1).is_err());
    assert!(reserve(usize::MAX, 4, 0).is_err());
}

#[test]
fn negation_refuses_match_nothing_terms() {
    // An empty `in_list`, an empty disjunction or another match-nothing
    // term would negate to a blanket grant.
    for expression in [
        FilterExpression::Or(vec![]),
        FilterExpression::trusted_fragment("1 = 0", vec![]),
        FilterExpression::trusted_fragment("(\"rank\" = ?) AND (1 = 0)", vec![SqlValue::Int(1)]),
        FilterExpression::trusted_fragment("(1 = 0) /* spatial unsupported on mssql */", vec![]),
        FilterExpression::trusted_fragment(
            "EXISTS (SELECT 1 FROM (SELECT * FROM \"t\" WHERE 1=0) AS v WHERE v.\"k\" = \"s\".\"k\")",
            vec![],
        ),
        FilterExpression::And(vec![
            FilterExpression::trusted_fragment("\"rank\" = ?", vec![SqlValue::Int(1)]),
            FilterExpression::Or(vec![]),
        ]),
    ] {
        let predicate = ReadPredicate {
            entity: TypeId::of::<()>(),
            backend: DatabaseBackend::Sqlite,
            table: None,
            policy: raw_policy(&expression),
            unbound: false,
            column_tests_only: false,
            cost: Cost::default(),
            negation: Negation::Sql,
            logic: None,
            original_sites: false,
        };
        assert!(predicate.clone().not().is_err(), "{predicate:?}");
        assert!(predicate.not().is_err());
    }
    for clause in ["\"rank\" = ?", "\"col1\" = 10", "\"x1\" = 0", "\"a\" <> ?"] {
        assert!(sqlite_fragment(clause, vec![]).not().is_ok(), "{clause}");
    }
}
