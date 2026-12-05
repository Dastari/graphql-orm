---
title: "GraphQL ORM workspace agent guide"
kind: reference
status: active
owner: workspace-maintainers
last_reviewed: 2026-08-07
review_by: 2027-02-01
supersedes: []
---

# GraphQL ORM workspace agent guide

These rules apply to the entire repository. More specific `AGENTS.md` files
under a crate add package-local invariants.

## Work queue

- Open issues in `Dastari/graphql-orm` are the agent work queue. When no other
  task is assigned, or the current one is finished, take the next open issue.
- Skip issues labelled `parked`. Issues that ask for a product or privacy
  decision ("Decide…", "Define…") need the maintainer's choice: bring the
  options back instead of choosing one.
- Work security and data-exposure issues first, then defects, then
  enhancements.
- Reference the issue in the pull request (`Fixes #<n>`). File newly found
  defects or follow-ups as issues rather than widening the current change.

## Workspace boundaries

- The workspace contains `graphql-orm`, `graphql-orm-macros`,
  `graphql-orm-operation-catalog`, `graphql-orm-storage`,
  `graphql-orm-backup`, `graphql-orm-ai-tool-profiles`, `graphql-orm-ai`,
  `graphql-orm-ai-harnesses`, `graphql-orm-router-protocol`, and
  `graphql-orm-router`.
- `agql-auth` remains external. Adopt a reviewed full revision or a published
  version release tag whose full locked commit is retained in the release manifest.
  Do not modify its repository unless the task explicitly includes it.
- Keep the packages independently consumable. Do not turn AI, backup, or
  storage into features or optional dependencies of the core ORM crate.
- Preserve this acyclic dependency direction. The list includes optional and
  dev-only declarations, including the duplicate dev dependency on the ORM:

  - `graphql-orm-ai -> graphql-orm`
  - `graphql-orm-ai -> graphql-orm` (dev-only)
  - `graphql-orm-ai -> graphql-orm-ai-tool-profiles`
  - `graphql-orm-ai -> graphql-orm-operation-catalog`
  - `graphql-orm-ai -> graphql-orm-storage`
  - `graphql-orm-ai-harnesses -> graphql-orm-ai`
  - `graphql-orm-ai-tool-profiles -> graphql-orm-operation-catalog`
  - `graphql-orm-ai-tool-profiles -> graphql-orm-router-protocol` (dev-only)
  - `graphql-orm-backup -> graphql-orm` (optional)
  - `graphql-orm-backup -> graphql-orm-storage`
  - `graphql-orm -> graphql-orm-ai-tool-profiles` (dev-only)
  - `graphql-orm -> graphql-orm-macros`
  - `graphql-orm -> graphql-orm-operation-catalog`
  - `graphql-orm -> graphql-orm-router-protocol` (dev-only)
  - `graphql-orm-operation-catalog -> graphql-orm-router-protocol` (optional)
  - `graphql-orm-router -> graphql-orm-router-protocol`

  The ORM's `router-protocol` feature enables the operation catalog's
  `router-protocol` feature. The ORM's direct protocol dependency is for examples.
- Keep Federation runtime and server dependencies inside
  `graphql-orm-router`. The protocol crate contains project-neutral data only,
  and neither router package depends on the ORM or companion packages.
- `graphql-orm-macros` must not depend directly on either router package.
- Internal packages use workspace path dependencies and the root `Cargo.lock`.
  Never add Git dependencies between packages in this workspace.

## Cross-crate changes

- Make reusable changes in the package that owns the contract and update all
  affected dependants in the same branch.
- Preserve crate-local security, restore, provider, schema, and locking
  invariants. Read the nearest crate `AGENTS.md` before editing below it.
- Keep public API cleanup separate from mechanical repository or dependency
  changes unless compatibility requires them together.
- Update package changelogs, migration notes, versions, and examples according
  to each crate's local release rules.
- Every release-bearing PR adds or updates its entry in
  `docs/reference/upgrade-guide.md` under `### Unreleased`: one line per
  host-facing change, marked **Action needed** or **No action**, naming the
  package version and linking the detailed `MIGRATION.md` or `CHANGELOG.md`
  section. After a workspace release is published, move its entries under a
  heading for the new workspace tag with the published package versions.

## Documentation authority

- `docs/README.md` is the central index. Follow
  `docs/decisions/ADR-0001-documentation-authority-and-lifecycle.md` for
  document purpose, metadata, lifecycle, and exceptions.
- Keep one canonical active document per topic. Code/configuration/schema and
  generated inventories describe mechanics; architecture describes durable
  boundaries; accepted ADRs explain why; runbooks describe operations.
- Never edit an accepted ADR. Add a later numbered ADR that declares the old
  record in `supersedes`.
- Active plans may exist only at
  `docs/plans/active/<initiative>/README.md`. Keep outcome, non-goals,
  dependencies, acceptance gates, and one current checkpoint; do not append
  chronological agent/session transcripts.
- Archive completed plans, investigations, incident evidence, superseded
  ledgers, prompts, and release chronology rather than deleting durable
  evidence. Put temporary agent/session handoffs in ignored `.handoff/`.
- Component-local README and topical reference files remain beside their code
  and must be linked from the central or component index.
- Do not hand-maintain dependency/version inventories. Run
  `python3 scripts/generate-workspace-inventory.py` after manifest changes.
- Run `python3 scripts/check-documentation.py` for documentation changes, and
  state documentation impact in every pull request.

## Verification

- Never use workspace `--all-features`; ORM database backends are alternative
  configurations.
- Use explicit `-p` and feature selections for backend and provider checks.
- Default database tests may use temporary SQLite. PostgreSQL or MSSQL tests
  may run only through test-owned disposable infrastructure documented by the
  affected crate; never use a live application database.
- Run `cargo fmt --all -- --check`, relevant package tests, warnings-denied
  Clippy and Rustdoc, dependency-tree checks, and all affected backend compile
  lanes before handoff.
