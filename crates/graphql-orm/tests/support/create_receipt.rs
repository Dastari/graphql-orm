//! The same application journal contract on SQLite and owned SQL Server.
use graphql_orm::futures::future::BoxFuture;
use graphql_orm::prelude::*;
#[cfg(feature = "sqlite")]
use sqlx::Row as _;
use std::sync::{
    Arc,
    atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst},
};

#[derive(async_graphql::InputObject)]
struct Attempt {
    token: String,
}

#[derive(GraphQLEntity, GraphQLOperations, Clone, Debug, serde::Serialize, serde::Deserialize)]
#[cfg_attr(
    feature = "sqlite",
    graphql_entity(
        table = "receipt_lines",
        plural = "ReceiptLines",
        default_sort = "batch_no ASC",
        mutation_shapes = "create,update,delete",
        auth = "required",
        notify_with = "notify",
        transient_input(
            type = "Attempt",
            on = "create",
            name = "attempt",
            prepare_create = "prepare"
        ),
        create_receipt = "Receipt"
    )
)]
#[cfg_attr(
    feature = "_mssql",
    graphql_entity(
        backend = "mssql",
        schema_policy = "external_writable",
        table = "dbo.receipt_lines",
        plural = "ReceiptLines",
        default_sort = "batch_no ASC",
        mutation_shapes = "create,update,delete",
        auth = "required",
        notify_with = "notify",
        transient_input(type = "Attempt", on = "create", name = "attempt"),
        create_receipt = "Receipt"
    )
)]
struct ReceiptLine {
    #[primary_key]
    #[sortable]
    batch_no: String,
    #[primary_key]
    line_no: i32,
    note: String,
}

#[cfg(feature = "sqlite")]
schema_roots! { query_custom_ops: [], entities: [ReceiptLine] }
#[cfg(feature = "_mssql")]
schema_roots! {
    backend: "mssql", schema_policy: "external_writable",
    generated_mutations: "allowlist", generated_mutation_allowlist: [ReceiptLine],
    query_custom_ops: [], entities: [ReceiptLine]
}

#[derive(Default)]
struct Probe {
    deny_create: AtomicBool,
    deny_field: AtomicBool,
    authorizations: AtomicUsize,
    deny_receipt: AtomicBool,
    fail_record: AtomicBool,
    lookups: AtomicUsize,
    transforms: AtomicUsize,
    notifications: AtomicUsize,
    #[cfg(feature = "sqlite")]
    guard: Arc<tokio::sync::Mutex<()>>,
}

#[cfg(feature = "sqlite")]
async fn prepare(
    ctx: &async_graphql::Context<'_>,
    _: &CreateReceiptLineInput,
    _: &Attempt,
) -> async_graphql::Result<tokio::sync::OwnedMutexGuard<()>> {
    Ok(ctx
        .data::<Arc<Probe>>()?
        .guard
        .clone()
        .try_lock_owned()
        .unwrap())
}

struct Policy(Arc<Probe>);
impl EntityPolicy for Policy {
    fn can_access_entity<'a>(
        &'a self,
        _: Option<&'a async_graphql::Context<'_>>,
        _: &'a Database,
        _: &'static str,
        _: Option<&'static str>,
        kind: EntityAccessKind,
        _: EntityAccessSurface,
    ) -> BoxFuture<'a, async_graphql::Result<bool>> {
        Box::pin(
            async move { Ok(kind == EntityAccessKind::Write && !self.0.deny_create.load(SeqCst)) },
        )
    }
}

impl FieldPolicy for Policy {
    fn can_read_field<'a>(
        &'a self,
        _: &'a async_graphql::Context<'_>,
        _: &'a Database,
        _: &'static str,
        _: &'static str,
        _: Option<&'static str>,
        _: Option<&'a (dyn std::any::Any + Send + Sync)>,
    ) -> BoxFuture<'a, async_graphql::Result<bool>> {
        Box::pin(async { Ok(false) })
    }
    fn can_write_field<'a>(
        &'a self,
        _: &'a async_graphql::Context<'_>,
        _: &'a Database,
        _: &'static str,
        _: &'static str,
        _: Option<&'static str>,
        _: Option<&'a (dyn std::any::Any + Send + Sync)>,
        value: Option<&'a (dyn std::any::Any + Send + Sync)>,
    ) -> BoxFuture<'a, async_graphql::Result<bool>> {
        Box::pin(async move {
            let forbidden = value
                .and_then(|v| v.downcast_ref::<String>())
                .is_some_and(|v| v == "blocked!");
            Ok(!self.0.deny_field.load(SeqCst) && !forbidden)
        })
    }
}

impl WriteInputTransform for Policy {
    fn before_create<'a>(
        &'a self,
        _: Option<&'a async_graphql::Context<'_>>,
        _: &'a Database,
        _: &'static str,
        input: &'a mut (dyn std::any::Any + Send + Sync),
    ) -> BoxFuture<'a, async_graphql::Result<()>> {
        self.0.transforms.fetch_add(1, SeqCst);
        input
            .downcast_mut::<CreateReceiptLineInput>()
            .unwrap()
            .note
            .push('!');
        Box::pin(async { Ok(()) })
    }
}

async fn notify(
    ctx: &async_graphql::Context<'_>,
    _: &<DefaultBackend as OrmBackend>::Pool,
    _: &ReceiptLine,
    _: ChangeAction,
) -> async_graphql::Result<()> {
    ctx.data::<Arc<Probe>>()?.notifications.fetch_add(1, SeqCst);
    Ok(())
}

#[derive(async_graphql::SimpleObject)]
struct Receipt {
    original: String,
}

fn token(tx: &MutationContext<'_>) -> SqlValue {
    SqlValue::String(tx.transient_input::<Attempt>().unwrap().token.clone())
}

fn binding(ctx: &async_graphql::Context<'_>, input: &CreateReceiptLineInput) -> String {
    serde_json::to_string(&(
        ctx.data_unchecked::<String>(),
        &input.batch_no,
        input.line_no,
        &input.note,
    ))
    .unwrap()
}

impl CreateReceipt<ReceiptLine, CreateReceiptLineInput> for Receipt {
    async fn lookup(
        ctx: &async_graphql::Context<'_>,
        tx: &mut MutationContext<'_>,
        input: &CreateReceiptLineInput,
    ) -> async_graphql::Result<Option<Self>> {
        let probe = ctx.data::<Arc<Probe>>()?;
        probe.lookups.fetch_add(1, SeqCst);
        #[cfg(feature = "sqlite")]
        assert!(probe.guard.try_lock().is_err());
        let sql = if cfg!(feature = "sqlite") {
            "SELECT token, binding, original FROM receipts WHERE token = ?"
        } else {
            "SELECT token, binding, original FROM receipts WHERE token = @P1"
        };
        let rows = tx
            .fetch_rows(sql, &[token(tx)])
            .await
            .map_err(graphql_error_from_sqlx)?;
        let Some(row) = rows.first() else {
            return Ok(None);
        };
        if row.try_get::<String, _>(0).unwrap() != tx.transient_input::<Attempt>().unwrap().token
            || row.try_get::<String, _>(1).unwrap() != binding(ctx, input)
        {
            return Err("private mismatch".into());
        }
        Ok(Some(Self {
            original: row.try_get(2).unwrap(),
        }))
    }

    async fn record(
        ctx: &async_graphql::Context<'_>,
        tx: &mut MutationContext<'_>,
        input: &CreateReceiptLineInput,
        row: &ReceiptLine,
    ) -> async_graphql::Result<Self> {
        let sql = if cfg!(feature = "sqlite") {
            "INSERT INTO receipts (token, binding, original) VALUES (?, ?, ?)"
        } else {
            "INSERT INTO receipts (token, binding, original) VALUES (@P1, @P2, @P3)"
        };
        tx.execute(
            sql,
            &[
                token(tx),
                SqlValue::String(binding(ctx, input)),
                SqlValue::String(row.note.clone()),
            ],
        )
        .await
        .map_err(graphql_error_from_sqlx)?;
        if ctx.data::<Arc<Probe>>()?.fail_record.load(SeqCst) {
            return Err("private failure".into());
        }
        Ok(Self {
            original: row.note.clone(),
        })
    }

    async fn authorize_read(
        &self,
        ctx: &async_graphql::Context<'_>,
        input: &CreateReceiptLineInput,
    ) -> async_graphql::Result<()> {
        ctx.data::<Arc<Probe>>()?
            .authorizations
            .fetch_add(1, SeqCst);
        assert_eq!(self.original, format!("{}!", input.note));
        if ctx.data::<Arc<Probe>>()?.deny_receipt.load(SeqCst) {
            return Err("private denial".into());
        }
        Ok(())
    }
}

#[tokio::test]
#[cfg_attr(
    feature = "_mssql",
    ignore = "starts a test-owned SQL Server 2022 container"
)]
async fn immutable_create_receipts() -> Result<(), Box<dyn std::error::Error>> {
    const DDL: &str = "CREATE TABLE receipt_lines (batch_no NVARCHAR(40) NOT NULL, line_no INT NOT NULL, note NVARCHAR(100) NOT NULL, PRIMARY KEY(batch_no,line_no));
        CREATE TABLE receipts (token NVARCHAR(40) PRIMARY KEY, binding NVARCHAR(500) NOT NULL, original NVARCHAR(100) NOT NULL);";
    #[cfg(feature = "sqlite")]
    let pool = sqlx::sqlite::SqlitePoolOptions::new()
        .max_connections(1)
        .connect("sqlite::memory:")
        .await?;
    #[cfg(feature = "sqlite")]
    let mut db = {
        sqlx::raw_sql(DDL).execute(&pool).await?;
        Database::new(pool.clone())
    };
    #[cfg(feature = "_mssql")]
    let mut server = super::owned_mssql::OwnedSqlServer::start().await?;
    #[cfg(feature = "_mssql")]
    let mut db = {
        super::owned_mssql::execute_batch(&server.connection_string, DDL).await?;
        let config = graphql_orm::tiberius::Config::from_ado_string(&server.connection_string)?;
        let pool =
            graphql_orm::db::mssql::MssqlPool::with_max_connections_external_writable(config, 2);
        Database::<MssqlBackend>::builder(pool)
            .schema_policy(SchemaPolicy::ExternalWritable)
            .build()
    };
    let probe = Arc::new(Probe::default());
    db.set_entity_policy(Policy(probe.clone()));
    db.set_field_policy(Policy(probe.clone()));
    db.set_write_input_transform(Policy(probe.clone()));
    let mut events = db
        .ensure_event_sender::<ReceiptLineChangedEvent>()
        .subscribe();
    let schema = schema_builder(db).data(probe.clone()).finish();
    let sdl = schema.sdl();
    let result = sdl
        .split("type CreateReceiptLineReceiptResult {")
        .nth(1)
        .unwrap()
        .split('}')
        .next()
        .unwrap();
    assert!(result.contains("receipt: Receipt!") && !result.contains("receiptLine"));
    let at_line = |id: &str, note: &str, line: i32| {
        format!(
            r#"createReceiptLine(input: {{batchNo:"b",lineNo:{line},note:"{note}"}},attempt:{{token:"{id}"}}) {{replayed receipt {{original}}}}"#
        )
    };
    let field = |id: &str, note: &str| at_line(id, note, 1);
    let first = field("one", "first");
    let run = |actor: &str, body: &str| {
        schema.execute(
            async_graphql::Request::new(format!("mutation {{ {body} }}"))
                .data(AuthSubject::new(actor))
                .data(actor.to_owned()),
        )
    };
    let check = |response: async_graphql::Response| {
        assert!(response.errors.is_empty(), "{:?}", response.errors);
        response.data.into_json().unwrap()
    };
    let refused = |response: async_graphql::Response| {
        assert!(!response.errors.is_empty());
        assert!(!format!("{response:?}").contains("private"));
        assert_eq!(response.data, async_graphql::Value::Null);
    };
    probe.fail_record.store(true, SeqCst);
    refused(run("a", &first).await);
    assert!(events.try_recv().is_err());
    assert_eq!(probe.notifications.load(SeqCst), 0);
    probe.fail_record.store(false, SeqCst);
    let created = check(run("a", &first).await);
    assert_eq!(
        created["createReceiptLine"],
        serde_json::json!({"replayed":false,"receipt":{"original":"first!"}})
    );
    events.try_recv().unwrap();
    let replay = serde_json::json!({"replayed":true,"receipt":{"original":"first!"}});
    for change in [
        "UPDATE receipt_lines SET note = 'edited'",
        "UPDATE receipt_lines SET line_no = 2",
    ] {
        #[cfg(feature = "sqlite")]
        sqlx::query(change).execute(&pool).await?;
        #[cfg(feature = "_mssql")]
        super::owned_mssql::execute_batch(&server.connection_string, change).await?;
        assert_eq!(check(run("a", &first).await)["createReceiptLine"], replay);
    }
    let second = field("two", "second");
    let aliases = check(run("a", &format!("b: {second} a: {first} c: {second}")).await);
    assert_eq!(aliases["a"], replay);
    assert_eq!(aliases["b"]["replayed"], false);
    assert_eq!(
        aliases["c"],
        serde_json::json!({"replayed":true,"receipt":{"original":"second!"}})
    );
    events.try_recv().unwrap();
    probe.deny_create.store(true, SeqCst);
    let lookups = probe.lookups.load(SeqCst);
    refused(run("a", &first).await);
    assert_eq!(probe.lookups.load(SeqCst), lookups);
    probe.deny_create.store(false, SeqCst);
    probe.deny_field.store(true, SeqCst);
    refused(run("a", &first).await);
    assert_eq!(probe.lookups.load(SeqCst), lookups);
    probe.deny_field.store(false, SeqCst);
    refused(run("a", &field("one", "changed")).await);
    refused(run("other", &first).await);
    probe.deny_receipt.store(true, SeqCst);
    refused(run("a", &first).await);
    probe.deny_receipt.store(false, SeqCst);

    // The raw note passes, but the transformed note must be checked again.
    // Reusing this token and position below also proves neither was consumed.
    let lookups = probe.lookups.load(SeqCst);
    let authorizations = probe.authorizations.load(SeqCst);
    refused(run("a", &at_line("four", "blocked", 3)).await);
    assert_eq!(probe.lookups.load(SeqCst), lookups + 1);
    assert_eq!(probe.transforms.load(SeqCst), 4);
    assert_eq!(probe.authorizations.load(SeqCst), authorizations);
    assert!(events.try_recv().is_err());
    assert_eq!(probe.notifications.load(SeqCst), 2);

    // Denying disclosure after a successful commit withholds the fresh
    // result and notification. The committed event and journal still exist.
    let private = at_line("four", "private-note", 3);
    probe.deny_receipt.store(true, SeqCst);
    refused(run("a", &private).await);
    assert_eq!(probe.authorizations.load(SeqCst), authorizations + 1);
    assert_eq!(probe.transforms.load(SeqCst), 5);
    assert_eq!(probe.notifications.load(SeqCst), 2);
    events.try_recv().unwrap();
    assert!(events.try_recv().is_err());
    probe.deny_receipt.store(false, SeqCst);
    assert_eq!(
        check(run("a", &private).await)["createReceiptLine"],
        serde_json::json!({"replayed":true,"receipt":{"original":"private-note!"}})
    );
    assert_eq!(probe.authorizations.load(SeqCst), authorizations + 2);
    assert_eq!(probe.transforms.load(SeqCst), 5);
    assert_eq!(probe.notifications.load(SeqCst), 2);
    assert!(events.try_recv().is_err());

    #[cfg(feature = "sqlite")]
    sqlx::query("DROP TABLE receipt_lines")
        .execute(&pool)
        .await?;
    #[cfg(feature = "_mssql")]
    super::owned_mssql::execute_batch(&server.connection_string, "DROP TABLE receipt_lines")
        .await?;
    assert_eq!(check(run("a", &first).await)["createReceiptLine"], replay);
    assert_eq!(probe.transforms.load(SeqCst), 5);
    assert_eq!(probe.notifications.load(SeqCst), 2);
    assert!(events.try_recv().is_err());
    #[cfg(feature = "sqlite")]
    {
        assert!(probe.guard.try_lock().is_ok());
        // Refuse only at COMMIT, after record returned a complete receipt.
        sqlx::raw_sql("CREATE TABLE parent (id INTEGER PRIMARY KEY);
            CREATE TABLE receipt_lines (batch_no TEXT, line_no INTEGER REFERENCES parent(id) DEFERRABLE INITIALLY DEFERRED, note TEXT, PRIMARY KEY(batch_no,line_no));")
            .execute(&pool).await?;
        let authorizations = probe.authorizations.load(SeqCst);
        refused(run("a", &field("three", "third")).await);
        assert_eq!(probe.authorizations.load(SeqCst), authorizations);
        assert_eq!(probe.transforms.load(SeqCst), 6);
        assert_eq!(probe.notifications.load(SeqCst), 2);
        assert!(events.try_recv().is_err());
    }
    #[cfg(feature = "_mssql")]
    server.cleanup()?;
    Ok(())
}
