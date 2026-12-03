---
title: SQL Server field migration
kind: reference
status: active
owner: graphql-orm-maintainers
last_reviewed: 2026-12-02
review_by: 2027-02-01
supersedes: []
---

# graphql-orm migration

## Breaking release (unreleased)

### Declare SQL Server temporal storage (#521)

**Action needed.** Match `mssql_type` to the deployed column on writable
SQL Server String fields, including aliases, annotated with `#[date_field]`
or `#[filterable(type = "date")]`. Declare physical temporal storage with
`#[graphql_orm(mssql_type = "DATETIME")]` or, for example,
`#[graphql_orm(mssql_type = "DATETIMEOFFSET(7)")]`. Declare text storage with
`#[graphql_orm(mssql_type = "NVARCHAR(64)")]`, using the deployed width.

Generated insert, update and upsert use native parameters for temporal
columns and preserve the original string for text columns. A matching
declaration needs no data migration. Verify by reading back a stored
`2026-04-09` under MDY and DMY logins and checking exact text on the
text column.

`DATETIME` and `DATETIME2` store the local clock and read it back with a UTC
label. To preserve the instant of an offset timestamp, normalize it to UTC
before writing or use `DATETIMEOFFSET`. SQL Server rounds `DATETIME` to
1/300-second ticks and `SMALLDATETIME` to minutes. Generated mutations
validate the rounded range before mutation hooks run and report an invalid
field as `INVALID_INPUT`.

[Workspace migration guide](../../MIGRATION.md#declare-sql-server-temporal-storage-521)
