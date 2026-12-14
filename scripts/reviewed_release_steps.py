"""The reviewed steps of the release guard, validators, bundle jobs and publishers.

`check-workflow-supply-chain.py` compares `release.yml` with these literals, so a
change to a step that approves, validates, bundles or verifies a release needs the
same change here. The comparison ignores action versions, which their own rule
pins, and YAML comments, but not comments inside a script.
"""

# Shared by the guard, bundle and publisher jobs.
GIT_AUTH = r'''  - id: git-auth
    name: Prepare masked Git authentication
    env:
      GH_TOKEN: ${{ github.token }}
    run: |
      set -euo pipefail
      encoded=$(printf 'x-access-token:%s' "$GH_TOKEN" | base64 -w0)
      echo "::add-mask::${encoded}"
      header="AUTHORIZATION: basic ${encoded}"
      echo "::add-mask::${header}"
      printf 'header=%s\n' "${header}" >> "${GITHUB_OUTPUT}"
'''

# Shared by the bundle and publisher jobs.
RESTORE_TAG_VISIBILITY = r'''  - name: Restore release tag visibility
    env:
      GIT_CONFIG_COUNT: "1"
      GIT_CONFIG_KEY_0: http.https://github.com/.extraheader
      GIT_CONFIG_VALUE_0: ${{ steps.git-auth.outputs.header }}
      TARGET_REF: ${{ inputs.target_ref }}
    run: |
      set -euo pipefail
      # The release identity proof - current main, unused workspace tag,
      # router approval - runs once in the guard job before any validation
      # lane, exactly as it did before validation was split. This job only
      # re-establishes the tag data that the manifest generator and the tag
      # step read, and confirms this runner checked out the validated
      # commit.
      git fetch origin main --tags --force
      test "$(git rev-parse HEAD)" = "${TARGET_REF}"
'''

# Every guard step after the checkout.
GUARD_STEPS = GIT_AUTH + r'''  - uses: dtolnay/rust-toolchain
  - name: Prove the selected source is current main
    env:
      GIT_CONFIG_COUNT: "1"
      GIT_CONFIG_KEY_0: http.https://github.com/.extraheader
      GIT_CONFIG_VALUE_0: ${{ steps.git-auth.outputs.header }}
      VALIDATION_PROFILE: ${{ inputs.validation_profile }}
      RELEASE_APPROVAL: ${{ inputs.release_approval_reference }}
      TARGET_REF: ${{ inputs.target_ref }}
      RELEASE_ID: ${{ inputs.release_id }}
      INCLUDE_ROUTER: ${{ inputs.include_router_artifact }}
      ROUTER_APPROVAL: ${{ inputs.router_distribution_approval }}
      GH_TOKEN: ${{ github.token }}
    run: |
      set -euo pipefail
      # An environment name alone does not enforce human approval.
      protection=$(gh api "repos/$GITHUB_REPOSITORY/environments/release" \
        --jq '.protection_rules | any(.type == "required_reviewers" and any(.reviewers[]; .type == "User" and .reviewer.login == "Dastari"))')
      test "$protection" = true
      [[ "${RELEASE_ID}" =~ ^workspace-[0-9]{4}\.[0-9]{2}\.[0-9]{2}\.[0-9]+$ ]]
      test "${GITHUB_REF}" = refs/heads/main
      test "${GITHUB_SHA}" = "${TARGET_REF}"
      git fetch origin main --tags --force
      test "$(git rev-parse HEAD)" = "${TARGET_REF}"
      test "$(git rev-parse HEAD)" = "$(git rev-parse origin/main)"
      if git show-ref --verify --quiet "refs/tags/${RELEASE_ID}"; then
        echo "release tag already exists: ${RELEASE_ID}" >&2
        exit 1
      fi
      if [[ "${INCLUDE_ROUTER}" == "true" ]]; then
        python3 scripts/check-release-approval.py "${ROUTER_APPROVAL}"
        env -u GIT_CONFIG_COUNT -u GIT_CONFIG_KEY_0 -u GIT_CONFIG_VALUE_0 -u GH_TOKEN \
          python3 scripts/generate-router-notices.py --check
      fi
      case "${VALIDATION_PROFILE}" in
        full) ;;
        replay-scoped-positive-v1)
          test "${INCLUDE_ROUTER}" = false
          python3 scripts/check-release-approval.py "${RELEASE_APPROVAL}"
          python3 scripts/replay_release.py reuse --ref "${TARGET_REF}" \
            --output "${RUNNER_TEMP}/scoped-admission.json"
          ;;
        *) echo "unsupported release validation profile" >&2; exit 1 ;;
      esac
'''

# Every publisher step from the checkout up to the tags. BUILDER is the bundle job
# and BUNDLE_PATH the directory it uploaded.
PUBLISHER_STEPS = GIT_AUTH + RESTORE_TAG_VISIBILITY + r'''  - name: Verify the bundle artifact identity
    env:
      GH_TOKEN: ${{ github.token }}
      RELEASE_ID: ${{ inputs.release_id }}
      ARTIFACT_ID: ${{ needs.BUILDER.outputs.artifact-id }}
      ARTIFACT_DIGEST: ${{ needs.BUILDER.outputs.artifact-digest }}
    run: |
      set -euo pipefail
      # The expected identity comes from the read-only build job's outputs.
      [[ "${ARTIFACT_ID}" =~ ^[0-9]+$ ]]
      [[ "${ARTIFACT_DIGEST#sha256:}" =~ ^[0-9a-f]{64}$ ]]
      artifact=$(gh api "repos/${GITHUB_REPOSITORY}/actions/artifacts/${ARTIFACT_ID}")
      test "$(jq -r .name <<<"${artifact}")" = "${RELEASE_ID}"
      test "$(jq -r .workflow_run.id <<<"${artifact}")" = "${GITHUB_RUN_ID}"
      test "$(jq -r .expired <<<"${artifact}")" = false
      digest=$(jq -r .digest <<<"${artifact}")
      test "${digest#sha256:}" = "${ARTIFACT_DIGEST#sha256:}"
  - uses: actions/download-artifact
    with:
      artifact-ids: ${{ needs.BUILDER.outputs.artifact-id }}
      merge-multiple: true
      path: BUNDLE_PATH
  - name: Verify every bundle file against the build job's checksum digest
    env:
      BUNDLE_DIR: BUNDLE_PATH
      EXPECTED_CHECKSUMS_SHA256: ${{ needs.BUILDER.outputs.checksums-sha256 }}
    run: |
      set -euo pipefail
      # The download action only warns on an archive digest mismatch, so
      # every file is checked here against the checksum list whose own
      # digest the read-only build job reported.
      [[ "${EXPECTED_CHECKSUMS_SHA256}" =~ ^[0-9a-f]{64}$ ]]
      cd "${BUNDLE_DIR}"
      test "$(sha256sum SHA256SUMS | cut -d' ' -f1)" = "${EXPECTED_CHECKSUMS_SHA256}"
      sha256sum --check --strict SHA256SUMS
      # Exactly the checksummed regular files: nothing added, nothing nested.
      test -z "$(find . -mindepth 1 ! -type f -print -quit)"
      listed=$(sed -E 's/^[0-9a-f]{64}  //' SHA256SUMS | LC_ALL=C sort)
      present=$(find . -mindepth 1 -type f ! -name SHA256SUMS -printf '%P\n' | LC_ALL=C sort)
      test -n "${listed}"
      test "${listed}" = "${present}"
  - name: Attest release assets
    uses: actions/attest-build-provenance
    with:
      subject-path: BUNDLE_PATH/*
'''

# The steps that follow. check-replay-release-positive.py compares those of `release`
# with the qualified release. check-workflow-supply-chain.py requires those of
# `release-scoped` to equal them, apart from the directory.
PUBLISHER_FINAL_STEPS = ["Create annotated release tags", "Publish immutable workspace release"]

# Every step of `release-bundle` after the checkout.
RELEASE_BUNDLE_STEPS = GIT_AUTH + RESTORE_TAG_VISIBILITY + r'''  - name: Reclaim runner disk
    if: inputs.include_router_artifact
    uses: ./.github/actions/reclaim-runner-disk
  - uses: dtolnay/rust-toolchain
  - name: Generate deterministic release bundle
    env:
      RELEASE_ID: ${{ inputs.release_id }}
    run: |
      mkdir -p release-dist
      python3 scripts/generate-release-manifest.py \
        --release-id "${RELEASE_ID}" \
        --ref HEAD \
        --check-clean \
        --verify-tags \
        --output "release-dist/${RELEASE_ID}.json" \
        --notes-output "release-dist/${RELEASE_ID}.md"
  - name: Build approved router artifact
    if: inputs.include_router_artifact
    env:
      RELEASE_ID: ${{ inputs.release_id }}
      ROUTER_APPROVAL: ${{ inputs.router_distribution_approval }}
    run: |
      set -euo pipefail
      test "$(rustc -vV | sed -n 's/^host: //p')" = "x86_64-unknown-linux-gnu"
      SOURCE_DATE_EPOCH=$(git show -s --format=%ct HEAD)
      export SOURCE_DATE_EPOCH
      python3 scripts/install-reviewed-cargo-tool.py cargo-cyclonedx
      cargo build -p graphql-orm-router --release --features auth-agql --locked
      cargo cyclonedx \
        --manifest-path crates/graphql-orm-router/Cargo.toml \
        --format json \
        --spec-version 1.5 \
        --features auth-agql \
        --target x86_64-unknown-linux-gnu
      install -m 0755 target/release/graphql-orm-router release-dist/graphql-orm-router
      python3 scripts/check-router-binary.py release-dist/graphql-orm-router
      cp crates/graphql-orm-router/graphql-orm-router.cdx.json \
        release-dist/graphql-orm-router.cdx.json
      cargo metadata --format-version 1 --locked \
        --filter-platform x86_64-unknown-linux-gnu \
        --features graphql-orm-router/auth-agql > release-dist/router-metadata.json
      python3 scripts/generate-router-notices.py \
        --metadata release-dist/router-metadata.json \
        --sbom release-dist/graphql-orm-router.cdx.json \
        --output release-dist/router-notices \
        --rust-sysroot "$(rustc --print sysroot)"
      rm release-dist/router-metadata.json
      cp LICENSE release-dist/LICENSE
      printf '%s\n' "${ROUTER_APPROVAL}" > release-dist/router-distribution-approval.txt
      tar -C release-dist --sort=name --mtime="@${SOURCE_DATE_EPOCH}" \
        --owner=0 --group=0 --numeric-owner \
        -czf "release-dist/${RELEASE_ID}-graphql-orm-router-x86_64-unknown-linux-gnu.tar.gz" \
        graphql-orm-router graphql-orm-router.cdx.json LICENSE \
        router-distribution-approval.txt router-notices
      rm -r -- release-dist/router-notices
      rm release-dist/graphql-orm-router release-dist/graphql-orm-router.cdx.json \
        release-dist/LICENSE release-dist/router-distribution-approval.txt
  - name: Create checksums
    run: |
      cd release-dist
      sha256sum -- * > SHA256SUMS
  - id: checksums
    name: Record the checksum list digest for the publisher
    env:
      BUNDLE_DIR: release-dist
    run: printf 'sha256=%s\n' "$(sha256sum "${BUNDLE_DIR}/SHA256SUMS" | cut -d' ' -f1)" >> "${GITHUB_OUTPUT}"
  - id: bundle
    uses: actions/upload-artifact
    with:
      name: ${{ inputs.release_id }}
      path: release-dist/
      if-no-files-found: error
      retention-days: 30
'''

# Every step of `release-scoped-bundle` after the checkout.
SCOPED_BUNDLE_STEPS = GIT_AUTH + RESTORE_TAG_VISIBILITY + r'''  - uses: dtolnay/rust-toolchain
  - uses: actions/download-artifact
    with:
      pattern: replay-scoped-*
      path: target/scoped-results
  - name: Retain verified scoped evidence and original qualification archives
    env:
      RELEASE_ID: ${{ inputs.release_id }}
      RELEASE_APPROVAL: ${{ inputs.release_approval_reference }}
    run: |
      python3 scripts/replay_release.py bundle --results target/scoped-results \
        --release-id "${RELEASE_ID}" --approval-reference "${RELEASE_APPROVAL}" \
        --output "target/scoped-dist/${RELEASE_ID}-verification.json"
  - name: Generate deterministic release bundle
    env:
      RELEASE_ID: ${{ inputs.release_id }}
    run: |
      mkdir -p target/scoped-dist
      python3 scripts/generate-release-manifest.py \
        --release-id "${RELEASE_ID}" \
        --ref HEAD \
        --check-clean \
        --verification-evidence "target/scoped-dist/${RELEASE_ID}-verification.json" \
        --verify-tags \
        --output "target/scoped-dist/${RELEASE_ID}.json" \
        --notes-output "target/scoped-dist/${RELEASE_ID}.md"
  - name: Create checksums
    run: |
      cd target/scoped-dist
      sha256sum -- * > SHA256SUMS
  - id: checksums
    name: Record the checksum list digest for the publisher
    env:
      BUNDLE_DIR: target/scoped-dist
    run: printf 'sha256=%s\n' "$(sha256sum "${BUNDLE_DIR}/SHA256SUMS" | cut -d' ' -f1)" >> "${GITHUB_OUTPUT}"
  - id: bundle
    uses: actions/upload-artifact
    with:
      name: ${{ inputs.release_id }}
      path: target/scoped-dist/
      if-no-files-found: error
      retention-days: 30
'''

# Every step of `replay-scoped-validate` after the checkout.
SCOPED_VALIDATE_STEPS = r'''  - name: Require all selected scoped jobs to have succeeded
    env:
      LANE_RESULTS: ${{ toJSON(needs) }}
    run: |
      python3 - <<'PYTHON'
      import json, os
      lanes = json.loads(os.environ['LANE_RESULTS'])
      expected = {'guard', 'replay-scoped-integrity', 'replay-scoped-positive'}
      if set(lanes) != expected or any(lane['result'] != 'success' for lane in lanes.values()):
          raise SystemExit('mandatory scoped release gate did not succeed')
      print('Every mandatory scoped gate succeeded; excluded full-profile gates remain unexecuted.')
      PYTHON
  - uses: actions/download-artifact
    with:
      pattern: replay-scoped-*
      path: target/scoped-results
  - name: Verify complete source-bound records, counts and checksums
    env:
      RELEASE_ID: ${{ inputs.release_id }}
      RELEASE_APPROVAL: ${{ inputs.release_approval_reference }}
    run: |
      python3 scripts/replay_release.py bundle --results target/scoped-results \
        --release-id "${RELEASE_ID}" --approval-reference "${RELEASE_APPROVAL}" \
        --output "target/validated/${RELEASE_ID}-verification.json"
'''
