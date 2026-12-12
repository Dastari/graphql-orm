#!/usr/bin/env python3
"""Check the CI and release supply-chain rules for workflows and test images.

The rules are:

- Every remote action is pinned to a full 40-character commit SHA and carries a
  version comment. Local actions (`./...`) are part of the checked-out source.
- Every `dtolnay/rust-toolchain` step selects a reviewed numeric toolchain:
  either the reviewed release-branch commit for the workspace baseline, or an
  explicit numeric `toolchain:` input. Floating `stable`, `beta` and `nightly`
  selections are rejected.
- A job that holds any write permission (contents, OIDC tokens, attestations,
  ...) runs no third-party build. It uses only the first-party checkout,
  artifact download and attestation actions, runs no compiler, interpreter,
  package manager or repository script, and consumes its assets from a
  read-only job whose output digest it verifies before use.
- Workflow-level permissions are read-only.
- A job may call only a reusable workflow in this repository. It passes an
  explicit read-only token and no secrets, and a release lane passes the release
  commit. The called workflow has no other trigger, declares no secrets, checks
  out the commit it is given, and cannot skip, or tolerate the failure of, any
  verification step.
- Full release validation runs the macros crate tests and the schema-export
  equivalence check, as CI does.
- Container images used by tests and local compose files are pinned by digest,
  and compose files publish ports on IPv4 loopback only, without fixed
  default passwords.
- Literal Docker/Podman run image arguments in scanned test sources must also
  carry a digest when untagged (otherwise they pull latest). This static check
  does not cover names/tags assembled from separate values, dynamic images, or
  files outside the scanned test/support directories. It is not a Rust parser.

The checks read text with indentation-based parsing rather than a YAML library,
so they run on a bare runner Python and on any checkout passed with `--root`.
"""

import argparse
import re
import sys
from pathlib import Path

# The release-branch commit of dtolnay/rust-toolchain whose default toolchain is
# the reviewed workspace compiler baseline (docs/operations/release/process.md).
REVIEWED_TOOLCHAIN_REFS = {
    "cf201f30d2291af293e25b32e435b13c42d51aaf": "1.97.1",
}
NUMERIC_TOOLCHAIN = re.compile(r"\d+\.\d+\.\d+")
MATRIX_TOOLCHAIN = "${{ matrix.toolchain }}"
PINNED_ACTION = re.compile(r"[A-Za-z0-9_.-]+/[A-Za-z0-9_./-]+@[0-9a-f]{40}")
IMAGE_DIGEST = re.compile(r"@sha256:[0-9a-f]{64}$")
LOCAL_WORKFLOW = re.compile(r"\./\.github/workflows/[A-Za-z0-9_-]+\.ya?ml")
# The one step a shared lane may run for CI only: it installs test tools.
CI_ONLY_STEP = "./.github/actions/ci-rust-test-tools"

# The only actions a job holding write permissions may run.
PUBLISHER_ACTIONS = {
    "actions/checkout",
    "actions/download-artifact",
    "actions/attest-build-provenance",
}
# Build tools, interpreters and package managers, any of which can run code
# from a dependency, a cache or the checked-out tree.
BUILD_TOOLS = re.compile(
    r"(?<![\w./-])(cargo|rustc|rustup|python3?|pip3?|pipx|npm|npx|node|yarn|pnpm"
    r"|make|cmake|docker|bash|sh|source)(?![\w-])"
)
REPOSITORY_SCRIPT = re.compile(r"(?<![\w-])(\./)?(scripts|\.github)/")

# Commands that full release validation must run because CI runs them.
RELEASE_MIRRORED_COMMANDS = ["scripts/check-schema-export.sh"]
SCHEMA_EXPORT_MACROS_TESTS = [
    "cargo test -p graphql-orm-macros --locked\n",
    "cargo test -p graphql-orm-macros --locked --features schema-export-only\n",
]

# Test fixtures that start containers from a default image reference.
IMAGE_DEFAULTS = {
    "crates/graphql-orm-storage/tests/samba/run.sh": re.compile(
        r"^IMAGE=\$\{SMB_TEST_IMAGE:-([^}]+)\}$", re.M
    ),
}


# Exact reviewed non-image test data (policy IDs, blob keys, sockets, failure
# codes, and one intentional negative Samba-runner fixture). No prefix/path-wide
# exemption: a new image-shaped literal in these files must still be reviewed.
NON_IMAGE_TEST_LITERALS = {'crates/graphql-orm-ai/src/orm_restore/tests/schema_compatibility.rs': ['workspace:restore'],
 'crates/graphql-orm-ai/src/provider_calls/tests/continuation_tests.rs': ['host:preview'],
 'crates/graphql-orm-ai/src/provider_calls/tests/static_offering_media_tests.rs': ['data:image'],
 'crates/graphql-orm-ai/src/provider_calls/tests/tool_media_tests.rs': ['data:image', 'v2:unknown'],
 'crates/graphql-orm-ai/tests/agql_session_bound_delegation.rs': ['sha256:reviewed-document'],
 'crates/graphql-orm-ai/tests/configuration_graphql.rs': ['ai:configure', 'pricing:test-v1'],
 'crates/graphql-orm-ai/tests/durable_parity/main.rs': ['ai:chat'],
 'crates/graphql-orm-ai/tests/orm_attachments.rs': ['sha256:reviewed-document'],
 'crates/graphql-orm-ai/tests/orm_run_cancellation.rs': ['sha256:reviewed-document'],
 'crates/graphql-orm-ai/tests/orm_run_disposition.rs': ['automatic_continuation_plan_failed:conflict',
                                                        'continuation_plan_failed:conflict',
                                                        'initial_plan_failed:invalid_configuration',
                                                        'supervised_continuation_plan_failed:budget_denied',
                                                        'supervised_initial_plan_failed:Budget',
                                                        'supervised_initial_plan_failed:budget_denied',
                                                        'supervised_initial_plan_failed:egress_denied',
                                                        'supervised_initial_plan_phase_invalid:conflict'],
 'crates/graphql-orm-ai/tests/orm_session_triage.rs': ['ai:chat'],
 'crates/graphql-orm-ai/tests/orm_sessions.rs': ['sha256:reviewed-document'],
 'crates/graphql-orm-ai/tests/principal_projection.rs': ['host:a',
                                                         'host:admin-clients',
                                                         'host:b',
                                                         'host:other-clients'],
 'crates/graphql-orm-ai/tests/runtime_contracts.rs': ['records:read', 'stale:scope'],
 'crates/graphql-orm-ai/tests/session_graphql.rs': ['ai:chat'],
 'crates/graphql-orm-router-protocol/tests/protocol.rs': ['sha256:UPPERCASE'],
 'crates/graphql-orm-router/tests/binary_smoke.rs': ['127.0.0.1:0'],
 'crates/graphql-orm-router/tests/outbound_proxy_environment.rs': ['127.0.0.1:0'],
 'crates/graphql-orm-storage/tests/storage_local/local_blob.rs': ['a:b', 'bucket:x', 'dir/c:d'],
 'crates/graphql-orm-storage/tests/storage_s3/s3_https_transport.rs': ['rsa:2048'],
 'crates/graphql-orm-storage/tests/storage_s3/s3_integration.rs': ['127.0.0.1:0'],
 'crates/graphql-orm-storage/tests/samba/test_run.py': ['dperson/samba:latest'],
 'crates/graphql-orm-storage/tests/storage_smb/smb_integration.rs': ['contract/a:b'],
 'crates/graphql-orm/tests/sqlite_append_only/append_only_create_authorization.rs': ['field:optional',
                                                                  'hook:After',
                                                                  'hook:Before',
                                                                  'read:entity',
                                                                  'read:row'],
 'crates/graphql-orm/tests/read_authority_and_partition_contracts/authorization_partitions.rs': ['bin:ff'],
 'crates/graphql-orm/tests/complete_group_pages.rs': ['alpha:r1',
                                                      'alpha:r2',
                                                      'beta:r1',
                                                      'tenant-alpha:revision-1'],
 'crates/graphql-orm/tests/contract_gaps.rs': ['create:created-by-transform', 'create:repo-managed'],
 'crates/graphql-orm/tests/fixtures/federation-end-to-end/federation-e2e/tests/catalog_descriptor.rs': ['slug:String'],
 'crates/graphql-orm/tests/read_authority_and_partition_contracts/referenced_field_read_authority.rs': ['deny:l_beta', 'deny:l_gamma'],
 'crates/graphql-orm/tests/fixtures/repository-aggregate-consumer/examples/complete_events.rs': ['verified-tenant-a:public-revision-1'],
 'crates/graphql-orm/tests/fixtures/repository-aggregate-consumer/examples/policy_projections.rs': ['verified-tenant-alpha:public-revision-1'],
 'crates/graphql-orm/tests/generated_error_sanitization.rs': ['graphql-orm-public:INTERNAL_ERROR'],
 'crates/graphql-orm/tests/mssql_owned_connections/mssql_transport.rs': ['127.0.0.1:0'],
 'crates/graphql-orm/tests/portable_group_pages.rs': ['alpha:r2', 'verified-alpha:policy-r1'],
 'crates/graphql-orm/tests/postgres_rls_coverage.rs': ['bin:ab01ff'],
 'crates/graphql-orm/tests/sqlite_query_contracts/query_shape_selection.rs': ['legacy:old'],
 'crates/graphql-orm/tests/row_policy_and_input_transform.rs': ['create:actor-a', 'update:actor-a'],
 'crates/graphql-orm/tests/filter_spatial_and_redaction_contracts/spatial_sqlite.rs': ['row-secret:database-password'],
 'crates/graphql-orm/tests/support/owned_mssql.rs': ['rsa:2048']}
# Fixture descriptor digests and Cargo's dep: feature syntax are also data.
NON_IMAGE_TEST_LITERALS.update(
{'crates/graphql-orm-router-protocol/tests/fixtures/generated_descriptor.json': ['sha256:0e9c92c674f7135bc3b43be7a6fdb0f33e41a5edb10902511ce30fe4443165e9',
                                                                                 'sha256:98375039a27d0e8917f0804234da943b7d6ccba028a84d9aef4080a784b25c0d',
                                                                                 'sha256:9b0ea0e669ba8144b8ef6ce53e795d33164014812d9f655efd2625ddf258fe25'],
 'crates/graphql-orm-router-protocol/tests/fixtures/handwritten_descriptor.json': ['sha256:1831af3828c65f488ac675f7c359572d27862608c7f1d7f4a695b85c43912e5d',
                                                                                   'sha256:31f3b764a0f68aff7097e1ace35f45e2bcf6d676ffb491f0f0c3c6f38f5db1e4',
                                                                                   'sha256:91a597d6cb0309e6f0ba3a34f0542474ab38ad8cfb3538171162afa12304936d'],
 'crates/graphql-orm/tests/fixtures/graphql-features/Cargo.toml': ['dep:agql-auth',
                                                                   'dep:graphql-orm',
                                                                   'dep:graphql-orm-ai',
                                                                   'dep:graphql-orm-ai-tool-profiles',
                                                                   'dep:graphql-orm-router',
                                                                   'dep:tempfile'],
 # Storage keys with the SMB stream separator, refused by key validation.
 'crates/graphql-orm-storage/tests/storage_core/blob.rs': ['a:b', 'dir/file:stream'],
 # A portable-key property regression: `:` is refused on SMB and Windows.
 'crates/graphql-orm-storage/tests/storage_core/key_properties.rs': ['a:b']}
)
TEST_IMAGE = re.compile('(?:(?:[a-z0-9]+(?:[._-][a-z0-9]+)*)(?::[0-9]+)?/)*[a-z0-9]+(?:[._-][a-z0-9]+)*:[A-Za-z0-9_][A-Za-z0-9_.-]*(?:@sha256:[a-f0-9]{64})?')


def test_source_files(root):
    for file in (root / 'crates').rglob('*'):
        if file.suffix in {'.rs', '.sh', '.py', '.toml', '.yaml', '.yml', '.json', '.js', '.ts'} and any(
                part in {'tests', 'support', 'test_support', 'test-support'} for part in file.parts):
            yield file


class Failures:
    def __init__(self):
        self.messages = []

    def __call__(self, path, message):
        self.messages.append(f"{path}: {message}")


def strip_comments(text):
    return "\n".join(line for line in text.splitlines() if not line.lstrip().startswith("#"))


def indent(line):
    return len(line) - len(line.lstrip(" "))


def block(lines, start):
    """Lines of the YAML node that starts at `start`, including that line."""
    base = indent(lines[start])
    end = start + 1
    while end < len(lines):
        line = lines[end]
        if line.strip() and indent(line) <= base:
            break
        end += 1
    return lines[start:end]


def jobs(text):
    """Map each job name to its body text."""
    if "\njobs:\n" not in text:
        return {}
    body = text[text.index("\njobs:\n") + len("\njobs:\n"):]
    matches = list(re.finditer(r"(?m)^  ([A-Za-z0-9_-]+):\n", body))
    return {
        match[1]: body[match.start():matches[i + 1].start() if i + 1 < len(matches) else len(body)]
        for i, match in enumerate(matches)
    }


def steps(job_text):
    """Each step of a job (or composite action) as text."""
    lines = job_text.splitlines()
    found = []
    for i, line in enumerate(lines):
        if line.strip() == "steps:":
            step_indent = None
            for j in range(i + 1, len(lines)):
                current = lines[j]
                if not current.strip():
                    continue
                if indent(current) <= indent(line):
                    break
                if current.lstrip().startswith("- ") and (step_indent is None or indent(current) == step_indent):
                    step_indent = indent(current)
                    found.append("\n".join(block(lines, j)))
    return found


def step_field(step, name):
    match = re.search(rf"(?m)^\s*(?:- )?{re.escape(name)}:[ \t]*(.*)$", step)
    return match[1].strip() if match else None


def uses_lines(text):
    return re.findall(r"(?m)^\s*(?:- )?uses:[ \t]*(\S+)[ \t]*(.*)$", text)


def run_scripts(job_text):
    """The shell text of every `run:` step, in single-line or block form."""
    scripts = []
    for step in steps(job_text):
        lines = step.splitlines()
        for i, line in enumerate(lines):
            match = re.match(r"^(\s*)(?:- )?run:[ \t]*(.*)$", line)
            if not match:
                continue
            value = match[2].strip()
            if value[:1] in {"|", ">"}:
                body = []
                for following in lines[i + 1:]:
                    if following.strip() and indent(following) <= indent(line):
                        break
                    body.append(following)
                scripts.append("\n".join(body))
            else:
                scripts.append(value)
    return scripts


def permissions(job_text):
    """The job's explicit permission map, or None when it inherits."""
    lines = job_text.splitlines()
    for i, line in enumerate(lines):
        if indent(line) == 4 and line.strip().startswith("permissions:"):
            value = line.split(":", 1)[1].strip()
            if value:
                return {"*": value}
            result = {}
            for entry in block(lines, i)[1:]:
                if entry.strip() and not entry.strip().startswith("#"):
                    key, _, scope = entry.strip().partition(":")
                    result[key.strip()] = scope.strip()
            return result
    return None


def workflow_permissions(text):
    match = re.search(r"(?m)^permissions:[ \t]*(.*)\n((?:  .*\n)*)", text)
    if not match:
        return None
    if match[1].strip():
        return {"*": match[1].strip()}
    return {
        key.strip(): value.strip()
        for key, _, value in (line.strip().partition(":") for line in match[2].splitlines())
        if key.strip() and not key.strip().startswith("#")
    }


def writes(scopes):
    return bool(scopes) and any(value in {"write", "write-all"} for value in scopes.values())


def needs(job_text):
    inline = re.search(r"(?m)^    needs:[ \t]*(\S.*)$", job_text)
    if inline:
        value = inline[1].strip()
        if value.startswith("["):
            return [item.strip() for item in value.strip("[]").split(",") if item.strip()]
        return [value]
    listed = re.search(r"(?m)^    needs:\n((?:      - .*\n)+)", job_text)
    return [line.strip()[2:].strip() for line in listed[1].splitlines()] if listed else []


def called_workflow(job_text):
    """The reusable workflow a job calls, or None when it has its own steps."""
    match = re.search(r"(?m)^    uses:[ \t]*(\S+)", job_text)
    return match[1] if match else None


def effective_job(root, job_text):
    """The job as it runs: a call is replaced by the called jobs' bodies, with
    the caller's inputs substituted and the steps its inputs switch off removed.

    Returns None when the called workflow cannot be read.
    """
    target = called_workflow(job_text)
    if target is None:
        return job_text
    if not LOCAL_WORKFLOW.fullmatch(target) or not (root / target).is_file():
        return None
    lines = job_text.splitlines()
    given = next((block(lines, i)[1:] for i, line in enumerate(lines) if line == "    with:"), [])
    values = {key.strip(): value.strip() for key, _, value in (line.partition(":") for line in given)}
    called = "".join(body.split("\n", 1)[1] for body in jobs((root / target).read_text()).values())
    for step in steps(called):
        if step_field(step, "if") != "inputs.ci":
            continue
        kept = step.replace("- if: inputs.ci\n        ", "- ", 1) + "\n" if values.get("ci") == "true" else ""
        called = called.replace(step + "\n", kept, 1)
    called = re.sub(r"\$\{\{ inputs\.ci && '([^']*)' \|\| '([^']*)' \}\}",
                    lambda m: m[1] if values.get("ci") == "true" else m[2], called)
    called = re.sub(r"\$\{\{ inputs\.ref \}\}", lambda _: values.get("ref", ""), called)
    header = "".join(line + "\n" for line in lines if re.match(r"(  \S|    (if|name|needs):|      - )", line))
    return header + called


def check_action_pins(path, text, fail):
    for target, comment in uses_lines(text):
        if target.startswith("./"):
            continue
        if target.startswith("docker://"):
            if not IMAGE_DIGEST.search(target):
                fail(path, f"container action is not pinned by digest: {target}")
            continue
        if not PINNED_ACTION.fullmatch(target):
            fail(path, f"action is not pinned to a full commit SHA: {target}")
        elif not re.fullmatch(r"# \S.*", comment.strip()):
            fail(path, f"pinned action has no version comment: {target}")


def check_toolchains(path, text, fail):
    for job_name, job_text in (jobs(text) or {"(action)": text}).items():
        matrix = re.search(r"(?m)^        toolchain:[ \t]*\[(.*)\]", job_text)
        matrix_values = [value.strip().strip("'\"") for value in matrix[1].split(",")] if matrix else []
        for step in steps(job_text):
            target = (step_field(step, "uses") or "").split("#", 1)[0].strip()
            if not target.startswith("dtolnay/rust-toolchain@"):
                continue
            ref = target.split("@", 1)[1]
            toolchain = step_field(step, "toolchain")
            if toolchain is None:
                if ref not in REVIEWED_TOOLCHAIN_REFS:
                    fail(path, f"{job_name}: rust-toolchain ref {ref} selects no reviewed toolchain")
            elif toolchain == MATRIX_TOOLCHAIN:
                if not matrix_values or not all(NUMERIC_TOOLCHAIN.fullmatch(v) for v in matrix_values):
                    fail(path, f"{job_name}: matrix toolchain values are not numeric releases")
            elif not NUMERIC_TOOLCHAIN.fullmatch(toolchain.strip("'\"")):
                fail(path, f"{job_name}: rust-toolchain selects floating toolchain {toolchain}")


def check_publishers(path, text, fail):
    top = workflow_permissions(text)
    if top is None or writes(top):
        fail(path, "workflow-level permissions must be explicit and read-only")
    for step in steps(text):
        if "uses: actions/checkout@" in step and "persist-credentials: false" not in step:
            fail(path, "checkout must disable persisted credentials")
    all_jobs = jobs(text)
    for name, job_text in all_jobs.items():
        # GitHub allows no timeout on a calling job; the called job has its own.
        if not called_workflow(job_text) and not re.search(r"(?m)^    timeout-minutes: [1-9][0-9]*$", job_text):
            fail(path, f"{name}: job must have a positive timeout")
        if not writes(permissions(job_text)):
            continue
        code = strip_comments(job_text)
        if 'test "${package_tags}" = "${expected_tags}"' not in code:
            fail(path, "publisher must bind tags to workspace manifests")
        for target, _ in uses_lines(code):
            action = target.split("@", 1)[0]
            if action not in PUBLISHER_ACTIONS:
                fail(path, f"{name}: job with write permissions uses {target}")
        for script in run_scripts(code):
            tool = BUILD_TOOLS.search(script)
            if tool:
                fail(path, f"{name}: job with write permissions runs {tool[1]}")
            if REPOSITORY_SCRIPT.search(script):
                fail(path, f"{name}: job with write permissions runs a repository script")
        # A build job uploads the bundle and reports its identity as outputs.
        builders = [job for job in needs(job_text)
                    if job in all_jobs and f"needs.{job}.outputs." in code
                    and re.search(r"(?m)^    outputs:\n", all_jobs[job])
                    and "actions/upload-artifact@" in all_jobs[job]]
        if not builders:
            fail(path, f"{name}: job with write permissions consumes no digest from a build job")
        for builder in builders:
            if writes(permissions(all_jobs[builder])):
                fail(path, f"{name}: build job {builder} holds write permissions")
        if "sha256sum --check --strict" not in code:
            fail(path, f"{name}: job with write permissions does not verify asset checksums")


def check_workflow_calls(root, path, text, fail):
    for name, job_text in jobs(text).items():
        code = strip_comments(job_text)
        target = called_workflow(code)
        if target is None:
            continue
        if not LOCAL_WORKFLOW.fullmatch(target):
            fail(path, f"{name}: calls a workflow outside this repository: {target}")
        elif not (root / target).is_file():
            fail(path, f"{name}: calls a missing workflow: {target}")
        elif not is_shared_lane((root / target).read_text()):
            fail(path, f"{name}: calls a workflow without a workflow_call trigger: {target}")
        scopes = permissions(code)
        if scopes is None or any(value not in {"read", "none"} for value in scopes.values()):
            fail(path, f"{name}: calling job must pass an explicit read-only token")
        if re.search(r"(?m)^    secrets:", code):
            fail(path, f"{name}: calling job must not pass secrets")
        if path.endswith("/release.yml") and "\n      ref: ${{ inputs.target_ref }}" not in code:
            fail(path, f"{name}: release lane does not pass the release commit")


def is_shared_lane(text):
    return bool(re.search(r"(?m)^[^#\n]*\bworkflow_call\b", text))


def check_shared_lane(path, text, fail):
    """Rules for a reusable workflow, whose result its callers trust."""
    code = strip_comments(text) + "\n"
    triggers = re.search(r"(?m)^on:[ \t]*\n((?:  .*\n|[ \t]*\n)+)", code)
    if not triggers or re.findall(r"(?m)^  (\S+?):", triggers[1]) != ["workflow_call"]:
        fail(path, "shared lane must have workflow_call as its only trigger")
    elif re.search(r"(?m)^    secrets:", triggers[1]):
        fail(path, "shared lane must not declare secrets")
    if "continue-on-error" in code:
        fail(path, "shared lane must not tolerate a failed step")
    for name, job_text in jobs(code).items():
        if called_workflow(job_text):
            fail(path, f"{name}: shared lane must not call another workflow")
        if writes(permissions(job_text)):
            fail(path, f"{name}: shared lane must not hold write permissions")
        # A lane that can skip itself could report success without verifying.
        if re.search(r"(?m)^    if:", job_text):
            fail(path, f"{name}: shared lane job must not be conditional")
        for step in steps(job_text):
            target = step_field(step, "uses") or ""
            if target.startswith("actions/checkout@") and step_field(step, "ref") != "${{ inputs.ref }}":
                fail(path, f"{name}: shared lane must check out the commit it is given")
            condition = step_field(step, "if")
            if condition and not (condition == "inputs.ci" and target == CI_ONLY_STEP
                                  or condition == "always()" and target.startswith("actions/upload-artifact@")):
                fail(path, f"{name}: shared lane step may be skipped: if: {condition}")


def check_release_validation(root, fail):
    path = ".github/workflows/release.yml"
    workflow = jobs((root / path).read_text())
    if "validate" not in workflow:
        fail(path, "full release validation job is missing")
        return
    lanes = needs(workflow["validate"])
    for command in RELEASE_MIRRORED_COMMANDS:
        if not any(command in strip_comments(effective_job(root, workflow.get(lane, "")) or "") for lane in lanes):
            fail(path, f"full release validation does not run {command}")
    script_path = "scripts/check-schema-export.sh"
    script = (root / script_path).read_text()
    for command in SCHEMA_EXPORT_MACROS_TESTS:
        if command not in script:
            fail(script_path, f"missing locked macros test: {command.strip()}")


def compose_files(root):
    for pattern in ["compose.y*ml", "compose.*.y*ml", "docker-compose*.y*ml"]:
        yield from sorted(root.glob(pattern))


def check_compose(root, fail):
    for file in compose_files(root):
        path = file.relative_to(root).as_posix()
        text = strip_comments(file.read_text())
        for image in re.findall(r"(?m)^\s+image:[ \t]*(\S+)", text):
            if not IMAGE_DIGEST.search(image.strip("'\"")):
                fail(path, f"image is not pinned by digest: {image}")
        lines = text.splitlines()
        for i, line in enumerate(lines):
            if line.strip() != "ports:":
                continue
            for entry in block(lines, i)[1:]:
                entry = entry.strip()
                if not entry.startswith("- "):
                    continue
                mapping = entry[2:].strip().strip("'\"")
                if not mapping.startswith("127.0.0.1:"):
                    fail(path, f"port is not bound to IPv4 loopback: {mapping}")
        for key, value in re.findall(r"(?m)^\s+([A-Z_]*PASSWORD[A-Z_]*):[ \t]*(.+)$", text):
            value = value.strip().strip("'\"")
            if not re.fullmatch(r"\$\{[A-Z0-9_]+:\?[^}]+\}", value):
                fail(path, f"{key} must come from a required environment variable")


def check_image_defaults(root, fail):
    for path, pattern in IMAGE_DEFAULTS.items():
        match = pattern.search((root / path).read_text())
        if not match:
            fail(path, "default test image declaration is missing")
        elif not IMAGE_DIGEST.search(match[1]):
            fail(path, f"default test image is not pinned by digest: {match[1]}")


def argument_tokens(text):
    """Split a literal Rust/Python argument array, preserving dynamic positions."""
    parts, start, depth, quoted, escaped = [], 0, 0, None, False
    for i, char in enumerate(text):
        if quoted:
            if escaped:
                escaped = False
            elif char == '\\':
                escaped = True
            elif char == quoted:
                quoted = None
        elif char in {'"', "'"}:
            quoted = char
        elif char in '([{':
            depth += 1
        elif char in ')]}':
            depth -= 1
        elif char == ',' and depth == 0:
            parts.append(text[start:i].strip())
            start = i + 1
    parts.append(text[start:].strip())
    return [re.fullmatch(r'''(?:r#*)?(["'])([^"'\n]+)\1#*''', part)[2]
            if re.fullmatch(r'''(?:r#*)?(["'])([^"'\n]+)\1#*''', part) else None
            for part in parts if part]


def literal_run_images(text):
    # Options with a separate value must not be mistaken for image names.
    value_options = {'--name', '--env', '-e', '--publish', '-p', '--volume', '-v',
                     '--label', '-l', '--network', '--user', '-u', '--workdir', '-w',
                     '--hostname', '-h', '--entrypoint', '--add-host', '--memory', '--memory-swap', '-m',
                     '--cpus', '--pull', '--health-cmd', '--health-interval',
                     '--health-timeout', '--health-retries', '--platform', '--shm-size'}
    calls = []
    for command in re.finditer(r'Command::new\(\s*"(?:docker|podman)"\s*\)(.*?);', text, re.S):
        body = command[1]
        array = re.search(r'\.args\(\s*&?\[(.*?)\]\s*\)', body, re.S)
        if array:
            calls.append(argument_tokens(array[1]))
        else:
            # Literal arg chains; dynamic positions remain None.
            args = re.findall(r'\.arg\((.*?)\)(?=\s*\.|\s*$)', body, re.S)
            calls.append([argument_tokens(value)[0] if argument_tokens(value) else None for value in args])
    for array in re.finditer(r'''\[\s*(["'])(?:docker|podman)\1\s*,(.*?)\]''', text, re.S):
        calls.append(argument_tokens(array[2]))
    for args in calls:
        if not args or args[0] != 'run':
            continue
        i = 1
        while i < len(args):
            value = args[i]
            if value is None:
                break  # Dynamic image: outside this literal-only check.
            if value in value_options:
                i += 2
            elif value == '--':
                if i + 1 < len(args) and args[i + 1] is not None:
                    yield args[i + 1]
                break
            elif value.startswith('-'):
                i += 1
            else:
                yield value
                break


def check_owned_postgres(root, fail):
    action = './.github/actions/owned-postgres-complete'
    for workflow, job in [('ci.yml', 'owned-postgres-complete'),
                          ('owned-postgres-manual.yml', 'qualify-postgres'),
                          ('release.yml', 'owned-postgres-complete')]:
        path = '.github/workflows/' + workflow
        body = jobs((root / path).read_text()).get(job, '')
        targets = [target for target, _ in uses_lines(body)]
        if (len(targets) != 2 or not targets[0].startswith('actions/checkout@')
                or targets[-1] != action or run_scripts(body)
                or '    timeout-minutes: 120\n' not in body
                or permissions(body) != {'contents': 'read'}):
            fail(path, 'owned PostgreSQL caller must use the shared action with the bounded read-only job')
    ci = (root / '.github/workflows/ci.yml').read_text()
    if 'workflow_dispatch' in ci:
        fail('.github/workflows/ci.yml', 'manual PostgreSQL dispatch must be separate from CI')
    manual = (root / '.github/workflows/owned-postgres-manual.yml').read_text()
    if ('on:\n  workflow_dispatch:\n' not in manual or '  push:' in manual
            or '  pull_request:' in manual or 'group: owned-postgres-manual-' not in manual):
        fail('.github/workflows/owned-postgres-manual.yml', 'manual PostgreSQL trigger/concurrency is not isolated')
    shared = (root / '.github/actions/owned-postgres-complete/action.yml').read_text()
    for command in ['scripts/run-owned-database-lanes.sh postgres\n',
                    'scripts/run-owned-database-lanes.sh postgres-legacy\n']:
        if command not in shared:
            fail(action, 'shared action is missing an owned PostgreSQL family')


def test_image_literals(file, text):
    # Cargo's explicit optional dependency feature syntax resembles an
    # image tag. Limit the exception to the manifest's [features] table.
    features = (
        re.search(r"(?ms)^[ \t]*\[features\][ \t]*(?:#[^\n]*)?\n(.*?)(?=^[ \t]*\[|\Z)", text)
        if file.name == "Cargo.toml" else None
    )
    for match in re.finditer(r"""["']([^"'\n]+)["']""", text):
        literal = match[1]
        if (features and features.start(1) <= match.start() < features.end(1)
                and re.fullmatch(r"dep:[A-Za-z0-9_-]+", literal)):
            continue
        yield literal


def check(root):
    fail = Failures()
    files = sorted((root / ".github/workflows").glob("*.y*ml"))
    files += sorted((root / ".github/actions").glob("**/action.y*ml"))
    for file in files:
        path = file.relative_to(root).as_posix()
        text = file.read_text()
        check_action_pins(path, text, fail)
        check_toolchains(path, text, fail)
        if "/workflows/" in f"/{path}":
            check_publishers(path, text, fail)
            check_workflow_calls(root, path, text, fail)
            if is_shared_lane(text):
                check_shared_lane(path, text, fail)
            for image in re.findall(r"(?m)^\s+(?:image|container):[ \t]*(\S+)$", strip_comments(text)):
                if not IMAGE_DIGEST.search(image.strip("'\"")):
                    fail(path, f"job container image is not pinned by digest: {image}")
    for file in test_source_files(root):
        path = file.relative_to(root).as_posix()
        text = file.read_text()
        for image in literal_run_images(text):
            if not IMAGE_DIGEST.search(image) and not re.fullmatch(r'sha256:[0-9a-f]{64}', image):
                fail(path, f"container run image is not pinned by digest: {image}")
        for literal in test_image_literals(file, text):
            if (TEST_IMAGE.fullmatch(literal) and not IMAGE_DIGEST.search(literal)
                    and literal not in NON_IMAGE_TEST_LITERALS.get(path, [])):
                fail(path, f"Rust test image is not pinned by digest: {literal}")
    check_owned_postgres(root, fail)
    check_release_validation(root, fail)
    for dockerfile in (root / "crates").rglob("*"):
        if not dockerfile.is_file() or not (dockerfile.name == 'Dockerfile'
                or dockerfile.name.endswith('.Dockerfile') or dockerfile.name.startswith('Dockerfile.')):
            continue
        for image in re.findall(r"(?mi)^FROM (?:--platform=\S+ )?([^\s]+)", dockerfile.read_text()):
            if image != "scratch" and not IMAGE_DIGEST.search(image):
                fail(dockerfile.relative_to(root), f"Dockerfile image is not pinned by digest: {image}")
    check_compose(root, fail)
    check_image_defaults(root, fail)
    return fail.messages, len(files)


def main():
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--root", type=Path, default=Path(__file__).resolve().parents[1],
                        help="checkout to inspect (default: this repository)")
    args = parser.parse_args()
    messages, count = check(args.root.resolve())
    if messages:
        for message in messages:
            print(f"workflow-supply-chain: {message}", file=sys.stderr)
        sys.exit(1)
    print(f"Workflow supply chain: {count} workflow/action files pinned; publishers run no builds; "
          "release validation mirrors CI schema export; shared lanes are read-only; test images digest-pinned.")


if __name__ == "__main__":
    main()
