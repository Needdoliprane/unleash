// SPDX-License-Identifier: Apache-2.0
//! Coffre de secrets local fail-closed et tampon mémoire rédigé pour la TUI (`TUI-010`, `REQ-SEC-003`).
//!
//! Garanties strictes :
//! - Aucun octet secret dans `Debug`, `Display`, les logs ou les enveloppes IPC ;
//! - Tampon UTF-8 borné réécrit à zéro avant libération (`Drop`, annulation, soumission) ;
//! - Aucun repli en clair sur disque (`UnavailableSecretVault` refuse en fail-closed).

use core::fmt;
use std::collections::BTreeMap;
use std::io::Write as _;
use std::process::{Command, Stdio};
use std::sync::Mutex;

use thiserror::Error;
use unleash_domain::SecretRef;
use zeroize::{Zeroize as _, Zeroizing};

/// Taille maximale en octets acceptée pour un secret saisi en TUI (16 KiB).
pub const MAX_TUI_SECRET_BYTES: usize = 16 * 1024;
/// Plafond visuel des astérisques affichés à l'écran.
pub const MAX_MASKED_ASTERISKS: usize = 64;
/// Nom canonique du service trousseau OS aligné sur `OsNativeKeyring` (`unleash-platform`).
pub const OS_KEYRING_SERVICE: &str = "ovpt.unleash";

const DEFAULT_OS_KEYRING_SERVICE: &str = OS_KEYRING_SERVICE;
#[cfg(any(target_os = "macos", test))]
const MACOS_KEYCHAIN_B64_PREFIX: &str = "ovpt-b64v1:";

/// Tampon mémoire rédigé pour la saisie masquée en TUI à capacité fixe pré-allouée
/// (`MAX_TUI_SECRET_BYTES`) et protégé par RAII [`Zeroizing`] afin de garantir le zéroïsage
/// sans réallocation ni copies résiduelles sur le tas.
///
/// Son implémentation [`fmt::Debug`] ne révèle jamais la longueur ni les octets du secret.
pub struct RedactedSecretBuffer {
    bytes: Zeroizing<Vec<u8>>,
}

impl Default for RedactedSecretBuffer {
    fn default() -> Self {
        Self::new()
    }
}

impl Clone for RedactedSecretBuffer {
    fn clone(&self) -> Self {
        let mut bytes = Zeroizing::new(Vec::with_capacity(MAX_TUI_SECRET_BYTES));
        bytes.extend_from_slice(&self.bytes);
        Self { bytes }
    }
}

impl fmt::Debug for RedactedSecretBuffer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("RedactedSecretBuffer([REDACTED])")
    }
}

impl RedactedSecretBuffer {
    /// Crée un tampon secret vide à capacité fixe pré-allouée (`MAX_TUI_SECRET_BYTES`).
    #[must_use]
    pub fn new() -> Self {
        Self {
            bytes: Zeroizing::new(Vec::with_capacity(MAX_TUI_SECRET_BYTES)),
        }
    }

    /// Indique si le tampon est vide.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.bytes.is_empty()
    }

    /// Nombre de caractères scalaires saisis (utile pour le masquage visuel `*`).
    #[must_use]
    pub fn masked_char_len(&self) -> usize {
        self.as_utf8().map_or(0, |s| s.chars().count())
    }

    /// Aperçu visuel purement masqué (`*`), plafonné à [`MAX_MASKED_ASTERISKS`].
    #[must_use]
    pub fn masked_preview(&self) -> String {
        "*".repeat(self.masked_char_len().min(MAX_MASKED_ASTERISKS))
    }

    /// Accès emprunté aux octets UTF-8 valides pour remise directe au coffre OS.
    #[must_use]
    pub fn as_bytes(&self) -> &[u8] {
        &self.bytes
    }

    /// Accès emprunté en `&str` si le tampon est UTF-8 valide.
    fn as_utf8(&self) -> Option<&str> {
        std::str::from_utf8(&self.bytes).ok()
    }

    /// Ajoute un caractère non-contrôle sans dépasser [`MAX_TUI_SECRET_BYTES`].
    pub fn push_char(&mut self, ch: char) -> bool {
        if ch.is_control() || ch == '\0' {
            return false;
        }
        let mut enc = [0u8; 4];
        let slice = ch.encode_utf8(&mut enc).as_bytes();
        if self.bytes.len().saturating_add(slice.len()) > MAX_TUI_SECRET_BYTES {
            return false;
        }
        self.bytes.extend_from_slice(slice);
        true
    }

    /// Ajoute une tranche collée en ignorant `\r`/`\n` et caractères de contrôle.
    pub fn push_pasted(&mut self, pasted: &str) {
        for ch in pasted.chars() {
            if !self.push_char(ch) && ch != '\r' && ch != '\n' {
                break;
            }
        }
    }

    /// Supprime le dernier caractère UTF-8 en réécrivant à zéro les octets retirés.
    pub fn pop_char(&mut self) -> bool {
        let Some(last_len) = self
            .as_utf8()
            .and_then(|s| s.chars().next_back())
            .map(char::len_utf8)
        else {
            return false;
        };
        let keep = self.bytes.len().saturating_sub(last_len);
        if let Some(tail) = self.bytes.get_mut(keep..) {
            tail.zeroize();
        }
        self.bytes.truncate(keep);
        true
    }

    /// Réécrit immédiatement à zéro tout le tampon et le vide tout en préservant sa capacité fixe.
    pub fn wipe(&mut self) {
        self.bytes.as_mut_slice().zeroize();
        self.bytes.clear();
    }
}

/// Erreur de coffre de secrets sans jamais exposer le secret saisi.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
#[non_exhaustive]
pub enum SecretVaultError {
    /// Coffre OS absent, non configuré ou sans bus de session actif.
    #[error("Coffre de secrets indisponible : {reason}")]
    Unavailable {
        /// Motif d'indisponibilité non secret.
        reason: String,
    },
    /// Coffre OS actuellement verrouillé.
    #[error("Coffre de secrets verrouillé (SECRET_STORE_LOCKED)")]
    Locked,
    /// Accès refusé par le trousseau OS.
    #[error("Accès au coffre de secrets refusé : {reason}")]
    AccessDenied {
        /// Motif du refus non secret.
        reason: String,
    },
    /// Référence ou valeur incompatible avec les règles de sécurité.
    #[error("Entrée de secret invalide : {reason}")]
    InvalidInput {
        /// Motif de rejet non secret.
        reason: String,
    },
    /// Erreur d'exécution du binaire OS.
    #[error("Erreur I/O du coffre de secrets : {reason}")]
    Io {
        /// Description non secrète de l'erreur I/O.
        reason: String,
    },
}

/// Port abstrait de persistance des octets secrets dans un coffre sécurisé (trousseau OS ou double de test).
pub trait SecretVaultBackend: Send + Sync + fmt::Debug {
    /// Identifiant technique du backend (`os_keychain`, `linux_secret_service`, `unavailable`, etc.).
    fn backend_kind(&self) -> &'static str;

    /// Persiste le secret UTF-8 sous la référence opaque `reference`.
    ///
    /// # Errors
    /// Retourne une erreur typée [`SecretVaultError`] sans divulguer `secret_utf8`.
    fn store_secret(
        &self,
        reference: &SecretRef,
        secret_utf8: &[u8],
    ) -> Result<(), SecretVaultError>;
}

/// Backend fail-closed lorsqu'aucun trousseau OS actif ou double de test n'est configuré.
#[derive(Debug, Default)]
pub struct UnavailableSecretVault {
    reason: String,
}

impl UnavailableSecretVault {
    /// Construit un adaptateur fail-closed explicite.
    #[must_use]
    pub fn new(reason: impl Into<String>) -> Self {
        Self {
            reason: reason.into(),
        }
    }
}

impl SecretVaultBackend for UnavailableSecretVault {
    fn backend_kind(&self) -> &'static str {
        "unavailable"
    }

    fn store_secret(
        &self,
        _reference: &SecretRef,
        _secret_utf8: &[u8],
    ) -> Result<(), SecretVaultError> {
        let msg = if self.reason.trim().is_empty() {
            String::from("Aucun trousseau OS configuré ou actif pour persister le secret")
        } else {
            self.reason.clone()
        };
        Err(SecretVaultError::Unavailable { reason: msg })
    }
}

/// Double testable en mémoire conservant uniquement des tampons protégés par RAII [`Zeroizing`].
#[derive(Default)]
pub struct InMemorySecretVault {
    entries: Mutex<BTreeMap<String, Zeroizing<Vec<u8>>>>,
    locked: Mutex<bool>,
}

impl fmt::Debug for InMemorySecretVault {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let count = self.entries.lock().map_or(0, |g| g.len());
        let locked = self.locked.lock().is_ok_and(|g| *g);
        f.debug_struct("InMemorySecretVault")
            .field("entry_count", &count)
            .field("locked", &locked)
            .field("entries", &"[REDACTED]")
            .finish()
    }
}

impl InMemorySecretVault {
    /// Crée un coffre en mémoire déverrouillé pour les tests.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Verrouille ou déverrouille ce coffre de test.
    pub fn set_locked(&self, locked: bool) {
        if let Ok(mut g) = self.locked.lock() {
            *g = locked;
        }
    }

    /// Vérifie si une référence donnée a été stockée avec le contenu attendu sans exposer le secret.
    #[must_use]
    pub fn contains_secret_matching(&self, reference: &SecretRef, expected_utf8: &[u8]) -> bool {
        self.entries
            .lock()
            .ok()
            .and_then(|g| {
                g.get(reference.as_opaque_str())
                    .map(|v| v.as_slice() == expected_utf8)
            })
            .unwrap_or(false)
    }

    /// Nombre de références enregistrées dans ce coffre.
    #[must_use]
    pub fn len(&self) -> usize {
        self.entries.lock().map_or(0, |g| g.len())
    }

    /// Indique si aucune référence n'est enregistrée.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

impl SecretVaultBackend for InMemorySecretVault {
    fn backend_kind(&self) -> &'static str {
        "in_memory_test_vault"
    }

    fn store_secret(
        &self,
        reference: &SecretRef,
        secret_utf8: &[u8],
    ) -> Result<(), SecretVaultError> {
        if self.locked.lock().is_ok_and(|g| *g) {
            return Err(SecretVaultError::Locked);
        }
        if secret_utf8.is_empty() || secret_utf8.contains(&0) {
            return Err(SecretVaultError::InvalidInput {
                reason: String::from("Secret vide ou contenant un octet nul interdit"),
            });
        }
        let Ok(mut guard) = self.entries.lock() else {
            return Err(SecretVaultError::Io {
                reason: String::from("Verrou interne du coffre empoisonné"),
            });
        };
        guard.insert(
            reference.as_opaque_str().to_owned(),
            Zeroizing::new(secret_utf8.to_vec()),
        );
        Ok(())
    }
}

#[derive(Debug, Clone)]
enum OsVaultDriver {
    #[cfg(target_os = "macos")]
    MacosSecurity,
    #[cfg(target_os = "linux")]
    LinuxSecretTool { dbus_session_bus_address: String },
}

/// Adaptateur OS natif compatible avec le format de stockage `unleash-platform` (`/usr/bin/security -i`
/// sur macOS, `secret-tool` sur Linux Secret Service).
#[derive(Debug, Clone)]
pub struct OsSecretVault {
    driver: OsVaultDriver,
    service: String,
}

impl OsSecretVault {
    /// Détecte l'adaptateur OS disponible ou retourne [`UnavailableSecretVault`] sans repli en clair.
    #[must_use]
    pub fn detect_default() -> std::sync::Arc<dyn SecretVaultBackend> {
        #[cfg(target_os = "macos")]
        {
            if !std::path::Path::new("/usr/bin/security").is_file() {
                return std::sync::Arc::new(UnavailableSecretVault::new(
                    "/usr/bin/security absent sur ce poste macOS",
                ));
            }
            match Command::new("/usr/bin/security")
                .arg("show-keychain-info")
                .stdin(Stdio::null())
                .output()
            {
                Ok(out) if out.status.success() => std::sync::Arc::new(Self {
                    driver: OsVaultDriver::MacosSecurity,
                    service: String::from(DEFAULT_OS_KEYRING_SERVICE),
                }),
                Ok(out) => {
                    let stderr_lower = String::from_utf8_lossy(&out.stderr).to_ascii_lowercase();
                    if stderr_lower.contains("locked")
                        || stderr_lower.contains("interaction is not allowed")
                    {
                        std::sync::Arc::new(UnavailableSecretVault::new(
                            "Trousseau OS macOS indisponible ou verrouillé en session courante",
                        ))
                    } else {
                        std::sync::Arc::new(UnavailableSecretVault::new(
                            "Trousseau OS macOS par défaut indisponible",
                        ))
                    }
                }
                Err(_) => std::sync::Arc::new(UnavailableSecretVault::new(
                    "Trousseau OS macOS indisponible",
                )),
            }
        }
        #[cfg(target_os = "linux")]
        {
            let dbus = std::env::var("DBUS_SESSION_BUS_ADDRESS")
                .ok()
                .map(|v| v.trim().to_owned())
                .filter(|v| !v.is_empty());
            let Some(dbus_session_bus_address) = dbus else {
                return std::sync::Arc::new(UnavailableSecretVault::new(
                    "DBUS_SESSION_BUS_ADDRESS absent (Secret Service Linux indisponible)",
                ));
            };
            let has_secret_tool = std::env::var_os("PATH").is_some_and(|p| {
                std::env::split_paths(&p).any(|dir| dir.join("secret-tool").is_file())
            });
            if !has_secret_tool {
                return std::sync::Arc::new(UnavailableSecretVault::new(
                    "Binaire `secret-tool` absent du PATH",
                ));
            }
            std::sync::Arc::new(Self {
                driver: OsVaultDriver::LinuxSecretTool {
                    dbus_session_bus_address,
                },
                service: String::from(DEFAULT_OS_KEYRING_SERVICE),
            })
        }
        #[cfg(not(any(target_os = "macos", target_os = "linux")))]
        {
            std::sync::Arc::new(UnavailableSecretVault::new(
                "Trousseau OS non pris en charge sur cette plateforme",
            ))
        }
    }

    fn validate_account(reference: &SecretRef) -> Result<&str, SecretVaultError> {
        let key = reference.as_opaque_str();
        let valid = !key.is_empty()
            && key.len() <= 256
            && !key.starts_with('-')
            && key.bytes().all(|b| {
                b.is_ascii_alphanumeric()
                    || matches!(b, b'.' | b'_' | b':' | b'/' | b'-' | b'@' | b'+' | b'=')
            });
        if !valid {
            return Err(SecretVaultError::InvalidInput {
                reason: String::from("Référence opaque invalide pour le trousseau OS"),
            });
        }
        Ok(key)
    }
}

#[cfg(any(target_os = "macos", test))]
fn encode_b64_bytes(bytes: &[u8]) -> Zeroizing<Vec<u8>> {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = Zeroizing::new(Vec::with_capacity(
        bytes.len().div_ceil(3).saturating_mul(4),
    ));
    for chunk in bytes.chunks(3) {
        let b0 = u32::from(chunk.first().copied().unwrap_or(0));
        let b1 = u32::from(chunk.get(1).copied().unwrap_or(0));
        let b2 = u32::from(chunk.get(2).copied().unwrap_or(0));
        let triple = (b0 << 16) | (b1 << 8) | b2;
        if let Some(&c0) = ALPHABET.get(((triple >> 18) & 0x3f) as usize) {
            out.push(c0);
        }
        if let Some(&c1) = ALPHABET.get(((triple >> 12) & 0x3f) as usize) {
            out.push(c1);
        }
        out.push(if chunk.len() > 1 {
            ALPHABET
                .get(((triple >> 6) & 0x3f) as usize)
                .copied()
                .unwrap_or(b'=')
        } else {
            b'='
        });
        out.push(if chunk.len() > 2 {
            ALPHABET
                .get((triple & 0x3f) as usize)
                .copied()
                .unwrap_or(b'=')
        } else {
            b'='
        });
    }
    out
}

#[cfg(any(target_os = "macos", test))]
fn append_hex_lower(out: &mut Vec<u8>, bytes: &[u8]) {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    for &b in bytes {
        if let Some(&hi) = HEX.get(usize::from(b >> 4)) {
            out.push(hi);
        }
        if let Some(&lo) = HEX.get(usize::from(b & 0x0f)) {
            out.push(lo);
        }
    }
}

/// Construit le script `security -i` à capacité exacte pré-allouée protégé par RAII [`Zeroizing`]
/// (zéro réallocation de tampons secrets, zéroïsage garanti même sur erreur `spawn()?`).
#[cfg(any(target_os = "macos", test))]
fn build_macos_keychain_script(
    service: &str,
    account: &str,
    secret_utf8: &[u8],
) -> Result<Zeroizing<Vec<u8>>, SecretVaultError> {
    let acl_args =
        unleash_platform::keyring::macos_trusted_application_acl_args().map_err(|_| {
            SecretVaultError::Unavailable {
                reason: String::from(
                    "Impossible de résoudre les exécutables Unleash pour l'ACL Keychain macOS",
                ),
            }
        })?;
    let b64 = encode_b64_bytes(secret_utf8);
    let mut wrapped = Zeroizing::new(Vec::with_capacity(
        MACOS_KEYCHAIN_B64_PREFIX.len().saturating_add(b64.len()),
    ));
    wrapped.extend_from_slice(MACOS_KEYCHAIN_B64_PREFIX.as_bytes());
    wrapped.extend_from_slice(&b64);
    drop(b64);

    let prefix = format!("add-generic-password -U -a {account} -s {service} {acl_args} -X ");
    let mut script = Zeroizing::new(Vec::with_capacity(
        prefix
            .len()
            .saturating_add(wrapped.len().saturating_mul(2))
            .saturating_add(1),
    ));
    script.extend_from_slice(prefix.as_bytes());
    append_hex_lower(&mut script, &wrapped);
    drop(wrapped);
    script.push(b'\n');
    Ok(script)
}

impl SecretVaultBackend for OsSecretVault {
    fn backend_kind(&self) -> &'static str {
        match self.driver {
            #[cfg(target_os = "macos")]
            OsVaultDriver::MacosSecurity => "os_keychain",
            #[cfg(target_os = "linux")]
            OsVaultDriver::LinuxSecretTool { .. } => "linux_secret_service",
        }
    }

    fn store_secret(
        &self,
        reference: &SecretRef,
        secret_utf8: &[u8],
    ) -> Result<(), SecretVaultError> {
        let account = Self::validate_account(reference)?;
        if secret_utf8.is_empty() || secret_utf8.contains(&0) {
            return Err(SecretVaultError::InvalidInput {
                reason: String::from("Secret vide ou contenant un octet nul interdit"),
            });
        }
        match &self.driver {
            #[cfg(target_os = "macos")]
            OsVaultDriver::MacosSecurity => store_secret_macos(&self.service, account, secret_utf8),
            #[cfg(target_os = "linux")]
            OsVaultDriver::LinuxSecretTool {
                dbus_session_bus_address,
            } => store_secret_linux(
                &self.service,
                dbus_session_bus_address,
                account,
                secret_utf8,
            ),
        }
    }
}

#[cfg(any(target_os = "macos", test))]
fn is_macos_duplicate_or_acl_conflict(code: Option<i32>, stderr: &[u8]) -> bool {
    let text = String::from_utf8_lossy(stderr).to_ascii_lowercase();
    let locked = code == Some(36)
        || code == Some(51)
        || text.contains("locked")
        || text.contains("interaction is not allowed")
        || text.contains("passphrase");
    !locked
        && (code == Some(45)
            || text.contains("-25299")
            || text.contains("errsecduplicateitem")
            || text.contains("already exists")
            || text.contains("seckeychainitemsetaccess"))
}

#[cfg(target_os = "macos")]
fn run_security_interactive(
    script: &mut Zeroizing<Vec<u8>>,
) -> Result<std::process::Output, SecretVaultError> {
    let mut child = Command::new("/usr/bin/security")
        .arg("-i")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| SecretVaultError::Unavailable {
            reason: format!("Impossible de lancer `/usr/bin/security` : {}", e.kind()),
        })?;
    if let Some(mut stdin) = child.stdin.take() {
        let write_res = stdin.write_all(script);
        script.zeroize();
        write_res.map_err(|e| SecretVaultError::Io {
            reason: format!("Écriture stdin `/usr/bin/security` : {}", e.kind()),
        })?;
    } else {
        script.zeroize();
    }
    child.wait_with_output().map_err(|e| SecretVaultError::Io {
        reason: format!("Attente `/usr/bin/security` : {}", e.kind()),
    })
}

#[cfg(target_os = "macos")]
fn store_secret_macos(
    service: &str,
    account: &str,
    secret_utf8: &[u8],
) -> Result<(), SecretVaultError> {
    let mut probe_script =
        Zeroizing::new(format!("find-generic-password -a {account} -s {service}\n").into_bytes());
    let probe_out = run_security_interactive(&mut probe_script)?;
    if probe_out.status.success() {
        let mut del_script = Zeroizing::new(
            format!("delete-generic-password -a {account} -s {service}\n").into_bytes(),
        );
        let _ = run_security_interactive(&mut del_script)?;
    }

    let mut script = build_macos_keychain_script(service, account, secret_utf8)?;
    let mut output = run_security_interactive(&mut script)?;
    if output.status.success() {
        return Ok(());
    }
    if is_macos_duplicate_or_acl_conflict(output.status.code(), &output.stderr) {
        let mut del_script = Zeroizing::new(
            format!("delete-generic-password -a {account} -s {service}\n").into_bytes(),
        );
        let del_out = run_security_interactive(&mut del_script)?;
        let del_lower = String::from_utf8_lossy(&del_out.stderr).to_ascii_lowercase();
        if del_out.status.success()
            || del_out.status.code() == Some(44)
            || del_lower.contains("could not be found")
        {
            let mut retry_script = build_macos_keychain_script(service, account, secret_utf8)?;
            let retry_out = run_security_interactive(&mut retry_script)?;
            if retry_out.status.success() {
                return Ok(());
            }
            output = retry_out;
        } else {
            output = del_out;
        }
    }
    let text = String::from_utf8_lossy(&output.stderr).to_ascii_lowercase();
    let code = output.status.code();
    if code == Some(36)
        || code == Some(51)
        || text.contains("locked")
        || text.contains("interaction is not allowed")
        || text.contains("passphrase")
    {
        return Err(SecretVaultError::Locked);
    }
    if text.contains("denied")
        || text.contains("permission")
        || text.contains("not permitted")
        || text.contains("errsecauthfailed")
    {
        return Err(SecretVaultError::AccessDenied {
            reason: String::from("Accès refusé par le trousseau macOS"),
        });
    }
    Err(SecretVaultError::Unavailable {
        reason: String::from("Échec d'enregistrement dans le trousseau macOS"),
    })
}

#[cfg(target_os = "linux")]
fn store_secret_linux(
    service: &str,
    dbus_session_bus_address: &str,
    account: &str,
    secret_utf8: &[u8],
) -> Result<(), SecretVaultError> {
    let label = format!("OVPT Unleash ({account})");
    let mut child = Command::new("secret-tool")
        .args([
            "store", "--label", &label, "service", service, "account", account,
        ])
        .env("DBUS_SESSION_BUS_ADDRESS", dbus_session_bus_address)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| SecretVaultError::Unavailable {
            reason: format!("Impossible de lancer `secret-tool` : {}", e.kind()),
        })?;
    if let Some(mut stdin) = child.stdin.take() {
        stdin
            .write_all(secret_utf8)
            .map_err(|e| SecretVaultError::Io {
                reason: format!("Écriture stdin `secret-tool` : {}", e.kind()),
            })?;
    }
    let output = child.wait_with_output().map_err(|e| SecretVaultError::Io {
        reason: format!("Attente `secret-tool` : {}", e.kind()),
    })?;
    if output.status.success() {
        return Ok(());
    }
    let text = String::from_utf8_lossy(&output.stderr).to_ascii_lowercase();
    if text.contains("locked") {
        return Err(SecretVaultError::Locked);
    }
    if text.contains("denied") || text.contains("permission") {
        return Err(SecretVaultError::AccessDenied {
            reason: String::from("Accès refusé par Secret Service"),
        });
    }
    Err(SecretVaultError::Unavailable {
        reason: String::from("Échec d'enregistrement via `secret-tool`"),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn os_service_matches_ovpt_unleash_and_buffers_never_reallocate() {
        assert_eq!(OS_KEYRING_SERVICE, "ovpt.unleash");

        let mut buf = RedactedSecretBuffer::new();
        let cap0 = buf.bytes.capacity();
        assert!(cap0 >= MAX_TUI_SECRET_BYTES);
        for i in 0..512 {
            let offset = u8::try_from(i % 26).unwrap_or(0);
            assert!(buf.push_char(char::from(b'a' + offset)));
        }
        assert_eq!(
            buf.bytes.capacity(),
            cap0,
            "zéro réallocation RedactedSecretBuffer"
        );
        let cloned = buf.clone();
        assert_eq!(
            cloned.bytes.capacity(),
            cap0,
            "clone garde capacité fixe pré-allouée"
        );
        buf.wipe();
        assert!(buf.is_empty());
        assert_eq!(
            buf.bytes.capacity(),
            cap0,
            "wipe preserve capacite fixe sans reallouer"
        );
        assert!(buf.push_char('z'));
        assert_eq!(buf.bytes.capacity(), cap0);

        let b64 = encode_b64_bytes(b"sk-test-secret");
        assert_eq!(b64.len(), b64.capacity(), "zéro réallocation base64");

        let script = build_macos_keychain_script(OS_KEYRING_SERVICE, "acct-1", b"sk-test-secret")
            .unwrap_or_else(|e| panic!("build_macos_keychain_script failed: {e}"));
        assert_eq!(
            script.len(),
            script.capacity(),
            "zéro réallocation script macOS"
        );
        let text = String::from_utf8(script.to_vec()).unwrap_or_default();
        assert!(text.starts_with(r#"add-generic-password -U -a acct-1 -s ovpt.unleash -T """#));
        assert!(text.contains(" -X "));
        assert!(!text.contains("sk-test-secret"));

        assert!(is_macos_duplicate_or_acl_conflict(
            Some(45),
            b"security: SecKeychainItemSetAccess: User canceled the operation.\nadd-generic-password: returned -25299\n"
        ));
        assert!(!is_macos_duplicate_or_acl_conflict(
            Some(36),
            b"The specified keychain is locked (User interaction is not allowed)."
        ));
    }
}
