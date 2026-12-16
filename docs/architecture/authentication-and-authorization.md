---
title: "Authentication and authorization architecture"
kind: architecture
status: active
owner: graphql-orm-maintainers
last_reviewed: 2026-12-16
review_by: 2027-02-01
supersedes: []
---

# Authentication and authorization

`graphql-orm` does not validate JWTs, manage cookies, or define product scope names. It only needs a
request principal shape that generated resolvers and policy hooks can understand.

## AuthSubject

Attach `AuthSubject` to each async-graphql request:

```rust
let subject = AuthSubject::builder(user.id.to_string())
    .roles(user.roles.clone())
    .scopes(user.scopes.clone())
    .build();

let request = request.data(subject);
```

Generated code and host policies can then use:

```rust
let subject = ctx.auth_subject()?;
let user_id = ctx.auth_user_id()?;
let maybe_subject = ctx.auth_subject_opt();
```

`ctx.auth_user()` remains as a deprecated alias for `ctx.auth_user_id()`. Only a typed
`AuthSubject` authenticates a request: other context data, including a bare `String`, is never read
as a subject. Use `AuthSubject::new(id)` for a subject with only an id.

## Generated Resolver Modes

Generated query, mutation, subscription, and relation resolvers support three auth modes:

- `required`: require an auth subject before database work.
- `optional`: read auth when present and let policies decide.
- `none`: do not read auth in generated resolvers.

Set a schema-root default:

```rust
schema_roots! {
    auth: "required",
    query_custom_ops: [],
    entities: [Ticket, Session],
}
```

Override per entity:

```rust
#[graphql_entity(table = "public_pages", plural = "PublicPages", auth = "none")]
pub struct PublicPage {
    #[primary_key]
    pub id: String,
}
```

The compatibility default remains fail-closed, matching previous generated resolver behavior. Use
`auth = "none"` for public generated schemas.

## ScopeEntityPolicy

`ScopeEntityPolicy` is an exact-scope `EntityPolicy` helper:

```rust
let mut database = Database::new(pool);
database.set_entity_policy(ScopeEntityPolicy::new(
    &["tickets.read"],
    &["tickets.write"],
));
```

Read operations check the `read` requirement; create/update/delete operations check `write`. With
`require_auth: true`, missing auth returns an unauthenticated GraphQL error; without it, the policy
denies. When a subject exists but lacks a required scope, the policy returns `Ok(false)`. An empty
scope list denies. Admitting any authenticated subject is explicit:

```rust
database.set_entity_policy(ScopeEntityPolicy::authenticated());
database.set_entity_policy(
    ScopeEntityPolicy::new(&[], &["tickets.write"])
        .with_read(ScopeRequirement::AnyAuthenticated),
);
```

Matching is exact by default. A subject with `tickets.*` does not satisfy `tickets.read` unless the
host installs a `ScopeMatcher` with `DatabaseBuilder::scope_matching`. That hook decides only whether
a subject holds one declared scope; the ORM keeps the requirement's shape, refuses empty requirements,
and leaves row, tenant, field and RLS policy independent of it. Exported catalogues then declare
`scope_matching: "host_custom"`, and a Federation subgraph publishes its SDL with
`federation_sdl_with_scope_matching`, which replaces host-matched root `@requiresScopes` with
`@federation__authenticated`; routers and AI brokers therefore never assume exact matching, and
routers still refuse unauthenticated callers. See
[Host Scope Matching](../reference/graphql-orm/strict-authorization.md#host-scope-matching).

## PostgreSQL RLS

When PostgreSQL RLS should receive the same request principal, attach `DbAuthContext` too:

```rust
let request = request
    .data(subject.clone())
    .data(DbAuthContext::from_subject(&subject));
```

RLS helper functions still use exact scope checks. Hierarchical or wildcard semantics should stay in
GraphQL/application policies.

## agql-auth Feature

Enable `auth-agql` for optional converters. See
[the agql-auth bridge](../reference/graphql-orm/agql-auth-bridge.md).

```rust
use graphql_orm::graphql::auth_agql::auth_bundle_from_principal;
let (subject, db_auth) = auth_bundle_from_principal(&principal);
```


## Authorization Modes

See [strict authorization](../reference/graphql-orm/strict-authorization.md).

```rust
let database = Database::new(pool)
    .with_authorization_mode(AuthorizationMode::DeclaredPoliciesRequired);
```

Current default: `DeclaredPoliciesRequired`. Sensitive applications should use
`ExplicitPolicyForAllExposedOperations`; neither mode creates tenant isolation.
For immediate revocation, retain a coherent accepted principal and use the
[current-authority bridge](../reference/graphql-orm/agql-auth-bridge.md).
Pure subject/database projections do not perform current-status checks.

## Expanded AuthSubject

`AuthSubject` now includes optional `user_id`, `claims`, `token_id`, `session_id`,
and `actor_id`. `Debug` redacts claim bodies. Scope comparison is case-sensitive.

## Safe Errors

Missing auth returns `UNAUTHENTICATED` via `OrmPublicError`. See
[error codes](../reference/graphql-orm/error-codes.md).

## Assurance and transport boundaries

Authentication transport remains host-owned: the ORM does not implement login,
JWT validation, HTTP cookie policy, WebSocket credential refresh, identity
provider callbacks, or MFA ceremonies. It consumes only the request principal
and evidence supplied through reviewed integration contracts.

Operation assurance is an additional server-side requirement for an already
authenticated and authorized operation. It does not grant authorization, and
its directive/client metadata is advisory. See
[operation assurance](operation-assurance.md) and
[ADR-0004](../decisions/ADR-0004-authentication-authorization-and-assurance-boundaries.md).
