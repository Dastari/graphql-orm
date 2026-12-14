---
title: Workspace release process
kind: runbook
status: active
owner: workspace-maintainers
last_reviewed: 2026-12-14
review_by: 2027-03-14
supersedes: []
---

# Workspace release process

The repository uses independent package versions and immutable Git-only workspace
releases under
[ADR-0013](../../decisions/ADR-0013-explicit-source-only-release-verification-profiles.md).
It is a virtual Cargo workspace, not one Cargo package, so there is deliberately no
single SemVer value for the repository.

## Release identities

Three identities have different purposes:

- A **development snapshot** is one full 40-character commit SHA on `main`.
  It is not a release merely because it is reachable.
- A **package release** uses the package's own SemVer and a qualified tag such
  as `graphql-orm-ai-v0.73.0`. A package tag identifies a package version
  within a workspace release and never moves. Package tags are not pinning
  selectors.
- A **workspace release** is a tested package set named
  `workspace-YYYY.MM.DD.N`, for example `workspace-2026.08.11.1`. Its attached
  manifest binds the source SHA, lockfile, every package source tree and
  version, package tags, external Git revisions, and durable wire/schema
  contract versions.

Consumers pin the workspace tag, for example
`tag = "workspace-2026.08.11.1"`, as one Git reference for every package in
the workspace, and record the commit from that release's attached manifest in
their own reviewed pin record. A published workspace tag is annotated and is
never moved, so the tag and the recorded commit stay one identity; a consumer
lockfile that resolves the tag to a different commit is the detection point.

## Version policy

Packages advance independently because they have different public contracts
and release cadence. `graphql-orm` and `graphql-orm-macros` remain aligned
because generated code and runtime support are one compatibility boundary.

A package version changes when its public Rust API, generated code, Cargo
features, wire contract, runtime behavior, or documented compatibility changes
under that package's release rules. A workspace release does not require a new
version for an unchanged package. The package boundary is Cargo's publishable
source, as defined in the [published-source reference](../../reference/published-source.md).
Published README, license, build script, data, and manifest changes also require
a version change; file extensions do not limit the gate. Pending the maintainer's
[#435 decision](https://github.com/Dastari/graphql-orm/issues/435), option B exempts
only workspace-sibling version requirement drift in the effective inherited
manifest. All other dependency fields and external requirements remain strict;
authored manifests still compare verbatim. The reference documents the one-line
switch to strict option A.

`graphql-orm-ai` additionally versions its persistent schema module. Router,
semantic-catalogue, tool-manifest, and operation-assurance protocols keep their
own contract versions. The generated release manifest records these values
separately from package SemVer. Contract rows are unique and name-sorted so the
same source commit and release ID always produce byte-identical output.

The workspace remains deliberately unpublished on crates.io. Every member
sets `publish = false`, and `scripts/check-release-state.py` enforces that
boundary. Registry publication would be a separate distribution project, not
a side effect of this process.

## Reviewed compiler baseline

CI and workspace release lanes select Rust **1.97.1** explicitly. The independent
workspace MSRV lane uses Rust **1.97.1**. Floating `stable` previously selected
Rust 1.99.0 on hosted runners while local acceptance used 1.97.1, producing
non-comparable evidence and new Clippy diagnostics in `async-trait`-generated
`must_use` attributes. The selected compiler retains all warnings-denied gates;
no lint is disabled and no test/provider/backend lane is removed.

The [MSRV script](../../../scripts/check-msrv.sh) checks every workspace target
and explicit backend/provider graphs. Full router tests already run on 1.97.1;
the release conformance checker permits only the recorded MSRV expansion while
keeping the remaining full lanes under their existing exact comparisons.

Changing this compiler baseline requires a separately reviewed build change and
full provider/backend validation before publication. Rust 1.99.0 ordinary ORM
and router test execution has passed, but companion Clippy compatibility remains
an open follow-up. Do not claim the pinned lane demonstrates current floating
stable Clippy support. Workflow configuration at the release source SHA records
the selected compiler; consumers may compile the Rust source themselves within
the documented package support contracts.

## Verification profile selection

`validation_profile=full` is the default. Its existing commands, provider matrix,
all-success/no-skips validator and immutable publisher remain unchanged. Full
profile execution requires authorization for its security, refusal, fault,
concurrency and mixed suites; an inspection-only approval does not permit it.

The only additional profile is
[`replay-scoped-positive-v1`](#replay-scoped-positive-v1), explicitly selected
with a publication approval reference. It is source-only and is eligible only
while exact qualified crate/dependency/configuration identities are unchanged.
It replaces the full-matrix acceptance requirement for that specific source
under ADR-0013; it does not report the full matrix as passed. The following
preparation/publication rules apply normally; the scoped section lists its
explicit command and audit-reuse substitutions.

## Prepare the release commit

1. Start from a clean branch based on current `main`.
2. Identify every changed package and direct workspace dependant.
3. Classify public API, GraphQL SDL, persistence, configuration, security,
   backup/restore, provider, and operational effects.
4. Update affected package versions, `CHANGELOG.md`, `MIGRATION.md`, README,
   and examples according to the package-local `AGENTS.md`.
5. Move completed work out of `docs/plans/active/`; an active plan must describe
   genuine remaining implementation rather than release chronology.
6. Regenerate the package inventory after manifest changes:

   ```bash
   python3 scripts/generate-workspace-inventory.py
   ```

7. Run the local release metadata gates:

   ```bash
   python3 scripts/check-documentation.py
   python3 scripts/generate-workspace-inventory.py --check
   python3 scripts/check-release-state.py
   scripts/check-workspace-dependencies.sh
   scripts/check-package-release-policy.sh <merge-base-or-reviewed-base-sha>
   scripts/check-semver.sh <merge-base-or-reviewed-base-sha>
   scripts/check-release-manifest.sh
   python3 scripts/test-router-notices.py
   cargo fmt --all -- --check
   ```

   The SemVer runner explicitly selects private packages and retains native
   per-package check counts. A successful tool exit without those records is
   not accepted. It preserves the tool's inferred release type: an intentionally
   breaking version increment can permit every lint and produce zero checks.
   Such a lane is reported separately as version-policy permission, never as
   API compatibility proof. For an independently approved additive-only gate,
   run an explicit package check with `--release-type minor --verbose` and
   require positive native check counts. Default features remain enabled;
   backend and provider compatibility still require their separate lanes. The
   hosted SemVer steps likewise explicitly select each package, enable verbose
   output and use Rust1.97.1. The pinned action still downloads the latest native
   tool unless one is already installed; retain its actual tool identity and
   native check output when assessing a hosted result.

8. Run every package, backend, provider, Clippy, Rustdoc, SemVer, migration,
   restore, and release-policy lane required by the root and package-local
   instructions. `scripts/check-ai-provider-lanes.sh` exercises each provider
   separately, and `scripts/run-owned-database-lanes.sh` supplies the disposable
   database evidence. Never use workspace `--all-features`; database backends
   are alternative profiles. Local command output is the acceptance evidence;
   hosted workflow success alone is insufficient.
9. Review the complete diff, dependency trees, generated schema/manifest
   changes, documentation links, and migration statements.
   Reconcile unsuppressed dependency scans with the
   [dependency security disposition](../../reference/dependency-security-disposition.md)
   for the exact release source, unified features and advisory snapshot. Preserve
   nonzero findings and changed applicability conditions; an earlier frozen scan
   or excluded call path does not establish a clean graph or runtime acceptance.
10. In the pull request, select exactly one documentation-impact option from
    the repository template. Release changes normally select
    `Documentation updated`; CI rejects missing or ambiguous declarations.
11. Merge and push the reviewed release commit to `main`. Do not tag it yet.

## Preview the release bill of materials

The generator is deterministic for one release ID and commit:

```bash
python3 scripts/generate-release-manifest.py \
  --release-id workspace-2026.08.11.1 \
  --ref 0123456789abcdef0123456789abcdef01234567 \
  --check-clean \
  --verify-tags \
  --output /tmp/workspace-release.json \
  --notes-output /tmp/workspace-release.md
```

`--verify-tags` permits an existing package tag only when that tag's package publishable
source is byte-identical under the comparison policy above, using Cargo's archive
independently at both refs. Contents, executable modes, and all generated manifest
fields (including inherited lints) are compared. The PR policy uses the same comparison.
Tests, fixtures, and fixture lockfiles excluded by Cargo do not require a bump; tests
that Cargo includes do. Generated resolution/provenance files are handled separately, as
described in the [reference](../../reference/published-source.md). The manifest's
`packageSourceTree` still records the entire Git directory for provenance; it is not the
equality gate. See the [release tag check runbook](../runbooks/release-tag-check.md) for
diagnosis.

## Publish through GitHub Actions

Run **Workspace release** manually and supply:

- `release_id`: the new `workspace-YYYY.MM.DD.N` identity;
- `target_ref`: the full commit SHA, which must equal current `main`;
- `validation_profile`: `full` by default, or explicitly `replay-scoped-positive-v1`;
- `release_approval_reference`: required for scoped publication; the owner approval
  must bind full source SHA, release ID, profile and retained limitations;
- `prerelease`: whether the workspace release is a candidate;
- `include_router_artifact`: normally false for source-only releases; and
- `router_distribution_approval`: required when a router binary is attached.

Both references must use the API-validated [approval URL format](#approval-reference-validation).

Configure `Dastari` as a required human reviewer on the `release` environment
and restrict it to `main` before dispatch. The guard rejects an environment
without that reviewer; naming an environment in YAML does not create protection.
The protected `release` environment is the human authorization boundary and
gates the workflow's entry job, so no release lane runs before approval. The
workflow then:

1. proves the requested commit is current `main` and the workspace tag is new
   (and, when `include_router_artifact` is enabled, validates
   `router_distribution_approval` and checks `config/router-notice-review.v1.json`
   against the resolved router dependency set before any matrix lane starts);
2. for `full`, reruns documentation, dependency, package, macros/schema-export,
   backend, provider, provider TLS, Clippy, and Rustdoc release lanes with the lockfile fixed, as parallel jobs that each
   own their `target/`, one per AI provider lane, all of which must succeed
   before anything is tagged or published; the explicitly scoped profile instead
   requires its own complete mandatory gates and attaches their evidence;
3. in the read-only `release-bundle` job, generates the canonical JSON
   manifest and Markdown release notes;
4. in the same job, optionally builds the approved Linux router executable and
   its CycloneDX inventory, then checksums every asset and uploads the bundle;
5. in the `release` publisher, verifies the bundle artifact's ID and digest
   and every file against the checksum list digest reported by the bundle
   job, then attests every release asset;
6. creates package-qualified annotated tags only for versions not already
   tagged, plus the annotated workspace tag, in one atomic push; and
7. publishes the GitHub Release from the existing workspace tag.

### Publisher permission boundary

Only the two publisher jobs, `release` and `release-scoped`, hold
`contents: write`, `id-token: write` and `attestations: write`. Every job that
compiles or interprets code, including the router build, `cargo install` of
the SBOM tool and the manifest generator, runs with `contents: read` only. The
bundle jobs restore no cache, so a published binary is built from a clean
target directory. A publisher uses only the pinned checkout, artifact download
and attestation actions plus `git`, `gh`, `jq` and coreutils. It consumes the
bundle only by digest: the bundle job reports the artifact ID, the artifact
digest and the SHA-256 of `SHA256SUMS` as job outputs, and the publisher
refuses an artifact from another run, an expired artifact, a different
digest, a changed checksum list, a file that fails its checksum, or any file
not listed. The download action itself only warns on a digest mismatch, so
these checks are the gate. `scripts/check-workflow-supply-chain.py` fails if a
job with write permissions gains a build step, cache, repository script or
unverified input; `scripts/check-replay-release-positive.py` requires every
original publisher step to move byte-identically to the bundle or publisher
job.

The same script requires every remote action in every workflow to be pinned
to a full commit SHA with a version comment, every Rust toolchain selection to
be the reviewed baseline or an explicit numeric version, full release
validation to run the macros crate tests and schema-export check
(`scripts/check-schema-export.sh`) as CI does, and test container images and
compose files to be digest-pinned with loopback-only ports.

Enable GitHub immutable releases for the repository. Prepare every required
asset before publication because neither a release tag nor an attached asset
may be replaced after publication.

### Release validation gate

`scripts/check-workflow-supply-chain.py` also protects the path from approval to
publication. In `release.yml` it requires:

- `guard` to keep the protected `release` environment, and its steps to equal the
  reviewed text in `scripts/reviewed_release_steps.py`. They prove the reviewer, the
  branch, the approvals and that the commit is current `main`;
- every other job to need `guard` and to run for exactly one validation profile;
- `validate`, or `replay-scoped-validate` for the scoped profile, to need every job
  of its profile that does not publish. The script reads that set from the
  workflow, so it reports a new lane that is missing from `needs`;
- the bundle and publisher jobs to need that validator, with bundle jobs limited
  to reviewed keys (`container` and `defaults` are rejected), `contents: read`
  permissions, `fetch-depth: 0` checkout, outputs and step lists in
  `scripts/reviewed_release_steps.py`;
- `release.yml` concurrency to set `cancel-in-progress: false`;
- each publisher to verify the bundle with the exact reviewed steps before it
  attests, tags or publishes, with no other step in between;
- `replay-scoped-integrity` and `replay-scoped-positive` to run their pinned
  commands, and `replay-scoped-validate` to match its reviewed validation steps;
- every non-calling workflow job to run on a reviewed GitHub-hosted runner label
  (no `self-hosted` or custom labels);
- `ci.yml` to keep its exact `pull_request`, `push` (`main`) and `schedule`
  triggers, set only variables in `CI_ENV` (rejecting `BASH_ENV`, `SHELLOPTS`,
  `PATH`, `LD_PRELOAD`, `PYTHONPATH`, `NEXTEST_NO_TESTS`, etc.), avoid default
  shell overrides, and keep `workspace-integrity` free of `container` or `needs`;
- every filtered or `-- --ignored` `cargo test` command across workflows and
  workflow-called shell scripts to run through the reviewed
  `scripts/run-filtered-cargo-test.sh` wrapper (or `cargo nextest run` without
  weakening `--no-tests`), under positive cargo subcommand and option allowlists,
  so a zero-test match fails closed;
- every step that runs tests to contain only plain commands, and every script that
  runs tests to match its digest in `config/test-script-digests.sha256`, as
  [testing and verification](../../development/testing.md#lanes-shared-by-ci-and-release-validation)
  describes;
- every checkout to use `target_ref` of this repository.

Many lanes run in
[reusable workflows shared with CI](../../development/testing.md#lanes-shared-by-ci-and-release-validation).
Each calling job must pass an explicit read-only token, no secrets and, in a
release, `target_ref` without the CI mode. The called workflow must be in this
repository, with `workflow_call` as its only trigger. It may not set an
environment, a concurrency group or any other unreviewed key, and may not read a
secret. The guard, the bundle jobs and the publishers stay in `release.yml`.

No lane, shared or inline, may skip a step, tolerate a failed step, change the
shell, set an environment variable that is not on the reviewed list, or run a
command whose failure the shell would ignore, such as `cargo test || true`. Local
actions must be on the reviewed list and follow the same rules.

The script rejects a workflow file that it cannot read exactly, for example one
with a quoted key. Two records keep a lane doing its job:

- For a lane that existed at the qualified release,
  `scripts/check-replay-release-positive.py` compares every command with that
  release and lists each reviewed difference with its pull request.
- For a lane added since, `LANE_COMMANDS` in
  `scripts/check-workflow-supply-chain.py` names commands that it must run. Other
  commands in those lanes can change without a report.

The replay check also requires `validate` to need exactly the recorded lanes, so
removing a lane is reported too. CI's `workspace-integrity` job runs both scripts.
When a reviewed change alters a recorded command, update the record in the same pull
request.

The release build and test lanes use the lockfile, so a new third-party version
cannot fail them. `fresh-consumers` resolves such versions, so it runs in CI and does
not block a release. Check its last run on `main` before you dispatch a release.

## replay-scoped-positive-v1

This profile is the bounded source-only policy for prepared ORM/macros 0.52.0,
qualified at `1e49f1c63728865b294795684e38a27e48258b5a`. Policy changes do not
advance package versions. No ORM algorithm, dependency, fixture, recipe, format
or consumer changes are included. Policy approval, policy-PR merge and actual
release publication are separate decisions. Do not dispatch until publication
is explicitly approved for the final current-main source and release identity.

### Mandatory jobs and literal commands

The protected `guard` binds `GITHUB_REF=refs/heads/main`, workflow `GITHUB_SHA`,
checked-out `target_ref` and current remote main. It checks unused workspace tag,
Dastari required reviewer, explicit scoped selection, an API-validated publication
approval URL and `include_router_artifact=false`, then checks source reuse
before any compiler/backend job runs. It never silently selects a recipe.

- `replay-scoped-integrity`: source/evidence reconciliation plus eight positive
  metadata commands; upload the exact records/logs.
- `replay-scoped-positive`: both exact compiler lanes, each running 38 literal
  commands and **16 selected positive tests**. These include ten feature-off/on
  SQLite/PostgreSQL/MSSQL/coexistence builds, six library Clippy and six Rustdoc
  gates with warnings denied, six external API test profiles, six dependency
  trees (three exact off/on comparisons), two live/offline positive replay
  selectors and an MSSQL library unit-target compile without execution.
- `replay-scoped-validate`: require guard/integrity/matrix success, both complete
  compiler records, every expected command/count and all log digests. No absent,
  skipped, cancelled or failed mandatory scoped job can publish.
- `release-scoped-bundle`: depends only on successful guard and scoped
  validator; with read-only permission it revalidates the evidence, generates
  the manifest/notes and checksums the bundle.
- `release-scoped`: depends on guard, scoped validator and the scoped bundle;
  it verifies the bundle by digest and invokes the attested immutable
  publisher. The existing full validator and full publisher remain separate.

The complete, literal command arrays and per-command environment/expected counts
are [replay-positive-commands.json](replay-positive-commands.json). The runner
executes its reviewed Python literals, never commands read from an archive,
caller string or JSON record. The positive conformance checker requires the
reference to match those literals. There are no broad test aliases or workspace
`--all-features`. The exact entry commands are:

```bash
python3 scripts/run-replay-release-positive.py metadata --output target/release-evidence/replay-scoped-integrity
python3 scripts/run-replay-release-positive.py 1.97.1 --output target/release-evidence/replay-scoped-1.97.1
python3 scripts/run-replay-release-positive.py 1.98.1 --output target/release-evidence/replay-scoped-1.98.1
```

Use fresh output directories; never overwrite a previous record. The two
compiler lanes record and require the exact stock release/hash and GNU x86_64
host, set that same build target, and require no wrappers/custom compiler flags.
Historical recipe `graphql-orm-owned-planning-8e1-v1` is only Rust 1.97.1 /
`8bab26f4f68e0e26f0bb7960be334d5b520ea452`; native recipe
`graphql-orm-owned-planning-8e1-rust1981-v1` is only Rust 1.98.1 /
`48a229ceaefd4985c50990b14116b6d856af0985`. Library admission remains authoritative.
Clippy wrapper compilation grants no runtime admission. The global companion
release compiler baseline is unchanged. No cross-compiler historical equivalence
is claimed. Replay stays default-off with explicit capture/custody consent.

The selected positive tests own in-memory SQLite and disposable PostgreSQL,
prove database identity before use and container identity/ownership before
cleanup, close pools and verify retained captures offline afterward. Never set
an application DATABASE_URL or use live infrastructure. Release all test-owned
resources. This profile does not execute MSSQL capture/refusal or live MSSQL.

### Source-qualified evidence reuse and dependency findings

`scripts/replay_release.py reuse` requires the selected full source to be HEAD
and a descendant of the qualification source. It compares the entire `crates`
Git tree, root Cargo manifest/lock, release configuration, existing compiler/
Cargo configuration and original source checker as exact identities. Source
working edits are rejected. Only the enumerated policy scripts, release
workflow, docs and root changelog/migration changes are eligible. Crate trees
include both fixture sets, build admission, manifests and vendor code.

The [archived evidence](../../archive/2026/replay-0.52.0-qualification/README.md)
contains 109 exact public qualification records plus the original 154-file
checksum list. The other 45 private operational/handoff/PR records are listed
as omitted; no claim is made to publish their bytes. Archive/member digests,
original source qualifiers, 82 successful development commands, final replay
runs, additive SemVer **196 pass / 57 skip** off/on and the retained exit-101
MSSQL supplementary compile are checked. The separate **0 / 253** repository
version-policy count remains permission, not compatibility proof. Reuse never
changes a record's source or represents it as fresh execution at a policy SHA.

This profile substitutes reconciliation/reuse of the retained UNSUPPRESSED
cargo-audit 0.22.2 exit-1 snapshot for a new scan. The scanned lock and provenance
are exact; normalizing only the aligned internal ORM/macros versions must leave
all lock records equal. Released feature/dependency tables, companion/vendor
source trees, applicability-condition sources and the conditional disposition
must also match. Original finding rows, advisory commit/time and coverage limits
remain attached. The release record computes actual advisory-snapshot age.
New advisories and current graph safety are unassessed. A condition/graph/source
change blocks this reuse and needs new review; do not run a scan without its
own authorization or suppress findings to satisfy a gate.

### Exclusions and release evidence

The full-profile jobs remain unexecuted under scoped selection. Their names are
listed individually as `unexecuted` in verification metadata; they are not
reported as passed. The full release-manifest/router-notice dispatchers and
security/refusal/malformed/resource-exhaustion/negative-auth/fault/cancellation/
security-concurrency/fuzz/penetration scenarios remain inspection-only and
runtime-unverified. Positive tests do not prove those properties.

The known MSSQL all-integration-target Clippy compile failure remains exit 101
in unchanged `tests/contract_gaps.rs`; passing library/API/unit-target profiles
are separate facts. Retain audit exit 1 and quick-xml, rsa, lru, atomic-polyfill
and unsafe-libyaml findings, applicability conditions and path/Git/vendor SMB
coverage gaps. A scoped release is not full-workspace runtime acceptance.

The publisher attaches `<release-id>-verification.json`, exact qualification
and audit archives, and an archive of all fresh selected logs/records. The
verification record binds source, profile, publication approval reference,
workflow run/attempt, original producer/qualification identities, protected
source trees, actual command arrays/counts/skips/failures, snapshot age and all
unexecuted obligations. The canonical manifest adds an optional `verification`
reference/digest only for this profile; default full manifest/notes remain
unchanged. This is release metadata, not a replay witness/receipt format change.
All assets, including evidence, are covered by SHA256SUMS and build provenance.

### Concrete publication after final review

1. Merge the reviewed policy PR only after owner approval. Fetch current main;
   retain its exact full SHA. Reconcile evidence and rerun the selected positive
   gates there; original evidence remains qualified to its original source.
2. Select an unused `workspace-YYYY.MM.DD.N` and review package tags/tree identity,
   prepared aligned 0.52.0 versions, limitations and source-only delivery.
   Obtain a separate publication approval reference binding that SHA, release
   ID, `replay-scoped-positive-v1`, retained findings and unexecuted obligations.
3. Verify immutable releases and main-only/Dastari protected environment, then
   dispatch **Workspace release** on main with that full `target_ref`, explicit
   scoped profile/reference and `include_router_artifact=false`. Do not dispatch
   `full` under an inspection-only approval. The human release environment
   approval gates entry before any validation lane.
4. Every mandatory scoped gate must pass. The scoped publisher checks current
   main again before creating tags. It generates the canonical manifest/notes,
   checksummed evidence and attestations, then atomically pushes annotated
   package/workspace tags and publishes through the normal GitHub release path.
   A failure stops publication; never change gates or publish manually around it.
5. Download and retain all immutable assets, verify SHA256SUMS, package/workspace
   tag/source/manifest identities and source-pinned attestations. Record exact
   release URL, source and artifact/provenance hashes. No consumer/pin update,
   deployment, historical receipt adoption or recipe relabeling follows.

## Router artifact boundary

Source and compiled-router distribution are distinct approvals. A router
binary may be selected only after the exact target, features, lockfile,
linked/native components, advisories, licenses, notices, SBOM, hashes, and
delivery channel have a designated approval under ADR-0008.

The binary lane is therefore opt-in and requires an evidence reference. It
builds the explicit `auth-agql` feature profile for
`x86_64-unknown-linux-gnu`, verifies with `scripts/check-router-binary.py` that
the built executable contains no Hive Laboratory or Monaco bundle markers,
packages the binary with the workspace license, CycloneDX inventory,
third-party notice/source evidence, and approval reference, and includes the
archive in the release checksums and provenance attestation. A later target or
feature set requires its own approval.

`scripts/generate-router-notices.py` collects packaged and nested/native notice
files and supplemental upstream notices whose URLs and SHA-256 values were
reviewed at recorded source commits. It also includes exact registry source
archives for MPL components and the explicitly recorded packages whose
standalone notice files were unavailable. The archives must match Cargo.lock
checksums. The generated inventory preserves original license expressions,
source URLs, file hashes, and source-only notice dispositions; it contains no
builder-local source paths. The bundle also retains the matching Rust standard-library
copyright notices shipped with the matching Rust compiler installation.

`config/router-notice-review.v1.json` binds these notice-source exceptions to
the router binary's resolved dependency set (name, version, source, lockfile
checksum, declared license, `licenseFile`, and — for workspace dependency
crates such as `graphql-orm-router-protocol` — `links`, `custom-build` script
presence and build script SHA-256 digests, and local notice digests for every
normal/build package in the `graphql-orm-router` `auth-agql` graph for
`x86_64-unknown-linux-gnu`), the root `graphql-orm-router` crate metadata
(declared license, `licenseFile`, workspace `LICENSE` SHA-256, `links`,
`custom-build` script presence and build script SHA-256 digests, and local
notice files), SBOM component set, target, and features, and retains the exact
`resolvedRoot` and `resolvedPackages` snapshot alongside
`routerDependenciesSha256` and `componentsSha256`. The root crate's own version
is intentionally excluded so code-only router version bumps without dependency,
native-linking, build-script, or license changes stay valid; matched notice or
license files placed inside `crates/graphql-orm-router`, as well as symlinked
directories or notice symlinks inside any package, are refused rather than
silently omitted. Unrelated workspace version bumps outside the router
dependency graph do not invalidate the review, whereas any router dependency,
source, checksum, component, workspace crate build-script/`links`, or license
change fails `python3 scripts/generate-router-notices.py --check` in pull
request CI (`workspace-integrity`), in the release workflow's `guard` job when
`include_router_artifact=true`, and during release notice generation, printing
both recorded and current digests along with the added, removed, or changed
packages and root fields. `--check` validates supplement URLs (`https://`),
SHA-256 syntax, and graph membership offline without fetching upstream URLs;
supplement downloads and content SHA-256 verification occur only at bundle time
during `release-bundle` notice generation. Local notice collection packages
license, copying, notice, copyright, third-party notice, and doc-only
attribution/acknowledgement files (with extensions `.rs`, `.c`, `.h`, `.toml`,
`.json`, `.py`, and `.sh` skipped as code/configuration files, and doc-only
names such as `AUTHORS`, `PATENTS`, `ACKNOWLEDGEMENTS`, `CREDITS`,
`CONTRIBUTORS`, `ATTRIBUTIONS`, and `LEGAL` restricted to extensionless,
`.md`, `.txt`, or `.rst` files). Validation separately checks by file name (not file contents) that each
dependency ships its own crate-level license file (a top-level license/copying
file, a top-level `licenses/`/`licences/` license file, or an explicit Cargo
`license-file`) or is covered by `supplements` or `sourceOnlyNoticePackages`;
attribution files (`AUTHORS`, `PATENTS`, `ACKNOWLEDGEMENTS`), standalone
`NOTICE`/`COPYRIGHT` files, third-party/dependency/bundled/header files, and
nested example or fixture files are packaged when present but do not satisfy
the crate license check and do not mark a `sourceOnlyNoticePackages` entry
stale. Because the automated check inspects file names rather than contents,
reviewers refreshing the review must also confirm that newly added or changed
crates ship actual license text rather than a short pointer or header (adding
supplements when needed, as for `siphasher 1.0.3` and `woothee 0.13.0`).
Entries in `supplements` or `sourceOnlyNoticePackages` for packages outside the
graph are rejected, and `sourceOnlyNoticePackages` entries for packages that
already ship their own license file (or have a supplement) are rejected.
Deliberate `supplements` for packages that also ship a nested, partial, or
header-only notice (such as `cadence 1.8.0`, `libdd-common 5.2.0`,
`opentelemetry-proto 0.32.0`, `siphasher 1.0.3`, and `woothee 0.13.0`) are
accepted and preserved.

`scripts/generate-router-notices.py` also scans every resolved router
dependency (and the root router crate) for non-Cargo build inputs: JavaScript
package manifests (`package.json`, `package-lock.json`, `npm-shrinkwrap.json`,
`yarn.lock`, `pnpm-lock.yaml`, `bun.lock`, `bun.lockb`), build-script
(`custom-build` targets, `build/` subdirectories, and helper modules reached
through `mod`, `#[path = "..."]`, or `include!`) invocations or literal
references to common package managers and downloaders (`npm`, `npx`, `yarn`,
`pnpm`, `bun`, `corepack`, `pip`, `pip3`, `uv`, `poetry`, `gem`, `bundle`,
`curl`, `wget`, `git`, `gh`, `fetch`, `aria2c`, `powershell`, `pwsh`,
`invoke-webrequest`, `bitsadmin`) alongside `Command::new`, direct network/VCS
client calls (`TcpStream::connect`, `reqwest::`, `ureq::`, `curl::`,
`minreq::`, `attohttpc::`, `isahc::`, `git2::`, `gix::`), and network/VCS
`build-dependencies`. Every flagged dependency must be recorded in
`nonCargoBuildContentPackages` in `config/router-notice-review.v1.json` with
its exact detected manifests, build-script signals, a short reviewed
disposition, and optional `requiredFeatures` / `forbiddenFeatures` guards
checked against the shipped router build's resolved feature set
(`cargo tree --locked -p graphql-orm-router --features auth-agql -e normal,build --target x86_64-unknown-linux-gnu`,
not workspace-wide feature unification); unrecorded packages, changed signals,
failed feature guards, stale entries, or non-Cargo inputs in the root router
crate fail `--check`, `--refresh`, and release notice generation.

What this static check cannot detect:

- Commands constructed dynamically at runtime, read from environment variables,
  called through a type or module alias (for example
  `use std::process::Command as C; C::new("npm")`), or executed indirectly
  through a shell wrapper (`sh -c`, `bash -c`, `cmd /c`) or inside a transitive
  build-dependency crate rather than the flagged crate's own build script.
- Build-script helper files reached through inline module blocks declaring
  external child modules (for example `mod a { pub mod b; }` loading `a/b.rs`)
  or non-literal `include!` paths constructed with macros (for example
  `include!(concat!(env!("CARGO_MANIFEST_DIR"), "/helper.rs"))`).
- Non-JavaScript ecosystem manifests outside the checked filenames (for example
  `requirements.txt`, `go.mod`, or `Gemfile`), or third-party assets and
  vendored code already committed inside a crate without a manifest or notice
  file.
- Which conditional branches actually execute during a given build: the scanner
  reads source text rather than sandboxing or tracing build-script syscalls.
  Building without `npm` on `PATH` and running `scripts/check-router-binary.py`
  on the compiled ELF executable (which checks ELF magic, requires the
  `Hive Router GraphiQL` marker, and rejects Laboratory/Monaco bundle markers)
  complement this check.

`supplements` entries in `config/router-notice-review.v1.json` can supply
upstream HTTPS notice URLs (`notices`, pinned to exact upstream repository
commits where available, or official license URLs such as
`https://www.apache.org/licenses/LICENSE-2.0.txt` protected by their SHA-256
digest rather than a commit), extracted in-crate source file headers pinned by
path, line range, and SHA-256 (`sourceHeaders`, packaged with their
crate/file/line origin when a third-party notice exists only as a source
header), and `includeSourceArchive: true` for crates whose declared license is
permissive but that embed copyleft/MPL data requiring a published `.crate`
source archive in `sources/` (such as `psl`).

To refresh `config/router-notice-review.v1.json` after an intentional router
dependency, workspace crate build-script/`links`, or license change:

1. Run `python3 scripts/generate-router-notices.py --check` to inspect the
   recorded vs current digests and the exact added, removed, or changed
   packages and root fields.
2. Review every new or updated crate's declared license expression (including
   legacy slash expressions and MPL-2.0 source obligations), packaged notice
   files, native linking, and dependency-audit status
   (`python3 scripts/check-dependency-audit.py`). Add reviewed `supplements`
   (HTTPS URLs verified by SHA-256 — pinned to exact upstream commits where
   available, or hash-verified official license texts such as `apache.org` —
   `sourceHeaders` for file-header-only third-party notices in Rust or native
   sources, and `includeSourceArchive: true` when embedded MPL data requires a
   source archive) or obtain owner approval before adding any
   `sourceOnlyNoticePackages` entry. Remove any `supplements` or
   `sourceOnlyNoticePackages` entry whose package left the graph, and remove
   any `sourceOnlyNoticePackages` entry whose package now ships its own license
   text (keep deliberate `supplements`, such as `cadence`, `libdd-common`, and
   `opentelemetry-proto`, that supply an upstream crate-level license alongside
   a nested or partial notice).
3. Run `python3 scripts/generate-router-notices.py --refresh` to recompute
   `routerDependenciesSha256`, `componentsSha256`, `resolvedRoot`, and
   `resolvedPackages` (the command validates license coverage and dispositions
   before writing and refuses to write if any package lacks license text
   coverage or has a stale disposition).
4. Generate a local notice bundle against a release router build and compare
   copyright and license headers in compiled crate source files against the
   generated bundle (for example with
   `python3 scripts/audit-router-source-notices.py --bundle <bundle-dir> --metadata <metadata.json> --deps-dir <target>/release/deps`).
   This comparison belongs to every refresh. With `--deps-dir`, the helper
   scans the Rust and `include_*` files recorded by `rustc` in `*.d` dep-info
   files and also scans native source files (`.c`, `.cc`, `.cpp`, `.cxx`, `.h`,
   `.hpp`, `.inl`, `.S`, `.s`, `.asm`, `.pl`) across the full package tree of
   every crate that links or builds native code (`links` or `custom-build`).
   What the helper cannot see: third-party data files without copyright or
   license headers (such as `psl` or `referencing` meta-schemas), code
   generated at build time outside the scanned crate directory, and which
   native source files a `cc`/CMake build script compiles or the linker retains
   in the final binary (confirm native findings against build outputs or
   release binary symbols). Group harmless own-project aliases whose license
   text is already present, add notices/supplements for any real third-party
   header or embedded-data gap, and escalate to the owner if anything cannot be
   covered by notices alone.
5. Inspect `git diff config/router-notice-review.v1.json`, verify with
   `python3 scripts/generate-router-notices.py --check`,
   `python3 scripts/test-router-notices.py`, and
   `python3 scripts/test-audit-router-source-notices.py`, and list every added
   or changed crate, license change, compiled-source notice comparison result,
   and owner-confirmation item in the pull request body.

This configuration is technical evidence, not distribution approval. The
designated owner must review source-only notice dispositions, legacy license
expressions, applicable source obligations, and the actual delivery contents
before providing the workflow's `router_distribution_approval` reference. Do not
treat a missing notice as an automatically approved exception.

External `agql-auth` dependencies select a reviewed full revision, or may select an
actually published `v<version>` release tag. The manifest keeps its full locked commit
in `externalGitDependencies[].revision` and records `tag` only for a tag selector; all
other external Git dependencies still require full revision pins. Generation fails if
the lockfile has no unique matching source or disagrees with an explicit revision.
Verify the auth release's attested manifest and peeled tag before adopting it. Consumers
seeking one Cargo source must use the same canonical selector: a `rev`, tag and path
remain different sources even at the same SHA. A reviewed merged revision is not proof
of release publication.

Pure Rust libraries do not receive optimized binary artifacts. Downstream
Cargo builds compile them from the pinned Git source.

## Failure and rollback

- Before tags are pushed, repair the release commit and rerun the workflow.
- If validation fails, do not publish a partial package/dependency set.
- Package and workspace tags are immutable. Never force-push, move, reuse, or
  delete a published release identity.
- If tagged source is defective, make a new commit, advance every affected
  package version, and publish a new workspace release.
- If tag creation succeeds but GitHub Release publication fails, retain the
  immutable tags, inspect the failed run, and attach the already attested
  assets to a release for that exact tag. Do not regenerate from another SHA.
- Consumers roll forward to a newly reviewed workspace tag and its recorded
  commit; published Git history is never rewritten.

## Broader PostgreSQL lanes

Main pushes, separate manual PostgreSQL dispatches, and full release validation each run
one additional owned-PostgreSQL job: `scripts/run-owned-database-lanes.sh postgres`
followed by `postgres-legacy`. The shared `.github/actions/owned-postgres-complete`
action owns both commands. Manual qualification uses `owned-postgres-manual.yml`,
isolated from CI's trigger, concurrency group and other job names. It adds no PR-push
runner, preserves all existing PR gates, and reuses one cache and runner across both
commands. The hard budget is 120 Linux runner minutes per main push/full release (actual
minutes must be measured from Actions; this is a ceiling, not a measured price).
Existing disposable-container safety checks still refuse ambient database URLs. Known
runtime defects remain owned by their issues; this job does not hide failures with
continue-on-error.


## Dependency disposition review

Each exact-version disposition has a `review_by` date in
`dependency-audit-dispositions.json`. CI emits warning annotations starting
fourteen days before each date. Expired dispositions fail beginning the day
after their review date. A disposition that matches no finding across all
tracked locks also fails.

Before the review date, run `python3 scripts/check-dependency-audit.py` through
the shared build-slot wrapper where required. Inspect the unfiltered JSON reports
and recorded advisory database revision. Upgrade affected owners where compatible;
remove entries only when no tracked lock reports that exact identity. For each
retained identity, re-check its owning feature paths and technical conditions,
record a specific reason and next review date in
`dependency-audit-dispositions.json`, and update the canonical
[dependency disposition reference](../../reference/dependency-security-disposition.md).
Submit the changes for repository review. Renewing a date does not create or
extend owner acceptance of risk.

The scan requires a fresh advisory-database clone and a successful registry-index
freshness preflight before the JSON scans. cargo-audit 0.22.2 can silently omit
yank checking after an index-fetch failure in JSON mode, so the preflight checks
its human output and rejects fetch/open failures. Advisory database, registry
index or connectivity failures fail the job; cached-only acceptance is forbidden.
Any JSON reports and preflight output produced are retained on failure.
Because cargo-audit 0.22.2 omits Git revision fields with `--no-fetch`, the raw
reports are bound by SHA-256 to the fresh checkout's verified full Git revision in
`database-provenance.json`. The scanner checks the checkout remains unchanged;
it never fills or rewrites the raw reports' missing metadata.

## Approval reference validation

Scoped source publication and router binary distribution each require a URL
`https://github.com/Dastari/graphql-orm/pull/<number>` to a PR merged into `main`, or that
PR URL with `#pullrequestreview-<id>` naming a currently APPROVED human review on a PR targeting `main`.
The review must have `author_association` OWNER, MEMBER or COLLABORATOR;
CONTRIBUTOR, NONE, FIRST_TIME_CONTRIBUTOR and missing associations are rejected.
The guard queries the GitHub API and rejects foreign repositories, unmerged
PRs, PRs targeting another branch, dismissed/non-approved or unaffiliated reviews,
malformed URLs and API failures. It uses
its job token with `pull-requests: read`, alongside the existing contents/actions
read permissions. This validates the reference; reviewers still check that its
content authorizes the chosen source, profile and retained gaps.
