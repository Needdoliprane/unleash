// SPDX-License-Identifier: Apache-2.0
//! Abstraction du coffre de secrets OS (`KeyringPort`) et adaptateur local sécurisé de test
//! utilisant `secrecy` et `zeroize` (`REQ-SEC-003`, `F017`, `security-boundaries.md`).

use core::fmt;
use std::collections::{BTreeMap, BTreeSet};
use std::io::Write as _;
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};

pub use secrecy::{ExposeSecret, SecretString};
use thiserror::Error;
use unleash_domain::SecretRef;
use zeroize::{Zeroize, Zeroizing};

/// Nature du backend de coffre de secrets actif.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum KeyringBackendKind {
    /// Trousseau natif macOS (Keychain).
    MacosKeychain,
    /// Service de secrets Linux (`Secret Service` / keyring).
    LinuxSecretService,
    /// Adaptateur local sécurisé de test (mémoire protégée `secrecy`/`zeroize`, sans écriture claire).
    LocalSecureTest,
    /// Aucun backend OS disponible ou configuré (refus fail-closed sans repli clair).
    Unavailable,
}

/// Statut observable d'une référence de secret sans en lire ni exposer la valeur.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum SecretStatus {
    /// Un secret existe pour cette référence.
    Present,
    /// Aucun secret enregistré pour cette référence.
    Missing,
    /// Le coffre de secrets est actuellement verrouillé.
    Locked,
}

/// Erreur typée émise par [`KeyringPort`], alignée sur le catalogue F017 sans fuite de secret.
#[derive(Debug, Error)]
#[non_exhaustive]
pub enum KeyringError {
    /// Coffre de secrets verrouillé (`CapabilityDenied/SECRET_STORE_LOCKED`).
    #[error("Coffre de secrets verrouillé (SECRET_STORE_LOCKED)")]
    Locked,

    /// Coffre de secrets indisponible (`InternalFailure/SECRET_STORE_UNAVAILABLE`).
    #[error("Coffre de secrets indisponible : {reason}")]
    Unavailable {
        /// Motif d'indisponibilité (sans valeur secrète).
        reason: String,
    },

    /// Accès au secret refusé (`CapabilityDenied/SECRET_ACCESS_DENIED`).
    #[error("Accès au coffre de secrets refusé : {reason}")]
    AccessDenied {
        /// Motif du refus (sans valeur secrète).
        reason: String,
    },

    /// Référence de secret introuvable (`NotFoundOrHidden/SECRET_REF_NOT_FOUND`).
    #[error("Référence de secret introuvable (SECRET_REF_NOT_FOUND)")]
    NotFound,

    /// Référence de secret malformée.
    #[error("Référence de secret invalide : {0}")]
    InvalidReference(String),

    /// Erreur d'I/O sous-jacente du backend.
    #[error("Erreur I/O du coffre de secrets : {0}")]
    Io(#[from] std::io::Error),
}

/// Port abstrait d'accès au coffre de secrets OS (`F017`).
///
/// L'implémentation ne doit jamais écrire de valeur secrète en clair dans les logs, erreurs ou
/// fichiers ordinaires (`security-boundaries.md` : « aucun fallback clair »).
pub trait KeyringPort: Send + Sync {
    /// Indique le backend implémenté par cet adaptateur.
    fn backend_kind(&self) -> KeyringBackendKind;

    /// Enregistre ou remplace le secret associé à `reference`.
    ///
    /// # Errors
    /// Retourne [`KeyringError::Locked`], [`KeyringError::Unavailable`],
    /// [`KeyringError::AccessDenied`] ou [`KeyringError::InvalidReference`].
    fn store(&self, reference: &SecretRef, secret: SecretString) -> Result<(), KeyringError>;

    /// Résout le secret associé à `reference` à l'usage strictement autorisé du transport.
    ///
    /// # Errors
    /// Retourne [`KeyringError::NotFound`] si absent, ou [`KeyringError::Locked`] /
    /// [`KeyringError::AccessDenied`] / [`KeyringError::Unavailable`].
    fn load(&self, reference: &SecretRef) -> Result<SecretString, KeyringError>;

    /// Supprime le secret associé à `reference` en zéroïsant sa mémoire.
    ///
    /// # Errors
    /// Retourne [`KeyringError::NotFound`] si absent, ou [`KeyringError::Locked`] /
    /// [`KeyringError::AccessDenied`] / [`KeyringError::Unavailable`].
    fn delete(&self, reference: &SecretRef) -> Result<(), KeyringError>;

    /// Interroge la disponibilité d'une référence sans jamais lire ni retourner la valeur secrète.
    ///
    /// # Errors
    /// Retourne [`KeyringError::Unavailable`] ou [`KeyringError::AccessDenied`].
    fn status(&self, reference: &SecretRef) -> Result<SecretStatus, KeyringError>;
}

#[derive(Default)]
struct LocalSecureState {
    entries: BTreeMap<String, SecretString>,
    locked: bool,
    unavailable: bool,
    denied_refs: BTreeSet<String>,
}

impl Drop for LocalSecureState {
    fn drop(&mut self) {
        for (_, mut secret) in std::mem::take(&mut self.entries) {
            secret.zeroize();
        }
    }
}

/// Adaptateur local sécurisé de test pour [`KeyringPort`].
///
/// Conserve les secrets exclusivement en mémoire protégée via [`secrecy::SecretString`] et
/// [`zeroize::Zeroize`] (aucun repli en clair sur disque) et permet aux tests F017 de simuler
/// coffre verrouillé, indisponible ou accès refusé.
#[derive(Default)]
pub struct LocalSecureKeyring {
    state: Mutex<LocalSecureState>,
}

impl fmt::Debug for LocalSecureKeyring {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let guard = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        f.debug_struct("LocalSecureKeyring")
            .field("backend_kind", &KeyringBackendKind::LocalSecureTest)
            .field("entry_count", &guard.entries.len())
            .field("locked", &guard.locked)
            .field("unavailable", &guard.unavailable)
            .field("entries", &"[REDACTED]")
            .finish()
    }
}

impl LocalSecureKeyring {
    /// Crée un nouvel adaptateur local sécurisé vide et déverrouillé.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Simule le verrouillage du trousseau OS (`SECRET_STORE_LOCKED`).
    pub fn lock(&self) {
        let mut guard = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.locked = true;
    }

    /// Simule le déverrouillage du trousseau OS.
    pub fn unlock(&self) {
        let mut guard = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.locked = false;
    }

    /// Simule l'indisponibilité du service de secrets (`SECRET_STORE_UNAVAILABLE`).
    pub fn set_unavailable(&self, unavailable: bool) {
        let mut guard = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.unavailable = unavailable;
    }

    /// Simule un refus ACL OS ciblé pour `reference` (`SECRET_ACCESS_DENIED`).
    pub fn deny_ref(&self, reference: &SecretRef) {
        let mut guard = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard
            .denied_refs
            .insert(reference.as_opaque_str().to_owned());
    }

    /// Lève le refus ACL simulé pour `reference`.
    pub fn allow_ref(&self, reference: &SecretRef) {
        let mut guard = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.denied_refs.remove(reference.as_opaque_str());
    }

    /// Vide toutes les entrées en zéroïsant chaque secret.
    pub fn clear(&self) {
        let mut guard = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        for (_, mut secret) in std::mem::take(&mut guard.entries) {
            secret.zeroize();
        }
    }
}

fn check_ref_syntax(reference: &SecretRef) -> Result<&str, KeyringError> {
    let key = reference.as_opaque_str();
    if key.trim().is_empty() {
        return Err(KeyringError::InvalidReference(String::from(
            "Référence vide",
        )));
    }
    Ok(key)
}

fn check_access(state: &LocalSecureState, key: &str) -> Result<(), KeyringError> {
    if state.unavailable {
        return Err(KeyringError::Unavailable {
            reason: String::from("Service de secrets local marqué indisponible"),
        });
    }
    if state.denied_refs.contains(key) {
        return Err(KeyringError::AccessDenied {
            reason: String::from("Accès refusé par la politique du coffre"),
        });
    }
    if state.locked {
        return Err(KeyringError::Locked);
    }
    Ok(())
}

impl KeyringPort for LocalSecureKeyring {
    fn backend_kind(&self) -> KeyringBackendKind {
        KeyringBackendKind::LocalSecureTest
    }

    fn store(&self, reference: &SecretRef, secret: SecretString) -> Result<(), KeyringError> {
        let key = check_ref_syntax(reference)?;
        let mut guard = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        check_access(&guard, key)?;
        if let Some(mut previous) = guard.entries.insert(key.to_owned(), secret) {
            previous.zeroize();
        }
        Ok(())
    }

    fn load(&self, reference: &SecretRef) -> Result<SecretString, KeyringError> {
        let key = check_ref_syntax(reference)?;
        let guard = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        check_access(&guard, key)?;
        guard
            .entries
            .get(key)
            .cloned()
            .ok_or(KeyringError::NotFound)
    }

    fn delete(&self, reference: &SecretRef) -> Result<(), KeyringError> {
        let key = check_ref_syntax(reference)?;
        let mut guard = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        check_access(&guard, key)?;
        let Some(mut removed) = guard.entries.remove(key) else {
            return Err(KeyringError::NotFound);
        };
        removed.zeroize();
        Ok(())
    }

    fn status(&self, reference: &SecretRef) -> Result<SecretStatus, KeyringError> {
        let key = check_ref_syntax(reference)?;
        let guard = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if guard.unavailable {
            return Err(KeyringError::Unavailable {
                reason: String::from("Service de secrets local marqué indisponible"),
            });
        }
        if guard.denied_refs.contains(key) {
            return Err(KeyringError::AccessDenied {
                reason: String::from("Accès refusé par la politique du coffre"),
            });
        }
        if guard.locked {
            return Ok(SecretStatus::Locked);
        }
        if guard.entries.contains_key(key) {
            Ok(SecretStatus::Present)
        } else {
            Ok(SecretStatus::Missing)
        }
    }
}

/// Adaptateur OS fail-closed utilisé lorsque aucun backend de trousseau OS signé (`EXT-DIST`)
/// n'est encore configuré ; n'effectue jamais de repli en clair sur disque.
#[derive(Debug, Clone)]
pub struct UnavailableOsKeyring {
    reason: String,
}

impl UnavailableOsKeyring {
    /// Construit un adaptateur fail-closed avec un motif diagnostic sans secret.
    #[must_use]
    pub fn new(reason: impl Into<String>) -> Self {
        Self {
            reason: reason.into(),
        }
    }
}

impl KeyringPort for UnavailableOsKeyring {
    fn backend_kind(&self) -> KeyringBackendKind {
        KeyringBackendKind::Unavailable
    }

    fn store(&self, _reference: &SecretRef, mut secret: SecretString) -> Result<(), KeyringError> {
        secret.zeroize();
        Err(KeyringError::Unavailable {
            reason: self.reason.clone(),
        })
    }

    fn load(&self, _reference: &SecretRef) -> Result<SecretString, KeyringError> {
        Err(KeyringError::Unavailable {
            reason: self.reason.clone(),
        })
    }

    fn delete(&self, _reference: &SecretRef) -> Result<(), KeyringError> {
        Err(KeyringError::Unavailable {
            reason: self.reason.clone(),
        })
    }

    fn status(&self, _reference: &SecretRef) -> Result<SecretStatus, KeyringError> {
        Err(KeyringError::Unavailable {
            reason: self.reason.clone(),
        })
    }
}

const DEFAULT_OS_KEYRING_SERVICE: &str = "ovpt.unleash";
const MACOS_SECURITY_BIN: &str = "/usr/bin/security";
const MACOS_KEYCHAIN_B64_PREFIX: &str = "ovpt-b64v1:";
const LINUX_SECRET_TOOL_CANDIDATES: [&str; 2] = ["/usr/bin/secret-tool", "/bin/secret-tool"];

fn resolve_linux_secret_tool_bin() -> Option<&'static str> {
    LINUX_SECRET_TOOL_CANDIDATES
        .into_iter()
        .find(|candidate| std::path::Path::new(candidate).is_file())
}

fn linux_secret_tool_bin() -> &'static str {
    resolve_linux_secret_tool_bin().unwrap_or(LINUX_SECRET_TOOL_CANDIDATES[0])
}

/// Sortie capturée d'un outil natif de trousseau OS, avec tampon `stdout` zéroïsé à la destruction.
///
/// N'expose jamais le contenu de `stdout` dans `Debug`.
pub struct KeyringCommandOutput {
    /// Code de sortie OS du processus.
    pub exit_code: Option<i32>,
    /// Flux `stdout` protégé dans `Zeroizing`.
    pub stdout: Zeroizing<Vec<u8>>,
    /// Flux `stderr` diagnostique (sans secret attendu).
    pub stderr: Vec<u8>,
}

impl fmt::Debug for KeyringCommandOutput {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("KeyringCommandOutput")
            .field("exit_code", &self.exit_code)
            .field("stdout", &"[REDACTED]")
            .field("stderr_len", &self.stderr.len())
            .finish()
    }
}

/// Couture d'exécution d'un utilitaire système de coffre OS, injectable pour tests cross-OS.
pub trait KeyringCommandRunner: Send + Sync {
    /// Exécute `program` avec `args` et optionnellement `stdin_bytes` (aucun secret en `argv`).
    ///
    /// # Errors
    /// Retourne `std::io::Error` si le binaire est absent ou si l'E/S de sous-processus échoue.
    fn run_command(
        &self,
        program: &str,
        args: &[&str],
        stdin_bytes: Option<&[u8]>,
        required_env: &[(&str, &str)],
    ) -> Result<KeyringCommandOutput, std::io::Error>;
}

struct SystemKeyringCommandRunner;

impl KeyringCommandRunner for SystemKeyringCommandRunner {
    fn run_command(
        &self,
        program: &str,
        args: &[&str],
        stdin_bytes: Option<&[u8]>,
        required_env: &[(&str, &str)],
    ) -> Result<KeyringCommandOutput, std::io::Error> {
        let mut cmd = Command::new(program);
        cmd.env_clear();
        cmd.args(args)
            .stdin(if stdin_bytes.is_some() {
                Stdio::piped()
            } else {
                Stdio::null()
            })
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        for (k, v) in required_env {
            cmd.env(k, v);
        }
        let mut child = cmd.spawn()?;
        if let Some(payload) = stdin_bytes
            && let Some(mut stdin) = child.stdin.take()
        {
            let write_res = stdin.write_all(payload).and_then(|()| stdin.flush());
            drop(stdin);
            if let Err(err) = write_res
                && err.kind() != std::io::ErrorKind::BrokenPipe
            {
                let _ = child.kill();
                let _ = child.wait();
                return Err(err);
            }
        }
        let output = child.wait_with_output()?;
        Ok(KeyringCommandOutput {
            exit_code: output.status.code(),
            stdout: Zeroizing::new(output.stdout),
            stderr: output.stderr,
        })
    }
}

#[derive(Debug, Clone)]
enum OsKeyringDriver {
    MacosSecurity,
    LinuxSecretTool { dbus_session_bus_address: String },
}

/// Adaptateur natif de coffre de secrets OS sans dépendance externe (`REQ-SEC-003`, `INV-029`).
///
/// - Sous **macOS** : utilise `/usr/bin/security -i` via `stdin` (encodage hexadécimal `-X`) ;
///   aucun secret n'apparaît jamais en `argv`.
/// - Sous **Linux** : utilise `secret-tool` via `stdin` avec contrôle strict de
///   `DBUS_SESSION_BUS_ADDRESS`.
pub struct OsNativeKeyring {
    driver: OsKeyringDriver,
    service: String,
    runner: Arc<dyn KeyringCommandRunner>,
    #[cfg(target_os = "macos")]
    use_native_security_framework: bool,
    #[cfg(target_os = "macos")]
    macos_keychain_path: Option<std::path::PathBuf>,
}

impl fmt::Debug for OsNativeKeyring {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OsNativeKeyring")
            .field("backend_kind", &self.backend_kind())
            .field("service", &self.service)
            .finish_non_exhaustive()
    }
}

impl OsNativeKeyring {
    /// Détecte le backend trousseau OS réel de la plateforme active ; échoue *fail-closed* via
    /// [`UnavailableOsKeyring`] si le service OS est absent, non configuré ou verrouillé (`EXT-DIST`).
    #[must_use]
    pub fn detect_default() -> Arc<dyn KeyringPort> {
        #[cfg(target_os = "macos")]
        {
            if !std::path::Path::new(MACOS_SECURITY_BIN).is_file() {
                return Arc::new(UnavailableOsKeyring::new(
                    "Trousseau OS macOS indisponible (/usr/bin/security absent, EXT-DIST)",
                ));
            }
            let runner = SystemKeyringCommandRunner;
            match runner.run_command(MACOS_SECURITY_BIN, &["show-keychain-info"], None, &[]) {
                Ok(out) if out.exit_code == Some(0) => Arc::new(Self::macos_default()),
                Ok(out) => {
                    let stderr_lower = String::from_utf8_lossy(&out.stderr).to_ascii_lowercase();
                    if stderr_lower.contains("locked")
                        || stderr_lower.contains("interaction is not allowed")
                    {
                        Arc::new(UnavailableOsKeyring::new(
                            "Trousseau OS macOS indisponible ou verrouillé en session courante (EXT-DIST)",
                        ))
                    } else {
                        Arc::new(UnavailableOsKeyring::new(
                            "Trousseau OS macOS par défaut indisponible (EXT-DIST)",
                        ))
                    }
                }
                Err(_) => Arc::new(UnavailableOsKeyring::new(
                    "Trousseau OS macOS indisponible (EXT-DIST)",
                )),
            }
        }
        #[cfg(target_os = "linux")]
        {
            let Some(dbus) = std::env::var("DBUS_SESSION_BUS_ADDRESS")
                .ok()
                .map(|v| v.trim().to_owned())
                .filter(|v| !v.is_empty())
            else {
                return Arc::new(UnavailableOsKeyring::new(
                    "Trousseau OS Linux Secret Service indisponible (DBUS_SESSION_BUS_ADDRESS absent, EXT-DIST)",
                ));
            };
            if resolve_linux_secret_tool_bin().is_none() {
                return Arc::new(UnavailableOsKeyring::new(
                    "Trousseau OS Linux Secret Service indisponible (/usr/bin/secret-tool ou /bin/secret-tool absent, EXT-DIST)",
                ));
            }
            Arc::new(Self::linux_default(dbus))
        }
        #[cfg(not(any(target_os = "macos", target_os = "linux")))]
        {
            Arc::new(UnavailableOsKeyring::new(
                "Trousseau OS indisponible sur cette plateforme (EXT-DIST)",
            ))
        }
    }

    /// Construit l'adaptateur macOS système (`/usr/bin/security -i`).
    #[must_use]
    pub fn macos_default() -> Self {
        #[cfg(target_os = "macos")]
        let isolated_kc = resolve_isolated_macos_keychain_from_env();
        Self {
            driver: OsKeyringDriver::MacosSecurity,
            service: String::from(DEFAULT_OS_KEYRING_SERVICE),
            runner: Arc::new(SystemKeyringCommandRunner),
            #[cfg(target_os = "macos")]
            use_native_security_framework: isolated_kc.is_none(),
            #[cfg(target_os = "macos")]
            macos_keychain_path: isolated_kc,
        }
    }

    /// Construit l'adaptateur macOS avec exécuteur injectable pour les tests.
    #[must_use]
    pub fn for_macos_with_runner(runner: Arc<dyn KeyringCommandRunner>) -> Self {
        Self {
            driver: OsKeyringDriver::MacosSecurity,
            service: String::from(DEFAULT_OS_KEYRING_SERVICE),
            runner,
            #[cfg(target_os = "macos")]
            use_native_security_framework: false,
            #[cfg(target_os = "macos")]
            macos_keychain_path: None,
        }
    }

    /// Construit l'adaptateur Linux système (`secret-tool`).
    #[must_use]
    pub fn linux_default(dbus_session_bus_address: impl Into<String>) -> Self {
        Self::for_linux_with_runner(
            dbus_session_bus_address,
            Arc::new(SystemKeyringCommandRunner),
        )
    }

    /// Construit l'adaptateur Linux `secret-tool` avec exécuteur injectable pour les tests.
    #[must_use]
    pub fn for_linux_with_runner(
        dbus_session_bus_address: impl Into<String>,
        runner: Arc<dyn KeyringCommandRunner>,
    ) -> Self {
        Self {
            driver: OsKeyringDriver::LinuxSecretTool {
                dbus_session_bus_address: dbus_session_bus_address.into(),
            },
            service: String::from(DEFAULT_OS_KEYRING_SERVICE),
            runner,
            #[cfg(target_os = "macos")]
            use_native_security_framework: false,
            #[cfg(target_os = "macos")]
            macos_keychain_path: None,
        }
    }

    fn validate_account(reference: &SecretRef) -> Result<&str, KeyringError> {
        let key = check_ref_syntax(reference)?;
        let is_safe_ascii = !key.is_empty()
            && key.len() <= 256
            && !key.starts_with('-')
            && key.bytes().all(|b| {
                b.is_ascii_alphanumeric()
                    || matches!(b, b'.' | b'_' | b':' | b'/' | b'-' | b'@' | b'+' | b'=')
            });
        if !is_safe_ascii {
            return Err(KeyringError::InvalidReference(String::from(
                "Référence de secret contient des caractères interdits pour le trousseau OS",
            )));
        }
        Ok(key)
    }

    fn run_macos_security_script(
        &self,
        script: &[u8],
    ) -> Result<KeyringCommandOutput, KeyringError> {
        self.runner
            .run_command(MACOS_SECURITY_BIN, &["-i"], Some(script), &[])
            .map_err(|err| KeyringError::Unavailable {
                reason: format!("Trousseau OS macOS indisponible : {}", err.kind()),
            })
    }

    fn delete_macos_entry_allow_missing(
        &self,
        account: &str,
        kc_suffix: &str,
    ) -> Result<(), KeyringError> {
        let del_script = Zeroizing::new(format!(
            "delete-generic-password -a {account} -s {}{kc_suffix}\n",
            self.service,
        ));
        let del_out = self.run_macos_security_script(del_script.as_bytes())?;
        let del_lower = String::from_utf8_lossy(&del_out.stderr).to_ascii_lowercase();
        if del_out.exit_code == Some(0) || is_macos_not_found(del_out.exit_code, &del_lower) {
            Ok(())
        } else {
            Err(map_macos_failure(del_out.exit_code, &del_out.stderr))
        }
    }

    fn store_macos(&self, account: &str, secret: &SecretString) -> Result<(), KeyringError> {
        // Encodage ASCII strict mono-ligne (`ovpt-b64v1:<base64>`) afin que `/usr/bin/security -w`
        // ne bascule jamais en sortie hexadécimale ambiguë sur multi-ligne / non-ASCII / clé hex.
        let acl_args = macos_trusted_application_acl_args()?;
        let b64_secret = base64_encode_zeroizing(secret.expose_secret().as_bytes());
        let wrapped = Zeroizing::new(format!(
            "{MACOS_KEYCHAIN_B64_PREFIX}{}",
            b64_secret.as_str()
        ));
        let hex_secret = hex_encode_lower(wrapped.as_bytes());
        #[cfg(target_os = "macos")]
        let kc_suffix = self
            .macos_keychain_path
            .as_ref()
            .map(|p| format!(" \"{}\"", p.display()))
            .unwrap_or_default();
        #[cfg(not(target_os = "macos"))]
        let kc_suffix = String::new();

        // Si une entrée existe déjà (ACL verrouillée sans `/usr/bin/security`),
        // `add-generic-password -U` déclenche `SecKeychainItemSetAccess` (`SecurityAgent` puis `-25299`).
        // Contrôler sans `-w` et supprimer d'abord l'ancienne entrée évite tout blocage UI/ACL tout
        // en conservant le repli `-25299` ci-dessous en cas de course concurrente.
        let probe_script = Zeroizing::new(format!(
            "find-generic-password -a {account} -s {}{kc_suffix}\n",
            self.service,
        ));
        let probe_out = self.run_macos_security_script(probe_script.as_bytes())?;
        if probe_out.exit_code == Some(0) {
            self.delete_macos_entry_allow_missing(account, &kc_suffix)?;
        } else {
            let probe_lower = String::from_utf8_lossy(&probe_out.stderr).to_ascii_lowercase();
            if !is_macos_not_found(probe_out.exit_code, &probe_lower) {
                return Err(map_macos_failure(probe_out.exit_code, &probe_out.stderr));
            }
        }

        let script = Zeroizing::new(format!(
            "add-generic-password -U -a {account} -s {} {acl_args} -X {}{kc_suffix}\n",
            self.service,
            hex_secret.as_str(),
        ));
        let out = self.run_macos_security_script(script.as_bytes())?;
        if out.exit_code == Some(0) {
            return Ok(());
        }
        let text_lower = String::from_utf8_lossy(&out.stderr).to_ascii_lowercase();
        if is_macos_duplicate_or_acl_conflict(out.exit_code, &text_lower) {
            self.delete_macos_entry_allow_missing(account, &kc_suffix)?;
            let retry = self.run_macos_security_script(script.as_bytes())?;
            if retry.exit_code == Some(0) {
                return Ok(());
            }
            return Err(map_macos_failure(retry.exit_code, &retry.stderr));
        }
        Err(map_macos_failure(out.exit_code, &out.stderr))
    }
}

fn strip_single_trailing_newline(raw: &mut Zeroizing<Vec<u8>>) {
    if raw.ends_with(b"\r\n") {
        let new_len = raw.len().saturating_sub(2);
        raw.truncate(new_len);
    } else if raw.ends_with(b"\n") {
        let new_len = raw.len().saturating_sub(1);
        raw.truncate(new_len);
    }
}

fn hex_encode_lower(bytes: &[u8]) -> Zeroizing<String> {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = Zeroizing::new(String::with_capacity(bytes.len().saturating_mul(2)));
    for &b in bytes {
        if let Some(&hi) = HEX.get(usize::from(b >> 4)) {
            out.push(char::from(hi));
        }
        if let Some(&lo) = HEX.get(usize::from(b & 0x0f)) {
            out.push(char::from(lo));
        }
    }
    out
}

fn base64_encode_zeroizing(bytes: &[u8]) -> Zeroizing<String> {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let cap = bytes.len().div_ceil(3).saturating_mul(4);
    let mut out = Zeroizing::new(String::with_capacity(cap));
    for chunk in bytes.chunks(3) {
        let b0 = u32::from(chunk.first().copied().unwrap_or(0));
        let b1 = u32::from(chunk.get(1).copied().unwrap_or(0));
        let b2 = u32::from(chunk.get(2).copied().unwrap_or(0));
        let triple = (b0 << 16) | (b1 << 8) | b2;
        if let Some(&c0) = ALPHABET.get(((triple >> 18) & 0x3f) as usize) {
            out.push(char::from(c0));
        }
        if let Some(&c1) = ALPHABET.get(((triple >> 12) & 0x3f) as usize) {
            out.push(char::from(c1));
        }
        if chunk.len() > 1 {
            if let Some(&c2) = ALPHABET.get(((triple >> 6) & 0x3f) as usize) {
                out.push(char::from(c2));
            }
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            if let Some(&c3) = ALPHABET.get((triple & 0x3f) as usize) {
                out.push(char::from(c3));
            }
        } else {
            out.push('=');
        }
    }
    out
}

fn decode_b64_byte(b: u8) -> Option<u8> {
    match b {
        b'A'..=b'Z' => Some(b - b'A'),
        b'a'..=b'z' => Some(b - b'a' + 26),
        b'0'..=b'9' => Some(b - b'0' + 52),
        b'+' => Some(62),
        b'/' => Some(63),
        _ => None,
    }
}

fn base64_decode_zeroizing(input: &[u8]) -> Result<Zeroizing<Vec<u8>>, KeyringError> {
    if input.is_empty() || !input.len().is_multiple_of(4) {
        return Err(KeyringError::Unavailable {
            reason: String::from("Encodage base64 macOS invalide retourné par le trousseau"),
        });
    }
    let mut out = Zeroizing::new(Vec::with_capacity((input.len() / 4).saturating_mul(3)));
    let total_chunks = input.len() / 4;
    for (idx, chunk) in input.chunks_exact(4).enumerate() {
        let is_last = idx.saturating_add(1) == total_chunks;
        let Some(&c0) = chunk.first() else {
            break;
        };
        let Some(&c1) = chunk.get(1) else {
            break;
        };
        let Some(&c2) = chunk.get(2) else {
            break;
        };
        let Some(&c3) = chunk.get(3) else {
            break;
        };
        let v0 = u32::from(
            decode_b64_byte(c0).ok_or_else(|| KeyringError::Unavailable {
                reason: String::from("Caractère base64 invalide retourné par le trousseau macOS"),
            })?,
        );
        let v1 = u32::from(
            decode_b64_byte(c1).ok_or_else(|| KeyringError::Unavailable {
                reason: String::from("Caractère base64 invalide retourné par le trousseau macOS"),
            })?,
        );
        if c2 == b'=' {
            if !is_last || c3 != b'=' || (v1 & 0x0f) != 0 {
                return Err(KeyringError::Unavailable {
                    reason: String::from("Remplissage base64 macOS invalide"),
                });
            }
            let triple = (v0 << 6) | v1;
            out.push(u8::try_from((triple >> 4) & 0xff).unwrap_or(0));
        } else if c3 == b'=' {
            if !is_last {
                return Err(KeyringError::Unavailable {
                    reason: String::from("Remplissage base64 macOS invalide"),
                });
            }
            let v2 = u32::from(
                decode_b64_byte(c2).ok_or_else(|| KeyringError::Unavailable {
                    reason: String::from(
                        "Caractère base64 invalide retourné par le trousseau macOS",
                    ),
                })?,
            );
            if (v2 & 0x03) != 0 {
                return Err(KeyringError::Unavailable {
                    reason: String::from("Remplissage base64 macOS invalide"),
                });
            }
            let triple = (v0 << 12) | (v1 << 6) | v2;
            out.push(u8::try_from((triple >> 10) & 0xff).unwrap_or(0));
            out.push(u8::try_from((triple >> 2) & 0xff).unwrap_or(0));
        } else {
            let v2 = u32::from(
                decode_b64_byte(c2).ok_or_else(|| KeyringError::Unavailable {
                    reason: String::from(
                        "Caractère base64 invalide retourné par le trousseau macOS",
                    ),
                })?,
            );
            let v3 = u32::from(
                decode_b64_byte(c3).ok_or_else(|| KeyringError::Unavailable {
                    reason: String::from(
                        "Caractère base64 invalide retourné par le trousseau macOS",
                    ),
                })?,
            );
            let triple = (v0 << 18) | (v1 << 12) | (v2 << 6) | v3;
            out.push(u8::try_from((triple >> 16) & 0xff).unwrap_or(0));
            out.push(u8::try_from((triple >> 8) & 0xff).unwrap_or(0));
            out.push(u8::try_from(triple & 0xff).unwrap_or(0));
        }
    }
    Ok(out)
}

fn is_macos_locked(code: Option<i32>, text: &str) -> bool {
    code == Some(36)
        || code == Some(51)
        || text.contains("locked")
        || text.contains("interaction is not allowed")
        || text.contains("passphrase")
}

fn is_macos_not_found(code: Option<i32>, text: &str) -> bool {
    code == Some(44) || text.contains("could not be found") || text.contains("errsecitemnotfound")
}

fn is_macos_duplicate_or_acl_conflict(code: Option<i32>, text: &str) -> bool {
    !is_macos_locked(code, text)
        && (code == Some(45)
            || text.contains("-25299")
            || text.contains("errsecduplicateitem")
            || text.contains("already exists")
            || text.contains("seckeychainitemsetaccess"))
}

fn map_macos_failure(code: Option<i32>, stderr: &[u8]) -> KeyringError {
    let text = String::from_utf8_lossy(stderr).to_ascii_lowercase();
    if is_macos_not_found(code, &text) {
        return KeyringError::NotFound;
    }
    if is_macos_locked(code, &text) {
        return KeyringError::Locked;
    }
    if text.contains("denied")
        || text.contains("permission")
        || text.contains("not permitted")
        || text.contains("errsecauthfailed")
    {
        return KeyringError::AccessDenied {
            reason: String::from("Accès refusé par le trousseau macOS"),
        };
    }
    KeyringError::Unavailable {
        reason: String::from("Échec d'accès au trousseau OS macOS"),
    }
}

fn map_linux_failure(code: Option<i32>, stderr: &[u8], lookup_semantics: bool) -> KeyringError {
    let text = String::from_utf8_lossy(stderr).to_ascii_lowercase();
    if text.contains("locked")
        || text.contains("unlock")
        || text.contains("interaction is not allowed")
    {
        return KeyringError::Locked;
    }
    if text.contains("denied") || text.contains("permission") || text.contains("refused") {
        return KeyringError::AccessDenied {
            reason: String::from("Accès refusé par Secret Service Linux"),
        };
    }
    if text.contains("dbus")
        || text.contains("d-bus")
        || text.contains("autolaunch")
        || text.contains("cannot connect")
        || text.contains("no such interface")
    {
        return KeyringError::Unavailable {
            reason: String::from("Bus D-Bus / Secret Service Linux indisponible"),
        };
    }
    if lookup_semantics && code == Some(1) && text.trim().is_empty() {
        return KeyringError::NotFound;
    }
    if text.contains("not found") || text.contains("no such") {
        return KeyringError::NotFound;
    }
    KeyringError::Unavailable {
        reason: String::from("Échec d'accès au Secret Service Linux"),
    }
}

fn encode_secret_from_zeroizing(mut raw: Zeroizing<Vec<u8>>) -> Result<SecretString, KeyringError> {
    let s = std::str::from_utf8(raw.as_slice()).map_err(|_| KeyringError::Unavailable {
        reason: String::from("Secret retourné par le trousseau OS non UTF-8"),
    })?;
    let mut owned = Zeroizing::new(String::with_capacity(s.len()));
    owned.push_str(s);
    raw.zeroize();
    Ok(SecretString::from(std::mem::take(&mut *owned)))
}

fn require_dbus_address(raw: &str) -> Result<&str, KeyringError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(KeyringError::Unavailable {
            reason: String::from("DBUS_SESSION_BUS_ADDRESS absent ou vide (EXT-DIST)"),
        });
    }
    Ok(trimmed)
}

fn sanitize_macos_trusted_app_path(path: &std::path::Path) -> Result<String, KeyringError> {
    let text = path.to_str().ok_or_else(|| KeyringError::Unavailable {
        reason: String::from("chemin binaire Unleash non UTF-8 pour l'ACL Keychain macOS"),
    })?;
    if text.is_empty()
        || text.bytes().any(|b| b.is_ascii_control())
        || text.contains(['"', '\'', '\\', '$', '`'])
    {
        return Err(KeyringError::Unavailable {
            reason: String::from(
                "chemin binaire Unleash invalide pour l'ACL Keychain macOS (caractères interdits)",
            ),
        });
    }
    Ok(text.to_owned())
}

/// Construit les drapeaux `-T` macOS Keychain retirant `/usr/bin/security` de l'ACL par défaut
/// (`-T ""`) et restreignant l'accès déchiffré au binaire courant (et éventuels binaires frères
/// Unleash co-localisés) (`AUD-UNL-015`).
///
/// # Errors
/// Retourne [`KeyringError::Unavailable`] si l'exécutable courant ne peut pas être résolu ou
/// contient des caractères incompatibles avec le script `security -i`.
pub fn macos_trusted_application_acl_args() -> Result<String, KeyringError> {
    let exe = std::env::current_exe()
        .and_then(std::fs::canonicalize)
        .map_err(|err| KeyringError::Unavailable {
            reason: format!(
                "impossible de résoudre l'exécutable courant pour l'ACL Keychain macOS : {}",
                err.kind()
            ),
        })?;
    let mut apps = BTreeSet::new();
    apps.insert(sanitize_macos_trusted_app_path(&exe)?);
    if let Some(parent) = exe.parent() {
        for sibling in [
            "unleashd",
            "unleash",
            "unleash-gui",
            "unleash-tui",
            "unleash-web",
        ] {
            let candidate = parent.join(sibling);
            if candidate.is_file()
                && let Ok(canon) = std::fs::canonicalize(&candidate)
                && let Ok(sanitized) = sanitize_macos_trusted_app_path(&canon)
            {
                apps.insert(sanitized);
            }
        }
    }
    let mut out = String::from(r#"-T """#);
    for app in apps {
        use core::fmt::Write as _;
        let _ = write!(&mut out, " -T \"{app}\"");
    }
    Ok(out)
}

#[cfg(target_os = "macos")]
fn resolve_isolated_macos_keychain_from_env() -> Option<std::path::PathBuf> {
    let raw = std::env::var("UNLEASH_MACOS_KEYCHAIN_PATH").ok()?;
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.len() > 512
        || trimmed
            .bytes()
            .any(|b| b < 0x20 || b == 0x7f || b == b'"' || b == b'\\')
        || trimmed.contains("/.claude/")
        || !(trimmed.ends_with(".keychain-db") || trimmed.ends_with(".keychain"))
    {
        return None;
    }
    let path = std::path::PathBuf::from(trimmed);
    if !path.is_absolute() || !path.is_file() {
        return None;
    }
    Some(path)
}

#[cfg(target_os = "macos")]
fn load_macos_security_framework(
    service: &str,
    account: &str,
    test_keychain: Option<&std::path::Path>,
) -> Result<SecretString, KeyringError> {
    use security_framework::os::macos::keychain::SecKeychain;
    use security_framework::os::macos::passwords::find_generic_password;

    let search_keychains = test_keychain
        .map(SecKeychain::open)
        .transpose()
        .map_err(|err| KeyringError::Unavailable {
            reason: format!(
                "trousseau test macOS indisponible (OSStatus {})",
                err.code()
            ),
        })?
        .map(|kc| vec![kc]);

    match find_generic_password(search_keychains.as_deref(), service, account) {
        Ok((password_bytes, _item)) => {
            let mut raw = Zeroizing::new(password_bytes.as_ref().to_vec());
            drop(password_bytes);
            if let Some(b64_payload) = raw
                .as_slice()
                .strip_prefix(MACOS_KEYCHAIN_B64_PREFIX.as_bytes())
            {
                let decoded = base64_decode_zeroizing(b64_payload)?;
                raw.zeroize();
                encode_secret_from_zeroizing(decoded)
            } else {
                encode_secret_from_zeroizing(raw)
            }
        }
        Err(err) => {
            let code = err.code();
            // errSecItemNotFound = -25300
            if code == -25300 {
                Err(KeyringError::NotFound)
            // errSecInteractionNotAllowed = -25308
            } else if code == -25308 {
                Err(KeyringError::Locked)
            // errSecAuthFailed = -25293, errSecUserCanceled = -128, errSecACLNotSimple = -25244
            } else if matches!(code, -25293 | -128 | -25244) {
                Err(KeyringError::AccessDenied {
                    reason: format!("accès au trousseau macOS refusé (OSStatus {code})"),
                })
            } else {
                Err(KeyringError::Unavailable {
                    reason: format!("trousseau macOS indisponible (OSStatus {code})"),
                })
            }
        }
    }
}

impl KeyringPort for OsNativeKeyring {
    fn backend_kind(&self) -> KeyringBackendKind {
        match self.driver {
            OsKeyringDriver::MacosSecurity => KeyringBackendKind::MacosKeychain,
            OsKeyringDriver::LinuxSecretTool { .. } => KeyringBackendKind::LinuxSecretService,
        }
    }

    fn store(&self, reference: &SecretRef, mut secret: SecretString) -> Result<(), KeyringError> {
        let account = match Self::validate_account(reference) {
            Ok(a) => a,
            Err(err) => {
                secret.zeroize();
                return Err(err);
            }
        };
        if secret.expose_secret().is_empty() || secret.expose_secret().contains('\0') {
            secret.zeroize();
            return Err(KeyringError::InvalidReference(String::from(
                "Valeur secrète vide ou contenant un octet nul interdite",
            )));
        }

        let res = match &self.driver {
            OsKeyringDriver::MacosSecurity => self.store_macos(account, &secret),
            OsKeyringDriver::LinuxSecretTool {
                dbus_session_bus_address,
            } => {
                let dbus = require_dbus_address(dbus_session_bus_address)?;
                let label = format!("OVPT Unleash ({account})");
                let out = self
                    .runner
                    .run_command(
                        linux_secret_tool_bin(),
                        &[
                            "store",
                            "--label",
                            &label,
                            "service",
                            &self.service,
                            "account",
                            account,
                        ],
                        Some(secret.expose_secret().as_bytes()),
                        &[("DBUS_SESSION_BUS_ADDRESS", dbus)],
                    )
                    .map_err(|err| KeyringError::Unavailable {
                        reason: format!("Secret Service Linux indisponible : {}", err.kind()),
                    })?;
                if out.exit_code == Some(0) {
                    Ok(())
                } else {
                    Err(map_linux_failure(out.exit_code, &out.stderr, false))
                }
            }
        };
        secret.zeroize();
        res
    }

    fn load(&self, reference: &SecretRef) -> Result<SecretString, KeyringError> {
        let account = Self::validate_account(reference)?;
        match &self.driver {
            OsKeyringDriver::MacosSecurity => {
                #[cfg(target_os = "macos")]
                if self.use_native_security_framework {
                    return load_macos_security_framework(
                        &self.service,
                        account,
                        self.macos_keychain_path.as_deref(),
                    );
                }
                #[cfg(target_os = "macos")]
                let kc_suffix = self
                    .macos_keychain_path
                    .as_ref()
                    .map(|p| format!(" \"{}\"", p.display()))
                    .unwrap_or_default();
                #[cfg(not(target_os = "macos"))]
                let kc_suffix = "";
                let script = Zeroizing::new(format!(
                    "find-generic-password -a {account} -s {} -w{kc_suffix}\n",
                    self.service,
                ));
                let mut out = self
                    .runner
                    .run_command(MACOS_SECURITY_BIN, &["-i"], Some(script.as_bytes()), &[])
                    .map_err(|err| KeyringError::Unavailable {
                        reason: format!("Trousseau OS macOS indisponible : {}", err.kind()),
                    })?;
                if out.exit_code != Some(0) {
                    return Err(map_macos_failure(out.exit_code, &out.stderr));
                }
                strip_single_trailing_newline(&mut out.stdout);
                if let Some(b64_payload) = out
                    .stdout
                    .as_slice()
                    .strip_prefix(MACOS_KEYCHAIN_B64_PREFIX.as_bytes())
                {
                    let decoded = base64_decode_zeroizing(b64_payload)?;
                    out.stdout.zeroize();
                    encode_secret_from_zeroizing(decoded)
                } else {
                    encode_secret_from_zeroizing(out.stdout)
                }
            }
            OsKeyringDriver::LinuxSecretTool {
                dbus_session_bus_address,
            } => {
                let dbus = require_dbus_address(dbus_session_bus_address)?;
                let mut out = self
                    .runner
                    .run_command(
                        linux_secret_tool_bin(),
                        &["lookup", "service", &self.service, "account", account],
                        None,
                        &[("DBUS_SESSION_BUS_ADDRESS", dbus)],
                    )
                    .map_err(|err| KeyringError::Unavailable {
                        reason: format!("Secret Service Linux indisponible : {}", err.kind()),
                    })?;
                if out.exit_code != Some(0) {
                    return Err(map_linux_failure(out.exit_code, &out.stderr, true));
                }
                strip_single_trailing_newline(&mut out.stdout);
                if let Some(b64_payload) = out
                    .stdout
                    .as_slice()
                    .strip_prefix(MACOS_KEYCHAIN_B64_PREFIX.as_bytes())
                {
                    let decoded = base64_decode_zeroizing(b64_payload)?;
                    out.stdout.zeroize();
                    encode_secret_from_zeroizing(decoded)
                } else {
                    encode_secret_from_zeroizing(out.stdout)
                }
            }
        }
    }

    fn delete(&self, reference: &SecretRef) -> Result<(), KeyringError> {
        let account = Self::validate_account(reference)?;
        match &self.driver {
            OsKeyringDriver::MacosSecurity => {
                #[cfg(target_os = "macos")]
                let kc_suffix = self
                    .macos_keychain_path
                    .as_ref()
                    .map(|p| format!(" \"{}\"", p.display()))
                    .unwrap_or_default();
                #[cfg(not(target_os = "macos"))]
                let kc_suffix = "";
                let script = Zeroizing::new(format!(
                    "delete-generic-password -a {account} -s {}{kc_suffix}\n",
                    self.service,
                ));
                let out = self
                    .runner
                    .run_command(MACOS_SECURITY_BIN, &["-i"], Some(script.as_bytes()), &[])
                    .map_err(|err| KeyringError::Unavailable {
                        reason: format!("Trousseau OS macOS indisponible : {}", err.kind()),
                    })?;
                if out.exit_code == Some(0) {
                    Ok(())
                } else {
                    Err(map_macos_failure(out.exit_code, &out.stderr))
                }
            }
            OsKeyringDriver::LinuxSecretTool {
                dbus_session_bus_address,
            } => {
                let dbus = require_dbus_address(dbus_session_bus_address)?;
                match self.status(reference)? {
                    SecretStatus::Missing => return Err(KeyringError::NotFound),
                    SecretStatus::Locked => return Err(KeyringError::Locked),
                    SecretStatus::Present => {}
                }
                let out = self
                    .runner
                    .run_command(
                        linux_secret_tool_bin(),
                        &["clear", "service", &self.service, "account", account],
                        None,
                        &[("DBUS_SESSION_BUS_ADDRESS", dbus)],
                    )
                    .map_err(|err| KeyringError::Unavailable {
                        reason: format!("Secret Service Linux indisponible : {}", err.kind()),
                    })?;
                if out.exit_code == Some(0) {
                    Ok(())
                } else {
                    Err(map_linux_failure(out.exit_code, &out.stderr, false))
                }
            }
        }
    }

    fn status(&self, reference: &SecretRef) -> Result<SecretStatus, KeyringError> {
        let account = Self::validate_account(reference)?;
        match &self.driver {
            OsKeyringDriver::MacosSecurity => {
                #[cfg(target_os = "macos")]
                let kc_suffix = self
                    .macos_keychain_path
                    .as_ref()
                    .map(|p| format!(" \"{}\"", p.display()))
                    .unwrap_or_default();
                #[cfg(not(target_os = "macos"))]
                let kc_suffix = "";
                // Intentionnellement SANS `-w` ni `-g` : vérifie la présence sans lire le secret.
                let script = Zeroizing::new(format!(
                    "find-generic-password -a {account} -s {}{kc_suffix}\n",
                    self.service,
                ));
                let out = self
                    .runner
                    .run_command(MACOS_SECURITY_BIN, &["-i"], Some(script.as_bytes()), &[])
                    .map_err(|err| KeyringError::Unavailable {
                        reason: format!("Trousseau OS macOS indisponible : {}", err.kind()),
                    })?;
                if out.exit_code == Some(0) {
                    return Ok(SecretStatus::Present);
                }
                match map_macos_failure(out.exit_code, &out.stderr) {
                    KeyringError::NotFound => Ok(SecretStatus::Missing),
                    KeyringError::Locked => Ok(SecretStatus::Locked),
                    other => Err(other),
                }
            }
            OsKeyringDriver::LinuxSecretTool {
                dbus_session_bus_address,
            } => {
                let dbus = require_dbus_address(dbus_session_bus_address)?;
                let out = self
                    .runner
                    .run_command(
                        linux_secret_tool_bin(),
                        &[
                            "search",
                            "--all",
                            "service",
                            &self.service,
                            "account",
                            account,
                        ],
                        None,
                        &[("DBUS_SESSION_BUS_ADDRESS", dbus)],
                    )
                    .map_err(|err| KeyringError::Unavailable {
                        reason: format!("Secret Service Linux indisponible : {}", err.kind()),
                    })?;
                if out.exit_code == Some(0) {
                    return Ok(SecretStatus::Present);
                }
                match map_linux_failure(out.exit_code, &out.stderr, true) {
                    KeyringError::NotFound => Ok(SecretStatus::Missing),
                    KeyringError::Locked => Ok(SecretStatus::Locked),
                    other => Err(other),
                }
            }
        }
    }
}

#[cfg(test)]
mod sec_p3_3_tests {
    use super::*;

    #[test]
    fn linux_secret_tool_path_is_absolute_and_runner_clears_environment() {
        let bin = linux_secret_tool_bin();
        assert!(
            bin == "/usr/bin/secret-tool" || bin == "/bin/secret-tool",
            "chemin secret-tool non absolu: {bin}"
        );
        if std::path::Path::new("/usr/bin/env").is_file() {
            let runner = SystemKeyringCommandRunner;
            let out = runner
                .run_command(
                    "/usr/bin/env",
                    &[],
                    None,
                    &[("DBUS_SESSION_BUS_ADDRESS", "unix:path=/tmp/test-dbus")],
                )
                .expect("exécution /usr/bin/env");
            assert_eq!(out.exit_code, Some(0));
            let stdout = String::from_utf8_lossy(&out.stdout);
            let lines: Vec<&str> = stdout.lines().collect();
            assert_eq!(
                lines,
                vec!["DBUS_SESSION_BUS_ADDRESS=unix:path=/tmp/test-dbus"]
            );
        }
    }

    #[cfg(all(test, target_os = "macos"))]
    #[test]
    fn macos_real_isolated_keychain_acl_and_rotation() {
        use std::process::Command;

        let dir = unleash_testkit::local_test_dir("macos-kc-acl").expect("local temp dir");
        let kc_path = dir.path().join("isolated-audit-015.keychain-db");
        let kc_pw = "unleash-isolated-test-kc-pw";

        let create = Command::new(MACOS_SECURITY_BIN)
            .args(["create-keychain", "-p", kc_pw])
            .arg(&kc_path)
            .output()
            .expect("create-keychain");
        assert!(
            create.status.success(),
            "create-keychain failed: {}",
            String::from_utf8_lossy(&create.stderr)
        );
        let unlock = Command::new(MACOS_SECURITY_BIN)
            .args(["unlock-keychain", "-p", kc_pw])
            .arg(&kc_path)
            .output()
            .expect("unlock-keychain");
        assert!(
            unlock.status.success(),
            "unlock-keychain failed: {}",
            String::from_utf8_lossy(&unlock.stderr)
        );

        let mut keyring = OsNativeKeyring::macos_default();
        keyring.service = format!("ovpt.unleash.test.{}", std::process::id());
        keyring.macos_keychain_path = Some(kc_path.clone());

        let sref = SecretRef::new("aud-015-isolated-rotation").expect("valid ref");
        keyring
            .store(&sref, SecretString::from("canary-real-kc-v1".to_owned()))
            .expect("initial real isolated keychain store succeeds");
        assert_eq!(keyring.status(&sref).unwrap(), SecretStatus::Present);

        // Inspect the actual Keychain ACL via `security dump-keychain -a` (non-interactive, no SecurityAgent prompt):
        // `/usr/bin/security` MUST be absent from the ACL while `current_exe` is pinned.
        let dump = Command::new(MACOS_SECURITY_BIN)
            .args(["dump-keychain", "-a"])
            .arg(&kc_path)
            .output()
            .expect("run security dump-keychain -a");
        assert!(
            dump.status.success(),
            "dump-keychain -a failed: {}",
            String::from_utf8_lossy(&dump.stderr)
        );
        let dump_text = String::from_utf8_lossy(&dump.stdout);
        let current_exe = std::env::current_exe().unwrap().canonicalize().unwrap();
        assert!(
            dump_text.contains(&current_exe.display().to_string()),
            "AUD-UNL-015: ACL must pin current_exe ({}):\n{dump_text}",
            current_exe.display()
        );
        assert!(
            !dump_text.contains("/usr/bin/security"),
            "AUD-UNL-015: /usr/bin/security MUST be stripped from ACL:\n{dump_text}"
        );

        // Native `security-framework` call from the trusted current_exe reads v1 cleanly
        assert_eq!(
            keyring.load(&sref).expect("native load v1").expose_secret(),
            "canary-real-kc-v1"
        );

        // Rotating the secret on the hardened item MUST succeed cleanly via delete + re-add (-25299 recovery)
        keyring
            .store(&sref, SecretString::from("canary-real-kc-v2".to_owned()))
            .expect("second store rotates cleanly on hardened macOS keychain item");
        assert_eq!(
            keyring.load(&sref).expect("native load v2").expose_secret(),
            "canary-real-kc-v2"
        );

        keyring.delete(&sref).expect("real delete succeeds");
        assert_eq!(keyring.status(&sref).unwrap(), SecretStatus::Missing);
    }
}
