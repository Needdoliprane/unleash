// SPDX-License-Identifier: Apache-2.0
//! Sous-commandes natives internes `unleash runtime` pour les conteneurs distroless sans shell
//! (`M299` Lot B2, `INV-032`, `INV-052`, `REQ-CORE-001`).
//!
//! Remplace intégralement tous les appels `/bin/sh` et `/bin/bash` des `initContainers`,
//! hooks `postStart` et sondes Docker Compose dans une image `gcr.io/distroless/cc-debian13:nonroot`.

use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions};
use std::io::{Read as _, Write as _};
#[cfg(unix)]
use std::os::unix::fs::{
    FileTypeExt as _, MetadataExt as _, OpenOptionsExt as _, PermissionsExt as _,
};
use std::path::{Component, Path, PathBuf};
use std::time::{Duration, Instant};

use clap::{Args, Subcommand};
use serde_json::{Map, Value, json};
use sha2::{Digest as _, Sha256};
use unleash_client::{ClientConfig, ClientError, UnleashClient};
use unleash_domain::{CommandId, RequestId, Revision};
use unleash_protocol::{
    ClientKind, CommandEnvelope, ErrorCode, MAX_FRAME_BYTES, ProtocolVersion, QueryEnvelope,
    from_json_str_strict,
};
use uuid::Uuid;

use crate::{CliError, next_uuid, resolve_socket_path};

/// Sous-commandes internes `unleash runtime` utilisées par Kubernetes et Docker Compose distroless.
#[derive(Debug, Subcommand)]
pub enum RuntimeCommand {
    /// Prépare les répertoires locaux/NFS, hydrate `SQLite` en fail-closed, fusionne le bundle CA et
    /// retire tout bit `S_ISGID` (`0700` exact, `BUG-M91-01`).
    InitDirs(RuntimeInitDirsArgs),
    /// Copie des fichiers secrets montés en lecture seule vers un tmpfs privé en mode strict (`0400`).
    StageSecrets(RuntimeStageSecretsArgs),
    /// Amorce de façon idempotente le fournisseur IA local Airgap et les réglages initiaux sur UDS.
    BootstrapAirgapProvider(RuntimeBootstrapAirgapProviderArgs),
    /// Sonde HTTP loopback native pour les healthchecks Docker Compose distroless.
    ProbeHttp(RuntimeProbeHttpArgs),
    /// Prépare les volumes locaux et `unleash-web.toml` pour `deploy/web/compose.local.yaml`.
    InitComposeLocal(RuntimeInitComposeLocalArgs),
    /// Inspecte l'état runtime en lecture seule sans shell et sans exposer aucun secret (`INV-052`).
    InspectRuntime(RuntimeInspectRuntimeArgs),
    /// Inspecte la persistance NFS, le symlink atomique `current` et `COMPLETE.json` sans shell.
    InspectPersist(RuntimeInspectPersistArgs),
    /// Sonde TCP/DNS native (positive ou `--expect-blocked`) émettant du JSON pur sur une ligne.
    ProbeTcp(RuntimeProbeTcpArgs),
}

/// Options de `unleash runtime init-dirs`.
#[derive(Debug, Clone, Args)]
pub struct RuntimeInitDirsArgs {
    /// Racine locale (`emptyDir`, défaut `/var/lib/unleash`).
    #[arg(long, default_value = "/var/lib/unleash")]
    pub local_root: PathBuf,

    /// Racine `SQLite` locale (défaut `/var/lib/unleash/data`).
    #[arg(long, default_value = "/var/lib/unleash/data")]
    pub data_root: PathBuf,

    /// Répertoire de persistance NFS (défaut `/var/lib/unleash-persist`).
    #[arg(long, default_value = "/var/lib/unleash-persist")]
    pub persist_sync_dir: PathBuf,

    /// Répertoire privé du socket Unix de rendez-vous (défaut `/run/unleash-rdv/rdv`).
    #[arg(long, default_value = "/run/unleash-rdv/rdv")]
    pub rendezvous_dir: PathBuf,

    /// Chemin du binaire `unleashd` à invoquer pour `--hydrate-only`.
    #[arg(long, default_value = "/usr/local/bin/unleashd")]
    pub daemon_bin: PathBuf,

    /// Ignorer l'appel `--hydrate-only` (réservé aux contextes sans synchronisation NFS).
    #[arg(long, default_value_t = false)]
    pub skip_hydrate: bool,

    /// Chemin du bundle CA système (ex. `/etc/ssl/certs/ca-certificates.crt` en Cloud ; omis en Airgap).
    #[arg(long)]
    pub system_ca: Option<PathBuf>,

    /// Chemin du certificat CA privé OVPT (ex. `/etc/ovtp-pki/ca.crt`).
    #[arg(long)]
    pub ovtp_ca: Option<PathBuf>,

    /// Échoue fermé si `--ovtp-ca` est absent (obligatoire en mode Airgap strict).
    #[arg(long, default_value_t = false)]
    pub require_ovtp_ca: bool,

    /// Fichier de sortie du bundle CA fusionné (ex. `/var/lib/unleash/config/ca-bundle.crt`).
    #[arg(long)]
    pub ca_bundle_out: Option<PathBuf>,

    /// Mode minimal : prépare uniquement ces répertoires `<chemin>:<mode_octal>` (ex. `/run/unleash/rdv:0700`)
    /// en retirant tout bit `S_ISGID`, sans toucher `--local-root` ni `--persist-sync-dir` (`RBH-010`).
    #[arg(long = "dir")]
    pub dirs: Vec<String>,
}

/// Options de `unleash runtime stage-secrets`.
#[derive(Debug, Clone, Args)]
pub struct RuntimeStageSecretsArgs {
    /// Répertoire source (utilisé conjointement avec `--dst-dir` et `--file`).
    #[arg(long)]
    pub src_dir: Option<PathBuf>,

    /// Répertoire destination tmpfs (utilisé conjointement avec `--src-dir` et `--file`).
    #[arg(long)]
    pub dst_dir: Option<PathBuf>,

    /// Fichier à copier (`<nom>` ou `<nom_source>:<nom_dest>`, répétable) sous `--src-dir`/`--dst-dir`.
    #[arg(long = "file")]
    pub files: Vec<String>,

    /// Copie explicite `<chemin_source>:<chemin_dest>` (répétable, supporte plusieurs volumes sources).
    #[arg(long = "copy")]
    pub copies: Vec<String>,

    /// Fichier sentinelle optionnel sous `--src-dir` : s'il est absent, purge les cibles et réussit (`0`).
    #[arg(long)]
    pub optional_sentinel: Option<String>,

    /// Permissions octales appliquées aux fichiers copiés (défaut `0400`, jamais world-readable).
    #[arg(long, default_value = "0400")]
    pub mode: String,
}

/// Options de `unleash runtime bootstrap-airgap-provider`.
#[derive(Debug, Clone, Args)]
pub struct RuntimeBootstrapAirgapProviderArgs {
    /// Identifiant UUID du profil fournisseur Airgap à amorcer.
    #[arg(long)]
    pub profile_id: Uuid,

    /// Version initiale attendue du profil fournisseur (défaut `1`).
    #[arg(long, default_value_t = 1)]
    pub profile_version: u64,

    /// Fichier JSON de définition du profil fournisseur (`provider-nemotron.json`).
    #[arg(long)]
    pub provider_file: PathBuf,

    /// Fichier JSON des réglages initiaux (`settings-airgap.json`).
    #[arg(long)]
    pub settings_file: PathBuf,

    /// Délai maximal d'attente de disponibilité du socket daemon en millisecondes.
    #[arg(long, default_value_t = 30_000)]
    pub wait_ms: u64,

    /// Intervalle de sondage du socket daemon en millisecondes.
    #[arg(long, default_value_t = 200)]
    pub poll_interval_ms: u64,
}

/// Options de `unleash runtime probe-http`.
#[derive(Debug, Clone, Args)]
pub struct RuntimeProbeHttpArgs {
    /// URL HTTP loopback à sonder (`http://127.0.0.1:...` ou `http://[::1]:...`).
    #[arg(long)]
    pub url: String,

    /// En-tête `Host` optionnel (garde anti-DNS-rebinding d'`unleash-web`).
    #[arg(long)]
    pub host: Option<String>,

    /// Code HTTP attendu (défaut `200`).
    #[arg(long, default_value_t = 200)]
    pub expected_status: u16,

    /// Sous-chaîne optionnelle devant figurer dans le corps de réponse.
    #[arg(long)]
    pub contains: Option<String>,

    /// Délai maximal de la requête en millisecondes (défaut `3000`).
    #[arg(long, default_value_t = 3_000)]
    pub timeout_ms: u64,
}

/// Options de `unleash runtime init-compose-local`.
#[derive(Debug, Clone, Args)]
pub struct RuntimeInitComposeLocalArgs {
    /// Port hôte publié sur `127.0.0.1` (défaut : `DOCKER_WEB_PORT` ou `17433`).
    #[arg(long)]
    pub web_port: Option<u16>,

    /// UID propriétaire appliqué aux répertoires et fichiers (défaut `1000`).
    #[arg(long, default_value_t = 1000)]
    pub uid: u32,

    /// GID propriétaire appliqué aux répertoires et fichiers (défaut `1000`).
    #[arg(long, default_value_t = 1000)]
    pub gid: u32,

    /// Racine des données daemon (défaut `/var/lib/unleash`).
    #[arg(long, default_value = "/var/lib/unleash")]
    pub data_base: PathBuf,

    /// Répertoire de rendez-vous UDS (défaut `/run/unleash/rdv`).
    #[arg(long, default_value = "/run/unleash/rdv")]
    pub rdv_dir: PathBuf,

    /// Répertoire de configuration `unleash-web` (défaut `/etc/unleash-web`).
    #[arg(long, default_value = "/etc/unleash-web")]
    pub config_dir: PathBuf,

    /// Ne pas invoquer `chown` (utile pour les tests non privilégiés).
    #[arg(long, default_value_t = false)]
    pub skip_chown: bool,
}

/// Options de `unleash runtime inspect-runtime` (lecture seule, zéro secret `INV-052`).
#[derive(Debug, Clone, Args)]
pub struct RuntimeInspectRuntimeArgs {
    /// Chemin dont on inspecte les métadonnées (`exists`, mode, UID/GID, taille, cible symlink).
    #[arg(long = "stat")]
    pub stats: Vec<PathBuf>,

    /// Vérifie qu'un chemin existe, n'est pas un symlink et a exactement le mode octal `<chemin>:<mode>`.
    #[arg(long = "check-mode")]
    pub check_modes: Vec<String>,

    /// Vérifie en mode fail-closed qu'aucun de ces chemins n'existe dans le conteneur.
    #[arg(long = "assert-absent")]
    pub assert_absent: Vec<PathBuf>,

    /// Liste les entrées d'un répertoire (jusqu'à `--max-depth`).
    #[arg(long = "list-dir")]
    pub list_dirs: Vec<PathBuf>,

    /// Profondeur maximale de `--list-dir` (`1..=5`, défaut `1`).
    #[arg(long, default_value_t = 1)]
    pub max_depth: usize,

    /// Calcule le SHA-256 hexadécimal d'un certificat/bundle public (`.crt`/`.pem`/`.cer`/`.pub` uniquement).
    #[arg(long = "sha256-public-cert")]
    pub sha256_public_certs: Vec<PathBuf>,

    /// Confirme explicitement le mode noms de variables d'environnement uniquement (jamais les valeurs).
    #[arg(long, default_value_t = false)]
    pub env_keys_only: bool,
}

/// Options de `unleash runtime inspect-persist` (vérification NFS & snapshots sans shell).
#[derive(Debug, Clone, Args)]
pub struct RuntimeInspectPersistArgs {
    /// Répertoire de persistance NFS (défaut `/var/lib/unleash-persist`).
    #[arg(long, default_value = "/var/lib/unleash-persist")]
    pub persist_dir: PathBuf,

    /// Échoue fermé si le point de montage résolu n'est pas un filesystem NFS.
    #[arg(long, default_value_t = false)]
    pub require_nfs: bool,

    /// Échoue fermé si `current`, `COMPLETE.json` ou `unleash-authority.db` est absent ou incohérent.
    #[arg(long, default_value_t = false)]
    pub require_complete: bool,

    /// Chaîne ASCII témoin (ex. UUID de projet) recherchée en flux dans `current/unleash-authority.db`.
    #[arg(long)]
    pub expect_needle: Option<String>,

    /// Échoue fermé si `--expect-needle` n'est pas trouvé dans `current/unleash-authority.db`.
    #[arg(long, default_value_t = false)]
    pub require_needle: bool,
}

/// Options de `unleash runtime probe-tcp` (sonde réseau/egress distroless JSON pur).
#[derive(Debug, Clone, Args)]
pub struct RuntimeProbeTcpArgs {
    /// Hôte IP ou FQDN cible.
    #[arg(long)]
    pub host: String,

    /// Port TCP cible (`1..=65535`).
    #[arg(long)]
    pub port: u16,

    /// Délai maximal DNS + connexion TCP en millisecondes (défaut `3000`).
    #[arg(long, default_value_t = 3_000)]
    pub timeout_ms: u64,

    /// Mode test négatif : réussit (`0`) uniquement si la connexion échoue (refus/timeout/DNS bloqué).
    #[arg(long, default_value_t = false)]
    pub expect_blocked: bool,
}

/// Exécute une sous-commande interne `unleash runtime`.
///
/// # Errors
/// Retourne [`CliError`] en cas d'argument invalide, d'erreur I/O, d'échec d'hydratation,
/// de sonde HTTP en échec ou d'erreur IPC non idempotente.
pub async fn run_runtime_command(
    action: &RuntimeCommand,
    explicit_socket: Option<&Path>,
    timeout: Duration,
) -> Result<Value, CliError> {
    match action {
        RuntimeCommand::InitDirs(args) => run_init_dirs(args).await,
        RuntimeCommand::StageSecrets(args) => {
            let owned = args.clone();
            tokio::task::spawn_blocking(move || run_stage_secrets(&owned))
                .await
                .map_err(|err| {
                    CliError::InvalidArgument(format!("Join error stage-secrets: {err}"))
                })?
        }
        RuntimeCommand::BootstrapAirgapProvider(args) => {
            run_bootstrap_airgap_provider(args, explicit_socket, timeout).await
        }
        RuntimeCommand::ProbeHttp(args) => run_probe_http(args).await,
        RuntimeCommand::InitComposeLocal(args) => {
            let owned = args.clone();
            tokio::task::spawn_blocking(move || run_init_compose_local(&owned))
                .await
                .map_err(|err| {
                    CliError::InvalidArgument(format!("Join error init-compose-local: {err}"))
                })?
        }
        RuntimeCommand::InspectRuntime(args) => {
            let owned = args.clone();
            tokio::task::spawn_blocking(move || run_inspect_runtime(&owned))
                .await
                .map_err(|err| {
                    CliError::InvalidArgument(format!("Join error inspect-runtime: {err}"))
                })?
        }
        RuntimeCommand::InspectPersist(args) => {
            let owned = args.clone();
            tokio::task::spawn_blocking(move || run_inspect_persist(&owned))
                .await
                .map_err(|err| {
                    CliError::InvalidArgument(format!("Join error inspect-persist: {err}"))
                })?
        }
        RuntimeCommand::ProbeTcp(args) => run_probe_tcp(args).await,
    }
}

/// Attend jusqu'à `wait_for` que le chemin de socket Unix existe en tant que socket (`S_IFSOCK`).
///
/// # Errors
/// Retourne [`CliError::Io`] si le socket n'apparaît pas dans le délai imparti.
pub async fn wait_for_unix_socket(socket_path: &Path, wait_for: Duration) -> Result<(), CliError> {
    if wait_for.is_zero() {
        return Ok(());
    }
    let deadline = Instant::now() + wait_for;
    loop {
        if is_unix_socket(socket_path) {
            return Ok(());
        }
        let now = Instant::now();
        if now >= deadline {
            return Err(CliError::Io(std::io::Error::new(
                std::io::ErrorKind::NotFound,
                format!(
                    "socket Unix daemon introuvable après {} ms : {}",
                    wait_for.as_millis(),
                    socket_path.display()
                ),
            )));
        }
        let remaining = deadline.saturating_duration_since(now);
        tokio::time::sleep(remaining.min(Duration::from_millis(200))).await;
    }
}

fn is_unix_socket(path: &Path) -> bool {
    let Ok(meta) = fs::symlink_metadata(path) else {
        return false;
    };
    #[cfg(unix)]
    {
        meta.file_type().is_socket()
    }
    #[cfg(not(unix))]
    {
        meta.is_file()
    }
}

fn reject_parent_traversal(path: &Path, label: &str) -> Result<(), CliError> {
    if path.as_os_str().is_empty() {
        return Err(CliError::InvalidArgument(format!(
            "{label} ne peut pas être vide"
        )));
    }
    for comp in path.components() {
        if matches!(comp, Component::ParentDir) {
            return Err(CliError::InvalidArgument(format!(
                "traversée de répertoire interdite dans {label} : {}",
                path.display()
            )));
        }
    }
    Ok(())
}

fn validate_single_filename(name: &str, label: &str) -> Result<(), CliError> {
    if name.is_empty()
        || name == "."
        || name == ".."
        || name.contains('/')
        || name.contains('\\')
        || name.contains('\0')
    {
        return Err(CliError::InvalidArgument(format!(
            "nom de fichier invalide pour {label} : {name:?}"
        )));
    }
    Ok(())
}

#[cfg(unix)]
fn set_mode(path: &Path, mode: u32) -> Result<(), CliError> {
    fs::set_permissions(path, fs::Permissions::from_mode(mode))?;
    Ok(())
}

#[cfg(not(unix))]
fn set_mode(_path: &Path, _mode: u32) -> Result<(), CliError> {
    Ok(())
}

fn strip_dir_tree_to_0700(root: &Path) -> Result<usize, CliError> {
    let mut count = 0_usize;
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let meta = fs::symlink_metadata(&dir)?;
        if meta.file_type().is_symlink() || !meta.is_dir() {
            continue;
        }
        set_mode(&dir, 0o700)?;
        count = count.saturating_add(1);
        for entry in fs::read_dir(&dir)? {
            let entry = entry?;
            let ft = entry.file_type()?;
            if ft.is_dir() && !ft.is_symlink() {
                stack.push(entry.path());
            }
        }
    }
    Ok(count)
}

async fn run_init_dirs(args: &RuntimeInitDirsArgs) -> Result<Value, CliError> {
    if !args.dirs.is_empty() {
        let mut prepared = Vec::with_capacity(args.dirs.len());
        for spec in &args.dirs {
            let (path, mode) = parse_dir_mode_spec(spec, "--dir")?;
            fs::create_dir_all(&path)?;
            set_mode(&path, mode)?;
            prepared.push(json!({
                "path": path.display().to_string(),
                "mode": format!("{mode:04o}"),
            }));
        }
        return Ok(json!({
            "status": "ok",
            "dirs_prepared": prepared.len(),
            "dirs": prepared,
        }));
    }

    reject_parent_traversal(&args.local_root, "--local-root")?;
    reject_parent_traversal(&args.data_root, "--data-root")?;
    reject_parent_traversal(&args.persist_sync_dir, "--persist-sync-dir")?;
    reject_parent_traversal(&args.rendezvous_dir, "--rendezvous-dir")?;

    let home_dir = args.local_root.join("home");
    let config_dir = args.local_root.join("config");
    let state_dir = args.local_root.join("state");
    let backups_dir = args.persist_sync_dir.join("backups");

    for dir in [
        &args.data_root,
        &home_dir,
        &config_dir,
        &state_dir,
        &backups_dir,
        &args.rendezvous_dir,
    ] {
        fs::create_dir_all(dir)?;
    }

    if !args.skip_hydrate {
        let status = tokio::process::Command::new(&args.daemon_bin)
            .args([
                "--hydrate-only",
                "--data-root",
                args.data_root.to_string_lossy().as_ref(),
                "--persist-sync-dir",
                args.persist_sync_dir.to_string_lossy().as_ref(),
            ])
            .status()
            .await
            .map_err(|err| {
                CliError::Io(std::io::Error::new(
                    err.kind(),
                    format!(
                        "impossible d'exécuter {} --hydrate-only : {err}",
                        args.daemon_bin.display()
                    ),
                ))
            })?;
        if !status.success() {
            return Err(CliError::Io(std::io::Error::other(format!(
                "hydratation SQLite fail-closed échouée (code={:?})",
                status.code()
            ))));
        }
    }

    let ca_mode = build_ca_bundle(args)?;

    let artifacts_dir = args.data_root.join("artifacts");
    let maintenance_dir = args.data_root.join("maintenance");
    fs::create_dir_all(&artifacts_dir)?;
    fs::create_dir_all(&maintenance_dir)?;

    for dir in [&home_dir, &config_dir, &state_dir, &args.rendezvous_dir] {
        set_mode(dir, 0o700)?;
    }
    let stripped_dirs = strip_dir_tree_to_0700(&args.data_root)?;

    Ok(json!({
        "status": "ok",
        "hydrated": !args.skip_hydrate,
        "ca_mode": ca_mode,
        "stripped_data_dirs": stripped_dirs,
    }))
}

fn build_ca_bundle(args: &RuntimeInitDirsArgs) -> Result<&'static str, CliError> {
    let Some(ref out_path) = args.ca_bundle_out else {
        return Ok("none");
    };
    reject_parent_traversal(out_path, "--ca-bundle-out")?;
    if let Some(parent) = out_path.parent() {
        fs::create_dir_all(parent)?;
    }

    let ovtp_bytes = match args.ovtp_ca.as_deref() {
        Some(path) => {
            reject_parent_traversal(path, "--ovtp-ca")?;
            if path.is_file() {
                Some(fs::read(path)?)
            } else if args.require_ovtp_ca {
                return Err(CliError::Io(std::io::Error::new(
                    std::io::ErrorKind::NotFound,
                    format!("CA OVPT requise introuvable : {}", path.display()),
                )));
            } else {
                None
            }
        }
        None if args.require_ovtp_ca => {
            return Err(CliError::InvalidArgument(String::from(
                "--require-ovtp-ca exige --ovtp-ca",
            )));
        }
        None => None,
    };

    let system_bytes = match args.system_ca.as_deref() {
        Some(path) => {
            reject_parent_traversal(path, "--system-ca")?;
            if !path.is_file() {
                return Err(CliError::Io(std::io::Error::new(
                    std::io::ErrorKind::NotFound,
                    format!("bundle CA système requis introuvable : {}", path.display()),
                )));
            }
            let bytes = fs::read(path)?;
            if bytes.iter().all(u8::is_ascii_whitespace) {
                return Err(CliError::InvalidArgument(format!(
                    "bundle CA système vide : {}",
                    path.display()
                )));
            }
            Some(bytes)
        }
        None => None,
    };

    let _ = fs::remove_file(out_path);
    match (system_bytes, ovtp_bytes) {
        (Some(mut sys), Some(ovtp)) => {
            if !sys.is_empty() && !sys.ends_with(b"\n") {
                sys.push(b'\n');
            }
            sys.extend_from_slice(&ovtp);
            write_file_mode(out_path, &sys, 0o600)?;
            Ok("merged_system_and_ovtp")
        }
        (None, Some(ovtp)) => {
            write_file_mode(out_path, &ovtp, 0o600)?;
            Ok("ovtp_only")
        }
        (Some(sys), None) => {
            write_file_mode(out_path, &sys, 0o600)?;
            Ok("system_only")
        }
        (None, None) => Ok("skipped"),
    }
}

fn parse_secret_mode(raw: &str) -> Result<u32, CliError> {
    let trimmed = raw.trim().trim_start_matches("0o").trim_start_matches("0O");
    let mode = u32::from_str_radix(trimmed, 8).map_err(|_| {
        CliError::InvalidArgument(format!("mode octal invalide pour --mode : {raw:?}"))
    })?;
    if mode == 0 || mode > 0o777 {
        return Err(CliError::InvalidArgument(format!(
            "mode hors bornes (0001..=0777) : {raw:?}"
        )));
    }
    if (mode & 0o007) != 0 {
        return Err(CliError::InvalidArgument(format!(
            "permissions world interdites pour un secret ({raw:?})"
        )));
    }
    Ok(mode)
}

fn write_file_mode(path: &Path, bytes: &[u8], final_mode: u32) -> Result<(), CliError> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let _ = fs::remove_file(path);
    let mut opts = OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        opts.mode(0o600);
    }
    let mut file = opts.open(path)?;
    file.write_all(bytes)?;
    file.sync_all()?;
    drop(file);
    set_mode(path, final_mode)?;
    Ok(())
}

fn parse_copy_pair(spec: &str) -> Result<(PathBuf, PathBuf), CliError> {
    let Some((src_raw, dst_raw)) = spec.split_once(':') else {
        return Err(CliError::InvalidArgument(format!(
            "spécification --copy attendue sous la forme <src>:<dst> : {spec:?}"
        )));
    };
    let src = PathBuf::from(src_raw);
    let dst = PathBuf::from(dst_raw);
    reject_parent_traversal(&src, "--copy source")?;
    reject_parent_traversal(&dst, "--copy destination")?;
    Ok((src, dst))
}

fn run_stage_secrets(args: &RuntimeStageSecretsArgs) -> Result<Value, CliError> {
    let mode = parse_secret_mode(&args.mode)?;
    let mut pairs: Vec<(PathBuf, PathBuf)> = Vec::new();

    for spec in &args.copies {
        pairs.push(parse_copy_pair(spec)?);
    }

    if !args.files.is_empty() {
        let Some(ref src_dir) = args.src_dir else {
            return Err(CliError::InvalidArgument(String::from(
                "--file exige --src-dir",
            )));
        };
        let Some(ref dst_dir) = args.dst_dir else {
            return Err(CliError::InvalidArgument(String::from(
                "--file exige --dst-dir",
            )));
        };
        reject_parent_traversal(src_dir, "--src-dir")?;
        reject_parent_traversal(dst_dir, "--dst-dir")?;
        for entry in &args.files {
            let (src_name, dst_name) = match entry.split_once(':') {
                Some((s, d)) => (s, d),
                None => (entry.as_str(), entry.as_str()),
            };
            validate_single_filename(src_name, "--file source")?;
            validate_single_filename(dst_name, "--file destination")?;
            pairs.push((src_dir.join(src_name), dst_dir.join(dst_name)));
        }
    }

    if pairs.is_empty() {
        return Err(CliError::InvalidArgument(String::from(
            "aucun fichier à copier (--file ou --copy requis)",
        )));
    }

    // Nettoyer d'abord toute cible résiduelle avant de vérifier la sentinelle optionnelle.
    for (_, dst) in &pairs {
        let _ = fs::remove_file(dst);
    }

    if let Some(ref sentinel) = args.optional_sentinel {
        let Some(ref src_dir) = args.src_dir else {
            return Err(CliError::InvalidArgument(String::from(
                "--optional-sentinel exige --src-dir",
            )));
        };
        reject_parent_traversal(src_dir, "--src-dir")?;
        validate_single_filename(sentinel, "--optional-sentinel")?;
        if !src_dir.join(sentinel).is_file() {
            return Ok(json!({
                "status": "skipped_optional",
                "staged_count": 0,
            }));
        }
    }

    for (src, dst) in &pairs {
        let bytes = fs::read(src)?;
        write_file_mode(dst, &bytes, mode)?;
    }

    Ok(json!({
        "status": "staged",
        "staged_count": pairs.len(),
        "mode": format!("{mode:04o}"),
    }))
}

fn read_strict_json_object(path: &Path) -> Result<Map<String, Value>, CliError> {
    reject_parent_traversal(path, "json file")?;
    let bytes = fs::read(path)?;
    if bytes.len() > MAX_FRAME_BYTES {
        return Err(CliError::InvalidArgument(format!(
            "fichier JSON trop volumineux : {}",
            path.display()
        )));
    }
    let text = String::from_utf8(bytes).map_err(|_| {
        CliError::InvalidArgument(format!("fichier non UTF-8 : {}", path.display()))
    })?;
    from_json_str_strict(&text).map_err(|_| {
        CliError::InvalidArgument(format!("objet JSON strict invalide : {}", path.display()))
    })
}

async fn connect_ready_daemon(
    socket_path: &Path,
    wait_ms: u64,
    poll_interval_ms: u64,
    timeout: Duration,
) -> Result<UnleashClient, CliError> {
    let poll_interval = Duration::from_millis(poll_interval_ms.max(20));
    let deadline = Instant::now() + Duration::from_millis(wait_ms.max(100));
    let connect_timeout = timeout.min(Duration::from_secs(5));
    loop {
        if is_unix_socket(socket_path) {
            let cfg = ClientConfig::new(
                socket_path.to_path_buf(),
                ClientKind::Cli,
                env!("CARGO_PKG_VERSION"),
            )
            .with_timeouts(connect_timeout, timeout);
            if let Ok(mut candidate) = UnleashClient::connect(cfg).await {
                let status_q = QueryEnvelope {
                    protocol_version: ProtocolVersion,
                    request_id: RequestId::from_uuid(next_uuid()),
                    query_type: String::from("GetDaemonStatus"),
                    project_id: None,
                    payload: Map::new(),
                };
                if candidate.query(&status_q).await.is_ok() {
                    return Ok(candidate);
                }
            }
        }
        let now = Instant::now();
        if now >= deadline {
            return Err(CliError::Io(std::io::Error::new(
                std::io::ErrorKind::TimedOut,
                format!(
                    "daemon indisponible sur {} après {wait_ms} ms",
                    socket_path.display(),
                ),
            )));
        }
        tokio::time::sleep(deadline.saturating_duration_since(now).min(poll_interval)).await;
    }
}

async fn ensure_airgap_provider_profile(
    client: &mut UnleashClient,
    profile_id: Uuid,
    profile_version: u64,
    provider_payload: Map<String, Value>,
) -> Result<bool, CliError> {
    let show_q = QueryEnvelope {
        protocol_version: ProtocolVersion,
        request_id: RequestId::from_uuid(next_uuid()),
        query_type: String::from("GetProviderProfile"),
        project_id: None,
        payload: Map::from_iter([
            (String::from("profile_id"), json!(profile_id)),
            (String::from("profile_version"), json!(profile_version)),
        ]),
    };
    match client.query(&show_q).await {
        Ok(_) => Ok(false),
        Err(ClientError::Remote(err)) if err.code == ErrorCode::NotFoundOrHidden => {
            let cmd = CommandEnvelope {
                protocol_version: ProtocolVersion,
                request_id: RequestId::from_uuid(next_uuid()),
                command_id: CommandId::from_uuid(next_uuid()),
                authority_generation: client.hello().authority_generation,
                actor_ref: None,
                project_id: None,
                aggregate_id: profile_id,
                expected_revision: Revision::INITIAL,
                command_type: String::from("SetProviderProfile"),
                payload: provider_payload,
            };
            match client.send_command(&cmd).await {
                Ok(_) => Ok(true),
                Err(ClientError::Remote(conflict))
                    if conflict.code == ErrorCode::RevisionConflict =>
                {
                    Ok(false)
                }
                Err(other) => Err(other.into()),
            }
        }
        Err(other) => Err(other.into()),
    }
}

async fn apply_initial_airgap_settings(
    client: &mut UnleashClient,
    settings_payload: Map<String, Value>,
) -> Result<bool, CliError> {
    let status_q = QueryEnvelope {
        protocol_version: ProtocolVersion,
        request_id: RequestId::from_uuid(next_uuid()),
        query_type: String::from("GetDaemonStatus"),
        project_id: None,
        payload: Map::new(),
    };
    let status_resp = client.query(&status_q).await?;
    let auth_gen_str = status_resp
        .result
        .get("authority_generation")
        .and_then(Value::as_str)
        .ok_or_else(|| {
            CliError::InvalidArgument(String::from(
                "authority_generation absent de GetDaemonStatus",
            ))
        })?;
    let auth_gen_uuid = Uuid::parse_str(auth_gen_str).map_err(|err| {
        CliError::InvalidArgument(format!(
            "authority_generation invalide ({auth_gen_str}): {err}"
        ))
    })?;

    let settings_cmd = CommandEnvelope {
        protocol_version: ProtocolVersion,
        request_id: RequestId::from_uuid(next_uuid()),
        command_id: CommandId::from_uuid(next_uuid()),
        authority_generation: client.hello().authority_generation,
        actor_ref: None,
        project_id: None,
        aggregate_id: auth_gen_uuid,
        expected_revision: Revision::INITIAL,
        command_type: String::from("SetSettings"),
        payload: settings_payload,
    };
    match client.send_command(&settings_cmd).await {
        Ok(_) => Ok(true),
        Err(ClientError::Remote(err)) if err.code == ErrorCode::RevisionConflict => Ok(false),
        Err(other) => Err(other.into()),
    }
}

async fn run_bootstrap_airgap_provider(
    args: &RuntimeBootstrapAirgapProviderArgs,
    explicit_socket: Option<&Path>,
    timeout: Duration,
) -> Result<Value, CliError> {
    if args.profile_id.is_nil() {
        return Err(CliError::InvalidArgument(String::from(
            "--profile-id ne peut pas être nil",
        )));
    }
    if args.profile_version == 0 {
        return Err(CliError::InvalidArgument(String::from(
            "--profile-version doit être >= 1",
        )));
    }

    let provider_file = args.provider_file.clone();
    let settings_file = args.settings_file.clone();
    let (provider_payload, settings_payload) = tokio::task::spawn_blocking(move || {
        Ok::<_, CliError>((
            read_strict_json_object(&provider_file)?,
            read_strict_json_object(&settings_file)?,
        ))
    })
    .await
    .map_err(|err| CliError::InvalidArgument(format!("Join error read json: {err}")))??;

    let explicit_owned = explicit_socket.map(Path::to_path_buf);
    let socket_path =
        tokio::task::spawn_blocking(move || resolve_socket_path(explicit_owned.as_deref()))
            .await
            .map_err(|err| {
                CliError::InvalidArgument(format!("Join error socket resolve: {err}"))
            })??;

    let mut client =
        connect_ready_daemon(&socket_path, args.wait_ms, args.poll_interval_ms, timeout).await?;
    let provider_created = ensure_airgap_provider_profile(
        &mut client,
        args.profile_id,
        args.profile_version,
        provider_payload,
    )
    .await?;
    let settings_applied = apply_initial_airgap_settings(&mut client, settings_payload).await?;

    Ok(json!({
        "status": "ok",
        "profile_id": args.profile_id,
        "provider_created": provider_created,
        "settings_applied": settings_applied,
    }))
}

async fn run_probe_http(args: &RuntimeProbeHttpArgs) -> Result<Value, CliError> {
    let parsed = reqwest::Url::parse(&args.url).map_err(|err| {
        CliError::InvalidArgument(format!("URL --url invalide ({}) : {err}", args.url))
    })?;
    if parsed.scheme() != "http" {
        return Err(CliError::InvalidArgument(format!(
            "probe-http n'accepte que http:// en loopback (reçu {})",
            parsed.scheme()
        )));
    }
    let host = parsed.host_str().unwrap_or_default();
    if host != "127.0.0.1" && host != "::1" && host != "[::1]" && host != "localhost" {
        return Err(CliError::InvalidArgument(format!(
            "probe-http refuse tout hôte hors loopback : {host:?}"
        )));
    }
    let timeout = Duration::from_millis(args.timeout_ms.max(100));
    let client = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(timeout)
        .build()
        .map_err(|err| CliError::Io(std::io::Error::other(format!("client HTTP: {err}"))))?;
    let mut req = client.get(parsed);
    if let Some(ref host_hdr) = args.host {
        req = req.header(reqwest::header::HOST, host_hdr);
    }
    let resp = req
        .send()
        .await
        .map_err(|err| CliError::Io(std::io::Error::other(format!("sonde HTTP échouée: {err}"))))?;
    let status = resp.status().as_u16();
    let body = resp.text().await.unwrap_or_default();
    if status != args.expected_status {
        return Err(CliError::Io(std::io::Error::other(format!(
            "sonde HTTP statut inattendu : reçu {status}, attendu {}",
            args.expected_status
        ))));
    }
    if let Some(ref needle) = args.contains
        && !body.contains(needle.as_str())
    {
        return Err(CliError::Io(std::io::Error::other(format!(
            "sonde HTTP motif absent dans la réponse : {needle:?}"
        ))));
    }
    Ok(json!({
        "status": "ok",
        "http_status": status,
    }))
}

fn run_init_compose_local(args: &RuntimeInitComposeLocalArgs) -> Result<Value, CliError> {
    reject_parent_traversal(&args.data_base, "--data-base")?;
    reject_parent_traversal(&args.rdv_dir, "--rdv-dir")?;
    reject_parent_traversal(&args.config_dir, "--config-dir")?;

    let port = match args.web_port {
        Some(p) if p > 0 => p,
        Some(_) => {
            return Err(CliError::InvalidArgument(String::from(
                "--web-port doit être >= 1",
            )));
        }
        None => match std::env::var("DOCKER_WEB_PORT") {
            Ok(raw) if !raw.trim().is_empty() => {
                let parsed = raw.trim().parse::<u16>().map_err(|_| {
                    CliError::InvalidArgument(format!("DOCKER_WEB_PORT invalide : {raw:?}"))
                })?;
                if parsed == 0 {
                    return Err(CliError::InvalidArgument(String::from(
                        "DOCKER_WEB_PORT doit être >= 1",
                    )));
                }
                parsed
            }
            _ => 17433,
        },
    };

    let subdirs = [
        args.data_base.clone(),
        args.data_base.join("data"),
        args.data_base.join("home"),
        args.data_base.join("config"),
        args.data_base.join("state"),
        args.rdv_dir.clone(),
    ];
    for dir in &subdirs {
        fs::create_dir_all(dir)?;
    }
    fs::create_dir_all(&args.config_dir)?;

    let toml_path = args.config_dir.join("unleash-web.toml");
    let toml_content = format!(
        "[web]\n\
listen_addr = \"0.0.0.0:7432\"\n\
public_origin = \"http://127.0.0.1:{port}\"\n\
dist_dir = \"/usr/share/unleash-web/dist\"\n\
auth_mode = \"none\"\n\
allow_unauthenticated_remote = true\n\
allow_insecure_http_remote = true\n"
    );
    write_file_mode(&toml_path, toml_content.as_bytes(), 0o444)?;

    #[cfg(unix)]
    if !args.skip_chown {
        for path in subdirs
            .iter()
            .chain(std::iter::once(&args.config_dir))
            .chain(std::iter::once(&toml_path))
        {
            std::os::unix::fs::chown(path, Some(args.uid), Some(args.gid))?;
        }
    }

    for dir in &subdirs {
        set_mode(dir, 0o700)?;
    }
    set_mode(&args.config_dir, 0o755)?;
    set_mode(&toml_path, 0o444)?;

    Ok(json!({
        "status": "ok",
        "web_port": port,
        "config_path": toml_path.display().to_string(),
    }))
}

fn parse_octal_mode_any(raw: &str, flag: &str) -> Result<u32, CliError> {
    let trimmed = raw.trim().trim_start_matches("0o").trim_start_matches("0O");
    let mode = u32::from_str_radix(trimmed, 8).map_err(|_| {
        CliError::InvalidArgument(format!("mode octal invalide pour {flag} : {raw:?}"))
    })?;
    if mode == 0 || mode > 0o7777 {
        return Err(CliError::InvalidArgument(format!(
            "mode hors bornes (0001..=7777) pour {flag} : {raw:?}"
        )));
    }
    Ok(mode)
}

fn parse_dir_mode_spec(spec: &str, flag: &str) -> Result<(PathBuf, u32), CliError> {
    let Some((path_raw, mode_raw)) = spec.rsplit_once(':') else {
        return Err(CliError::InvalidArgument(format!(
            "spécification {flag} attendue sous la forme <chemin>:<mode_octal> : {spec:?}"
        )));
    };
    let path = PathBuf::from(path_raw);
    reject_parent_traversal(&path, flag)?;
    let mode = parse_octal_mode_any(mode_raw, flag)?;
    Ok((path, mode))
}

fn validate_public_cert_path(path: &Path) -> Result<(), CliError> {
    reject_parent_traversal(path, "--sha256-public-cert")?;
    let name = path
        .file_name()
        .and_then(std::ffi::OsStr::to_str)
        .unwrap_or_default()
        .to_ascii_lowercase();
    let forbidden_tokens = [
        "key",
        "secret",
        "token",
        "password",
        "credential",
        "private",
    ];
    if forbidden_tokens.iter().any(|tok| name.contains(tok)) {
        return Err(CliError::InvalidArgument(format!(
            "INV-052 : refus de hacher un chemin potentiellement secret : {}",
            path.display()
        )));
    }
    let ext = path
        .extension()
        .and_then(std::ffi::OsStr::to_str)
        .unwrap_or_default()
        .to_ascii_lowercase();
    if !matches!(ext.as_str(), "crt" | "pem" | "cer" | "pub") {
        return Err(CliError::InvalidArgument(format!(
            "INV-052 : --sha256-public-cert n'accepte que .crt/.pem/.cer/.pub : {}",
            path.display()
        )));
    }
    Ok(())
}

fn sha256_file_hex(path: &Path) -> Result<String, CliError> {
    let mut file = File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0_u8; 64 * 1024];
    loop {
        let read = file.read(&mut buf)?;
        if read == 0 {
            break;
        }
        hasher.update(buf.get(..read).unwrap_or_default());
    }
    Ok(hex::encode(hasher.finalize()))
}

fn file_contains_bytes_streaming(path: &Path, needle: &[u8]) -> Result<bool, CliError> {
    if needle.is_empty() {
        return Ok(true);
    }
    let mut file = File::open(path)?;
    let chunk_size = 64 * 1024_usize.max(needle.len().saturating_mul(2));
    let mut buf = vec![0_u8; chunk_size];
    let mut carry = Vec::<u8>::new();
    let overlap = needle.len().saturating_sub(1);
    loop {
        let read = file.read(&mut buf)?;
        if read == 0 {
            return Ok(false);
        }
        let slice = buf.get(..read).unwrap_or_default();
        if carry.is_empty() {
            if slice.windows(needle.len()).any(|w| w == needle) {
                return Ok(true);
            }
            if overlap > 0 {
                let start = slice.len().saturating_sub(overlap);
                carry.extend_from_slice(slice.get(start..).unwrap_or_default());
            }
        } else {
            let mut combined = Vec::with_capacity(carry.len() + slice.len());
            combined.extend_from_slice(&carry);
            combined.extend_from_slice(slice);
            if combined.windows(needle.len()).any(|w| w == needle) {
                return Ok(true);
            }
            carry.clear();
            if overlap > 0 {
                let start = combined.len().saturating_sub(overlap);
                carry.extend_from_slice(combined.get(start..).unwrap_or_default());
            }
        }
    }
}

fn parse_proc_mounts_text(text: &str) -> Vec<Value> {
    text.lines()
        .filter_map(|line| {
            let mut parts = line.split_whitespace();
            let device = parts.next()?;
            let mountpoint = parts.next()?;
            let fstype = parts.next()?;
            let options = parts.next().unwrap_or_default();
            Some(json!({
                "device": device,
                "mountpoint": mountpoint,
                "fstype": fstype,
                "options": options,
            }))
        })
        .collect()
}

fn decode_proc_ipv4(hex_addr: &str) -> Option<String> {
    if hex_addr.len() != 8 {
        return None;
    }
    let raw = u32::from_str_radix(hex_addr, 16).ok()?;
    let [b0, b1, b2, b3] = raw.to_ne_bytes();
    Some(format!("{b0}.{b1}.{b2}.{b3}"))
}

fn parse_proc_net_tcp_text(text: &str, proto: &str) -> Vec<Value> {
    let mut out = Vec::new();
    for line in text.lines().skip(1) {
        let cols: Vec<&str> = line.split_whitespace().collect();
        let Some(local_raw) = cols.get(1) else {
            continue;
        };
        let Some(state) = cols.get(3) else {
            continue;
        };
        if *state != "0A" {
            continue;
        }
        let Some((addr_hex, port_hex)) = local_raw.split_once(':') else {
            continue;
        };
        let Ok(port) = u16::from_str_radix(port_hex, 16) else {
            continue;
        };
        let local_addr = if proto == "tcp" {
            decode_proc_ipv4(addr_hex).unwrap_or_else(|| addr_hex.to_owned())
        } else {
            addr_hex.to_owned()
        };
        let inode = cols.get(9).and_then(|v| v.parse::<u64>().ok()).unwrap_or(0);
        out.push(json!({
            "proto": proto,
            "local_addr": local_addr,
            "port": port,
            "inode": inode,
        }));
    }
    out
}

fn stat_path_json(path: &Path) -> Value {
    let Ok(meta) = fs::symlink_metadata(path) else {
        return json!({
            "exists": false,
        });
    };
    let ft = meta.file_type();
    let is_symlink = ft.is_symlink();
    let target_meta = if is_symlink {
        fs::metadata(path).ok()
    } else {
        None
    };
    let effective_ft = target_meta.as_ref().map_or(ft, fs::Metadata::file_type);
    #[cfg(unix)]
    let (is_socket, mode_full, mode_perm, uid, gid) = (
        effective_ft.is_socket(),
        meta.mode() & 0o7777,
        meta.mode() & 0o777,
        meta.uid(),
        meta.gid(),
    );
    #[cfg(not(unix))]
    let (is_socket, mode_full, mode_perm, uid, gid) = (false, 0_u32, 0_u32, 0_u32, 0_u32);
    let canonical_target = fs::canonicalize(path).ok().map(|p| p.display().to_string());
    json!({
        "exists": true,
        "is_file": effective_ft.is_file(),
        "is_dir": effective_ft.is_dir(),
        "is_symlink": is_symlink,
        "is_socket": is_socket,
        "mode_octal": format!("{mode_perm:04o}"),
        "mode_full_octal": format!("{mode_full:04o}"),
        "uid": uid,
        "gid": gid,
        "size_bytes": meta.len(),
        "canonical_target": canonical_target,
    })
}

fn collect_dir_entries(root: &Path, max_depth: usize) -> Value {
    if !root.exists() {
        return json!({
            "exists": false,
            "entries": [],
        });
    }
    let mut entries = Vec::new();
    let mut stack = vec![(root.to_path_buf(), 0_usize)];
    let limit = 1_000_usize;
    while let Some((dir, depth)) = stack.pop() {
        let Ok(read_dir) = fs::read_dir(&dir) else {
            continue;
        };
        let mut children: Vec<PathBuf> =
            read_dir.filter_map(Result::ok).map(|e| e.path()).collect();
        children.sort();
        for child in children {
            if entries.len() >= limit {
                break;
            }
            let Ok(meta) = fs::symlink_metadata(&child) else {
                continue;
            };
            let ft = meta.file_type();
            #[cfg(unix)]
            let (kind, mode_perm) = {
                let k = if ft.is_symlink() {
                    "symlink"
                } else if ft.is_dir() {
                    "dir"
                } else if ft.is_socket() {
                    "socket"
                } else if ft.is_file() {
                    "file"
                } else {
                    "other"
                };
                (k, meta.mode() & 0o7777)
            };
            #[cfg(not(unix))]
            let (kind, mode_perm) = {
                let k = if ft.is_symlink() {
                    "symlink"
                } else if ft.is_dir() {
                    "dir"
                } else if ft.is_file() {
                    "file"
                } else {
                    "other"
                };
                (k, 0_u32)
            };
            let rel = child
                .strip_prefix(root)
                .map_or_else(|_| child.display().to_string(), |p| p.display().to_string());
            entries.push(json!({
                "path": rel,
                "full_path": child.display().to_string(),
                "type": kind,
                "mode_octal": format!("{mode_perm:04o}"),
                "size_bytes": meta.len(),
            }));
            if ft.is_dir() && !ft.is_symlink() && depth + 1 < max_depth {
                stack.push((child, depth + 1));
            }
        }
    }
    json!({
        "exists": true,
        "entries": entries,
    })
}

fn current_gid() -> u32 {
    #[cfg(unix)]
    {
        if let Ok(meta) = fs::metadata("/proc/self") {
            return meta.gid();
        }
    }
    0
}

fn run_inspect_runtime(args: &RuntimeInspectRuntimeArgs) -> Result<Value, CliError> {
    let max_depth = args.max_depth.clamp(1, 5);

    let mut absent_verified = Vec::with_capacity(args.assert_absent.len());
    for path in &args.assert_absent {
        reject_parent_traversal(path, "--assert-absent")?;
        if fs::symlink_metadata(path).is_ok() {
            return Err(CliError::Io(std::io::Error::new(
                std::io::ErrorKind::AlreadyExists,
                format!(
                    "chemin interdit présent dans le conteneur : {}",
                    path.display()
                ),
            )));
        }
        absent_verified.push(path.display().to_string());
    }

    let mut checked_modes = Vec::with_capacity(args.check_modes.len());
    for spec in &args.check_modes {
        let (path, expected_mode) = parse_dir_mode_spec(spec, "--check-mode")?;
        let meta = fs::symlink_metadata(&path).map_err(|err| {
            CliError::Io(std::io::Error::new(
                err.kind(),
                format!("--check-mode chemin introuvable {} : {err}", path.display()),
            ))
        })?;
        if meta.file_type().is_symlink() {
            return Err(CliError::InvalidArgument(format!(
                "--check-mode refuse un symlink : {}",
                path.display()
            )));
        }
        #[cfg(unix)]
        let actual_mode = meta.mode() & 0o7777;
        #[cfg(not(unix))]
        let actual_mode = expected_mode;
        if actual_mode != expected_mode {
            return Err(CliError::InvalidArgument(format!(
                "--check-mode échec sur {} : mode observé {:04o}, attendu {:04o}",
                path.display(),
                actual_mode,
                expected_mode
            )));
        }
        checked_modes.push(json!({
            "path": path.display().to_string(),
            "mode_octal": format!("{actual_mode:04o}"),
            "expected_octal": format!("{expected_mode:04o}"),
        }));
    }

    let mut stats_map = BTreeMap::new();
    for path in &args.stats {
        reject_parent_traversal(path, "--stat")?;
        stats_map.insert(path.display().to_string(), stat_path_json(path));
    }

    let mut dir_listings = BTreeMap::new();
    for dir in &args.list_dirs {
        reject_parent_traversal(dir, "--list-dir")?;
        dir_listings.insert(
            dir.display().to_string(),
            collect_dir_entries(dir, max_depth),
        );
    }

    let mut public_cert_sha256 = BTreeMap::new();
    for cert_path in &args.sha256_public_certs {
        validate_public_cert_path(cert_path)?;
        let digest = sha256_file_hex(cert_path)?;
        public_cert_sha256.insert(cert_path.display().to_string(), digest);
    }

    // INV-052 : expose uniquement les NOMS triés des variables d'environnement, jamais leurs valeurs.
    let mut env_keys: Vec<String> = std::env::vars_os()
        .map(|(k, _)| k.to_string_lossy().into_owned())
        .collect();
    env_keys.sort();
    env_keys.dedup();

    let mut listening_tcp = Vec::new();
    if let Ok(raw_tcp) = fs::read_to_string("/proc/net/tcp") {
        listening_tcp.extend(parse_proc_net_tcp_text(&raw_tcp, "tcp"));
    }
    if let Ok(raw_tcp6) = fs::read_to_string("/proc/net/tcp6") {
        listening_tcp.extend(parse_proc_net_tcp_text(&raw_tcp6, "tcp6"));
    }

    let mounts = fs::read_to_string("/proc/mounts")
        .map(|raw| parse_proc_mounts_text(&raw))
        .unwrap_or_default();

    let _ = args.env_keys_only;
    Ok(json!({
        "status": "ok",
        "uid": unleash_platform::effective_uid(),
        "gid": current_gid(),
        "pid": std::process::id(),
        "env_keys_only": true,
        "env_keys": env_keys,
        "listening_tcp": listening_tcp,
        "mounts": mounts,
        "stats": stats_map,
        "checked_modes": checked_modes,
        "absent_verified": absent_verified,
        "dir_listings": dir_listings,
        "public_cert_sha256": public_cert_sha256,
    }))
}

fn find_mount_for_path(mounts: &[Value], target: &Path) -> Option<Value> {
    let target_str = target.to_string_lossy();
    let mut best: Option<(usize, Value)> = None;
    for entry in mounts {
        let Some(mp) = entry.get("mountpoint").and_then(Value::as_str) else {
            continue;
        };
        let matches_prefix = if mp == "/" {
            target_str.starts_with('/')
        } else {
            target_str.as_ref() == mp
                || (target_str.starts_with(mp)
                    && target_str.as_bytes().get(mp.len()) == Some(&b'/'))
        };
        if matches_prefix && best.as_ref().is_none_or(|(len, _)| mp.len() > *len) {
            let fstype = entry
                .get("fstype")
                .and_then(Value::as_str)
                .unwrap_or_default();
            let is_nfs = fstype.to_ascii_lowercase().starts_with("nfs");
            best = Some((
                mp.len(),
                json!({
                    "device": entry.get("device").cloned().unwrap_or(Value::Null),
                    "mountpoint": mp,
                    "fstype": fstype,
                    "is_nfs": is_nfs,
                }),
            ));
        }
    }
    best.map(|(_, val)| val)
}

fn validate_persist_completeness(
    persist_dir: &Path,
    current_is_symlink: bool,
    complete_present: bool,
    db_exists: bool,
    db_size_bytes: u64,
    db_sha256_matches: Option<bool>,
) -> Result<(), CliError> {
    if !current_is_symlink || !complete_present || !db_exists || db_size_bytes == 0 {
        return Err(CliError::Io(std::io::Error::new(
            std::io::ErrorKind::NotFound,
            format!(
                "snapshot NFS incomplet sous {} (symlink={}, complete={}, db_size={})",
                persist_dir.display(),
                current_is_symlink,
                complete_present,
                db_size_bytes
            ),
        )));
    }
    if db_sha256_matches == Some(false) {
        return Err(CliError::Io(std::io::Error::other(
            "empreinte SHA-256 unleash-authority.db divergente de COMPLETE.json",
        )));
    }
    Ok(())
}

fn run_inspect_persist(args: &RuntimeInspectPersistArgs) -> Result<Value, CliError> {
    reject_parent_traversal(&args.persist_dir, "--persist-dir")?;
    let mounts = fs::read_to_string("/proc/mounts")
        .map(|raw| parse_proc_mounts_text(&raw))
        .unwrap_or_default();
    let mount_info = find_mount_for_path(&mounts, &args.persist_dir);
    let is_nfs = mount_info
        .as_ref()
        .and_then(|m| m.get("is_nfs"))
        .and_then(Value::as_bool)
        .unwrap_or(false);
    if args.require_nfs && !is_nfs {
        return Err(CliError::Io(std::io::Error::other(format!(
            "montage NFS requis absent sur {}",
            args.persist_dir.display()
        ))));
    }

    let current_path = args.persist_dir.join("current");
    let current_is_symlink = fs::symlink_metadata(&current_path)
        .map(|m| m.file_type().is_symlink())
        .unwrap_or(false);
    let current_target = fs::read_link(&current_path)
        .ok()
        .map(|p| p.display().to_string());
    let current_canonical = fs::canonicalize(&current_path).ok();
    if let (Ok(canon_root), Some(canon_cur)) =
        (fs::canonicalize(&args.persist_dir), &current_canonical)
        && !canon_cur.starts_with(&canon_root)
    {
        return Err(CliError::InvalidArgument(format!(
            "échappement symlink interdit sur current : {}",
            canon_cur.display()
        )));
    }

    let complete_path = current_path.join("COMPLETE.json");
    let complete_json = fs::read_to_string(&complete_path)
        .ok()
        .and_then(|raw| serde_json::from_str::<Value>(&raw).ok());

    let db_path = current_path.join("unleash-authority.db");
    let db_meta = fs::metadata(&db_path).ok();
    let db_exists = db_meta.as_ref().is_some_and(fs::Metadata::is_file);
    let db_size_bytes = db_meta.as_ref().map_or(0, fs::Metadata::len);
    let db_sha256 = if db_exists {
        Some(sha256_file_hex(&db_path)?)
    } else {
        None
    };
    let expected_sha = complete_json
        .as_ref()
        .and_then(|v| v.get("db_sha256").and_then(Value::as_str))
        .map(|s| s.trim().strip_prefix("sha256:").unwrap_or(s.trim()));
    let db_sha256_matches = match (db_sha256.as_deref(), expected_sha) {
        (Some(actual), Some(expected)) => Some(actual.eq_ignore_ascii_case(expected)),
        _ => None,
    };

    if args.require_complete {
        validate_persist_completeness(
            &args.persist_dir,
            current_is_symlink,
            complete_json.is_some(),
            db_exists,
            db_size_bytes,
            db_sha256_matches,
        )?;
    }

    let needle_found = match args.expect_needle.as_deref() {
        Some(needle) if db_exists => {
            Some(file_contains_bytes_streaming(&db_path, needle.as_bytes())?)
        }
        Some(_) => Some(false),
        None => None,
    };
    if args.require_needle && needle_found != Some(true) {
        return Err(CliError::Io(std::io::Error::new(
            std::io::ErrorKind::NotFound,
            "motif témoin absent dans current/unleash-authority.db",
        )));
    }

    let legacy_db_exists = args.persist_dir.join("data/db.sqlite").is_file();
    let backups_dir_exists = args.persist_dir.join("backups").is_dir();

    Ok(json!({
        "status": "ok",
        "persist_dir": args.persist_dir.display().to_string(),
        "mount": mount_info,
        "current_is_symlink": current_is_symlink,
        "current_target": current_target,
        "current_canonical": current_canonical.map(|p| p.display().to_string()),
        "complete_json": complete_json,
        "db_path": db_path.display().to_string(),
        "db_exists": db_exists,
        "db_size_bytes": db_size_bytes,
        "db_sha256": db_sha256,
        "db_sha256_matches": db_sha256_matches,
        "legacy_db_exists": legacy_db_exists,
        "backups_dir_exists": backups_dir_exists,
        "needle_found": needle_found,
    }))
}

async fn run_probe_tcp(args: &RuntimeProbeTcpArgs) -> Result<Value, CliError> {
    let host = args.host.trim();
    if host.is_empty() || host.chars().any(char::is_whitespace) {
        return Err(CliError::InvalidArgument(format!(
            "hôte --host invalide : {:?}",
            args.host
        )));
    }
    if args.port == 0 {
        return Err(CliError::InvalidArgument(String::from(
            "--port doit être >= 1",
        )));
    }
    let timeout = Duration::from_millis(args.timeout_ms.max(100));
    let started = Instant::now();
    let deadline = started + timeout;

    let (status, error_msg) =
        match tokio::time::timeout(timeout, tokio::net::lookup_host((host, args.port))).await {
            Err(_) => ("timeout", Some(String::from("DNS lookup timed out"))),
            Ok(Err(err)) => ("dns_failed", Some(err.to_string())),
            Ok(Ok(addrs)) => {
                let resolved: Vec<std::net::SocketAddr> = addrs.collect();
                if resolved.is_empty() {
                    ("dns_failed", Some(String::from("no addresses resolved")))
                } else {
                    let mut connected = false;
                    let mut last_err = String::from("connection refused");
                    let mut timed_out = false;
                    for addr in resolved {
                        let remaining = deadline.saturating_duration_since(Instant::now());
                        if remaining.is_zero() {
                            timed_out = true;
                            last_err = String::from("TCP connect timed out");
                            break;
                        }
                        match tokio::time::timeout(remaining, tokio::net::TcpStream::connect(addr))
                            .await
                        {
                            Ok(Ok(_stream)) => {
                                connected = true;
                                break;
                            }
                            Ok(Err(err)) => {
                                last_err = err.to_string();
                            }
                            Err(_) => {
                                timed_out = true;
                                last_err = String::from("TCP connect timed out");
                                break;
                            }
                        }
                    }
                    if connected {
                        ("connected", None)
                    } else if timed_out {
                        ("timeout", Some(last_err))
                    } else {
                        ("blocked", Some(last_err))
                    }
                }
            }
        };

    let elapsed_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
    let payload = json!({
        "status": status,
        "host": host,
        "port": args.port,
        "elapsed_ms": elapsed_ms,
        "error": error_msg,
    });

    if args.expect_blocked {
        if status == "connected" {
            return Err(CliError::Io(std::io::Error::other(format!(
                "egress inattendu autorisé vers {host}:{} ({payload})",
                args.port
            ))));
        }
        return Ok(payload);
    }

    if status != "connected" {
        return Err(CliError::Io(std::io::Error::other(format!(
            "sonde TCP vers {host}:{} échouée ({payload})",
            args.port
        ))));
    }
    Ok(payload)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing)]
mod proc_parser_tests {
    use super::{find_mount_for_path, parse_proc_mounts_text, parse_proc_net_tcp_text};
    use std::path::Path;

    #[test]
    fn parses_proc_net_tcp_listening_only() {
        let sample = "\
  sl  local_address rem_address   st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode
   0: 00000000:1D08 00000000:0000 0A 00000000:00000000 00:00000000 00000000  1000        0 424242 1 0
   1: 0100007F:9999 0100007F:1D08 01 00000000:00000000 00:00000000 00000000  1000        0 999999 1 0
";
        let rows = parse_proc_net_tcp_text(sample, "tcp");
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0]["port"], 7432);
        assert_eq!(rows[0]["inode"], 424_242);
    }

    #[test]
    fn parses_proc_mounts_and_resolves_longest_nfs_prefix() {
        let sample = "\
overlay / overlay rw 0 0
192.168.1.30:/mnt/pool/unleash /var/lib/unleash-persist nfs4 rw,relatime 0 0
";
        let mounts = parse_proc_mounts_text(sample);
        assert_eq!(mounts.len(), 2);
        let found = find_mount_for_path(&mounts, Path::new("/var/lib/unleash-persist"))
            .expect("mount found");
        assert_eq!(found["is_nfs"], true);
        assert_eq!(found["fstype"], "nfs4");
    }
}
