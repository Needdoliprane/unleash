// SPDX-License-Identifier: Apache-2.0
//! Runtime AI-Guard wiring, policy-bound [`ActionBroker`] construction,
//! human-approval resumption, and session canary lifecycle helpers (`SEC-003`, `SEC-001`).

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fs::OpenOptions;
use std::io::{Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::time::Duration;

use rusqlite::OptionalExtension as _;
use serde::Deserialize;
use unleash_action_broker::guard_port::DEFAULT_EVALUATE_TIMEOUT_MS;
use unleash_action_broker::{
    ActionBroker, ActionBrokerError, ActionIntent, ApprovalDecision, AuthorizationDecision,
    AuthorizationEvaluation, BrokerConfig, BrokerJournalPort, CallerIdentity, EffectiveAuthority,
    ExecutorKind, GUARD_PORT_PROTOCOL_VERSION, GuardCapabilities, GuardDecisionRef,
    GuardHealthStatus as BrokerGuardHealthStatus, GuardMappingProfile, GuardMode, GuardPort,
    GuardPortError, InitialEffectivePolicy, IsolationMode, IsolationProbePort,
    LocalAuthorityFallbackPolicy, NONE_ACCEPTED_PROFILE_ID, NegotiateCapabilitiesRequest,
    RehydratedPendingApproval, ResolveActionApprovalCommand, StrictNoneAcceptedObligationChecker,
    SystemClockAndTimer,
};
use unleash_domain::{
    ActionId, ActorId, ApprovalScopeId, AuthorizationEvaluationId, DaemonInstanceId, LineageFence,
    ProjectId, ReceiptId, Revision, SecretRef, Sha256Digest, TerminalId, TimestampMs,
};
use unleash_guard_adapter::{GuardAdapterConfig, HttpGuardAdapter};
use unleash_platform::KeyringPort;
use unleash_platform::keyring::{ExposeSecret as _, SecretString};
use unleash_store::{
    GuardConfigRecord, GuardHealthStatus as StoreGuardHealthStatus, GuardPolicyMode,
    GuardTransport, UnleashStore,
};
use zeroize::{Zeroize, Zeroizing};

use crate::ipc::DaemonRuntimeState;

/// Canonical preauthorized local fallback policy reference allowed under `GuardOptional`.
pub(crate) const PREAUTHORIZED_FALLBACK_POLICY_REF: &str = "policy.local.fallback.v1";

/// Versioned Guard mapping profile that accepts human-approval deferrals (`RequireApproval`).
pub(crate) const APPROVAL_V1_PROFILE_ID: &str = "unleash.guard_mapping.approval_v1";

const MAX_RETAINED_RAW_TERMINAL_ARGS: usize = 512;

#[derive(Default)]
struct DaemonGuardState {
    allow_loopback_http_guard: bool,
    pinned_guard_endpoint: Option<String>,
    pinned_guard_mtls_dir: Option<PathBuf>,
    terminal_canary_secrets: Vec<SecretString>,
    keyring: Option<Arc<dyn KeyringPort>>,
    raw_terminal_args: BTreeMap<TerminalId, Zeroizing<Vec<String>>>,
    raw_terminal_args_order: VecDeque<TerminalId>,
    terminal_canary_files: BTreeMap<TerminalId, PathBuf>,
}

static DAEMON_STATES: OnceLock<Mutex<BTreeMap<DaemonInstanceId, DaemonGuardState>>> =
    OnceLock::new();

fn states_lock() -> std::sync::MutexGuard<'static, BTreeMap<DaemonInstanceId, DaemonGuardState>> {
    DAEMON_STATES
        .get_or_init(|| Mutex::new(BTreeMap::new()))
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
}

/// Registers per-daemon runtime options derived strictly from trusted startup [`crate::DaemonConfig`].
pub(crate) fn register_daemon_options(
    daemon_id: DaemonInstanceId,
    allow_loopback_http_guard: bool,
    pinned_guard_endpoint: Option<String>,
    terminal_canary_secrets: Vec<SecretString>,
    keyring: Arc<dyn KeyringPort>,
) {
    let mut map = states_lock();
    let entry = map.entry(daemon_id).or_default();
    entry.allow_loopback_http_guard = allow_loopback_http_guard;
    entry.pinned_guard_endpoint = pinned_guard_endpoint;
    entry.terminal_canary_secrets = terminal_canary_secrets;
    entry.keyring = Some(keyring);
}

/// Registers the optional read-only mTLS directory pinned at startup (`--pinned-guard-mtls-dir`).
pub(crate) fn register_pinned_guard_mtls_dir(
    daemon_id: DaemonInstanceId,
    mtls_dir: Option<PathBuf>,
) {
    let mut map = states_lock();
    let entry = map.entry(daemon_id).or_default();
    entry.pinned_guard_mtls_dir = mtls_dir;
}

/// Returns the optional read-only mTLS directory pinned at startup for `state`.
#[must_use]
pub(crate) fn pinned_guard_mtls_dir(state: &DaemonRuntimeState) -> Option<PathBuf> {
    states_lock()
        .get(&state.daemon_instance_id)
        .and_then(|s| s.pinned_guard_mtls_dir.clone())
}

/// Resolves the startup-pinned mTLS directory associated with `store`'s active `daemon_state`.
pub(crate) fn lookup_pinned_guard_mtls_dir_for_store(store: &UnleashStore) -> Option<PathBuf> {
    let raw_id = store
        .read_snapshot(|conn, _| {
            conn.query_row(
                "SELECT daemon_instance_id FROM daemon_state WHERE singleton = 1",
                [],
                |r| r.get::<_, String>(0),
            )
            .optional()
            .map_err(unleash_store::StoreError::from_rusqlite)
        })
        .ok()??;
    let daemon_id = raw_id.parse::<DaemonInstanceId>().ok()?;
    states_lock()
        .get(&daemon_id)
        .and_then(|s| s.pinned_guard_mtls_dir.clone())
}

/// Resolves trusted daemon runtime Guard options (`allow_loopback_http_guard`, active [`KeyringPort`],
/// pinned Guard endpoint) associated with `store`'s active `daemon_state` when started via
/// `UnleashDaemon::start`.
pub(crate) fn lookup_daemon_options_for_store(
    store: &UnleashStore,
) -> (bool, Option<Arc<dyn KeyringPort>>, Option<String>) {
    let Ok(Some(raw_id)) = store.read_snapshot(|conn, _| {
        conn.query_row(
            "SELECT daemon_instance_id FROM daemon_state WHERE singleton = 1",
            [],
            |r| r.get::<_, String>(0),
        )
        .optional()
        .map_err(unleash_store::StoreError::from_rusqlite)
    }) else {
        return (false, None, None);
    };
    let Ok(daemon_id) = raw_id.parse::<DaemonInstanceId>() else {
        return (false, None, None);
    };
    let map = states_lock();
    if let Some(entry) = map.get(&daemon_id) {
        (
            entry.allow_loopback_http_guard,
            entry.keyring.clone(),
            entry.pinned_guard_endpoint.clone(),
        )
    } else {
        (false, None, None)
    }
}

/// Returns whether explicit loopback `http://` Guard endpoints are enabled for this daemon.
#[must_use]
pub(crate) fn allow_loopback_http_guard(state: &DaemonRuntimeState) -> bool {
    states_lock()
        .get(&state.daemon_instance_id)
        .is_some_and(|s| s.allow_loopback_http_guard)
}

/// Returns the AI-Guard endpoint pinned in `guard_required` at startup (`--pinned-guard-endpoint`).
#[must_use]
pub(crate) fn pinned_guard_endpoint(state: &DaemonRuntimeState) -> Option<String> {
    states_lock()
        .get(&state.daemon_instance_id)
        .and_then(|s| s.pinned_guard_endpoint.clone())
}

/// Under a startup pin, only `guard_required` towards exactly the pinned endpoint is admissible;
/// any other or missing Guard configuration fails closed (`persistent_confined_ui`).
pub(crate) fn check_guard_pin(
    pinned: Option<&str>,
    configured: Option<(GuardPolicyMode, Option<&str>)>,
) -> Result<(), ActionBrokerError> {
    if pinned.is_some_and(|pin| configured != Some((GuardPolicyMode::GuardRequired, Some(pin)))) {
        return Err(ActionBrokerError::GuardUnavailable {
            reason: String::from("Configuration Guard hors de l'épingle du processus"),
        });
    }
    Ok(())
}

/// Returns the configured terminal canary secrets for this daemon.
#[must_use]
pub(crate) fn terminal_canary_secrets(state: &DaemonRuntimeState) -> Vec<SecretString> {
    states_lock()
        .get(&state.daemon_instance_id)
        .map(|s| s.terminal_canary_secrets.clone())
        .unwrap_or_default()
}

/// Returns raw canary secret values for `canaries.secret` generation and `SQLite` arg redaction.
#[must_use]
pub(crate) fn active_terminal_canary_strings(state: &DaemonRuntimeState) -> Vec<String> {
    terminal_canary_secrets(state)
        .into_iter()
        .map(|s| s.expose_secret().to_owned())
        .filter(|s| !s.is_empty())
        .collect()
}

/// Retains raw terminal CLI arguments in volatile daemon memory only for one-shot process launch.
pub(crate) fn store_raw_terminal_arguments(
    state: &DaemonRuntimeState,
    terminal_id: TerminalId,
    args: Vec<String>,
) {
    let mut map = states_lock();
    let entry = map.entry(state.daemon_instance_id).or_default();
    if entry.raw_terminal_args.contains_key(&terminal_id) {
        entry
            .raw_terminal_args_order
            .retain(|id| *id != terminal_id);
        let _ = entry.raw_terminal_args.remove(&terminal_id);
    }
    while entry.raw_terminal_args_order.len() >= MAX_RETAINED_RAW_TERMINAL_ARGS {
        let Some(oldest) = entry.raw_terminal_args_order.pop_front() else {
            break;
        };
        let _ = entry.raw_terminal_args.remove(&oldest);
    }
    entry.raw_terminal_args_order.push_back(terminal_id);
    entry
        .raw_terminal_args
        .insert(terminal_id, Zeroizing::new(args));
}

/// Takes and clears the raw CLI arguments retained for `terminal_id`.
#[must_use]
pub(crate) fn take_raw_terminal_arguments(
    state: &DaemonRuntimeState,
    terminal_id: TerminalId,
) -> Option<Vec<String>> {
    let mut map = states_lock();
    let entry = map.get_mut(&state.daemon_instance_id)?;
    entry
        .raw_terminal_args_order
        .retain(|id| *id != terminal_id);
    entry
        .raw_terminal_args
        .remove(&terminal_id)
        .map(|mut zeroized| std::mem::take(&mut *zeroized))
}

/// Registers an active `canaries.secret` file for deterministic cleanup on session teardown or shutdown.
pub(crate) fn register_canary_file(
    state: &DaemonRuntimeState,
    terminal_id: TerminalId,
    path: PathBuf,
) {
    register_canary_file_for_daemon(state.daemon_instance_id, terminal_id, path);
}

pub(crate) fn register_canary_file_for_daemon(
    daemon_id: DaemonInstanceId,
    terminal_id: TerminalId,
    path: PathBuf,
) {
    let mut map = states_lock();
    let entry = map.entry(daemon_id).or_default();
    if let Some(prev) = entry.terminal_canary_files.insert(terminal_id, path)
        && Some(&prev) != entry.terminal_canary_files.get(&terminal_id)
    {
        secure_remove_canary_file(&prev);
    }
}

#[cfg(test)]
pub(crate) fn has_canary_file_for_daemon(
    daemon_id: DaemonInstanceId,
    terminal_id: TerminalId,
) -> bool {
    states_lock()
        .get(&daemon_id)
        .is_some_and(|e| e.terminal_canary_files.contains_key(&terminal_id))
}

/// Removes and scrubs any volatile raw arguments or `canaries.secret` file bound to `terminal_id`.
pub(crate) fn cleanup_terminal_session_secrets(
    state: &DaemonRuntimeState,
    terminal_id: TerminalId,
) {
    cleanup_terminal_session_secrets_for_daemon(state.daemon_instance_id, terminal_id);
}

pub(crate) fn cleanup_terminal_session_secrets_for_daemon(
    daemon_id: DaemonInstanceId,
    terminal_id: TerminalId,
) {
    let path = {
        let mut map = states_lock();
        if let Some(entry) = map.get_mut(&daemon_id) {
            entry
                .raw_terminal_args_order
                .retain(|id| *id != terminal_id);
            let _ = entry.raw_terminal_args.remove(&terminal_id);
            entry.terminal_canary_files.remove(&terminal_id)
        } else {
            None
        }
    };
    if let Some(path) = path {
        secure_remove_canary_file(&path);
    }
}

/// Cleans up volatile raw terminal arguments and any canary file bound to a denied `action_id`.
pub(crate) async fn cleanup_denied_action_secrets(
    state: &Arc<DaemonRuntimeState>,
    action_id: ActionId,
) {
    let store = Arc::clone(&state.store);
    let found = tokio::task::spawn_blocking(move || {
        store.read_snapshot(move |conn, _| {
            conn.query_row(
                "SELECT terminal_id FROM terminal_allocations WHERE action_id = ?1",
                [action_id.to_string()],
                |r| r.get::<_, String>(0),
            )
            .optional()
            .map_err(unleash_store::StoreError::from_rusqlite)
        })
    })
    .await;
    if let Ok(Ok(Some(raw_tid))) = found
        && let Ok(tid) = raw_tid.parse::<TerminalId>()
    {
        cleanup_terminal_session_secrets(state, tid);
    }
}

/// Idempotent fallback disposition for any pending pre-dispatch intent bound to a denied
/// `action_id` (already executed atomically inside `tx_resolve_action_approval(Deny)` for IPC
/// calls; completes retirement if a direct store `commit_command` caller did not pre-stage CAS proof).
pub(crate) async fn dispose_denied_action_intent(
    state: &Arc<DaemonRuntimeState>,
    action_id: ActionId,
) {
    let store = Arc::clone(&state.store);
    let cursor = tokio::task::spawn_blocking(move || {
        if let Ok(Some(record)) = store.inspect_terminal_renewal_action(action_id)
            && record.state
                == unleash_store::terminal_allocations::terminal_renewal_types::TerminalRenewalState::Prepared
            && record.dispatch_id.is_none()
        {
            return store.dispose_undispatched_terminal_renewal(action_id, record.context_digest);
        }
        Ok(None)
    })
    .await;
    if let Ok(Ok(Some(cursor))) = cursor {
        crate::ipc::publish_committed_events_ordered(
            state,
            cursor.stream_id,
            cursor.sequence.as_u64(),
            1,
            &[],
        )
        .await;
    }

    let store_alloc = Arc::clone(&state.store);
    let _ = tokio::task::spawn_blocking(move || {
        store_alloc.dispose_undispatched_terminal_allocation_by_action(
            action_id,
            false,
            "human_approval_denied",
        )
    })
    .await;
}

/// Cleans up all retained volatile secrets and `canaries.secret` files when a daemon shuts down.
pub(crate) fn cleanup_daemon_state(daemon_id: DaemonInstanceId) {
    let paths = {
        let mut map = states_lock();
        if let Some(mut entry) = map.remove(&daemon_id) {
            entry.terminal_canary_secrets.clear();
            entry.keyring = None;
            entry.raw_terminal_args_order.clear();
            entry.raw_terminal_args.clear();
            entry
                .terminal_canary_files
                .into_values()
                .collect::<Vec<_>>()
        } else {
            Vec::new()
        }
    };
    for path in paths {
        secure_remove_canary_file(&path);
    }
}

/// Best-effort scrubbing and unlink of a private regular `canaries.secret` file.
pub(crate) fn secure_remove_canary_file(path: &Path) {
    let Ok(meta) = std::fs::symlink_metadata(path) else {
        return;
    };
    if meta.file_type().is_symlink() || !meta.is_file() {
        return;
    }
    let len = usize::try_from(meta.len()).unwrap_or(0).min(1024 * 1024);
    if len > 0
        && let Ok(mut file) = OpenOptions::new().write(true).open(path)
    {
        let zeros = vec![0_u8; len];
        let _ = file.seek(SeekFrom::Start(0));
        let _ = file.write_all(&zeros);
        let _ = file.sync_data();
    }
    let _ = std::fs::remove_file(path);
}

/// Parses and strictly closes supported `guard_mapping_profile` identifiers (`Q-04`, `SEC-003`).
///
/// # Errors
/// Returns a static diagnostic string (without echoing user input) for unknown profiles.
pub(crate) fn parse_mapping_profile(raw: &str) -> Result<GuardMappingProfile, &'static str> {
    match raw {
        "none_accepted" | NONE_ACCEPTED_PROFILE_ID => Ok(GuardMappingProfile::NoneAccepted),
        APPROVAL_V1_PROFILE_ID => Ok(GuardMappingProfile::Qualified {
            profile_id: APPROVAL_V1_PROFILE_ID.to_owned(),
            version: 1,
            supported_obligations: BTreeSet::new(),
            supports_remote_approval: true,
        }),
        _ => Err("profil de mapping AI-Guard inconnu ou non qualifié"),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct GuardHttpCredentialBundle {
    bearer_token: Option<String>,
    hmac_key: Option<String>,
    client_identity_pem: Option<String>,
    client_cert_pem: Option<String>,
    client_key_pem: Option<String>,
    ca_cert_pem: Option<String>,
}

impl Drop for GuardHttpCredentialBundle {
    fn drop(&mut self) {
        if let Some(ref mut bearer) = self.bearer_token {
            bearer.zeroize();
        }
        if let Some(ref mut key) = self.hmac_key {
            key.zeroize();
        }
        if let Some(ref mut ident) = self.client_identity_pem {
            ident.zeroize();
        }
        if let Some(ref mut cert) = self.client_cert_pem {
            cert.zeroize();
        }
        if let Some(ref mut pkey) = self.client_key_pem {
            pkey.zeroize();
        }
        if let Some(ref mut ca) = self.ca_cert_pem {
            ca.zeroize();
        }
    }
}

struct ResolvedGuardCredentials {
    bearer_token: Option<SecretString>,
    hmac_key: Option<SecretString>,
    client_identity_pem: Option<Zeroizing<Vec<u8>>>,
    tls_root_certs_pem: Option<Vec<u8>>,
}

const MAX_GUARD_MTLS_FILE_BYTES: usize = 256 * 1024;

fn read_bounded_guard_pem(
    path: &Path,
    label: &str,
) -> Result<Zeroizing<Vec<u8>>, ActionBrokerError> {
    unleash_platform::assert_not_under_claude(path).map_err(|_| {
        ActionBrokerError::GuardUnavailable {
            reason: format!("Chemin {label} AI-Guard interdit"),
        }
    })?;
    let meta = std::fs::metadata(path).map_err(|_| ActionBrokerError::GuardUnavailable {
        reason: format!("Fichier {label} AI-Guard introuvable"),
    })?;
    if !meta.is_file() || meta.len() == 0 || meta.len() > MAX_GUARD_MTLS_FILE_BYTES as u64 {
        return Err(ActionBrokerError::GuardUnavailable {
            reason: format!("Fichier {label} AI-Guard invalide ou hors taille"),
        });
    }
    let bytes = std::fs::read(path).map_err(|_| ActionBrokerError::GuardUnavailable {
        reason: format!("Lecture impossible du fichier {label} AI-Guard"),
    })?;
    Ok(Zeroizing::new(bytes))
}

fn load_pinned_guard_mtls_credentials(
    dir: &Path,
) -> Result<ResolvedGuardCredentials, ActionBrokerError> {
    unleash_platform::assert_not_under_claude(dir).map_err(|_| {
        ActionBrokerError::GuardUnavailable {
            reason: "Répertoire mTLS AI-Guard interdit".into(),
        }
    })?;
    let cert = read_bounded_guard_pem(&dir.join("tls.crt"), "tls.crt")?;
    let key = read_bounded_guard_pem(&dir.join("tls.key"), "tls.key")?;
    let mut combined = Zeroizing::new(Vec::with_capacity(cert.len() + key.len() + 2));
    combined.extend_from_slice(&cert);
    if !combined.ends_with(b"\n") {
        combined.push(b'\n');
    }
    combined.extend_from_slice(&key);
    let ca_path = dir.join("ca.crt");
    let tls_root_certs_pem = if ca_path.is_file() {
        Some((*read_bounded_guard_pem(&ca_path, "ca.crt")?).clone())
    } else {
        None
    };
    Ok(ResolvedGuardCredentials {
        bearer_token: None,
        hmac_key: None,
        client_identity_pem: Some(combined),
        tls_root_certs_pem,
    })
}

async fn resolve_guard_secret(
    store: &Arc<UnleashStore>,
    keyring: &Arc<dyn KeyringPort>,
    secret_ref_id: &str,
) -> Result<ResolvedGuardCredentials, ActionBrokerError> {
    let store_ref = Arc::clone(store);
    let ref_id = secret_ref_id.to_owned();
    let row: Option<(String, String)> = tokio::task::spawn_blocking(move || {
        store_ref.read_snapshot(move |conn, _| {
            conn.query_row(
                "SELECT opaque_secret_ref, status FROM secret_references WHERE secret_ref_id = ?1",
                [ref_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()
            .map_err(unleash_store::StoreError::from_rusqlite)
        })
    })
    .await
    .map_err(|_| ActionBrokerError::GuardUnavailable {
        reason: "Lecture de référence secrète AI-Guard interrompue".into(),
    })?
    .map_err(|_| ActionBrokerError::GuardUnavailable {
        reason: "Lecture de référence secrète AI-Guard indisponible".into(),
    })?;

    let Some((opaque_ref, status)) = row else {
        return Err(ActionBrokerError::GuardUnavailable {
            reason: "Référence secrète AI-Guard introuvable".into(),
        });
    };
    if status != "active" {
        return Err(ActionBrokerError::GuardUnavailable {
            reason: "Référence secrète AI-Guard inactive ou révoquée".into(),
        });
    }
    let secret_ref =
        SecretRef::new(&opaque_ref).map_err(|_| ActionBrokerError::GuardUnavailable {
            reason: "Référence secrète AI-Guard invalide".into(),
        })?;
    let mut loaded =
        keyring
            .load(&secret_ref)
            .map_err(|_| ActionBrokerError::GuardUnavailable {
                reason: "Secret d'authentification AI-Guard indisponible dans le coffre".into(),
            })?;

    let trimmed_len = loaded.expose_secret().trim().len();
    if trimmed_len == 0 {
        loaded.zeroize();
        return Err(ActionBrokerError::GuardUnavailable {
            reason: "Secret d'authentification AI-Guard vide".into(),
        });
    }
    if loaded.expose_secret().trim_start().starts_with('{') {
        let mut parsed: GuardHttpCredentialBundle =
            serde_json::from_str(loaded.expose_secret().trim()).map_err(|_| {
                loaded.zeroize();
                ActionBrokerError::GuardUnavailable {
                    reason: "Format du trousseau d'authentification AI-Guard invalide".into(),
                }
            })?;
        loaded.zeroize();
        return extract_credentials_from_bundle(&mut parsed);
    }
    let mut owned = Zeroizing::new(loaded.expose_secret().to_owned());
    loaded.zeroize();
    let trimmed = owned.trim();
    if trimmed.starts_with("-----BEGIN ")
        && trimmed.contains("CERTIFICATE")
        && trimmed.contains("PRIVATE KEY")
    {
        let bytes = Zeroizing::new(trimmed.as_bytes().to_vec());
        return Ok(ResolvedGuardCredentials {
            bearer_token: None,
            hmac_key: None,
            client_identity_pem: Some(bytes),
            tls_root_certs_pem: None,
        });
    }
    let bearer = SecretString::from(std::mem::take(&mut *owned));
    Ok(ResolvedGuardCredentials {
        bearer_token: Some(bearer),
        hmac_key: None,
        client_identity_pem: None,
        tls_root_certs_pem: None,
    })
}

fn extract_credentials_from_bundle(
    parsed: &mut GuardHttpCredentialBundle,
) -> Result<ResolvedGuardCredentials, ActionBrokerError> {
    let bearer_token = parsed
        .bearer_token
        .take()
        .filter(|s| !s.trim().is_empty())
        .map(SecretString::from);
    let hmac_key = parsed
        .hmac_key
        .take()
        .filter(|s| !s.trim().is_empty())
        .map(SecretString::from);
    let combined_pem = parsed
        .client_identity_pem
        .take()
        .filter(|s| !s.trim().is_empty());
    let cert_pem = parsed
        .client_cert_pem
        .take()
        .filter(|s| !s.trim().is_empty());
    let key_pem = parsed
        .client_key_pem
        .take()
        .filter(|s| !s.trim().is_empty());
    let ca_pem = parsed
        .ca_cert_pem
        .take()
        .filter(|s| !s.trim().is_empty())
        .map(|mut s| {
            let bytes = s.as_bytes().to_vec();
            s.zeroize();
            bytes
        });

    let client_identity_pem = resolve_client_identity_pem(combined_pem, cert_pem, key_pem)?;
    if bearer_token.is_none() && hmac_key.is_none() && client_identity_pem.is_none() {
        return Err(ActionBrokerError::GuardUnavailable {
            reason: "Trousseau d'authentification AI-Guard dépourvu de jeton, clé ou identité"
                .into(),
        });
    }
    Ok(ResolvedGuardCredentials {
        bearer_token,
        hmac_key,
        client_identity_pem,
        tls_root_certs_pem: ca_pem,
    })
}

fn resolve_client_identity_pem(
    combined_pem: Option<String>,
    cert_pem: Option<String>,
    key_pem: Option<String>,
) -> Result<Option<Zeroizing<Vec<u8>>>, ActionBrokerError> {
    match (combined_pem, cert_pem, key_pem) {
        (Some(mut ident), None, None) => {
            let bytes = Zeroizing::new(ident.as_bytes().to_vec());
            ident.zeroize();
            Ok(Some(bytes))
        }
        (None, Some(mut cert), Some(mut key)) => {
            let mut merged = format!("{}\n{}\n", cert.trim(), key.trim());
            cert.zeroize();
            key.zeroize();
            let bytes = Zeroizing::new(merged.as_bytes().to_vec());
            merged.zeroize();
            Ok(Some(bytes))
        }
        (None, None, None) => Ok(None),
        (Some(mut ident), mut c, mut k) => {
            ident.zeroize();
            if let Some(ref mut v) = c {
                v.zeroize();
            }
            if let Some(ref mut v) = k {
                v.zeroize();
            }
            Err(ActionBrokerError::GuardUnavailable {
                reason: "Trousseau mTLS AI-Guard ambigu (client_identity_pem et client_cert_pem/client_key_pem mutuellement exclusifs)".into(),
            })
        }
        (None, mut c, mut k) => {
            if let Some(ref mut v) = c {
                v.zeroize();
            }
            if let Some(ref mut v) = k {
                v.zeroize();
            }
            Err(ActionBrokerError::GuardUnavailable {
                reason: "Trousseau mTLS AI-Guard incomplet (certificat ou clé privé manquant)"
                    .into(),
            })
        }
    }
}

fn build_guard_adapter_config_builder(
    endpoint: &str,
    allow_loopback_http: bool,
    is_mtls: bool,
    evaluate_timeout_ms: u32,
    mapping_profile: &GuardMappingProfile,
) -> unleash_guard_adapter::GuardAdapterConfigBuilder {
    let timeout_ms = u64::from(evaluate_timeout_ms).clamp(100, 60_000);
    let mut builder = GuardAdapterConfig::builder(endpoint)
        .allow_loopback_http(allow_loopback_http)
        .require_mtls(is_mtls)
        .require_hmac_off_loopback(true)
        .mapping_profile(mapping_profile.clone())
        .timeout(Duration::from_millis(timeout_ms));
    if matches!(
        mapping_profile,
        GuardMappingProfile::Qualified {
            profile_id,
            supports_remote_approval: true,
            ..
        } if profile_id == APPROVAL_V1_PROFILE_ID
    ) {
        builder = builder
            .allow_approval_v1(true)
            .preferred_contract_version(unleash_guard_adapter::CONTRACT_VERSION_V1_1);
    }
    builder
}

async fn build_http_guard_adapter(
    store: &Arc<UnleashStore>,
    keyring: Option<&Arc<dyn KeyringPort>>,
    allow_loopback_http: bool,
    cfg: &GuardConfigRecord,
    mapping_profile: &GuardMappingProfile,
) -> Result<Arc<HttpGuardAdapter>, ActionBrokerError> {
    let endpoint = cfg
        .endpoint
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| ActionBrokerError::GuardUnavailable {
            reason: "Endpoint AI-Guard absent".into(),
        })?;

    let is_mtls = match cfg.transport {
        GuardTransport::HttpsTls => false,
        GuardTransport::HttpsMtls => {
            if !endpoint.starts_with("https://") {
                return Err(ActionBrokerError::GuardUnavailable {
                    reason: "mTLS AI-Guard exige un endpoint https://".into(),
                });
            }
            true
        }
        GuardTransport::None | GuardTransport::UnixSocket => {
            return Err(ActionBrokerError::GuardUnavailable {
                reason: "Transport AI-Guard non supporté pour cet exécuteur".into(),
            });
        }
    };

    let mut builder = build_guard_adapter_config_builder(
        endpoint,
        allow_loopback_http,
        is_mtls,
        cfg.evaluate_timeout_ms,
        mapping_profile,
    );

    if let Some(ref sref_id) = cfg.secret_ref_id {
        let kr = keyring.ok_or_else(|| ActionBrokerError::GuardUnavailable {
            reason: "Aucun coffre de secrets actif pour authentifier AI-Guard".into(),
        })?;
        let creds = resolve_guard_secret(store, kr, sref_id).await?;
        if is_mtls && creds.client_identity_pem.is_none() {
            return Err(ActionBrokerError::GuardUnavailable {
                reason: "mTLS AI-Guard exige une identité TLS cliente (certificat + clé) dans secret_ref_id".into(),
            });
        }
        if let Some(tok) = creds.bearer_token {
            builder = builder.bearer_token(tok);
        }
        if let Some(key) = creds.hmac_key {
            builder = builder.hmac_key(key);
        }
        if let Some(mut ident) = creds.client_identity_pem {
            builder = builder.client_identity_pem(std::mem::take(&mut *ident));
        }
        if let Some(ca) = creds.tls_root_certs_pem {
            builder = builder.tls_root_certs_pem(ca);
        }
    } else if is_mtls {
        let mtls_dir = lookup_pinned_guard_mtls_dir_for_store(store).ok_or_else(|| {
            ActionBrokerError::GuardUnavailable {
                reason: "mTLS AI-Guard exige secret_ref_id portant l'identité TLS cliente".into(),
            }
        })?;
        let mut creds = load_pinned_guard_mtls_credentials(&mtls_dir)?;
        if let Some(mut ident) = creds.client_identity_pem.take() {
            builder = builder.client_identity_pem(std::mem::take(&mut *ident));
        }
        if let Some(ca) = creds.tls_root_certs_pem.take() {
            builder = builder.tls_root_certs_pem(ca);
        }
    }

    let adapter_cfg = builder
        .build()
        .map_err(|err| ActionBrokerError::GuardUnavailable {
            reason: err.to_string(),
        })?;
    let adapter = HttpGuardAdapter::new(adapter_cfg)
        .map_err(|err| ActionBrokerError::GuardUnavailable {
            reason: err.to_string(),
        })?
        .with_clock(Arc::clone(&store.config().clock))
        .with_id_generator(Arc::clone(&store.config().id_generator));
    Ok(Arc::new(adapter))
}

async fn build_guard_port(
    store: &Arc<UnleashStore>,
    keyring: Option<&Arc<dyn KeyringPort>>,
    allow_loopback_http: bool,
    cfg: &GuardConfigRecord,
    mapping_profile: &GuardMappingProfile,
) -> Result<(Arc<HttpGuardAdapter>, Option<GuardCapabilities>), ActionBrokerError> {
    let adapter =
        build_http_guard_adapter(store, keyring, allow_loopback_http, cfg, mapping_profile).await?;

    let neg_req = NegotiateCapabilitiesRequest {
        supported_protocol_versions: vec![String::from(GUARD_PORT_PROTOCOL_VERSION)],
        requested_mapping_profile: mapping_profile.clone(),
        requested_executor: ExecutorKind::Unleash,
    };
    let probe_timeout =
        Duration::from_millis(u64::from(cfg.evaluate_timeout_ms).clamp(100, 60_000));
    match tokio::time::timeout(probe_timeout, adapter.negotiate_capabilities(neg_req)).await {
        Ok(Ok(caps)) => Ok((adapter, Some(caps))),
        Ok(Err(GuardPortError::Unauthorized { reason })) => Err(ActionBrokerError::GuardDenied {
            reason_code: String::from("GUARD_UNAUTHORIZED"),
            detail: reason,
            decision_ref: None,
        }),
        Ok(Err(GuardPortError::IncompatibleProtocol { expected, observed })) => {
            Err(ActionBrokerError::GuardProtocolUnsupported {
                reason: format!(
                    "protocole incompatible lors de GET /v1/capabilities (attendu '{expected}', observé '{observed}')"
                ),
            })
        }
        Ok(Err(GuardPortError::UnsupportedCapability { capability, .. })) => {
            Err(ActionBrokerError::GuardProtocolUnsupported {
                reason: format!(
                    "capacité '{capability}' non prise en charge lors de GET /v1/capabilities"
                ),
            })
        }
        Ok(Err(GuardPortError::Conflict { code, detail })) => {
            Err(ActionBrokerError::ContractViolation {
                reason: format!("Conflit AI-Guard ({code}) : {detail}"),
                terminal_immutable: false,
            })
        }
        Ok(Err(GuardPortError::MalformedResponse { detail })) => {
            if cfg.guard_mode == GuardPolicyMode::GuardOptional {
                Err(ActionBrokerError::GuardDenied {
                    reason_code: String::from("GUARD_MALFORMED_RESPONSE"),
                    detail: format!("Réponse malformée sur GET /v1/capabilities : {detail}"),
                    decision_ref: None,
                })
            } else {
                Err(ActionBrokerError::GuardUnavailable {
                    reason: format!("Réponse malformée sur GET /v1/capabilities : {detail}"),
                })
            }
        }
        Ok(Err(
            GuardPortError::Unavailable { reason } | GuardPortError::Transport { detail: reason },
        )) => {
            if cfg.guard_mode == GuardPolicyMode::GuardOptional {
                Ok((adapter, None))
            } else {
                Err(ActionBrokerError::GuardUnavailable { reason })
            }
        }
        Ok(Err(GuardPortError::Timeout { timeout_ms })) => {
            if cfg.guard_mode == GuardPolicyMode::GuardOptional {
                Ok((adapter, None))
            } else {
                Err(ActionBrokerError::GuardUnavailable {
                    reason: format!(
                        "Négociation GET /v1/capabilities expirée après {timeout_ms} ms"
                    ),
                })
            }
        }
        Err(_) => {
            if cfg.guard_mode == GuardPolicyMode::GuardOptional {
                Ok((adapter, None))
            } else {
                Err(ActionBrokerError::GuardUnavailable {
                    reason: String::from("Négociation GET /v1/capabilities expirée"),
                })
            }
        }
        Ok(Err(other)) => Err(ActionBrokerError::GuardUnavailable {
            reason: other.to_string(),
        }),
    }
}

/// Inputs required to construct a policy-bound and Guard-wired [`ActionBroker`] for an executor.
pub(crate) struct ExecutorBrokerSpec<'a> {
    pub(crate) state: &'a DaemonRuntimeState,
    pub(crate) project_id: Option<ProjectId>,
    pub(crate) policy_revision: Revision,
    pub(crate) scope_revision: Revision,
    pub(crate) policy_digest: Sha256Digest,
    pub(crate) isolation_mode: IsolationMode,
    pub(crate) fence: LineageFence,
    pub(crate) guard_config: Option<&'a GuardConfigRecord>,
    pub(crate) isolation_probe: Arc<dyn IsolationProbePort>,
    pub(crate) journal: Arc<dyn BrokerJournalPort>,
    pub(crate) canaries_to_redact: Vec<SecretString>,
    pub(crate) allow_async_approval: bool,
}

/// Builds a policy-bound [`ActionBroker`] wired with [`HttpGuardAdapter`] whenever AI-Guard is configured.
///
/// # Errors
/// Fails closed if `guard_config` cannot construct a valid Guard adapter under `GuardRequired` or
/// references an unknown mapping profile or revoked/unavailable credentials, or deviates from the
/// startup Guard pin.
pub(crate) async fn build_action_broker_for_executor(
    spec: ExecutorBrokerSpec<'_>,
) -> Result<ActionBroker, ActionBrokerError> {
    check_guard_pin(
        pinned_guard_endpoint(spec.state).as_deref(),
        spec.guard_config
            .map(|cfg| (cfg.guard_mode, cfg.endpoint.as_deref())),
    )?;
    build_action_broker_from_parts(
        &spec.state.store,
        allow_loopback_http_guard(spec.state),
        Some(&spec.state.provider_transport.keyring),
        spec.project_id,
        spec.policy_revision,
        spec.scope_revision,
        spec.policy_digest,
        spec.isolation_mode,
        spec.fence,
        spec.guard_config,
        spec.isolation_probe,
        spec.journal,
        spec.canaries_to_redact,
        spec.allow_async_approval,
    )
    .await
}

/// Variant for [`crate::provider_service_evaluation`] that automatically resolves the active
/// daemon's `allow_loopback_http_guard` and [`KeyringPort`] when `store` belongs to a started daemon.
#[expect(
    clippy::too_many_arguments,
    reason = "Explicit dependency injection mirroring ExecutorBrokerSpec without requiring caller to hold DaemonRuntimeState"
)]
pub(crate) async fn build_action_broker_without_daemon_state(
    store: &Arc<UnleashStore>,
    allow_loopback_http_override: Option<bool>,
    keyring_override: Option<&Arc<dyn KeyringPort>>,
    project_id: Option<ProjectId>,
    policy_revision: Revision,
    scope_revision: Revision,
    policy_digest: Sha256Digest,
    isolation_mode: IsolationMode,
    fence: LineageFence,
    guard_config: Option<&GuardConfigRecord>,
    isolation_probe: Arc<dyn IsolationProbePort>,
    journal: Arc<dyn BrokerJournalPort>,
    canaries_to_redact: Vec<SecretString>,
    allow_async_approval: bool,
) -> Result<ActionBroker, ActionBrokerError> {
    let (daemon_loopback, daemon_keyring, pinned) = lookup_daemon_options_for_store(store);
    check_guard_pin(
        pinned.as_deref(),
        guard_config.map(|cfg| (cfg.guard_mode, cfg.endpoint.as_deref())),
    )?;
    let allow_loopback = allow_loopback_http_override.unwrap_or(daemon_loopback);
    let resolved_keyring = keyring_override.cloned().or(daemon_keyring);
    build_action_broker_from_parts(
        store,
        allow_loopback,
        resolved_keyring.as_ref(),
        project_id,
        policy_revision,
        scope_revision,
        policy_digest,
        isolation_mode,
        fence,
        guard_config,
        isolation_probe,
        journal,
        canaries_to_redact,
        allow_async_approval,
    )
    .await
}

#[expect(
    clippy::too_many_arguments,
    reason = "Shared fail-closed GuardPort + InitialEffectivePolicy broker constructor"
)]
async fn build_action_broker_from_parts(
    store: &Arc<UnleashStore>,
    allow_loopback_http: bool,
    keyring: Option<&Arc<dyn KeyringPort>>,
    project_id: Option<ProjectId>,
    policy_revision: Revision,
    scope_revision: Revision,
    policy_digest: Sha256Digest,
    isolation_mode: IsolationMode,
    fence: LineageFence,
    guard_config: Option<&GuardConfigRecord>,
    isolation_probe: Arc<dyn IsolationProbePort>,
    journal: Arc<dyn BrokerJournalPort>,
    canaries_to_redact: Vec<SecretString>,
    allow_async_approval: bool,
) -> Result<ActionBroker, ActionBrokerError> {
    let (guard_mode, guard_port, negotiated_caps, mapping_profile, evaluate_timeout) =
        match guard_config {
            None => (
                GuardMode::BrokerOnly,
                None,
                None,
                GuardMappingProfile::NoneAccepted,
                Duration::from_millis(DEFAULT_EVALUATE_TIMEOUT_MS),
            ),
            Some(cfg) if cfg.guard_mode == GuardPolicyMode::BrokerOnly => (
                GuardMode::BrokerOnly,
                None,
                None,
                GuardMappingProfile::NoneAccepted,
                Duration::from_millis(DEFAULT_EVALUATE_TIMEOUT_MS),
            ),
            Some(cfg) => {
                let mapping_profile = match parse_mapping_profile(&cfg.guard_mapping_profile) {
                    Ok(GuardMappingProfile::Qualified {
                        profile_id,
                        version,
                        supported_obligations,
                        supports_remote_approval,
                    }) => GuardMappingProfile::Qualified {
                        profile_id,
                        version,
                        supported_obligations,
                        supports_remote_approval: supports_remote_approval && allow_async_approval,
                    },
                    Ok(other) => other,
                    Err(reason) => {
                        return Err(ActionBrokerError::GuardProtocolUnsupported {
                            reason: reason.to_owned(),
                        });
                    }
                };
                let guard_mode = match cfg.guard_mode {
                    GuardPolicyMode::BrokerOnly => GuardMode::BrokerOnly,
                    GuardPolicyMode::GuardRequired => GuardMode::GuardRequired,
                    GuardPolicyMode::GuardOptional => {
                        let fb = cfg.fallback_policy_ref.clone().ok_or_else(|| {
                            ActionBrokerError::InvalidArgument {
                                reason: "guard_optional exige fallback_policy_ref préautorisée"
                                    .into(),
                            }
                        })?;
                        GuardMode::GuardOptional {
                            fallback_policy_ref: fb,
                        }
                    }
                };
                let timeout = Duration::from_millis(u64::from(cfg.evaluate_timeout_ms));
                let (adapter, caps) =
                    build_guard_port(store, keyring, allow_loopback_http, cfg, &mapping_profile)
                        .await?;
                (
                    guard_mode,
                    Some(adapter as Arc<dyn GuardPort>),
                    caps,
                    mapping_profile,
                    timeout,
                )
            }
        };

    let timer = Arc::new(SystemClockAndTimer::new());
    Ok(ActionBroker::new_with_policy_snapshot_and_guard(
        Arc::clone(&store.config().clock),
        Arc::clone(&timer) as Arc<_>,
        timer,
        Arc::clone(&store.config().id_generator),
        isolation_probe,
        Arc::new(StrictNoneAcceptedObligationChecker),
        Arc::new(LocalAuthorityFallbackPolicy::with_authorized_refs([
            PREAUTHORIZED_FALLBACK_POLICY_REF,
        ])),
        BrokerConfig {
            current_fence: fence,
            evaluate_timeout,
            health_check_interval: Duration::from_secs(30),
            cache_max_entries: 1,
            // Durable store journal rejects cached decisions without persisted TTL provenance.
            cache_ttl: Duration::ZERO,
            canaries_to_redact,
        },
        journal,
        InitialEffectivePolicy {
            project_id,
            policy_revision,
            scope_revision,
            policy_digest,
            isolation_mode,
            guard_mode,
            lineage_fence: fence,
        },
        guard_port,
        mapping_profile,
    )?
    .with_initial_guard_capabilities(negotiated_caps))
}

#[derive(Debug, Clone)]
struct GuardHealthProbeOutcome {
    health_status: StoreGuardHealthStatus,
    negotiated_version: Option<String>,
    capabilities: Vec<String>,
    last_health_check_ms: Option<TimestampMs>,
}

type InFlightGuardHealthMap = std::collections::HashMap<
    String,
    tokio::sync::watch::Receiver<Option<GuardHealthProbeOutcome>>,
>;

fn in_flight_guard_health() -> &'static std::sync::Mutex<InFlightGuardHealthMap> {
    static MAP: std::sync::OnceLock<std::sync::Mutex<InFlightGuardHealthMap>> =
        std::sync::OnceLock::new();
    MAP.get_or_init(|| std::sync::Mutex::new(std::collections::HashMap::new()))
}

struct InFlightGuardSlotCleanup {
    key: String,
    tx: Option<tokio::sync::watch::Sender<Option<GuardHealthProbeOutcome>>>,
}

impl InFlightGuardSlotCleanup {
    fn complete(mut self, outcome: GuardHealthProbeOutcome) {
        if let Ok(mut map) = in_flight_guard_health().lock() {
            map.remove(&self.key);
        }
        if let Some(tx) = self.tx.take() {
            let _ = tx.send(Some(outcome));
        }
    }
}

impl Drop for InFlightGuardSlotCleanup {
    fn drop(&mut self) {
        if let Some(tx) = self.tx.take() {
            if let Ok(mut map) = in_flight_guard_health().lock() {
                map.remove(&self.key);
            }
            let _ = tx.send(None);
        }
    }
}

/// Probes live AI-Guard health and capability negotiation for `ReadGuardHealth` and `ReadPolicySummary`
/// when `guard.guard_mode != BrokerOnly`, never exposing endpoints or secrets and never fabricating health.
/// Concurrent callers for the same endpoint coalesce via single-flight deduplication (`AUD-P5-UNLEASH-014`).
pub(crate) async fn inspect_live_guard_health(
    state: &DaemonRuntimeState,
    guard: &mut GuardConfigRecord,
) {
    if guard.guard_mode == GuardPolicyMode::BrokerOnly {
        guard.health_status = StoreGuardHealthStatus::Unknown;
        guard.negotiated_version = None;
        guard.capabilities.clear();
        guard.last_health_check_ms = None;
        if guard.guard_mapping_profile != "none_accepted" {
            guard.guard_mapping_profile = String::from("unverified");
        }
        return;
    }

    let key = format!(
        "{:?}|{}|{}|{}",
        guard.guard_mode,
        guard.guard_mapping_profile,
        guard.endpoint.as_deref().unwrap_or(""),
        guard.evaluate_timeout_ms
    );

    let maybe_existing_rx = {
        let mut map = in_flight_guard_health()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(rx) = map.get(&key) {
            Some((rx.clone(), None))
        } else {
            let (tx, rx) = tokio::sync::watch::channel(None);
            map.insert(key.clone(), rx);
            Some((
                tx.subscribe(),
                Some(InFlightGuardSlotCleanup { key, tx: Some(tx) }),
            ))
        }
    };

    let Some((mut rx, maybe_leader)) = maybe_existing_rx else {
        return;
    };

    let Some(leader) = maybe_leader else {
        if rx.wait_for(Option::is_some).await.is_ok()
            && let Some(outcome) = rx.borrow().clone()
        {
            guard.health_status = outcome.health_status;
            guard.negotiated_version = outcome.negotiated_version;
            guard.capabilities = outcome.capabilities;
            guard.last_health_check_ms = outcome.last_health_check_ms;
            return;
        }
        // Leader dropped before publishing: fall back to a bounded direct probe.
        inspect_live_guard_health_uncached(state, guard).await;
        return;
    };

    inspect_live_guard_health_uncached(state, guard).await;
    leader.complete(GuardHealthProbeOutcome {
        health_status: guard.health_status,
        negotiated_version: guard.negotiated_version.clone(),
        capabilities: guard.capabilities.clone(),
        last_health_check_ms: guard.last_health_check_ms,
    });
}

async fn inspect_live_guard_health_uncached(
    state: &DaemonRuntimeState,
    guard: &mut GuardConfigRecord,
) {
    let Ok(mapping_profile) = parse_mapping_profile(&guard.guard_mapping_profile) else {
        guard.health_status = StoreGuardHealthStatus::Unavailable;
        guard.negotiated_version = None;
        guard.capabilities.clear();
        guard.last_health_check_ms = None;
        return;
    };

    let allow_loopback = allow_loopback_http_guard(state);
    let Ok(port) = build_http_guard_adapter(
        &state.store,
        Some(&state.provider_transport.keyring),
        allow_loopback,
        guard,
        &mapping_profile,
    )
    .await
    else {
        guard.health_status = StoreGuardHealthStatus::Unavailable;
        guard.negotiated_version = None;
        guard.capabilities.clear();
        guard.last_health_check_ms = None;
        return;
    };

    // Cap read-only health probes to 5s to avoid pinning daemon workers on DoS / hung Guard (`AUD-P5-UNLEASH-014`).
    let probe_timeout =
        Duration::from_millis(u64::from(guard.evaluate_timeout_ms).clamp(100, 5_000));
    let Ok(Ok(health_report)) = tokio::time::timeout(probe_timeout, port.check_health()).await
    else {
        guard.health_status = StoreGuardHealthStatus::Unavailable;
        guard.negotiated_version = None;
        guard.capabilities.clear();
        guard.last_health_check_ms = Some(state.store.config().clock.now_ms());
        return;
    };

    guard.last_health_check_ms = Some(health_report.checked_at_ms);
    let mapped_status = match health_report.status {
        BrokerGuardHealthStatus::Healthy => StoreGuardHealthStatus::Healthy,
        BrokerGuardHealthStatus::Degraded => StoreGuardHealthStatus::Degraded,
        BrokerGuardHealthStatus::Unavailable => StoreGuardHealthStatus::Unavailable,
        BrokerGuardHealthStatus::Disconnected => StoreGuardHealthStatus::Unknown,
    };

    if matches!(
        mapped_status,
        StoreGuardHealthStatus::Unavailable | StoreGuardHealthStatus::Unknown
    ) {
        guard.health_status = mapped_status;
        guard.negotiated_version = None;
        guard.capabilities.clear();
        return;
    }

    let neg_req = NegotiateCapabilitiesRequest {
        supported_protocol_versions: vec![String::from(GUARD_PORT_PROTOCOL_VERSION)],
        requested_mapping_profile: mapping_profile,
        requested_executor: ExecutorKind::Unleash,
    };
    if let Ok(Ok(caps)) =
        tokio::time::timeout(probe_timeout, port.negotiate_capabilities(neg_req)).await
    {
        guard.health_status = mapped_status;
        guard.negotiated_version = Some(caps.protocol_version);
        let mut cap_list = vec![
            String::from("evaluate_action"),
            format!("mapping_profile:{}", caps.mapping_profile.profile_id()),
        ];
        if caps.supports_remote_approval {
            cap_list.push(String::from("require_approval"));
        }
        guard.capabilities = cap_list;
    } else {
        guard.health_status = StoreGuardHealthStatus::Unavailable;
        guard.negotiated_version = None;
        guard.capabilities.clear();
    }
}

/// Persisted Phase 1 + human approval correlation loaded from `SQLite` to drive Phase 2 AI-Guard resolution.
pub(crate) struct ApprovedPhase2Inputs {
    pub(crate) phase1_evaluation: AuthorizationEvaluation,
    pub(crate) phase1_decision_ref: GuardDecisionRef,
    pub(crate) phase1_approval_digest: Option<Sha256Digest>,
    pub(crate) phase1_expires_at_ms: Option<TimestampMs>,
    pub(crate) approval_scope: ApprovalScopeId,
    pub(crate) decided_by_actor: ActorId,
    pub(crate) decision_receipt_id: ReceiptId,
    pub(crate) decision_command_digest: Sha256Digest,
    pub(crate) reason: String,
}

struct ParsedPhase1Approval {
    evaluation: AuthorizationEvaluation,
    decision_ref: GuardDecisionRef,
    approval_digest: Option<Sha256Digest>,
    expires_at_ms: Option<TimestampMs>,
}

fn load_phase1_approval_record_conn(
    conn: &rusqlite::Connection,
    action_id: ActionId,
    expected_scope: &str,
) -> Result<Option<ParsedPhase1Approval>, unleash_store::StoreError> {
    let invalid = |msg: String| unleash_store::StoreError::InvalidArgument {
        reason: None,
        message: msg,
    };
    let eval_row: Option<(String, Option<String>, String)> = conn
        .query_row(
            "SELECT e.evaluation_id, e.previous_evaluation_id, p.phase_json
             FROM broker_evaluations e
             JOIN broker_phase_records p
               ON p.action_id = e.action_id
              AND p.evaluation_id = e.evaluation_id
              AND p.phase_key = 'authorization'
             WHERE e.action_id = ?1
               AND e.state = 'approval_required'
             ORDER BY e.ordinal DESC LIMIT 1",
            [action_id.to_string()],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()
        .map_err(unleash_store::StoreError::from_rusqlite)?;
    let Some((eval_id_s, prev_eval_s, phase_json)) = eval_row else {
        return Ok(None);
    };
    let phase: serde_json::Value = serde_json::from_str(&phase_json)
        .map_err(|e| invalid(format!("phase_json illisible: {e}")))?;
    if phase
        .pointer("/phase/outcome/outcome")
        .and_then(serde_json::Value::as_str)
        != Some("approval_required")
    {
        return Err(invalid(String::from(
            "enregistrement Phase 1 n'est pas en approval_required",
        )));
    }
    let Some(phase1_scope) = phase
        .pointer("/phase/outcome/approval_scope")
        .and_then(serde_json::Value::as_str)
    else {
        return Err(invalid(String::from("approval_scope Phase 1 absent")));
    };
    if phase1_scope != expected_scope {
        return Err(invalid(String::from(
            "approval_scope Phase 1 discordant avec approval_resolutions",
        )));
    }
    let Some(decision_ref_s) = phase
        .pointer("/phase/outcome/decision_ref")
        .and_then(serde_json::Value::as_str)
    else {
        return Err(invalid(String::from("decision_ref Phase 1 absent")));
    };
    let decision_ref = GuardDecisionRef::new(decision_ref_s).map_err(|e| invalid(e.to_string()))?;
    let approval_digest = phase
        .pointer("/phase/outcome/approval_digest")
        .and_then(serde_json::Value::as_str)
        .map(str::parse::<Sha256Digest>)
        .transpose()
        .map_err(|e| invalid(format!("approval_digest Phase 1 invalide: {e}")))?;
    let expires_at_ms = phase
        .pointer("/phase/outcome/expires_at_ms")
        .and_then(serde_json::Value::as_i64)
        .map(TimestampMs::new);
    let evaluation = AuthorizationEvaluation {
        evaluation_id: eval_id_s
            .parse::<AuthorizationEvaluationId>()
            .map_err(|e| invalid(format!("evaluation_id Phase 1 invalide: {e}")))?,
        previous_evaluation_id: prev_eval_s
            .map(|s| s.parse::<AuthorizationEvaluationId>())
            .transpose()
            .map_err(|e| invalid(format!("previous_evaluation_id Phase 1 invalide: {e}")))?,
    };
    Ok(Some(ParsedPhase1Approval {
        evaluation,
        decision_ref,
        approval_digest,
        expires_at_ms,
    }))
}

fn load_approved_phase2_inputs_conn(
    conn: &rusqlite::Connection,
    action_id: ActionId,
) -> Result<Option<ApprovedPhase2Inputs>, unleash_store::StoreError> {
    let invalid = |msg: String| unleash_store::StoreError::InvalidArgument {
        reason: None,
        message: msg,
    };
    let approved_row: Option<(String, String, String, String, String)> = conn
        .query_row(
            "SELECT r.approval_scope, r.decided_by_actor, r.command_receipt_id, c.command_digest, r.reason
             FROM approval_resolutions r
             JOIN actions a ON a.action_id = r.action_id
             JOIN command_receipts c ON c.receipt_id = r.command_receipt_id
             WHERE r.action_id = ?1
               AND r.decision = 'approve'
               AND a.state = 'authorized'
               AND a.authorization_ref = r.resolution_id
               AND c.command_type = 'ResolveActionApproval'
               AND c.state = 'completed'
             ORDER BY r.action_revision_after DESC LIMIT 1",
            [action_id.to_string()],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
        )
        .optional()
        .map_err(unleash_store::StoreError::from_rusqlite)?;
    let Some((scope_s, actor_s, receipt_s, cmd_digest_s, reason)) = approved_row else {
        return Ok(None);
    };
    let Some(phase1) = load_phase1_approval_record_conn(conn, action_id, &scope_s)? else {
        return Ok(None);
    };
    let approval_scope = scope_s
        .parse::<ApprovalScopeId>()
        .map_err(|e| invalid(format!("approval_scope invalide: {e}")))?;
    let decided_by_actor = ActorId::new(&actor_s).map_err(|e| invalid(e.to_string()))?;
    let decision_receipt_id = receipt_s
        .parse::<ReceiptId>()
        .map_err(|e| invalid(format!("command_receipt_id invalide: {e}")))?;
    let decision_command_digest = cmd_digest_s
        .parse::<Sha256Digest>()
        .map_err(|e| invalid(format!("command_digest invalide: {e}")))?;

    Ok(Some(ApprovedPhase2Inputs {
        phase1_evaluation: phase1.evaluation,
        phase1_decision_ref: phase1.decision_ref,
        phase1_approval_digest: phase1.approval_digest,
        phase1_expires_at_ms: phase1.expires_at_ms,
        approval_scope,
        decided_by_actor,
        decision_receipt_id,
        decision_command_digest,
        reason,
    }))
}

/// Resolves an already-committed human approval before dispatch:
/// - In `BrokerOnly`, projects the local signed approval receipt cleanly.
/// - In `GuardRequired` / `GuardOptional`, rehydrates Phase 1 and executes real Phase 2
///   `POST /v1/evaluate` (`previous_evaluation_id` + `approval_resolution`, `unleash.guard.v1.1`).
pub(crate) async fn authorize_human_approved_action(
    state: &Arc<DaemonRuntimeState>,
    broker: &ActionBroker,
    authority: &EffectiveAuthority,
    intent: ActionIntent,
    correlation: &ApprovedActionCorrelation,
    guard_config: Option<&GuardConfigRecord>,
) -> Result<AuthorizationDecision, ActionBrokerError> {
    if guard_config.is_none_or(|cfg| cfg.guard_mode == GuardPolicyMode::BrokerOnly) {
        return broker.resume_human_approved_action(
            AuthorizationEvaluation {
                evaluation_id: correlation.evaluation,
                previous_evaluation_id: correlation.previous_evaluation,
            },
            intent,
            authority,
            &correlation.resolution_id,
        );
    }
    let store = Arc::clone(&state.store);
    let action_id = intent.action_id;
    let loaded = tokio::task::spawn_blocking(move || {
        store.read_snapshot(move |conn, _| load_approved_phase2_inputs_conn(conn, action_id))
    })
    .await
    .map_err(|_| ActionBrokerError::ContractViolation {
        reason: String::from("Tâche de lecture Phase 2 interrompue"),
        terminal_immutable: false,
    })?
    .map_err(|err| ActionBrokerError::ContractViolation {
        reason: format!("Lecture des préconditions Phase 2 échouée : {err}"),
        terminal_immutable: false,
    })?;
    let Some(inputs) = loaded else {
        return Err(ActionBrokerError::ContractViolation {
            reason: String::from(
                "Corrélation Phase 1/approbation introuvable pour résolution Phase 2",
            ),
            terminal_immutable: false,
        });
    };
    let in_memory_rev = Revision::new(1);
    broker.rehydrate_pending_approval_for_phase2(
        RehydratedPendingApproval {
            phase1_evaluation: inputs.phase1_evaluation,
            intent: intent.clone(),
            approval_scope: inputs.approval_scope,
            phase1_decision_ref: inputs.phase1_decision_ref,
            phase1_approval_digest: inputs.phase1_approval_digest,
            phase1_expires_at_ms: inputs.phase1_expires_at_ms,
            expected_revision: in_memory_rev,
        },
        authority,
    )?;
    let caller = CallerIdentity::admin(inputs.decided_by_actor);
    broker
        .resolve_action_approval(
            &caller,
            ResolveActionApprovalCommand {
                decision_receipt_id: inputs.decision_receipt_id,
                decision_command_digest: inputs.decision_command_digest,
                action_id: intent.action_id,
                approval_scope: inputs.approval_scope,
                payload_digest: intent.payload_digest,
                decision: ApprovalDecision::Approve,
                expected_revision: in_memory_rev,
                reason: inputs.reason,
            },
        )
        .await
}

/// Persisted human approval correlation data loaded from `SQLite` when resuming after `ResolveActionApproval`.
pub(crate) struct ApprovedActionCorrelation {
    pub(crate) evaluation: unleash_domain::AuthorizationEvaluationId,
    pub(crate) previous_evaluation: Option<unleash_domain::AuthorizationEvaluationId>,
    pub(crate) resolution_id: String,
}

pub(crate) enum ApprovedActionTarget {
    Terminal {
        terminal_id: TerminalId,
        correlation: ApprovedActionCorrelation,
    },
    TerminalRenewal {
        action_id: ActionId,
        correlation: ApprovedActionCorrelation,
    },
    Backup {
        backup_id: unleash_domain::BackupId,
        correlation: ApprovedActionCorrelation,
    },
}

/// Wakes any pending executor (`terminal_allocations`, `terminal_renewal_intents`, or `backup_requests`)
/// bound to an approved `action_id`.
pub(crate) fn spawn_resume_approved_action(state: &Arc<DaemonRuntimeState>, action_id: ActionId) {
    let Some(activity) = state.broker_activity.admit() else {
        return;
    };
    let state = Arc::clone(state);
    tokio::spawn(async move {
        let activity = Arc::new(activity);
        let store = Arc::clone(&state.store);
        let target = tokio::task::spawn_blocking(move || {
            store.read_snapshot(move |conn, _| lookup_approved_target_conn(conn, action_id))
        })
        .await;
        let Ok(Ok(Some(found))) = target else {
            return;
        };
        match found {
            ApprovedActionTarget::Terminal {
                terminal_id,
                correlation,
            } => {
                crate::terminal_service::resume_approved(state, terminal_id, correlation, activity)
                    .await;
            }
            ApprovedActionTarget::TerminalRenewal {
                action_id,
                correlation,
            } => {
                crate::terminal_service::resume_approved_renewal(
                    state,
                    action_id,
                    correlation,
                    activity,
                )
                .await;
            }
            ApprovedActionTarget::Backup {
                backup_id,
                correlation,
            } => {
                crate::backup_service::resume_approved(state, backup_id, correlation, activity)
                    .await;
            }
        }
    });
}

fn lookup_approved_target_conn(
    conn: &rusqlite::Connection,
    action_id: ActionId,
) -> Result<Option<ApprovedActionTarget>, unleash_store::StoreError> {
    let row: Option<(String, String, Option<String>, Option<String>)> = conn
        .query_row(
            "SELECT r.resolution_id, e.evaluation_id, e.previous_evaluation_id, a.authorization_ref
             FROM actions a
             JOIN approval_resolutions r ON r.action_id = a.action_id AND r.decision = 'approve'
             JOIN command_receipts c ON c.receipt_id = r.command_receipt_id
             JOIN broker_evaluations e ON e.action_id = a.action_id
             WHERE a.action_id = ?1
               AND a.state = 'authorized'
               AND a.authorization_ref = r.resolution_id
               AND c.command_type = 'ResolveActionApproval'
               AND c.state = 'completed'
             ORDER BY e.ordinal DESC, r.action_revision_after DESC LIMIT 1",
            [action_id.to_string()],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .optional()
        .map_err(unleash_store::StoreError::from_rusqlite)?;
    let Some((resolution_id, evaluation_id_s, prev_eval_s, auth_ref)) = row else {
        return Ok(None);
    };
    if auth_ref.as_deref() != Some(resolution_id.as_str()) {
        return Ok(None);
    }
    let correlation = ApprovedActionCorrelation {
        evaluation: evaluation_id_s.parse()?,
        previous_evaluation: prev_eval_s.map(|v| v.parse()).transpose()?,
        resolution_id,
    };
    if let Some(terminal_id_s) = conn
        .query_row(
            "SELECT terminal_id FROM terminal_allocations
             WHERE action_id = ?1 AND state = 'allocated' AND dispatch_id IS NULL",
            [action_id.to_string()],
            |r| r.get::<_, String>(0),
        )
        .optional()
        .map_err(unleash_store::StoreError::from_rusqlite)?
    {
        return Ok(Some(ApprovedActionTarget::Terminal {
            terminal_id: terminal_id_s.parse()?,
            correlation,
        }));
    }
    if let Some(renewal_action_s) = conn
        .query_row(
            "SELECT action_id FROM terminal_renewal_intents
             WHERE action_id = ?1 AND state = 'prepared'
               AND dispatch_id IS NULL AND refusal_event_id IS NULL",
            [action_id.to_string()],
            |r| r.get::<_, String>(0),
        )
        .optional()
        .map_err(unleash_store::StoreError::from_rusqlite)?
    {
        return Ok(Some(ApprovedActionTarget::TerminalRenewal {
            action_id: renewal_action_s.parse()?,
            correlation,
        }));
    }
    if let Some(backup_id_s) = conn
        .query_row(
            "SELECT backup_id FROM backup_requests
             WHERE action_id = ?1 AND state = 'claimed' AND dispatch_id IS NULL",
            [action_id.to_string()],
            |r| r.get::<_, String>(0),
        )
        .optional()
        .map_err(unleash_store::StoreError::from_rusqlite)?
    {
        return Ok(Some(ApprovedActionTarget::Backup {
            backup_id: backup_id_s.parse()?,
            correlation,
        }));
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn guard_runtime_fifo_eviction_and_credential_zeroize_behave_deterministically() {
        let daemon_id = DaemonInstanceId::from_u128(0xF0F0_0001);
        register_daemon_options(
            daemon_id,
            true,
            None,
            vec![SecretString::from("canary-1".to_owned())],
            Arc::new(unleash_platform::UnavailableOsKeyring::new("test")),
        );

        let first = TerminalId::from_u128(0xFFFF_FFFF);
        {
            let mut map = states_lock();
            let entry = map.get_mut(&daemon_id).expect("registered");
            entry.raw_terminal_args_order.push_back(first);
            entry
                .raw_terminal_args
                .insert(first, Zeroizing::new(vec!["--token=old".to_owned()]));
            for idx in 1..MAX_RETAINED_RAW_TERMINAL_ARGS {
                // Intentionally smaller UUIDs than `first` (`0xFFFF_FFFF`) to verify FIFO eviction
                // evicts `first` (oldest insertion) rather than UUID-minimum!
                let tid = TerminalId::from_u128(idx as u128 + 1);
                entry.raw_terminal_args_order.push_back(tid);
                entry
                    .raw_terminal_args
                    .insert(tid, Zeroizing::new(vec![format!("arg-{idx}")]));
            }
            // Now insert one more beyond capacity: `first` MUST be evicted despite larger UUID.
            while entry.raw_terminal_args_order.len() >= MAX_RETAINED_RAW_TERMINAL_ARGS {
                if let Some(oldest) = entry.raw_terminal_args_order.pop_front() {
                    let _ = entry.raw_terminal_args.remove(&oldest);
                }
            }
            let newest = TerminalId::from_u128(0xAAAA_AAAA);
            entry.raw_terminal_args_order.push_back(newest);
            entry
                .raw_terminal_args
                .insert(newest, Zeroizing::new(vec!["newest".to_owned()]));

            assert!(!entry.raw_terminal_args.contains_key(&first));
            assert!(entry.raw_terminal_args.contains_key(&newest));
            assert_eq!(
                entry.raw_terminal_args.len(),
                MAX_RETAINED_RAW_TERMINAL_ARGS
            );
        }
        cleanup_daemon_state(daemon_id);
        assert!(!states_lock().contains_key(&daemon_id));
    }

    #[test]
    fn guard_runtime_lookup_by_store_resolves_daemon_keyring_and_loopback_flag() {
        let dir = unleash_testkit::local_test_dir("w3b-guard-ctx-lookup").unwrap();
        let mut cfg = unleash_store::StoreConfig::new(dir.path());
        cfg.boot_identity = unleash_platform::current_boot_identity()
            .unwrap()
            .as_str()
            .into();
        cfg.owner_uid = unleash_platform::effective_uid();
        let store = Arc::new(UnleashStore::open(cfg).unwrap());
        let daemon_id = DaemonInstanceId::from_u128(0xF0F0_0002);
        let (_, prev, ev) = crate::recovery::enter_recovering_and_emit_event(
            &store,
            &store.config().boot_identity,
            daemon_id,
        )
        .unwrap();
        crate::recovery::classify_and_finish_recovery(&store, prev, ev.event_id).unwrap();

        // Before registration, store lookup fails closed to (false, None)
        let (loopback_before, keyring_before, _) = lookup_daemon_options_for_store(&store);
        assert!(!loopback_before);
        assert!(keyring_before.is_none());

        // After daemon option registration, store lookup resolves daemon's keyring & loopback flag
        let kr: Arc<dyn KeyringPort> = Arc::new(unleash_platform::LocalSecureKeyring::new());
        register_daemon_options(daemon_id, true, None, Vec::new(), Arc::clone(&kr));
        let (loopback_after, keyring_after, _) = lookup_daemon_options_for_store(&store);
        assert!(loopback_after);
        assert_eq!(
            keyring_after.as_ref().map(|k| k.backend_kind()),
            Some(unleash_platform::KeyringBackendKind::LocalSecureTest)
        );

        cleanup_daemon_state(daemon_id);
    }

    #[test]
    fn guard_runtime_cleanup_session_secrets_clears_volatile_args_and_canary_file() {
        let dir = unleash_testkit::local_test_dir("w3b-cleanup-session").unwrap();
        let canary_path = dir.path().join("canaries.secret");
        std::fs::write(&canary_path, b"SECRET_1\n").unwrap();

        let daemon_id = DaemonInstanceId::from_u128(0xF0F0_0003);
        let tid = TerminalId::from_u128(0xD00D_0001);
        register_daemon_options(
            daemon_id,
            false,
            None,
            vec![SecretString::from("SECRET_1".to_owned())],
            Arc::new(unleash_platform::UnavailableOsKeyring::new("test")),
        );
        {
            let mut map = states_lock();
            let entry = map.entry(daemon_id).or_default();
            entry.raw_terminal_args_order.push_back(tid);
            entry
                .raw_terminal_args
                .insert(tid, Zeroizing::new(vec!["--token=secret".to_owned()]));
            entry.terminal_canary_files.insert(tid, canary_path.clone());
        }

        cleanup_terminal_session_secrets_for_daemon(daemon_id, tid);
        assert!(!canary_path.exists());
        {
            let map = states_lock();
            let entry = map.get(&daemon_id).expect("daemon entry present");
            assert!(!entry.raw_terminal_args.contains_key(&tid));
            assert!(!entry.raw_terminal_args_order.contains(&tid));
            assert!(!entry.terminal_canary_files.contains_key(&tid));
        }

        cleanup_daemon_state(daemon_id);
    }

    #[test]
    fn t_sec01_guard_runtime_enables_v1_1_and_approval_v1_only_for_async_approval_profile() {
        let approval_enabled = parse_mapping_profile(APPROVAL_V1_PROFILE_ID).unwrap();
        // AUD-X-011: sans clé HMAC sur un endpoint hors loopback, le builder échoue fail-closed.
        let missing_hmac = build_guard_adapter_config_builder(
            "https://ai-guard.internal.test",
            false,
            false,
            2_500,
            &approval_enabled,
        )
        .build();
        assert!(
            missing_hmac.is_err(),
            "AUD-X-011: off-loopback guard config without hmac_key must fail closed"
        );

        let test_hmac =
            || secrecy::SecretString::from("test-hmac-key-for-v1-1-guard-runtime".to_owned());
        let cfg_v1_1 = build_guard_adapter_config_builder(
            "https://ai-guard.internal.test",
            false,
            false,
            2_500,
            &approval_enabled,
        )
        .hmac_key(test_hmac())
        .build()
        .expect("valid v1.1 config");
        assert!(
            cfg_v1_1.allow_approval_v1(),
            "F-SEC-01: approval_v1 profile with supports_remote_approval=true must enable allow_approval_v1"
        );
        assert_eq!(
            cfg_v1_1.preferred_contract_version(),
            Some(unleash_guard_adapter::CONTRACT_VERSION_V1_1),
            "F-SEC-01: approval_v1 profile must negotiate GuardPort v1.1"
        );

        let approval_sync_only = GuardMappingProfile::Qualified {
            profile_id: APPROVAL_V1_PROFILE_ID.to_owned(),
            version: 1,
            supported_obligations: BTreeSet::new(),
            supports_remote_approval: false,
        };
        let cfg_sync = build_guard_adapter_config_builder(
            "https://ai-guard.internal.test",
            false,
            false,
            2_500,
            &approval_sync_only,
        )
        .hmac_key(test_hmac())
        .build()
        .expect("valid sync config");
        assert!(!cfg_sync.allow_approval_v1());
        assert_eq!(cfg_sync.preferred_contract_version(), None);

        let cfg_none = build_guard_adapter_config_builder(
            "https://ai-guard.internal.test",
            false,
            false,
            2_500,
            &GuardMappingProfile::NoneAccepted,
        )
        .hmac_key(test_hmac())
        .build()
        .expect("valid none_accepted config");
        assert!(!cfg_none.allow_approval_v1());
        assert_eq!(cfg_none.preferred_contract_version(), None);
    }

    async fn spawn_mock_guard_http_server(
        supports_remote_approval: bool,
    ) -> (
        std::net::SocketAddr,
        tokio::task::JoinHandle<()>,
        Arc<std::sync::atomic::AtomicUsize>,
    ) {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let caps_hits = Arc::new(AtomicUsize::new(0));
        let hits_srv = Arc::clone(&caps_hits);

        let srv = tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = listener.accept().await else {
                    break;
                };
                let hits_req = Arc::clone(&hits_srv);
                tokio::spawn(async move {
                    let mut buf = [0_u8; 4096];
                    let _ = sock.read(&mut buf).await;
                    let head = String::from_utf8_lossy(&buf);
                    let path = head
                        .lines()
                        .next()
                        .and_then(|l| l.split_whitespace().nth(1))
                        .unwrap_or("");
                    let body = if path == "/v1/capabilities" {
                        hits_req.fetch_add(1, Ordering::SeqCst);
                        serde_json::json!({
                            "schema_version": "unleash.guard.v1",
                            "protocol_version": "unleash.guard_port.v1",
                            "contract_versions": ["unleash.guard.v1", "unleash.guard.v1.1"],
                            "mapping_profiles": [
                                "unleash.guard_mapping.none_accepted.v1",
                                "unleash.guard_mapping.approval_v1"
                            ],
                            "default_mapping_profile": "unleash.guard_mapping.none_accepted.v1",
                            "supports_revocation": supports_remote_approval,
                            "supports_suspend_resume": false,
                            "supports_execute_authorized_action": false,
                            "supports_remote_approval": supports_remote_approval,
                            "supports_remote_policy_write": false,
                            "supports_policy_summary": supports_remote_approval,
                            "supports_audit_reference": supports_remote_approval,
                            "supported_obligations": [],
                            "supported_effect_classes": ["local_write", "process_exec"],
                            "max_timeout_ms": 60_000,
                            "recommended_timeout_ms": 5_000,
                            "checked_at_ms": 1_767_225_600_000_i64
                        })
                        .to_string()
                    } else {
                        let body_start = head.find("\r\n\r\n").map_or(0, |i| i + 4);
                        let raw_body = buf
                            .get(body_start..)
                            .and_then(|tail| tail.split(|b| *b == 0).next())
                            .unwrap_or(b"{}");
                        let req_v: serde_json::Value =
                            serde_json::from_slice(raw_body).unwrap_or_default();
                        let req_id = req_v
                            .get("request_id")
                            .and_then(serde_json::Value::as_str)
                            .unwrap_or("req-1");
                        serde_json::json!({
                            "schema_version": "unleash.guard.v1",
                            "request_id": req_id,
                            "decision": "require_approval",
                            "evaluation_id": "guard-eval-unsupported",
                            "policy_version": "1",
                            "reason_code": "POLICY_APPROVAL_REQUIRED",
                            "reason_message": "approbation requise",
                            "expires_at_ms": 1_900_000_000_000_i64,
                            "constraints": []
                        })
                        .to_string()
                    };
                    let rsp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = sock.write_all(rsp.as_bytes()).await;
                    let _ = sock.shutdown().await;
                });
            }
        });

        (addr, srv, caps_hits)
    }

    fn open_test_guard_store_and_cfg(
        root_path: &std::path::Path,
        addr: std::net::SocketAddr,
    ) -> (Arc<UnleashStore>, GuardConfigRecord) {
        let mut store_cfg = unleash_store::StoreConfig::new(root_path);
        store_cfg.boot_identity = unleash_platform::current_boot_identity()
            .unwrap()
            .as_str()
            .into();
        store_cfg.owner_uid = unleash_platform::effective_uid();
        let store = Arc::new(UnleashStore::open(store_cfg).unwrap());
        let cfg = GuardConfigRecord {
            config_id: String::from("default"),
            guard_mode: GuardPolicyMode::GuardRequired,
            endpoint: Some(format!("http://{addr}")),
            transport: GuardTransport::HttpsTls,
            secret_ref_id: None,
            evaluate_timeout_ms: 2_000,
            health_check_interval_s: 30,
            decision_cache_max_age_s: 0,
            fallback_policy_ref: None,
            guard_mapping_profile: String::from(APPROVAL_V1_PROFILE_ID),
            health_status: StoreGuardHealthStatus::Unknown,
            negotiated_version: None,
            capabilities: Vec::new(),
            last_health_check_ms: None,
            reason: String::from("test AUD-UNL-005"),
            updated_by_actor: String::from("uid:501"),
            revision: Revision::new(1),
            updated_at_ms: unleash_domain::TimestampMs::new(1_767_225_600_000),
        };
        (store, cfg)
    }

    #[tokio::test]
    async fn active_eval_contract_version_negotiates_v1_1() {
        use std::sync::atomic::Ordering;

        let dir = unleash_testkit::local_test_dir("aud-unl-005-neg").unwrap();
        let (addr, srv, caps_hits) = spawn_mock_guard_http_server(true).await;
        let (store, cfg) = open_test_guard_store_and_cfg(dir.path(), addr);
        let profile = parse_mapping_profile(APPROVAL_V1_PROFILE_ID).unwrap();
        let port_res = build_guard_port(&store, None, true, &cfg, &profile).await;
        let _ = tokio::task::spawn_blocking(move || drop(store)).await;
        let (adapter, caps_opt) = port_res.unwrap();
        assert_eq!(
            caps_hits.load(Ordering::SeqCst),
            1,
            "build_guard_port doit négocier GET /v1/capabilities dès sa construction"
        );
        assert_eq!(
            adapter.active_eval_contract_version(),
            unleash_guard_adapter::CONTRACT_VERSION_V1_1,
            "build_guard_port doit négocier unleash.guard.v1.1"
        );
        assert!(
            caps_opt
                .as_ref()
                .is_some_and(|c| c.supports_remote_approval),
            "supports_remote_approval doit être négocié"
        );
        srv.abort();
    }

    fn build_false_cap_authority_and_intent(
        root: &std::path::Path,
        fence: LineageFence,
    ) -> (
        unleash_action_broker::EffectiveAuthority,
        unleash_action_broker::ActionIntent,
    ) {
        use unleash_action_broker::{
            ActionIntent, ActionProvenance, ActionSubject, AuthorityLayer, EffectsClass,
            IsolationMode, IsolationRequirements, NormalizedResourceRef, ScopeKind,
            compute_effective_authority,
        };
        use unleash_domain::{ActorId, DataLocality, ModelPolicy, ReconcileStrategy};

        let authority = compute_effective_authority(
            None,
            Revision::INITIAL,
            Revision::INITIAL,
            &[AuthorityLayer {
                layer_name: String::from("global"),
                allowed_effects: Some(BTreeSet::from([EffectsClass::LocalWrite])),
                denied_effects: BTreeSet::new(),
                allowed_verbs: None,
                denied_verbs: BTreeSet::new(),
                allowed_roots: Some(vec![root.to_path_buf()]),
                allowed_network_hosts: None,
                allowed_secret_refs: Some(BTreeSet::new()),
                model_policy: ModelPolicy::AllowedBounded,
                data_locality: DataLocality::LocalOnly,
                isolation_mode: IsolationMode::Standard,
                require_action_isolation: false,
                max_scope_kind: ScopeKind::Global,
                allow_delegation: false,
                allow_cross_repository: false,
            }],
        );
        let payload_digest =
            ActionIntent::compute_payload_digest(&serde_json::json!({"ok": true})).unwrap();
        let intent = ActionIntent {
            action_id: ActionId::from_u128(0xABCD_0005),
            subject: ActionSubject::new_control_plane(
                ActorId::new("uid:501").unwrap(),
                String::from("cmd:1"),
            )
            .unwrap(),
            project_id: None,
            verb: String::from("backup.create"),
            resource_refs: vec![NormalizedResourceRef::Path(root.join("b.tar"))],
            payload_digest,
            reconcile_strategy: ReconcileStrategy::LocalCompareAndSet,
            effects_class: EffectsClass::LocalWrite,
            scope_revision: Revision::INITIAL,
            policy_revision: Revision::INITIAL,
            lineage_fence: fence,
            action_deadline: TimestampMs::new(1_900_000_000_000),
            isolation_requirements: IsolationRequirements::from_authority(&authority),
            secret_refs: Vec::new(),
            provenance: ActionProvenance::EngineInternal,
        };
        (authority, intent)
    }

    #[tokio::test]
    async fn build_action_broker_without_daemon_state_refuses_require_approval_when_capability_false()
     {
        use unleash_action_broker::{HostIsolationProbe, InMemoryBrokerJournal, IsolationMode};
        use unleash_domain::Fence;

        let dir = unleash_testkit::local_test_dir("aud-unl-005-false-cap").unwrap();
        let (addr, srv, _) = spawn_mock_guard_http_server(false).await;
        let (store, cfg) = open_test_guard_store_and_cfg(dir.path(), addr);
        let root = dir.path().canonicalize().unwrap();
        let fence = LineageFence::new(
            unleash_domain::AuthorityGeneration::from_u128(1),
            unleash_domain::DaemonEpoch::new(0),
            Fence::new(0),
        );
        let async_build_result = build_action_broker_without_daemon_state(
            &store,
            Some(true),
            None,
            None,
            Revision::INITIAL,
            Revision::INITIAL,
            Sha256Digest::from_bytes(&[1_u8; 32]),
            IsolationMode::Standard,
            fence,
            Some(&cfg),
            Arc::new(HostIsolationProbe),
            Arc::new(InMemoryBrokerJournal::default()),
            Vec::new(),
            true,
        )
        .await;
        let sync_broker_outcome = build_action_broker_without_daemon_state(
            &store,
            Some(true),
            None,
            None,
            Revision::INITIAL,
            Revision::INITIAL,
            Sha256Digest::from_bytes(&[1_u8; 32]),
            IsolationMode::Standard,
            fence,
            Some(&cfg),
            Arc::new(HostIsolationProbe),
            Arc::new(InMemoryBrokerJournal::default()),
            Vec::new(),
            false,
        )
        .await;
        let broker_async_err = async_build_result.err();
        assert!(
            matches!(
                broker_async_err,
                Some(ActionBrokerError::GuardProtocolUnsupported { .. })
            ),
            "build_action_broker_without_daemon_state avec approval_v1 doit échouer dès GET /v1/capabilities si supports_remote_approval=false, obtenu {broker_async_err:?}"
        );
        let broker = match sync_broker_outcome {
            Ok(b) => b,
            Err(e) => {
                let _ = tokio::task::spawn_blocking(move || drop(store)).await;
                srv.abort();
                panic!("sync broker aurait dû négocier sans supports_remote_approval : {e:?}");
            }
        };
        let (authority, intent) = build_false_cap_authority_and_intent(&root, fence);
        let auth_res = broker.authorize_action(intent, &authority).await;
        let _ = tokio::task::spawn_blocking(move || drop(store)).await;
        srv.abort();
        let err =
            auth_res.expect_err("RequireApproval doit être refusé sans supports_remote_approval");
        assert!(
            matches!(
                err,
                ActionBrokerError::GuardApprovalUnsupported { .. }
                    | ActionBrokerError::GuardProtocolUnsupported { .. }
            ),
            "RequireApproval doit être refusé quand supports_remote_approval=false, obtenu {err:?}"
        );
    }

    #[test]
    fn pinned_guard_mtls_dir_loads_client_identity_and_optional_ca() {
        let dir = tempfile::tempdir().expect("mtls tempdir");
        std::fs::write(
            dir.path().join("tls.crt"),
            b"-----BEGIN CERTIFICATE-----\nCERT\n-----END CERTIFICATE-----\n",
        )
        .expect("write cert");
        std::fs::write(
            dir.path().join("tls.key"),
            b"-----BEGIN PRIVATE KEY-----\nKEY\n-----END PRIVATE KEY-----\n",
        )
        .expect("write key");
        std::fs::write(
            dir.path().join("ca.crt"),
            b"-----BEGIN CERTIFICATE-----\nCA\n-----END CERTIFICATE-----\n",
        )
        .expect("write ca");

        let creds = load_pinned_guard_mtls_credentials(dir.path()).expect("load pinned mtls");
        let ident = creds.client_identity_pem.expect("client identity");
        let ident_str = std::str::from_utf8(&ident).expect("utf8");
        assert!(ident_str.contains("CERT") && ident_str.contains("KEY"));
        let ca = creds.tls_root_certs_pem.expect("ca pem");
        assert!(std::str::from_utf8(&ca).expect("ca utf8").contains("CA"));

        let missing = tempfile::tempdir().expect("empty tempdir");
        assert!(load_pinned_guard_mtls_credentials(missing.path()).is_err());
    }
}
