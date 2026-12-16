#[cfg(test)]
mod mssql_money_domain_tests {
    use super::super::*;
    use std::str::FromStr;

    #[test]
    fn exact_money_domain_preserves_portable_decimal_limit() {
        let money = DecimalDef::mssql_money();
        for text in [
            "-922337203685477.5808",
            "922337203685477.5807",
            "0",
            "0.0001",
            "-0.0001",
        ] {
            let value = rust_decimal::Decimal::from_str(text).unwrap();
            assert_eq!(money.normalize(value).unwrap(), value);
        }
        for text in ["922337203685477.5808", "-922337203685477.5809", "0.00001"] {
            assert!(
                money
                    .normalize(rust_decimal::Decimal::from_str(text).unwrap())
                    .is_err()
            );
        }
        assert!(DecimalDef::new(19, 4).is_err());
        assert!(DecimalDef::new(18, 4).is_ok());
        assert_eq!(
            serde_json::to_string(&DecimalDef::new(18, 4).unwrap()).unwrap(),
            r#"{"precision":18,"scale":4}"#
        );
        assert_eq!(
            serde_json::from_str::<DecimalDef>(r#"{"precision":19,"scale":4,"mssql_money":true}"#)
                .unwrap(),
            money
        );
        assert!(serde_json::from_str::<DecimalDef>(r#"{"precision":19,"scale":4}"#).is_err());
    }

    #[test]
    fn encode_hex_lower_matches_byte_formatting() {
        assert_eq!(encode_hex_lower(&[]), "");
        assert_eq!(encode_hex_lower(&[0x00, 0x0a, 0x9f, 0xff]), "000a9fff");
        assert_eq!(binary_key_id(&[0xde, 0xad, 0x01]), "bin:dead01");
    }
}

#[cfg(all(
    test,
    any(feature = "sqlite", feature = "postgres", feature = "_mssql")
))]
mod statement_changed_rows_tests {
    use super::super::mutation_context::statement_changed_rows;

    #[test]
    fn control_statements_never_count() {
        for sql in [
            "SAVEPOINT graphql_orm_cas",
            "release savepoint graphql_orm_cas",
            "ROLLBACK TO SAVEPOINT graphql_orm_cas",
            "SAVE TRANSACTION graphql_orm_cas",
            "SET LOCAL row_security = off",
        ] {
            assert!(!statement_changed_rows(sql, 1), "{sql}");
        }
    }

    #[test]
    fn data_statements_count_only_changed_rows() {
        for sql in [
            "INSERT INTO t (a) VALUES (?) ON CONFLICT (a) DO NOTHING",
            "  update t SET a = ?",
            "DELETE FROM t",
            "MERGE INTO t USING s ON (t.a = s.a)",
        ] {
            assert!(!statement_changed_rows(sql, 0), "{sql}");
            assert!(statement_changed_rows(sql, 2), "{sql}");
        }
    }

    #[test]
    fn other_statements_count_whatever_they_report() {
        // SQLite reports the previous statement's change count for these.
        assert!(statement_changed_rows(
            "SELECT 1 INTO #source; MERGE INTO t USING #source",
            0
        ));
        assert!(statement_changed_rows("EXEC write_rows", 0));
    }
}

#[cfg(all(
    test,
    any(feature = "sqlite", feature = "postgres", feature = "_mssql")
))]
mod retention_context_poisoned_cleanup_tests {
    use super::super::super::backend::{OrmBackend, TransactionBackend, WriteBackend};
    use super::super::super::dialect::DatabaseBackend;
    use super::super::{MutationContext, RetentionContext, SqlValue, TransactionMode};
    use crate::db::Database;
    use futures::future::BoxFuture;
    use std::sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    };

    #[derive(Default)]
    struct RetentionState {
        clear_calls: AtomicUsize,
        rollback_calls: AtomicUsize,
        commit_calls: AtomicUsize,
        auth_calls: AtomicUsize,
        fail_clear: AtomicBool,
        fail_auth: AtomicBool,
        fail_rollback: AtomicBool,
    }

    #[derive(Copy, Clone)]
    struct RecordingRetentionBackend;

    struct RecordingTx {
        state: Arc<RetentionState>,
    }

    impl OrmBackend for RecordingRetentionBackend {
        type Pool = Arc<RetentionState>;
        type Row = ();
        const DIALECT: DatabaseBackend = DatabaseBackend::Sqlite;
        const READ_ONLY: bool = false;

        fn fetch_rows<'a>(
            _pool: &'a Self::Pool,
            _sql: &'a str,
            _values: &'a [SqlValue],
        ) -> BoxFuture<'a, crate::Result<Vec<Self::Row>>> {
            Box::pin(async { Ok(Vec::new()) })
        }

        fn try_get_i64(_row: &Self::Row, _column: &str) -> crate::Result<i64> {
            Err(sqlx::Error::RowNotFound)
        }

        fn try_get_f64(_row: &Self::Row, _column: &str) -> crate::Result<f64> {
            Err(sqlx::Error::RowNotFound)
        }

        fn try_get_string(_row: &Self::Row, _column: &str) -> crate::Result<String> {
            Err(sqlx::Error::RowNotFound)
        }

        fn try_get_optional_i64(_row: &Self::Row, _column: &str) -> crate::Result<Option<i64>> {
            Err(sqlx::Error::RowNotFound)
        }

        fn try_get_optional_f64(_row: &Self::Row, _column: &str) -> crate::Result<Option<f64>> {
            Err(sqlx::Error::RowNotFound)
        }

        fn try_get_optional_string(
            _row: &Self::Row,
            _column: &str,
        ) -> crate::Result<Option<String>> {
            Err(sqlx::Error::RowNotFound)
        }
    }

    impl WriteBackend for RecordingRetentionBackend {
        type WriteResult = u64;
        type Transaction<'pool> = RecordingTx;

        fn rows_affected(result: &Self::WriteResult) -> u64 {
            *result
        }

        fn execute_with_binds<'a>(
            _pool: &'a Self::Pool,
            _sql: &'a str,
            _values: &'a [SqlValue],
        ) -> BoxFuture<'a, crate::Result<Self::WriteResult>> {
            Box::pin(async { Ok(0) })
        }

        fn begin_write_transaction<'a>(
            pool: &'a Self::Pool,
            _mode: TransactionMode,
        ) -> BoxFuture<'a, crate::Result<Self::Transaction<'a>>> {
            let state = Arc::clone(pool);
            Box::pin(async move { Ok(RecordingTx { state }) })
        }

        fn fetch_rows_in_transaction<'a>(
            _transaction: &'a mut Self::Transaction<'_>,
            _sql: &'a str,
            _values: &'a [SqlValue],
        ) -> BoxFuture<'a, crate::Result<Vec<Self::Row>>> {
            Box::pin(async { Ok(Vec::new()) })
        }

        fn execute_in_transaction<'a>(
            _transaction: &'a mut Self::Transaction<'_>,
            _sql: &'a str,
            _values: &'a [SqlValue],
        ) -> BoxFuture<'a, crate::Result<Self::WriteResult>> {
            Box::pin(async { Ok(0) })
        }

        fn commit_write_transaction<'a>(
            transaction: Self::Transaction<'a>,
        ) -> BoxFuture<'a, crate::Result<()>> {
            Box::pin(async move {
                transaction
                    .state
                    .commit_calls
                    .fetch_add(1, Ordering::SeqCst);
                Ok(())
            })
        }

        fn apply_auth_context_to_write_transaction<'a>(
            transaction: &'a mut Self::Transaction<'_>,
            _auth: Option<&'a super::super::DbAuthContext>,
        ) -> BoxFuture<'a, crate::Result<()>> {
            let state = Arc::clone(&transaction.state);
            Box::pin(async move {
                state.auth_calls.fetch_add(1, Ordering::SeqCst);
                if state.fail_auth.load(Ordering::SeqCst) {
                    return Err(sqlx::Error::Protocol(
                        "apply_auth_context failed".to_string(),
                    ));
                }
                Ok(())
            })
        }

        fn rollback_write_transaction<'a>(
            transaction: Self::Transaction<'a>,
        ) -> BoxFuture<'a, crate::Result<()>> {
            Box::pin(async move {
                transaction
                    .state
                    .rollback_calls
                    .fetch_add(1, Ordering::SeqCst);
                if transaction.state.fail_rollback.load(Ordering::SeqCst) {
                    return Err(sqlx::Error::Protocol("rollback failed".to_string()));
                }
                Ok(())
            })
        }

        fn is_retryable_write_error(error: &sqlx::Error) -> bool {
            let text = error.to_string();
            text.contains("apply_auth_context failed")
                || text.contains("clear_retention_context failed")
        }
    }

    impl TransactionBackend for RecordingRetentionBackend {
        fn clear_retention_context<'a>(
            tx: &'a mut Self::Transaction<'_>,
        ) -> BoxFuture<'a, crate::Result<()>> {
            let state = Arc::clone(&tx.state);
            Box::pin(async move {
                state.clear_calls.fetch_add(1, Ordering::SeqCst);
                if state.fail_clear.load(Ordering::SeqCst) {
                    return Err(sqlx::Error::Protocol(
                        "clear_retention_context failed".to_string(),
                    ));
                }
                Ok(())
            })
        }
    }

    #[tokio::test]
    async fn poisoned_commit_and_emit_explicitly_clears_context_and_rolls_back() {
        let state = Arc::new(RetentionState::default());
        let db = Database::<RecordingRetentionBackend>::__gom_default_for_pool(Arc::clone(&state));
        let tx = RecordingRetentionBackend::begin_write_transaction(
            db.pool(),
            TransactionMode::StateMachine,
        )
        .await
        .unwrap();
        let mut ctx = RetentionContext::new(MutationContext::new_with_mode(
            &db,
            tx,
            TransactionMode::StateMachine,
        ));
        ctx.poisoned = true;

        let err = ctx
            .commit_and_emit()
            .await
            .expect_err("poisoned retention context must refuse commit");
        assert!(
            err.to_string().contains(
                "retention transaction cannot commit after a failed maintenance operation"
            ),
            "unexpected error: {err}"
        );
        assert_eq!(state.clear_calls.load(Ordering::SeqCst), 1);
        assert_eq!(state.rollback_calls.load(Ordering::SeqCst), 1);
        assert_eq!(state.commit_calls.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn poisoned_commit_and_emit_rolls_back_and_preserves_error_when_clear_fails() {
        let state = Arc::new(RetentionState::default());
        state.fail_clear.store(true, Ordering::SeqCst);
        let db = Database::<RecordingRetentionBackend>::__gom_default_for_pool(Arc::clone(&state));
        let tx = RecordingRetentionBackend::begin_write_transaction(
            db.pool(),
            TransactionMode::StateMachine,
        )
        .await
        .unwrap();
        let mut ctx = RetentionContext::new(MutationContext::new_with_mode(
            &db,
            tx,
            TransactionMode::StateMachine,
        ));
        ctx.poisoned = true;

        let err = ctx
            .commit_and_emit()
            .await
            .expect_err("poisoned retention context must refuse commit");
        assert!(
            err.to_string().contains(
                "retention transaction cannot commit after a failed maintenance operation"
            ),
            "clear error must not mask poisoned error: {err}"
        );
        assert_eq!(state.clear_calls.load(Ordering::SeqCst), 1);
        assert_eq!(state.rollback_calls.load(Ordering::SeqCst), 1);
        assert_eq!(state.commit_calls.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn clear_context_failure_during_commit_explicitly_rolls_back() {
        let state = Arc::new(RetentionState::default());
        state.fail_clear.store(true, Ordering::SeqCst);
        let db = Database::<RecordingRetentionBackend>::__gom_default_for_pool(Arc::clone(&state));
        let tx = RecordingRetentionBackend::begin_write_transaction(
            db.pool(),
            TransactionMode::StateMachine,
        )
        .await
        .unwrap();
        let ctx = RetentionContext::new(MutationContext::new_with_mode(
            &db,
            tx,
            TransactionMode::StateMachine,
        ));

        let err = ctx
            .commit_and_emit()
            .await
            .expect_err("clear_retention_context failure must abort commit");
        assert!(err.to_string().contains("clear_retention_context failed"));
        assert_eq!(state.clear_calls.load(Ordering::SeqCst), 1);
        assert_eq!(state.rollback_calls.load(Ordering::SeqCst), 1);
        assert_eq!(state.commit_calls.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn transaction_setup_failure_awaits_rollback_and_preserves_setup_error() {
        for fail_rollback in [false, true] {
            let state = Arc::new(RetentionState::default());
            state.fail_auth.store(true, Ordering::SeqCst);
            state.fail_rollback.store(fail_rollback, Ordering::SeqCst);
            let db =
                Database::<RecordingRetentionBackend>::__gom_default_for_pool(Arc::clone(&state));

            let err = db
                .transaction::<(), _>(TransactionMode::StateMachine, |_| {
                    Box::pin(async {
                        panic!("callback must not run when transaction setup fails");
                    })
                })
                .await
                .expect_err("setup failure must abort transaction");
            // `RecordingRetentionBackend::is_retryable_write_error` marks setup errors retryable
            // and rollback errors non-retryable, proving the setup error is never masked by rollback.
            assert!(
                matches!(err, super::super::TransactionError::Retryable(_)),
                "fail_rollback={fail_rollback}: original setup error must be preserved, got {err:?}"
            );
            assert_eq!(state.auth_calls.load(Ordering::SeqCst), 1);
            assert_eq!(
                state.rollback_calls.load(Ordering::SeqCst),
                1,
                "fail_rollback={fail_rollback}: setup failure must explicitly await rollback"
            );
            assert_eq!(state.commit_calls.load(Ordering::SeqCst), 0);
        }
    }

    #[tokio::test]
    async fn retention_transaction_setup_failure_awaits_rollback_and_preserves_setup_error() {
        for (fail_auth, fail_clear, fail_rollback) in [
            (true, false, false),
            (true, false, true),
            (false, true, false),
            (false, true, true),
        ] {
            let state = Arc::new(RetentionState::default());
            state.fail_auth.store(fail_auth, Ordering::SeqCst);
            state.fail_clear.store(fail_clear, Ordering::SeqCst);
            state.fail_rollback.store(fail_rollback, Ordering::SeqCst);
            let db =
                Database::<RecordingRetentionBackend>::__gom_default_for_pool(Arc::clone(&state));

            let err = db
                .retention_transaction::<(), _>(|_| {
                    Box::pin(async {
                        panic!("callback must not run when retention setup fails");
                    })
                })
                .await
                .expect_err("retention setup failure must abort transaction");
            assert!(
                matches!(err, super::super::TransactionError::Retryable(_)),
                "fail_auth={fail_auth} fail_clear={fail_clear} fail_rollback={fail_rollback}: original setup error must be preserved, got {err:?}"
            );
            assert_eq!(
                state.rollback_calls.load(Ordering::SeqCst),
                1,
                "fail_auth={fail_auth} fail_clear={fail_clear} fail_rollback={fail_rollback}: setup failure must explicitly await rollback"
            );
            assert_eq!(state.commit_calls.load(Ordering::SeqCst), 0);
        }
    }

    /// #1622: a failed begin is safe to retry; a failed commit's outcome is
    /// unknown, so its public error is never marked retryable, whatever its
    /// transaction error variant.
    #[test]
    fn commit_failures_are_unknown_and_never_retryable() {
        use super::super::TransactionError;
        use crate::graphql::errors::MutationOutcome;
        let transient = || sqlx::Error::Protocol("clear_retention_context failed".to_string());

        let begin = crate::db::classify_transaction_error::<RecordingRetentionBackend>(transient());
        let TransactionError::Retryable(begin) = begin else {
            panic!("a transient begin failure is retryable: {begin:?}");
        };
        assert!(begin.is_retryable());
        assert_eq!(begin.commit_outcome(), None);

        let commit = crate::db::classify_commit_error::<RecordingRetentionBackend>(transient());
        let TransactionError::Retryable(commit) = commit else {
            panic!("the transaction error variant is unchanged: {commit:?}");
        };
        assert!(!commit.is_retryable(), "{commit:?}");
        assert_eq!(commit.commit_outcome(), Some(MutationOutcome::Unknown));

        let failed = crate::db::classify_commit_error::<RecordingRetentionBackend>(
            sqlx::Error::Protocol("disk I/O error".to_string()),
        );
        let TransactionError::Failed(failed) = failed else {
            panic!("a non-transient commit failure fails: {failed:?}");
        };
        assert!(!failed.is_retryable());
        assert_eq!(failed.commit_outcome(), Some(MutationOutcome::Unknown));
    }

    /// #1622: a retention transaction that rolls back before `COMMIT` reports
    /// no unknown commit outcome.
    #[tokio::test]
    async fn retention_rollback_before_commit_has_no_unknown_outcome() {
        for poison in [false, true] {
            let state = Arc::new(RetentionState::default());
            let db =
                Database::<RecordingRetentionBackend>::__gom_default_for_pool(Arc::clone(&state));
            let in_callback = Arc::clone(&state);
            let err = db
                .retention_transaction::<(), _>(move |ctx| {
                    Box::pin(async move {
                        // Setup cleared the context; the commit's clear fails.
                        in_callback.fail_clear.store(!poison, Ordering::SeqCst);
                        ctx.poisoned = poison;
                        Ok(())
                    })
                })
                .await
                .expect_err("a refused retention commit fails");
            let public = match &err {
                super::super::TransactionError::Retryable(public)
                | super::super::TransactionError::Failed(public)
                | super::super::TransactionError::Rejected(public) => public,
            };
            assert_eq!(public.commit_outcome(), None, "poison={poison}: {err:?}");
            assert_eq!(
                matches!(err, super::super::TransactionError::Retryable(_)),
                public.is_retryable(),
                "poison={poison}: {err:?}"
            );
            assert_eq!(state.rollback_calls.load(Ordering::SeqCst), 1);
            assert_eq!(state.commit_calls.load(Ordering::SeqCst), 0);
        }
    }
}
