//! Composite host implementing all five Phase 1 AI harness control-plane
//! traits from `graphql-orm-ai`.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use agql_auth::AuthPrincipal;
use async_trait::async_trait;
use graphql_orm_ai::{
    AiError, AiHarnessAccountService, AiHarnessAccountStatusView, AiHarnessAuthCallbackSubmission,
    AiHarnessAuthCredentialEntry, AiHarnessAuthFlowState, AiHarnessAuthFlowStatus,
    AiHarnessControlPlaneAccessPolicy, AiHarnessControlPlaneAction, AiHarnessDiscoveryService,
    AiHarnessDriverKind, AiHarnessInstallOrigin, AiHarnessInstanceId,
    AiHarnessInstanceLockRegistry, AiHarnessMaintenanceService, AiHarnessModelCatalogEntry,
    AiHarnessModelCatalogService, AiHarnessQuotaService, AiHarnessQuotaSnapshot,
    AiHarnessQuotaUpdate, AiHarnessReadiness, AiHarnessUpdateAdvisory, AiHarnessUpdateOutcome,
    AiHarnessUsageAccess, AiInstalledHarnessView, AiQuotaUnavailableReason, AiScope,
    DenyAllAiHarnessControlPlaneAccessPolicy, MAX_AI_HARNESS_INSTANCES, apply_quota_update,
    authorize_harness_control_plane_action, resolve_quota_after_probe,
};
use tokio::sync::RwLock;
use uuid::Uuid;

use crate::config::{AiHarnessCommandLimits, AiHarnessInstanceConfig};
use crate::driver::{DriverAccountProbe, LocalHarnessDriver, LocalHarnessDriverRegistry};
use crate::drivers::{now_unix_secs, updater_env};
use crate::process::{
    AiHarnessCommandRequest, AiHarnessCommandRunner, TokioHarnessCommandRunner,
    sha256_file_bounded, verify_executable_on_disk,
};

struct InstanceRuntimeState {
    config: AiHarnessInstanceConfig,
    usage_access: AiHarnessUsageAccess,
    cached_quota: Option<AiHarnessQuotaSnapshot>,
    auth_flow: AiHarnessAuthFlowState,
}

/// Builder for [`LocalHarnessControlPlaneHost`].
///
/// Defaults to [`DenyAllAiHarnessControlPlaneAccessPolicy`] (fail-closed),
/// [`LocalHarnessDriverRegistry::with_builtin_drivers`],
/// [`TokioHarnessCommandRunner`], and [`AiHarnessCommandLimits::default`].
pub struct LocalHarnessControlPlaneHostBuilder {
    policy: Arc<dyn AiHarnessControlPlaneAccessPolicy>,
    registry: LocalHarnessDriverRegistry,
    runner: Arc<dyn AiHarnessCommandRunner>,
    limits: AiHarnessCommandLimits,
    instances: Vec<AiHarnessInstanceConfig>,
}

impl Default for LocalHarnessControlPlaneHostBuilder {
    fn default() -> Self {
        Self::new()
    }
}

impl LocalHarnessControlPlaneHostBuilder {
    /// Creates a new fail-closed host builder with all built-in drivers.
    pub fn new() -> Self {
        Self {
            policy: Arc::new(DenyAllAiHarnessControlPlaneAccessPolicy),
            registry: LocalHarnessDriverRegistry::with_builtin_drivers(),
            runner: Arc::new(TokioHarnessCommandRunner),
            limits: AiHarnessCommandLimits::default(),
            instances: Vec::new(),
        }
    }

    /// Sets the host-owned [`AiHarnessControlPlaneAccessPolicy`].
    pub fn with_access_policy(
        mut self,
        policy: Arc<dyn AiHarnessControlPlaneAccessPolicy>,
    ) -> Self {
        self.policy = policy;
        self
    }

    /// Replaces the crate-local driver registry.
    pub fn with_driver_registry(mut self, registry: LocalHarnessDriverRegistry) -> Self {
        self.registry = registry;
        self
    }

    /// Sets a custom [`AiHarnessCommandRunner`] (useful for deterministic tests).
    pub fn with_command_runner(mut self, runner: Arc<dyn AiHarnessCommandRunner>) -> Self {
        self.runner = runner;
        self
    }

    /// Sets bounded subprocess and file limits.
    pub fn with_command_limits(mut self, limits: AiHarnessCommandLimits) -> Self {
        self.limits = limits;
        self
    }

    /// Adds one isolated harness instance configuration.
    pub fn with_instance(mut self, config: AiHarnessInstanceConfig) -> Self {
        self.instances.push(config);
        self
    }

    /// Adds multiple isolated harness instance configurations.
    pub fn with_instances(
        mut self,
        configs: impl IntoIterator<Item = AiHarnessInstanceConfig>,
    ) -> Self {
        self.instances.extend(configs);
        self
    }

    /// Validates all configurations and builds a [`LocalHarnessControlPlaneHost`].
    ///
    /// # Errors
    ///
    /// Returns [`AiError::InvalidConfiguration`] or [`AiError::AlreadyExists`]
    /// if limits are invalid, instance count exceeds
    /// [`MAX_AI_HARNESS_INSTANCES`], instance IDs, isolated `profile_dir`
    /// paths, or host-bound `transcript_root` paths collide, or a configured
    /// driver kind is not registered.
    pub fn build(self) -> Result<LocalHarnessControlPlaneHost, AiError> {
        self.limits.validate()?;
        if self.instances.len() > MAX_AI_HARNESS_INSTANCES {
            return Err(AiError::InvalidConfiguration(
                "configured AI harness instances exceed MAX_AI_HARNESS_INSTANCES".to_owned(),
            ));
        }

        let mut map = BTreeMap::new();
        let mut seen_profiles: BTreeSet<PathBuf> = BTreeSet::new();
        let mut seen_transcript_roots: BTreeSet<PathBuf> = BTreeSet::new();
        let mut antigravity_count = 0_usize;
        let now = now_unix_secs();

        for config in self.instances {
            config.validate()?;
            if config.driver_kind.as_str() == AiHarnessDriverKind::ANTIGRAVITY {
                if !self.registry.has_builtin_antigravity() {
                    return Err(AiError::InvalidConfiguration(
                        "antigravity instances require the built-in Antigravity driver".to_owned(),
                    ));
                }
                antigravity_count += 1;
                if antigravity_count > 1 {
                    return Err(AiError::InvalidConfiguration(
                        "antigravity supports at most one isolated instance per host".to_owned(),
                    ));
                }
            }
            if self.registry.get(&config.driver_kind).is_none() {
                return Err(AiError::InvalidConfiguration(format!(
                    "no local harness driver registered for `{}`",
                    config.driver_kind
                )));
            }
            if let Some(profile_dir) = &config.profile_dir
                && !seen_profiles.insert(profile_dir.clone())
            {
                return Err(AiError::InvalidConfiguration(
                    "distinct AI harness instances must not share a profile_dir".to_owned(),
                ));
            }
            if let Some(transcript_root) = &config.transcript_root
                && !seen_transcript_roots.insert(transcript_root.clone())
            {
                return Err(AiError::InvalidConfiguration(
                    "distinct AI harness instances must not share a transcript_root".to_owned(),
                ));
            }
            if map.contains_key(&config.instance_id) {
                return Err(AiError::AlreadyExists(format!(
                    "duplicate AI harness instance `{}`",
                    config.instance_id
                )));
            }

            let initial_usage_access = config.initial_usage_access;
            let auth_flow = AiHarnessAuthFlowState {
                flow_id: None,
                instance_id: config.instance_id.as_str().to_owned(),
                driver_kind: config.driver_kind.as_str().to_owned(),
                status: AiHarnessAuthFlowStatus::Idle,
                interaction: None,
                status_message: None,
                updated_at: now,
            };
            map.insert(
                config.instance_id.clone(),
                InstanceRuntimeState {
                    config,
                    usage_access: initial_usage_access,
                    cached_quota: None,
                    auth_flow,
                },
            );
        }

        Ok(LocalHarnessControlPlaneHost {
            policy: self.policy,
            registry: self.registry,
            runner: self.runner,
            limits: self.limits,
            locks: AiHarnessInstanceLockRegistry::new(),
            instances: RwLock::new(map),
        })
    }
}

/// Composite host implementing all five Phase 1 AI harness control-plane
/// service traits on top of [`LocalHarnessDriverRegistry`].
///
/// Mount `Arc<LocalHarnessControlPlaneHost>` into `async-graphql` schema data
/// as `Arc<dyn AiHarnessDiscoveryService>`,
/// `Arc<dyn AiHarnessModelCatalogService>`,
/// `Arc<dyn AiHarnessMaintenanceService>`, `Arc<dyn AiHarnessAccountService>`,
/// and `Arc<dyn AiHarnessQuotaService>` alongside
/// [`graphql_orm_ai::AiHarnessQueryRoot`] and
/// [`graphql_orm_ai::AiHarnessMutationRoot`].
pub struct LocalHarnessControlPlaneHost {
    policy: Arc<dyn AiHarnessControlPlaneAccessPolicy>,
    registry: LocalHarnessDriverRegistry,
    runner: Arc<dyn AiHarnessCommandRunner>,
    limits: AiHarnessCommandLimits,
    locks: AiHarnessInstanceLockRegistry,
    instances: RwLock<BTreeMap<AiHarnessInstanceId, InstanceRuntimeState>>,
}

impl std::fmt::Debug for LocalHarnessControlPlaneHost {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("LocalHarnessControlPlaneHost")
            .field("registry", &self.registry)
            .field("limits", &self.limits)
            .finish()
    }
}

impl LocalHarnessControlPlaneHost {
    /// Returns a fail-closed [`LocalHarnessControlPlaneHostBuilder`].
    pub fn builder() -> LocalHarnessControlPlaneHostBuilder {
        LocalHarnessControlPlaneHostBuilder::new()
    }

    /// Returns a reference to the single-flight per-instance lock registry.
    pub fn lock_registry(&self) -> &AiHarnessInstanceLockRegistry {
        &self.locks
    }

    /// Returns the current [`AiHarnessUsageAccess`] consent state for one
    /// configured instance.
    ///
    /// # Trust boundary
    ///
    /// This is a host-internal, policy-free accessor intended for trusted host
    /// runtime code only. Never expose this directly to untrusted callers
    /// without checking [`AiHarnessControlPlaneAccessPolicy`].
    ///
    /// # Errors
    ///
    /// Returns [`AiError::NotFound`] when `instance_id` is not registered.
    pub async fn usage_access(
        &self,
        instance_id: &AiHarnessInstanceId,
    ) -> Result<AiHarnessUsageAccess, AiError> {
        let guard = self.instances.read().await;
        guard
            .get(instance_id)
            .map(|entry| entry.usage_access)
            .ok_or(AiError::NotFound)
    }

    /// Merges a sparse in-band [`AiHarnessQuotaUpdate`] (for example from a
    /// live Codex app-server rate-limit notification) into the instance's
    /// cached quota snapshot via [`apply_quota_update`].
    ///
    /// Fail-closed on consent: if the instance does not have
    /// [`AiHarnessUsageAccess::Allowed`], cached bars are cleared and a
    /// `needs_usage_access = true` snapshot is returned.
    ///
    /// # Trust boundary
    ///
    /// This is a host-internal, policy-free ingestion API for trusted in-process
    /// provider runtimes only. Never wire untrusted network input directly into
    /// this method.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::NotFound`] if the instance is unknown, or
    /// [`AiError::InvalidInput`] if `update` fails contract validation or
    /// mismatches the instance's driver kind.
    pub async fn apply_in_band_quota_update(
        &self,
        update: AiHarnessQuotaUpdate,
    ) -> Result<AiHarnessQuotaSnapshot, AiError> {
        if update.driver_kind.as_str() == AiHarnessDriverKind::ANTIGRAVITY {
            let mut guard = self.instances.write().await;
            if let Some(entry) = guard.get_mut(&update.instance_id) {
                entry.cached_quota = None;
            }
            return Err(AiError::InvalidConfiguration(
                "in-band quota updates are prohibited for `antigravity` harnesses".to_owned(),
            ));
        }
        let mut guard = self.instances.write().await;
        let entry = guard
            .get_mut(&update.instance_id)
            .ok_or(AiError::NotFound)?;
        if entry.config.driver_kind.as_str() == AiHarnessDriverKind::ANTIGRAVITY {
            entry.cached_quota = None;
            return Err(AiError::InvalidConfiguration(
                "in-band quota updates are prohibited for `antigravity` harnesses".to_owned(),
            ));
        }
        if entry.config.driver_kind != update.driver_kind {
            return Err(AiError::InvalidInput(
                "in-band quota update driver_kind does not match instance".to_owned(),
            ));
        }
        if !entry.usage_access.is_allowed() {
            entry.cached_quota = None;
            let blocked = AiHarnessQuotaSnapshot {
                instance_id: entry.config.instance_id.as_str().to_owned(),
                driver_kind: entry.config.driver_kind.as_str().to_owned(),
                checked_at: update.checked_at,
                credential_fingerprint: None,
                needs_usage_access: true,
                zero_spend_cap: false,
                unavailable: None,
                reset_credits: None,
                windows: Vec::new(),
            };
            blocked.validate()?;
            return Ok(blocked);
        }
        let merged = apply_quota_update(entry.cached_quota.as_ref(), update)?;
        entry.cached_quota = Some(merged.clone());
        Ok(merged)
    }

    /// Scans the host-configured local CLI JSONL transcript directory for one
    /// consented instance when the opt-in `local-transcript-scan` Cargo feature
    /// is enabled.
    ///
    /// Security properties:
    /// - Enforces [`AiHarnessControlPlaneAction::ReadQuota`] against the host's
    ///   [`AiHarnessControlPlaneAccessPolicy`].
    /// - Enforces live [`AiHarnessUsageAccess::Allowed`] consent both before
    ///   and after scanning.
    /// - Reads exclusively from `AiHarnessInstanceConfig::transcript_root`
    ///   (never from a caller-supplied path) and attributes records to the
    ///   host-configured `transcript_owner_subject` (never to the admin who
    ///   triggered the scan).
    /// - Excludes any session/thread IDs passed in `excluded_session_ids`.
    ///   Hosts that run Codex app-server or Claude Code through `graphql-orm-ai`
    ///   against the same profile/transcript directory **must** supply the
    ///   provider session / Codex thread IDs already logged by `graphql-orm-ai`
    ///   in `excluded_session_ids` to avoid double-counting.
    /// - Executes blocking filesystem I/O inside [`tokio::task::spawn_blocking`]
    ///   so async Tokio worker threads are never pinned.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::Forbidden`] when policy or usage consent denies
    /// access, [`AiError::NotFound`] when `instance_id` is unknown, or
    /// [`AiError::InvalidConfiguration`] when `transcript_root` is unconfigured
    /// or the driver does not support local transcript scanning.
    #[cfg(feature = "local-transcript-scan")]
    pub async fn scan_instance_transcripts(
        &self,
        principal: &AuthPrincipal,
        scope: AiScope,
        instance_id: AiHarnessInstanceId,
        excluded_session_ids: &BTreeSet<String>,
        limits: &crate::transcript_scan::TranscriptScanLimits,
    ) -> Result<crate::transcript_scan::TranscriptScanReport, AiError> {
        authorize_harness_control_plane_action(
            self.policy.as_ref(),
            principal,
            &scope,
            Some(&instance_id),
            AiHarnessControlPlaneAction::ReadQuota,
        )
        .await?;
        let (config, usage_access) = {
            let guard = self.instances.read().await;
            let entry = guard.get(&instance_id).ok_or(AiError::NotFound)?;
            (entry.config.clone(), entry.usage_access)
        };
        if config.driver_kind.as_str() == AiHarnessDriverKind::ANTIGRAVITY {
            return Err(AiError::InvalidConfiguration(
                "local transcript scanning is prohibited for `antigravity` harnesses".to_owned(),
            ));
        }
        if !usage_access.is_allowed() {
            return Err(AiError::Forbidden);
        }
        let excluded = excluded_session_ids.clone();
        let limits = *limits;
        let report = tokio::task::spawn_blocking(move || {
            crate::transcript_scan::scan_local_transcripts(
                &config,
                usage_access,
                &excluded,
                &limits,
            )
        })
        .await
        .map_err(|_| AiError::ProviderFailed)??;
        // Re-check live consent before returning in case consent was revoked
        // while the filesystem scan was running.
        let still_allowed = {
            let guard = self.instances.read().await;
            guard
                .get(&instance_id)
                .is_some_and(|entry| entry.usage_access.is_allowed())
        };
        if !still_allowed {
            return Err(AiError::Forbidden);
        }
        Ok(report)
    }

    async fn lookup_config_and_driver(
        &self,
        instance_id: &AiHarnessInstanceId,
    ) -> Result<
        (
            AiHarnessInstanceConfig,
            AiHarnessUsageAccess,
            Arc<dyn LocalHarnessDriver>,
        ),
        AiError,
    > {
        let guard = self.instances.read().await;
        let entry = guard.get(instance_id).ok_or(AiError::NotFound)?;
        let driver = self
            .registry
            .get(&entry.config.driver_kind)
            .cloned()
            .ok_or_else(|| {
                AiError::InvalidConfiguration(format!(
                    "missing driver for `{}`",
                    entry.config.driver_kind
                ))
            })?;
        Ok((entry.config.clone(), entry.usage_access, driver))
    }

    async fn build_discovery_view(
        &self,
        config: &AiHarnessInstanceConfig,
        usage_access: AiHarnessUsageAccess,
        driver: &dyn LocalHarnessDriver,
    ) -> Result<AiInstalledHarnessView, AiError> {
        let probe = driver
            .probe_discovery(config, self.runner.as_ref(), &self.limits)
            .await?;
        let readiness = if !config.enabled {
            AiHarnessReadiness::Disabled
        } else if !probe.installed {
            AiHarnessReadiness::NotInstalled
        } else if !driver.supports_account_status() {
            AiHarnessReadiness::Unavailable
        } else {
            let account = driver
                .probe_account(config, self.runner.as_ref(), &self.limits)
                .await?;
            if account.signed_in {
                AiHarnessReadiness::Ready
            } else {
                AiHarnessReadiness::AuthRequired
            }
        };
        let view = AiInstalledHarnessView {
            instance_id: config.instance_id.as_str().to_owned(),
            driver_kind: config.driver_kind.as_str().to_owned(),
            display_name: config.display_name.clone(),
            enabled: config.enabled,
            installed: probe.installed,
            observed_version: probe.observed_version,
            readiness,
            usage_access,
            capabilities: probe.capabilities,
        };
        view.validate()?;
        Ok(view)
    }

    async fn resolve_instance_quota(
        &self,
        instance_id: &AiHarnessInstanceId,
    ) -> Result<AiHarnessQuotaSnapshot, AiError> {
        let (config, usage_access, driver) = self.lookup_config_and_driver(instance_id).await?;
        if config.driver_kind.as_str() == AiHarnessDriverKind::ANTIGRAVITY {
            let mut guard = self.instances.write().await;
            if let Some(entry) = guard.get_mut(instance_id) {
                entry.cached_quota = None;
            }
            return Err(AiError::InvalidConfiguration(
                "quota probing is prohibited for `antigravity` harnesses".to_owned(),
            ));
        }
        let now = now_unix_secs();

        if !usage_access.is_allowed() {
            let mut guard = self.instances.write().await;
            if let Some(entry) = guard.get_mut(instance_id) {
                entry.cached_quota = None;
            }
            return build_needs_usage_access_snapshot(&config, now);
        }

        let account = if driver.supports_account_status() {
            driver
                .probe_account(&config, self.runner.as_ref(), &self.limits)
                .await?
        } else {
            DriverAccountProbe {
                signed_in: false,
                account_label: None,
                plan_tier: None,
                credential_owner: graphql_orm_ai::AiHarnessCredentialOwner::None,
                credential_fingerprint: None,
            }
        };
        let probed = driver
            .probe_quota(&config, &account, now, self.runner.as_ref(), &self.limits)
            .await?;

        let mut guard = self.instances.write().await;
        let entry = guard.get_mut(instance_id).ok_or(AiError::NotFound)?;

        // Re-check live consent after probing so a concurrent
        // `set_usage_access(Denied | Unset)` cannot be undone by an in-flight
        // probe repopulating the cache.
        if !entry.usage_access.is_allowed() {
            entry.cached_quota = None;
            return build_needs_usage_access_snapshot(&entry.config, now);
        }

        // Preserve valid in-band quota snapshots pushed via
        // `apply_in_band_quota_update` when a driver has no standalone quota
        // probe, provided the external credential fingerprint still matches.
        if probed.unavailable == Some(AiQuotaUnavailableReason::Unsupported)
            && let Some(cached) = entry.cached_quota.as_ref()
            && !cached.needs_usage_access
            && cached.unavailable != Some(AiQuotaUnavailableReason::Unsupported)
            && !cached.windows.is_empty()
            && cached.credential_fingerprint == account.credential_fingerprint
        {
            return Ok(cached.clone());
        }

        let resolved = resolve_quota_after_probe(entry.cached_quota.as_ref(), probed)?;
        entry.cached_quota = Some(resolved.clone());
        Ok(resolved)
    }
}

fn build_needs_usage_access_snapshot(
    config: &AiHarnessInstanceConfig,
    checked_at: i64,
) -> Result<AiHarnessQuotaSnapshot, AiError> {
    let blocked = AiHarnessQuotaSnapshot {
        instance_id: config.instance_id.as_str().to_owned(),
        driver_kind: config.driver_kind.as_str().to_owned(),
        checked_at,
        credential_fingerprint: None,
        needs_usage_access: true,
        zero_spend_cap: false,
        unavailable: None,
        reset_credits: None,
        windows: Vec::new(),
    };
    blocked.validate()?;
    Ok(blocked)
}

#[async_trait]
impl AiHarnessDiscoveryService for LocalHarnessControlPlaneHost {
    async fn list_harnesses(
        &self,
        principal: &AuthPrincipal,
        scope: AiScope,
    ) -> Result<Vec<AiInstalledHarnessView>, AiError> {
        authorize_harness_control_plane_action(
            self.policy.as_ref(),
            principal,
            &scope,
            None,
            AiHarnessControlPlaneAction::ReadDiscovery,
        )
        .await?;

        let snapshots: Vec<(
            AiHarnessInstanceConfig,
            AiHarnessUsageAccess,
            Arc<dyn LocalHarnessDriver>,
        )> = {
            let guard = self.instances.read().await;
            let mut items = Vec::with_capacity(guard.len());
            for (instance_id, entry) in guard.iter() {
                if !self
                    .policy
                    .can_access_harness(
                        principal,
                        &scope,
                        Some(instance_id),
                        AiHarnessControlPlaneAction::ReadDiscovery,
                    )
                    .await
                {
                    continue;
                }
                if let Some(driver) = self.registry.get(&entry.config.driver_kind).cloned() {
                    items.push((entry.config.clone(), entry.usage_access, driver));
                }
            }
            items
        };

        let mut views = Vec::with_capacity(snapshots.len());
        for (config, usage_access, driver) in snapshots {
            views.push(
                self.build_discovery_view(&config, usage_access, driver.as_ref())
                    .await?,
            );
        }
        Ok(views)
    }

    async fn resolve_harnesses(
        &self,
        principal: &AuthPrincipal,
        scope: AiScope,
        instance_ids: &[AiHarnessInstanceId],
    ) -> Result<Vec<AiInstalledHarnessView>, AiError> {
        authorize_harness_control_plane_action(
            self.policy.as_ref(),
            principal,
            &scope,
            None,
            AiHarnessControlPlaneAction::ReadDiscovery,
        )
        .await?;

        if instance_ids.is_empty() {
            return Ok(Vec::new());
        }

        // Deduplicate requested IDs and preserve deterministic lexicographic
        // ordering matching `list_harnesses`.
        let requested: BTreeSet<&AiHarnessInstanceId> = instance_ids.iter().collect();
        let candidates: Vec<(AiHarnessInstanceConfig, AiHarnessUsageAccess)> = {
            let guard = self.instances.read().await;
            let mut items = Vec::with_capacity(requested.len().min(guard.len()));
            for instance_id in requested {
                if let Some(entry) = guard.get(instance_id) {
                    items.push((entry.config.clone(), entry.usage_access));
                }
            }
            items
        };

        let mut views = Vec::with_capacity(candidates.len());
        for (config, usage_access) in candidates {
            if !self
                .policy
                .can_access_harness(
                    principal,
                    &scope,
                    Some(&config.instance_id),
                    AiHarnessControlPlaneAction::ReadDiscovery,
                )
                .await
            {
                continue;
            }
            let driver = self
                .registry
                .get(&config.driver_kind)
                .cloned()
                .ok_or_else(|| {
                    AiError::InvalidConfiguration(format!(
                        "missing driver for `{}`",
                        config.driver_kind
                    ))
                })?;
            views.push(
                self.build_discovery_view(&config, usage_access, driver.as_ref())
                    .await?,
            );
        }
        Ok(views)
    }

    async fn set_usage_access(
        &self,
        principal: &AuthPrincipal,
        scope: AiScope,
        instance_id: AiHarnessInstanceId,
        usage_access: AiHarnessUsageAccess,
    ) -> Result<AiInstalledHarnessView, AiError> {
        authorize_harness_control_plane_action(
            self.policy.as_ref(),
            principal,
            &scope,
            Some(&instance_id),
            AiHarnessControlPlaneAction::ManageUsageAccess,
        )
        .await?;
        // Consent revocation (Denied or Unset) must never be refused with
        // Conflict while a long-running update or sign-out holds the
        // single-flight instance lease. Only enabling consent acquires it.
        let _lease = if usage_access.is_allowed() {
            Some(self.locks.try_acquire(&instance_id)?)
        } else {
            None
        };

        let (config, driver) = {
            let mut guard = self.instances.write().await;
            let entry = guard.get_mut(&instance_id).ok_or(AiError::NotFound)?;
            if entry.config.driver_kind.as_str() == AiHarnessDriverKind::ANTIGRAVITY {
                entry.cached_quota = None;
                if usage_access.is_allowed() {
                    return Err(AiError::InvalidConfiguration(
                        "usage-access probing and transcript scanning are prohibited for `antigravity` harnesses"
                            .to_owned(),
                    ));
                }
            }
            entry.usage_access = usage_access;
            if !usage_access.is_allowed() {
                entry.cached_quota = None;
            }
            let driver = self
                .registry
                .get(&entry.config.driver_kind)
                .cloned()
                .ok_or_else(|| {
                    AiError::InvalidConfiguration("missing local harness driver".to_owned())
                })?;
            (entry.config.clone(), driver)
        };

        self.build_discovery_view(&config, usage_access, driver.as_ref())
            .await
    }
}

#[async_trait]
impl AiHarnessModelCatalogService for LocalHarnessControlPlaneHost {
    async fn list_models(
        &self,
        principal: &AuthPrincipal,
        scope: AiScope,
        instance_id: AiHarnessInstanceId,
    ) -> Result<Vec<AiHarnessModelCatalogEntry>, AiError> {
        authorize_harness_control_plane_action(
            self.policy.as_ref(),
            principal,
            &scope,
            Some(&instance_id),
            AiHarnessControlPlaneAction::ReadModelCatalog,
        )
        .await?;
        let (config, _usage_access, driver) = self.lookup_config_and_driver(&instance_id).await?;
        let models = driver
            .list_models(&config, self.runner.as_ref(), &self.limits)
            .await?;
        for model in &models {
            model.validate()?;
        }
        Ok(models)
    }
}

#[async_trait]
impl AiHarnessMaintenanceService for LocalHarnessControlPlaneHost {
    async fn check_update(
        &self,
        principal: &AuthPrincipal,
        scope: AiScope,
        instance_id: AiHarnessInstanceId,
    ) -> Result<AiHarnessUpdateAdvisory, AiError> {
        authorize_harness_control_plane_action(
            self.policy.as_ref(),
            principal,
            &scope,
            Some(&instance_id),
            AiHarnessControlPlaneAction::ReadUpdateAdvisory,
        )
        .await?;
        let (config, _usage_access, driver) = self.lookup_config_and_driver(&instance_id).await?;
        let probe = driver
            .probe_discovery(&config, self.runner.as_ref(), &self.limits)
            .await?;
        let plan = driver.build_update_plan(&config, probe.install_origin)?;
        let can_auto_update = config.enabled
            && config.allow_auto_update
            && probe.install_origin.allows_reviewed_auto_update()
            && plan.is_some();
        let latest_version = config.latest_known_version.clone();
        let update_available = match (&probe.observed_version, &latest_version) {
            (Some(current), Some(latest)) => current != latest,
            (None, Some(_)) => true,
            _ => false,
        };
        let advisory = AiHarnessUpdateAdvisory {
            instance_id: config.instance_id.as_str().to_owned(),
            driver_kind: config.driver_kind.as_str().to_owned(),
            current_version: probe.observed_version,
            latest_version,
            update_available,
            install_origin: probe.install_origin,
            can_auto_update,
            manual_command_display_only: Some(driver.manual_update_command(probe.install_origin)),
            checked_at: now_unix_secs(),
        };
        advisory.validate()?;
        Ok(advisory)
    }

    async fn apply_update(
        &self,
        principal: &AuthPrincipal,
        scope: AiScope,
        instance_id: AiHarnessInstanceId,
    ) -> Result<AiHarnessUpdateOutcome, AiError> {
        authorize_harness_control_plane_action(
            self.policy.as_ref(),
            principal,
            &scope,
            Some(&instance_id),
            AiHarnessControlPlaneAction::ApplyUpdate,
        )
        .await?;
        let _lease = self.locks.try_acquire(&instance_id)?;

        let (config, _usage_access, driver) = self.lookup_config_and_driver(&instance_id).await?;
        if config.driver_kind.as_str() == AiHarnessDriverKind::ANTIGRAVITY {
            return Err(AiError::InvalidConfiguration(
                "automated updates are prohibited for `antigravity` harnesses".to_owned(),
            ));
        }
        if !config.enabled {
            return Err(AiError::InvalidConfiguration(
                "cannot update a disabled AI harness instance".to_owned(),
            ));
        }
        if !config.allow_auto_update {
            return Err(AiError::InvalidConfiguration(
                "auto-update is disabled for this AI harness instance".to_owned(),
            ));
        }

        let before = driver
            .probe_discovery(&config, self.runner.as_ref(), &self.limits)
            .await?;
        let Some(plan) = driver.build_update_plan(&config, before.install_origin)? else {
            return Err(AiError::InvalidConfiguration(
                "AI harness install origin or driver does not permit reviewed auto-update"
                    .to_owned(),
            ));
        };

        // Mandatory on-disk verification: updater binary must be a real,
        // non-symlink, non-world-writable executable in a safe directory chain.
        let verified_updater = verify_executable_on_disk(Path::new(plan.executable()), true)?;

        // Do not set profile_env_key (e.g. CODEX_HOME/GROK_HOME) or HOME on
        // updater runs so native self-updaters do not install a stray build
        // inside the isolated credential profile directory (native updaters
        // therefore update the OS service user's default install rather than a
        // standalone binary under a custom CODEX_HOME/GROK_HOME; post-update
        // verification fails closed if the configured executable did not
        // change). Mise updaters receive an explicit minimal system PATH.
        let registered_profile_keys = self.registry.profile_env_keys();
        let request = AiHarnessCommandRequest {
            executable: verified_updater,
            args: plan.args().to_vec(),
            env: updater_env(before.install_origin, &config, &registered_profile_keys)?,
            current_dir: None,
            timeout: self.limits.update_timeout,
            maximum_stdout_bytes: self.limits.maximum_stdout_bytes,
            maximum_stderr_bytes: self.limits.maximum_stderr_bytes,
        };
        let output = self.runner.run(request).await?;
        if !output.success {
            return Err(AiError::ProviderFailed);
        }

        // Post-update verification: re-verify binary on disk, compute SHA-256,
        // re-probe version, and require that the observed version changed.
        let target_executable = config.executable_path.as_deref().ok_or_else(|| {
            AiError::InvalidConfiguration(
                "AI harness executable_path is required for post-update verification".to_owned(),
            )
        })?;
        let require_no_symlink_target =
            before.install_origin == AiHarnessInstallOrigin::NativeInstaller;
        verify_executable_on_disk(target_executable, require_no_symlink_target)?;
        let hash_path = if require_no_symlink_target {
            target_executable.to_path_buf()
        } else {
            fs::canonicalize(target_executable).map_err(|_| {
                AiError::InvalidConfiguration(
                    "failed to resolve updated AI harness binary for SHA-256 verification"
                        .to_owned(),
                )
            })?
        };
        let observed_binary_sha256 =
            sha256_file_bounded(&hash_path, self.limits.maximum_binary_hash_bytes)?;

        let after = driver
            .probe_discovery(&config, self.runner.as_ref(), &self.limits)
            .await?;
        let observed_version = after.observed_version.ok_or_else(|| {
            AiError::InvalidConfiguration(
                "post-update version verification failed to observe a version".to_owned(),
            )
        })?;
        if before.observed_version.as_deref() == Some(observed_version.as_str()) {
            return Err(AiError::InvalidConfiguration(
                "AI harness update completed without changing the observed version".to_owned(),
            ));
        }

        let outcome = AiHarnessUpdateOutcome {
            instance_id: config.instance_id.as_str().to_owned(),
            driver_kind: config.driver_kind.as_str().to_owned(),
            previous_version: before.observed_version,
            observed_version,
            observed_binary_sha256,
            install_origin: before.install_origin,
            completed_at: now_unix_secs(),
        };
        outcome.validate()?;
        Ok(outcome)
    }
}

#[async_trait]
impl AiHarnessAccountService for LocalHarnessControlPlaneHost {
    async fn account_status(
        &self,
        principal: &AuthPrincipal,
        scope: AiScope,
        instance_id: AiHarnessInstanceId,
    ) -> Result<AiHarnessAccountStatusView, AiError> {
        authorize_harness_control_plane_action(
            self.policy.as_ref(),
            principal,
            &scope,
            Some(&instance_id),
            AiHarnessControlPlaneAction::ReadAccountStatus,
        )
        .await?;
        let (config, _usage_access, driver) = self.lookup_config_and_driver(&instance_id).await?;
        let probe = driver
            .probe_account(&config, self.runner.as_ref(), &self.limits)
            .await?;
        let view = AiHarnessAccountStatusView {
            instance_id: config.instance_id.as_str().to_owned(),
            driver_kind: config.driver_kind.as_str().to_owned(),
            signed_in: probe.signed_in,
            account_label: probe.account_label,
            plan_tier: probe.plan_tier,
            credential_owner: probe.credential_owner,
            checked_at: now_unix_secs(),
        };
        view.validate()?;
        Ok(view)
    }

    async fn auth_flow_state(
        &self,
        principal: &AuthPrincipal,
        scope: AiScope,
        instance_id: AiHarnessInstanceId,
    ) -> Result<AiHarnessAuthFlowState, AiError> {
        authorize_harness_control_plane_action(
            self.policy.as_ref(),
            principal,
            &scope,
            Some(&instance_id),
            AiHarnessControlPlaneAction::ReadAccountStatus,
        )
        .await?;
        let can_manage = self
            .policy
            .can_access_harness(
                principal,
                &scope,
                Some(&instance_id),
                AiHarnessControlPlaneAction::ManageAccountAuth,
            )
            .await;

        let guard = self.instances.read().await;
        let entry = guard.get(&instance_id).ok_or(AiError::NotFound)?;
        let mut state = entry.auth_flow.clone();
        if !can_manage {
            state.interaction = None;
        }
        state.validate()?;
        Ok(state)
    }

    async fn start_auth_flow(
        &self,
        principal: &AuthPrincipal,
        scope: AiScope,
        instance_id: AiHarnessInstanceId,
    ) -> Result<AiHarnessAuthFlowState, AiError> {
        authorize_harness_control_plane_action(
            self.policy.as_ref(),
            principal,
            &scope,
            Some(&instance_id),
            AiHarnessControlPlaneAction::ManageAccountAuth,
        )
        .await?;
        let _lease = self.locks.try_acquire(&instance_id)?;
        let (config, _usage_access, driver) = self.lookup_config_and_driver(&instance_id).await?;

        let flow_id = format!("flow-{}", Uuid::new_v4().simple());
        let step = driver
            .start_auth_flow(&config, &flow_id, self.runner.as_ref(), &self.limits)
            .await?;

        let state = AiHarnessAuthFlowState {
            flow_id: Some(flow_id),
            instance_id: config.instance_id.as_str().to_owned(),
            driver_kind: config.driver_kind.as_str().to_owned(),
            status: step.status,
            interaction: step.interaction,
            status_message: step.status_message,
            updated_at: now_unix_secs(),
        };
        state.validate()?;

        let mut guard = self.instances.write().await;
        let entry = guard.get_mut(&instance_id).ok_or(AiError::NotFound)?;
        entry.auth_flow = state.clone();
        Ok(state)
    }

    async fn submit_auth_callback(
        &self,
        principal: &AuthPrincipal,
        scope: AiScope,
        instance_id: AiHarnessInstanceId,
        submission: AiHarnessAuthCallbackSubmission,
    ) -> Result<AiHarnessAuthFlowState, AiError> {
        authorize_harness_control_plane_action(
            self.policy.as_ref(),
            principal,
            &scope,
            Some(&instance_id),
            AiHarnessControlPlaneAction::ManageAccountAuth,
        )
        .await?;
        let _lease = self.locks.try_acquire(&instance_id)?;

        let (config, driver) = {
            let guard = self.instances.read().await;
            let entry = guard.get(&instance_id).ok_or(AiError::NotFound)?;
            if entry.auth_flow.status != AiHarnessAuthFlowStatus::Waiting
                || entry.auth_flow.flow_id.as_deref() != Some(submission.flow_id())
            {
                return Err(AiError::Conflict);
            }
            let driver = self
                .registry
                .get(&entry.config.driver_kind)
                .cloned()
                .ok_or_else(|| {
                    AiError::InvalidConfiguration("missing local harness driver".to_owned())
                })?;
            (entry.config.clone(), driver)
        };

        let step = driver
            .submit_auth_callback(&config, &submission, self.runner.as_ref(), &self.limits)
            .await?;
        let state = AiHarnessAuthFlowState {
            flow_id: Some(submission.flow_id().to_owned()),
            instance_id: config.instance_id.as_str().to_owned(),
            driver_kind: config.driver_kind.as_str().to_owned(),
            status: step.status,
            interaction: step.interaction,
            status_message: step.status_message,
            updated_at: now_unix_secs(),
        };
        state.validate()?;

        let mut guard = self.instances.write().await;
        let entry = guard.get_mut(&instance_id).ok_or(AiError::NotFound)?;
        if state.status == AiHarnessAuthFlowStatus::Succeeded {
            entry.cached_quota = None;
        }
        entry.auth_flow = state.clone();
        Ok(state)
    }

    async fn submit_auth_credentials(
        &self,
        principal: &AuthPrincipal,
        scope: AiScope,
        instance_id: AiHarnessInstanceId,
        flow_id: String,
        entries: Vec<AiHarnessAuthCredentialEntry>,
    ) -> Result<AiHarnessAuthFlowState, AiError> {
        authorize_harness_control_plane_action(
            self.policy.as_ref(),
            principal,
            &scope,
            Some(&instance_id),
            AiHarnessControlPlaneAction::ManageAccountAuth,
        )
        .await?;
        let _lease = self.locks.try_acquire(&instance_id)?;

        let (config, driver) = {
            let guard = self.instances.read().await;
            let entry = guard.get(&instance_id).ok_or(AiError::NotFound)?;
            if entry.auth_flow.status != AiHarnessAuthFlowStatus::Waiting
                || entry.auth_flow.flow_id.as_deref() != Some(flow_id.as_str())
            {
                return Err(AiError::Conflict);
            }
            let driver = self
                .registry
                .get(&entry.config.driver_kind)
                .cloned()
                .ok_or_else(|| {
                    AiError::InvalidConfiguration("missing local harness driver".to_owned())
                })?;
            (entry.config.clone(), driver)
        };

        let step = driver
            .submit_auth_credentials(
                &config,
                &flow_id,
                &entries,
                self.runner.as_ref(),
                &self.limits,
            )
            .await?;
        let state = AiHarnessAuthFlowState {
            flow_id: Some(flow_id),
            instance_id: config.instance_id.as_str().to_owned(),
            driver_kind: config.driver_kind.as_str().to_owned(),
            status: step.status,
            interaction: step.interaction,
            status_message: step.status_message,
            updated_at: now_unix_secs(),
        };
        state.validate()?;

        let mut guard = self.instances.write().await;
        let entry = guard.get_mut(&instance_id).ok_or(AiError::NotFound)?;
        if state.status == AiHarnessAuthFlowStatus::Succeeded {
            entry.cached_quota = None;
        }
        entry.auth_flow = state.clone();
        Ok(state)
    }

    async fn cancel_auth_flow(
        &self,
        principal: &AuthPrincipal,
        scope: AiScope,
        instance_id: AiHarnessInstanceId,
        flow_id: Option<String>,
    ) -> Result<AiHarnessAuthFlowState, AiError> {
        authorize_harness_control_plane_action(
            self.policy.as_ref(),
            principal,
            &scope,
            Some(&instance_id),
            AiHarnessControlPlaneAction::ManageAccountAuth,
        )
        .await?;
        let _lease = self.locks.try_acquire(&instance_id)?;

        let mut guard = self.instances.write().await;
        let entry = guard.get_mut(&instance_id).ok_or(AiError::NotFound)?;
        if entry.auth_flow.status == AiHarnessAuthFlowStatus::Idle {
            return Err(AiError::Conflict);
        }
        if let Some(requested_flow_id) = &flow_id
            && entry.auth_flow.flow_id.as_deref() != Some(requested_flow_id.as_str())
        {
            return Err(AiError::Conflict);
        }
        let cancelled = AiHarnessAuthFlowState {
            flow_id: entry.auth_flow.flow_id.clone(),
            instance_id: entry.config.instance_id.as_str().to_owned(),
            driver_kind: entry.config.driver_kind.as_str().to_owned(),
            status: AiHarnessAuthFlowStatus::Cancelled,
            interaction: None,
            status_message: Some("Authentication flow cancelled.".to_owned()),
            updated_at: now_unix_secs(),
        };
        cancelled.validate()?;
        entry.auth_flow = cancelled.clone();
        Ok(cancelled)
    }

    async fn sign_out(
        &self,
        principal: &AuthPrincipal,
        scope: AiScope,
        instance_id: AiHarnessInstanceId,
    ) -> Result<AiHarnessAccountStatusView, AiError> {
        authorize_harness_control_plane_action(
            self.policy.as_ref(),
            principal,
            &scope,
            Some(&instance_id),
            AiHarnessControlPlaneAction::ManageAccountAuth,
        )
        .await?;
        let _lease = self.locks.try_acquire(&instance_id)?;
        let (config, _usage_access, driver) = self.lookup_config_and_driver(&instance_id).await?;

        driver
            .sign_out(&config, self.runner.as_ref(), &self.limits)
            .await?;

        let now = now_unix_secs();
        {
            let mut guard = self.instances.write().await;
            let entry = guard.get_mut(&instance_id).ok_or(AiError::NotFound)?;
            entry.cached_quota = None;
            entry.auth_flow = AiHarnessAuthFlowState {
                flow_id: None,
                instance_id: entry.config.instance_id.as_str().to_owned(),
                driver_kind: entry.config.driver_kind.as_str().to_owned(),
                status: AiHarnessAuthFlowStatus::Idle,
                interaction: None,
                status_message: None,
                updated_at: now,
            };
        }

        let probe = driver
            .probe_account(&config, self.runner.as_ref(), &self.limits)
            .await?;
        let view = AiHarnessAccountStatusView {
            instance_id: config.instance_id.as_str().to_owned(),
            driver_kind: config.driver_kind.as_str().to_owned(),
            signed_in: probe.signed_in,
            account_label: probe.account_label,
            plan_tier: probe.plan_tier,
            credential_owner: probe.credential_owner,
            checked_at: now,
        };
        view.validate()?;
        Ok(view)
    }
}

#[async_trait]
impl AiHarnessQuotaService for LocalHarnessControlPlaneHost {
    async fn quota_snapshot(
        &self,
        principal: &AuthPrincipal,
        scope: AiScope,
        instance_id: AiHarnessInstanceId,
    ) -> Result<AiHarnessQuotaSnapshot, AiError> {
        authorize_harness_control_plane_action(
            self.policy.as_ref(),
            principal,
            &scope,
            Some(&instance_id),
            AiHarnessControlPlaneAction::ReadQuota,
        )
        .await?;
        self.resolve_instance_quota(&instance_id).await
    }

    async fn quota_snapshots(
        &self,
        principal: &AuthPrincipal,
        scope: AiScope,
        driver_kind: Option<AiHarnessDriverKind>,
    ) -> Result<Vec<AiHarnessQuotaSnapshot>, AiError> {
        authorize_harness_control_plane_action(
            self.policy.as_ref(),
            principal,
            &scope,
            None,
            AiHarnessControlPlaneAction::ReadQuota,
        )
        .await?;

        if driver_kind
            .as_ref()
            .is_some_and(|kind| kind.as_str() == AiHarnessDriverKind::ANTIGRAVITY)
        {
            let mut guard = self.instances.write().await;
            for entry in guard.values_mut() {
                if entry.config.driver_kind.as_str() == AiHarnessDriverKind::ANTIGRAVITY {
                    entry.cached_quota = None;
                }
            }
            return Err(AiError::InvalidConfiguration(
                "quota probing is prohibited for `antigravity` harnesses".to_owned(),
            ));
        }

        let permitted_ids: Vec<AiHarnessInstanceId> = {
            let mut guard = self.instances.write().await;
            let mut ids = Vec::new();
            for (instance_id, entry) in guard.iter_mut() {
                if entry.config.driver_kind.as_str() == AiHarnessDriverKind::ANTIGRAVITY {
                    entry.cached_quota = None;
                    continue;
                }
                if let Some(filter) = &driver_kind
                    && &entry.config.driver_kind != filter
                {
                    continue;
                }
                if self
                    .policy
                    .can_access_harness(
                        principal,
                        &scope,
                        Some(instance_id),
                        AiHarnessControlPlaneAction::ReadQuota,
                    )
                    .await
                {
                    ids.push(instance_id.clone());
                }
            }
            ids
        };

        let mut snapshots = Vec::with_capacity(permitted_ids.len());
        for instance_id in permitted_ids {
            snapshots.push(self.resolve_instance_quota(&instance_id).await?);
        }
        Ok(snapshots)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use agql_auth::AuthUser;

    struct AllowAll;

    #[async_trait]
    impl AiHarnessControlPlaneAccessPolicy for AllowAll {
        async fn can_access_harness(
            &self,
            _: &AuthPrincipal,
            _: &AiScope,
            _: Option<&AiHarnessInstanceId>,
            _: AiHarnessControlPlaneAction,
        ) -> bool {
            true
        }
    }

    #[tokio::test]
    async fn antigravity_stale_cached_quota_is_invalidated_and_never_returned() {
        let agy_id = AiHarnessInstanceId::new("agy-stale-cache").unwrap();
        let host = LocalHarnessControlPlaneHost::builder()
            .with_access_policy(Arc::new(AllowAll))
            .with_instance(
                AiHarnessInstanceConfig::new(
                    agy_id.clone(),
                    AiHarnessDriverKind::antigravity(),
                    "Antigravity",
                )
                .unwrap(),
            )
            .build()
            .expect("host builds");

        // Seed a synthetic stale cached quota entry directly to verify invalidation.
        {
            let mut guard = host.instances.write().await;
            let entry = guard.get_mut(&agy_id).unwrap();
            entry.cached_quota = Some(AiHarnessQuotaSnapshot {
                instance_id: agy_id.as_str().to_owned(),
                driver_kind: AiHarnessDriverKind::ANTIGRAVITY.to_owned(),
                checked_at: 1_700_000_000,
                credential_fingerprint: None,
                needs_usage_access: false,
                zero_spend_cap: false,
                unavailable: Some(AiQuotaUnavailableReason::Unsupported),
                reset_credits: None,
                windows: Vec::new(),
            });
        }

        let principal = AuthPrincipal::from(AuthUser::new("admin", uuid::Uuid::new_v4()));
        let scope = AiScope::new("org", "tenant");
        assert!(matches!(
            host.quota_snapshot(&principal, scope, agy_id.clone()).await,
            Err(AiError::InvalidConfiguration(_))
        ));

        let guard = host.instances.read().await;
        assert!(
            guard.get(&agy_id).unwrap().cached_quota.is_none(),
            "stale cached quota must be invalidated immediately on read"
        );
    }
}
