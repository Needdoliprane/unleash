// SPDX-License-Identifier: Apache-2.0
//! REQ-TERM-003 : le secret de contrôle d'un hôte de processus ne dérive pas du générateur
//! d'identifiants, et une source d'aléa indisponible est un refus net rendu avant toute écriture
//! durable.
//!
//! T-F011-003. Les scénarios exécutent le chemin réel : démon en bibliothèque dans le processus de
//! test, IPC authentifié, `SQLite`, courtier d'actions et store réels. Seule la source d'aléa est
//! substituée, par le point d'entrée [`crate::terminal_service::start_with`].
#![allow(clippy::unwrap_used)]

use crate::ipc::DaemonRuntimeState;
use crate::terminal_host_launcher::TerminalHostLauncher;
use crate::terminal_service::{
    ControlSecretSource, SystemControlSecretSource, TerminalEffectError, start_with,
    terminal_effect_failure,
};
use crate::{
    AuthenticatedSession, DaemonConfig, DaemonError, DaemonHandle, DaemonStartOutcome,
    UnleashDaemon,
};
use std::collections::HashSet;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};
use unleash_action_broker::ActionExecutionFailure;
use unleash_client::{ClientConfig, UnleashClient};
use unleash_domain::{
    ActionState, ActorId, AuthorityGeneration, CommandId, DispatchId, ProjectId, RequestId,
    Revision, TerminalId,
};
use unleash_process_host::{HostControlSecret, ProcessHostError};
use unleash_protocol::{ClientKind, CommandEnvelope, ProtocolVersion, ReceiptState};
use unleash_store::{TerminalAllocationRecord, TerminalAllocationState};
use uuid::Uuid;

type TestResult = Result<(), Box<dyn std::error::Error>>;

const DEADLINE: Duration = Duration::from_secs(20);
const PROJECT: ProjectId = ProjectId::from_u128(0xf011_0001);
const MISSION: Uuid = Uuid::from_u128(0xf011_0002);
const TERMINAL: Uuid = Uuid::from_u128(0xf011_0003);

#[test]
fn control_secret_does_not_follow_the_identifier_generator() {
    // Le générateur d'identifiants du démon donne une séquence reproductible : un secret qui en
    // dérive serait calculable par quiconque connaît la graine ou l'heure de démarrage.
    let source = SystemControlSecretSource;
    let first = source.generate().unwrap().expose_secret().to_owned();
    let second = source.generate().unwrap().expose_secret().to_owned();
    // L'échec n'imprime jamais la valeur d'un secret.
    assert!(
        first != second,
        "deux secrets de contrôle successifs doivent différer"
    );
    assert_eq!(first.len(), 64, "256 bits encodés en hexadécimal");
    assert!(
        !first.starts_with("terminal-control:"),
        "le secret de contrôle ne doit pas dériver du générateur d'identifiants"
    );
    assert!(
        first.chars().all(|c| c.is_ascii_hexdigit()),
        "le secret de contrôle est la forme hexadécimale de 32 octets aléatoires"
    );
}

/// Source d'aléa toujours indisponible : aucune lecture du système, aucun repli.
struct UnavailableRandomSource;

impl ControlSecretSource for UnavailableRandomSource {
    fn generate(&self) -> Result<HostControlSecret, ProcessHostError> {
        Err(ProcessHostError::RandomSourceUnavailable)
    }
}

/// Source indisponible qui relève l'état durable au moment précis du tirage.
struct PermitProbe {
    store: Arc<unleash_store::UnleashStore>,
    terminal: TerminalId,
    host_runtime: PathBuf,
    allocation_at_draw: Mutex<Option<TerminalAllocationState>>,
    host_runtime_at_draw: Mutex<bool>,
}

impl ControlSecretSource for PermitProbe {
    fn generate(&self) -> Result<HostControlSecret, ProcessHostError> {
        let allocation = self
            .store
            .inspect_terminal_allocation_snapshot(self.terminal)
            .ok()
            .and_then(|snapshot| snapshot.value)
            .map(|record| record.state);
        *self
            .allocation_at_draw
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = allocation;
        *self
            .host_runtime_at_draw
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = self.host_runtime.exists();
        Err(ProcessHostError::RandomSourceUnavailable)
    }
}

/// Un démon réel par test, avec projet, mission et configuration terminal nominale.
struct LaunchFixture {
    daemon: DaemonHandle,
    runtime: Arc<DaemonRuntimeState>,
    session: AuthenticatedSession,
    authority: AuthorityGeneration,
    client: UnleashClient,
    /// Racines de la fixture : elles doivent vivre autant que le démon.
    _directories: Vec<tempfile::TempDir>,
}

impl LaunchFixture {
    async fn start() -> Result<Self, Box<dyn std::error::Error>> {
        Self::start_with(Arc::new(
            crate::terminal_host_launcher::PackagedTerminalHostLauncher,
        ))
        .await
    }

    async fn start_with(
        launcher: Arc<dyn crate::terminal_host_launcher::TerminalHostLauncher>,
    ) -> Result<Self, Box<dyn std::error::Error>> {
        Self::start_with_socket_bytes(launcher, None).await
    }

    async fn start_with_socket_bytes(
        launcher: Arc<dyn crate::terminal_host_launcher::TerminalHostLauncher>,
        socket_bytes: Option<usize>,
    ) -> Result<Self, Box<dyn std::error::Error>> {
        let rendezvous = unleash_testkit::local_test_dir("req-term-003-rdv")?;
        let data_prefix = if socket_bytes.is_some() {
            "d"
        } else {
            "req-term-003-data"
        };
        let data = unleash_testkit::local_test_dir(data_prefix)?;
        let project_root = unleash_testkit::local_test_dir("req-term-003-project")?;
        std::fs::set_permissions(rendezvous.path(), std::fs::Permissions::from_mode(0o700))?;
        let mut data_root = data.path().canonicalize()?;
        if let Some(bytes) = socket_bytes {
            let suffix = Path::new("process-hosts")
                .join(unleash_domain::HostId::from_u128(0).to_string())
                .join(unleash_process_host::HOST_SOCKET_FILENAME);
            let padding = bytes - data_root.join(&suffix).as_os_str().as_encoded_bytes().len() - 1;
            data_root = data_root.join(format!(
                "{}{}",
                "Ж".repeat(padding / 2),
                "a".repeat(padding % 2)
            ));
            std::fs::create_dir(&data_root)?;
            assert_eq!(
                data_root.join(suffix).as_os_str().as_encoded_bytes().len(),
                bytes
            );
        }
        let socket = rendezvous.path().join("daemon.sock");
        let config = DaemonConfig {
            data_root: Some(data_root),
            rendezvous_dir: Some(rendezvous.path().to_path_buf()),
            terminal_host_launcher: launcher,
            ..DaemonConfig::default()
        };
        let DaemonStartOutcome::Started(daemon) = UnleashDaemon::start(config)
            .await
            .map_err(|e| format!("{e:?}"))?
        else {
            return Err("la fixture doit démarrer sa propre autorité".into());
        };
        daemon.wait_ready().await.map_err(|e| format!("{e:?}"))?;
        let runtime = daemon.test_runtime_state();
        let mut client =
            UnleashClient::connect(ClientConfig::new(socket, ClientKind::Cli, "req-term-003"))
                .await
                .map_err(|e| format!("{e:?}"))?;
        let authority = client.hello().authority_generation;
        let project_path = project_root.path().canonicalize()?;
        configure_nominal_terminal(
            &mut client,
            project_path.to_str().ok_or("chemin de projet non UTF-8")?,
        )
        .await?;
        let actor = ActorId::new(format!("uid:{}", unleash_platform::effective_uid()))?;
        let session = AuthenticatedSession {
            peer_creds: unleash_platform::PeerCredentials {
                uid: unleash_platform::effective_uid(),
                gid: 0,
                pid: None,
            },
            client_kind: ClientKind::Cli,
            actor_ref: actor.to_string(),
            actor_id: actor,
            capabilities: HashSet::new(),
            allowed_projects: None,
        };
        Ok(Self {
            daemon,
            runtime,
            session,
            authority,
            client,
            _directories: vec![rendezvous, data, project_root],
        })
    }

    /// Lâche les références au store puis arrête le démon : l'arrêt attend que le store n'ait
    /// plus de propriétaire actif.
    ///
    /// Chaque demande d'arrêt garde son propre délai, et le démon rend une erreur tant qu'un
    /// travail admis ou un propriétaire du store reste actif. La demande est rejouée, bornée,
    /// comme le font les tests de sauvegarde du démon.
    ///
    /// Rend les répertoires de la fixture : ils vivent jusqu'à ce que l'appelant les lâche, si
    /// une lecture après l'arrêt du démon est nécessaire.
    async fn finish(
        self,
        reason: &str,
    ) -> Result<Vec<tempfile::TempDir>, Box<dyn std::error::Error>> {
        let Self {
            daemon,
            runtime,
            session: _,
            client,
            authority: _,
            _directories: directories,
        } = self;
        drop(runtime);
        drop(client);
        let deadline = Instant::now() + DEADLINE;
        loop {
            match daemon.shutdown_graceful(reason).await {
                Ok(_) => break,
                Err(DaemonError::InvalidConfiguration(message))
                    if (message.starts_with("Propriétaires du Store encore actifs")
                        || message.starts_with("Travaux broker encore actifs"))
                        && Instant::now() < deadline =>
                {
                    tokio::time::sleep(Duration::from_millis(20)).await;
                }
                Err(error) => return Err(format!("{error:?}").into()),
            }
        }
        Ok(directories)
    }

    /// Prépare et commet l'allocation sans lancer l'hôte : le lancement revient au test.
    async fn allocate(
        &self,
        readiness_timeout_ms: u64,
    ) -> Result<TerminalId, Box<dyn std::error::Error>> {
        let terminal = TerminalId::from_uuid(TERMINAL);
        let acquire = command(
            self.authority,
            0xf011_0015,
            TERMINAL,
            0,
            "AcquireTerminal",
            &serde_json::json!({"mission_id":MISSION, "invocation_id":null,
                "purpose_key":"fixture-terminal", "reuse_policy":"reuse_compatible",
                "scope_id":PROJECT.to_string(), "scope_revision":2, "worktree_id":null,
                "cwd":".", "program":"/usr/bin/printf", "arguments":["terminal-ready\n"],
                "environment_profile_id":"terminal-test", "pty":{"rows":24,"cols":80},
                "readiness":{"kind":"process_started","timeout_ms":readiness_timeout_ms}}),
        )?;
        let request =
            crate::terminal_service::prepare_acquisition(&self.runtime, &self.session, acquire)
                .await
                .map_err(|e| format!("préparation de l'acquisition refusée : {e:?}"))?;
        let store = Arc::clone(&self.runtime.store);
        tokio::task::spawn_blocking(move || store.commit_command(request))
            .await?
            .map_err(|e| format!("commit de l'allocation refusé : {e:?}"))?;
        Ok(terminal)
    }

    /// Relit l'allocation une fois l'action du lancement dans un état terminal.
    async fn settled(
        &self,
        terminal: TerminalId,
    ) -> Result<TerminalAllocationRecord, Box<dyn std::error::Error>> {
        let deadline = Instant::now() + DEADLINE;
        loop {
            let store = Arc::clone(&self.runtime.store);
            let record = tokio::task::spawn_blocking(move || {
                store
                    .inspect_terminal_allocation_snapshot(terminal)
                    .map(|snapshot| snapshot.value)
            })
            .await?
            .map_err(|e| format!("relecture de l'allocation : {e:?}"))?
            .ok_or("allocation absente")?;
            if matches!(
                record.action_state,
                Some(
                    ActionState::ObservedFailure
                        | ActionState::OutcomeUnknown
                        | ActionState::ObservedSuccess
                )
            ) {
                return Ok(record);
            }
            if Instant::now() >= deadline {
                return Err(format!(
                    "l'action du lancement n'a pas d'issue après {DEADLINE:?} : {:?}",
                    record.action_state
                )
                .into());
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    fn host_runtime(&self, record: &TerminalAllocationRecord) -> PathBuf {
        self.runtime
            .store
            .config()
            .data_root
            .join("process-hosts")
            .join(record.context.host_id.to_string())
    }
}

fn command(
    authority: AuthorityGeneration,
    id: u128,
    aggregate: Uuid,
    revision: u64,
    name: &str,
    payload: &serde_json::Value,
) -> Result<CommandEnvelope, Box<dyn std::error::Error>> {
    let payload = payload
        .as_object()
        .ok_or("la charge utile de fixture doit être un objet")?
        .clone();
    Ok(CommandEnvelope {
        protocol_version: ProtocolVersion,
        request_id: RequestId::from_u128(id),
        command_id: CommandId::from_u128(id),
        authority_generation: authority,
        actor_ref: None,
        project_id: Some(PROJECT),
        aggregate_id: aggregate,
        expected_revision: Revision::new(revision),
        command_type: name.into(),
        payload,
    })
}

async fn send(
    client: &mut UnleashClient,
    command: &CommandEnvelope,
) -> Result<(), Box<dyn std::error::Error>> {
    let receipt = tokio::time::timeout(DEADLINE, client.send_command(command))
        .await?
        .map_err(|e| format!("commande de fixture refusée : {e:?}"))?;
    let expected = if command.command_type == "CreateProject" {
        ReceiptState::Completed
    } else {
        ReceiptState::Accepted
    };
    assert_eq!(receipt.state, expected);
    Ok(())
}

async fn configure_nominal_terminal(
    client: &mut UnleashClient,
    project_path: &str,
) -> Result<(), Box<dyn std::error::Error>> {
    let authority = client.hello().authority_generation;
    let setup = [
        command(
            authority,
            0xf011_0011,
            PROJECT.as_uuid(),
            0,
            "CreateProject",
            &serde_json::json!({"name":"F011 fixture", "weight":1}),
        )?,
        command(
            authority,
            0xf011_0012,
            PROJECT.as_uuid(),
            1,
            "ReviseProject",
            &serde_json::json!({"name":"F011 fixture", "description":"", "weight":1,
                "primary_root_path":project_path,
                "sources":[{"kind":"directory", "path_or_uri":project_path,
                            "label":"fixture", "read_only":false}],
                "repositories":[], "settings_json":{}}),
        )?,
        command(
            authority,
            0xf011_0013,
            MISSION,
            0,
            "AssignMission",
            &serde_json::json!({}),
        )?,
    ];
    for cmd in &setup {
        send(client, cmd).await?;
    }
    let mut configuration = command(
        authority,
        0xf011_0016,
        authority.as_uuid(),
        0,
        "SetSettings",
        &serde_json::json!({"scope_kind":"user","scope_id":"default","patch":{"terminal_runtime":{
            "schema_version":1,"profiles":[{"profile_id":"terminal-test","version":1,
                "variables":{"LANG":"C","TERM":"xterm"}}],
            "max_hosts":2,"max_processes":2,"max_ptys":2,"lease_ttl_ms":60000
        }}}),
    )?;
    configuration.project_id = None;
    send(client, &configuration).await
}

// T-F011-003 / AC-F011-003 / REQ-TERM-003
// Propriété (b) : le refus survient avant la résolution du permis à usage unique.
#[tokio::test]
async fn t_f011_003_launch_draws_the_control_secret_before_the_launch_permit() -> TestResult {
    let fixture = LaunchFixture::start().await?;
    let terminal = fixture.allocate(10_000).await?;
    let host_root = fixture
        .runtime
        .store
        .config()
        .data_root
        .join("process-hosts");
    assert!(
        !host_root.exists(),
        "précondition : aucun répertoire d'hôte avant le lancement"
    );
    let probe = Arc::new(PermitProbe {
        store: Arc::clone(&fixture.runtime.store),
        terminal,
        host_runtime: host_root,
        host_runtime_at_draw: Mutex::new(false),
        allocation_at_draw: Mutex::new(None),
    });
    start_with(&fixture.runtime, terminal, probe.clone());
    let settled = fixture.settled(terminal).await?;
    let allocation_at_draw = *probe
        .allocation_at_draw
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    let host_root_at_draw = *probe
        .host_runtime_at_draw
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    assert_eq!(
        allocation_at_draw,
        Some(TerminalAllocationState::Allocated),
        "le permis doit être intact au moment du tirage ; action finale : {:?}",
        settled.action_state
    );
    assert!(
        !host_root_at_draw,
        "aucun répertoire d'hôte ne doit exister au moment du tirage"
    );
    // La sonde détient le store : elle doit le lâcher avant l'arrêt du démon.
    drop(probe);
    fixture.finish("req-term-003 ordre").await?;
    Ok(())
}

// T-F011-003 / AC-F011-003 / REQ-TERM-003
// Propriété (a) : une source d'aléa indisponible est un refus certain, sans aucune écriture durable.
#[tokio::test]
async fn t_f011_003_unavailable_random_source_refuses_the_launch_without_durable_write()
-> TestResult {
    let fixture = LaunchFixture::start().await?;
    let terminal = fixture.allocate(10_000).await?;
    let before = tokio::task::spawn_blocking({
        let store = Arc::clone(&fixture.runtime.store);
        move || store.inspect_terminal_allocation_snapshot(terminal)
    })
    .await?
    .map_err(|e| format!("{e:?}"))?
    .value
    .ok_or("allocation absente avant le lancement")?;
    assert!(matches!(before.state, TerminalAllocationState::Allocated));
    start_with(
        &fixture.runtime,
        terminal,
        Arc::new(UnavailableRandomSource),
    );
    let settled = fixture.settled(terminal).await?;
    // Allocation, action et permis relus après l'échec.
    assert_eq!(
        settled.revision, before.revision,
        "l'allocation n'est pas modifiée"
    );
    assert_eq!(
        settled.dispatch_id, None,
        "le permis à usage unique est intact"
    );
    assert!(
        matches!(settled.state, TerminalAllocationState::Allocated),
        "le lancement n'est pas résolu : {:?}",
        settled.state
    );
    assert_eq!(
        settled.action_state,
        Some(ActionState::ObservedFailure),
        "le refus est certain, pas une issue à réconcilier"
    );
    assert!(
        !fixture.host_runtime(&settled).exists(),
        "aucun répertoire ni fichier d'hôte n'est créé"
    );
    fixture.finish("req-term-003 refus").await?;
    Ok(())
}

/// Source qui compte ses tirages et refuse toujours : une seconde entrée qui atteindrait
/// l'exécuteur est comptée, sans lancer d'hôte.
struct CountingRefusal(Arc<AtomicUsize>);

impl ControlSecretSource for CountingRefusal {
    fn generate(&self) -> Result<HostControlSecret, ProcessHostError> {
        self.0.fetch_add(1, Ordering::SeqCst);
        Err(ProcessHostError::RandomSourceUnavailable)
    }
}

// T-F011-003 / AC-F011-003 / REQ-TERM-003
// Propriété (d) : un refus certain n'est jamais suivi d'une exécution de la même action. Une
// nouvelle entrée sur la même allocation, comme en fait un rejeu d'`AcquireTerminal`, n'atteint
// pas l'exécuteur.
#[tokio::test]
async fn t_f011_003_certain_refusal_cannot_be_reentered_on_the_same_allocation() -> TestResult {
    let fixture = LaunchFixture::start().await?;
    let terminal = fixture.allocate(10_000).await?;
    start_with(
        &fixture.runtime,
        terminal,
        Arc::new(UnavailableRandomSource),
    );
    let refused = fixture.settled(terminal).await?;
    assert_eq!(
        refused.action_state,
        Some(ActionState::ObservedFailure),
        "précondition : le lancement est refusé certainement"
    );
    assert!(
        refused.dispatch_id.is_none(),
        "précondition : permis intact"
    );
    let data_root = fixture.runtime.store.config().data_root.clone();

    // Seconde entrée par le point d'entrée du lancement, avec une source qui compte.
    let draws = Arc::new(AtomicUsize::new(0));
    start_with(
        &fixture.runtime,
        terminal,
        Arc::new(CountingRefusal(Arc::clone(&draws))),
    );
    // Le drainage réel termine toute tâche de lancement : ce qui est observé ensuite est final.
    let directories = fixture.finish("req-term-003 double entrée").await?;
    assert_eq!(
        draws.load(Ordering::SeqCst),
        0,
        "une nouvelle entrée n'atteint pas l'exécuteur après un refus certain"
    );
    let conn = rusqlite::Connection::open_with_flags(
        data_root.join("unleash-authority.db"),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )?;
    let (state, dispatch_id, action): (String, Option<String>, String) = conn.query_row(
        "SELECT t.state,t.dispatch_id,a.state FROM terminal_allocations t JOIN actions a ON a.action_id=t.action_id WHERE t.terminal_id=?1",
        [terminal.to_string()],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
    )?;
    assert_eq!(state, "allocated", "le lancement n'est pas résolu");
    assert_eq!(dispatch_id, None, "le permis à usage unique est intact");
    assert_eq!(
        action, "observed_failure",
        "le jugement du refus certain n'est pas remplacé"
    );
    assert!(
        !data_root.join("process-hosts").exists(),
        "aucun hôte n'est créé"
    );
    drop(directories);
    Ok(())
}

/// Lance un processus court qui ne sera jamais un hôte : ni socket, ni manifeste.
struct SilentHostLauncher;

impl TerminalHostLauncher for SilentHostLauncher {
    fn spawn(&self, _executable: &Path, _bootstrap: &Path) -> std::io::Result<Child> {
        let mut command = Command::new("/bin/sleep");
        command
            .arg("2")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        unleash_process_host::configure_setsid_pre_exec(&mut command);
        command.spawn()
    }
}

// T-F011-003 / AC-F011-003 / REQ-TERM-003
// Propriété (c) : une erreur survenue après l'envoi à l'hôte reste une issue inconnue.
#[tokio::test]
async fn t_f011_003_launch_failure_after_host_creation_stays_outcome_unknown() -> TestResult {
    let fixture = LaunchFixture::start_with(Arc::new(SilentHostLauncher)).await?;
    let terminal = fixture.allocate(300).await?;
    start_with(
        &fixture.runtime,
        terminal,
        Arc::new(SystemControlSecretSource),
    );
    let settled = fixture.settled(terminal).await?;
    assert!(
        settled.dispatch_id.is_some(),
        "précondition : le permis a été consommé, l'hôte a été créé"
    );
    assert!(
        fixture.host_runtime(&settled).is_dir(),
        "précondition : les fichiers de l'hôte existent"
    );
    assert_eq!(
        settled.action_state,
        Some(ActionState::OutcomeUnknown),
        "l'impossibilité d'observer un hôte créé n'est jamais un refus certain"
    );
    fixture.finish("req-term-003 après envoi").await?;
    Ok(())
}

/// Lance un script d'hôte qui refuse au démarrage via le lanceur de production.
struct EarlyExitHostLauncher {
    script: PathBuf,
}

impl TerminalHostLauncher for EarlyExitHostLauncher {
    fn spawn(&self, _executable: &Path, bootstrap: &Path) -> std::io::Result<Child> {
        crate::terminal_host_launcher::PackagedTerminalHostLauncher.spawn(&self.script, bootstrap)
    }
}

// T-F011-003 / REQ-TERM-002 / REQ-TERM-003 : lorsque le binaire hôte quitte au démarrage avec un
// refus typé, l'attente cesse dès sa sortie et la première ligne reste lisible dans son répertoire
// privé (`0600`), sans manifeste ni socket.
#[tokio::test]
async fn t_f011_003_connect_stops_waiting_when_spawned_host_exits_and_keeps_diagnostic()
-> TestResult {
    let script_dir = unleash_testkit::local_test_dir("req-term-003-early-exit")?;
    let script = script_dir.path().join("host-early-exit");
    let expected =
        "unleash-process-host error: Contrat bootstrap non respecté (PROTOCOL_INCOMPATIBLE)";
    let body = format!("#!/bin/sh\nprintf '%s\\n' '{expected}' >&2\nexit 1\n");
    std::fs::write(&script, body.as_bytes())?;
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o700))?;

    let fixture = LaunchFixture::start_with(Arc::new(EarlyExitHostLauncher { script })).await?;
    let terminal = fixture.allocate(15_000).await?;
    let started = Instant::now();
    start_with(
        &fixture.runtime,
        terminal,
        Arc::new(SystemControlSecretSource),
    );
    let settled = fixture.settled(terminal).await?;
    let elapsed = started.elapsed();
    assert!(
        elapsed < Duration::from_secs(5),
        "l'attente doit cesser dès la sortie du fils sans consommer readiness_timeout_ms ({elapsed:?})"
    );
    assert_eq!(settled.action_state, Some(ActionState::OutcomeUnknown));
    let runtime = fixture.host_runtime(&settled);
    let observed = crate::terminal_host_launcher::read_host_stderr_first_line(&runtime);
    assert_eq!(observed.as_deref(), Some(expected));
    let manifest = runtime.join(unleash_process_host::HOST_MANIFEST_FILENAME);
    let socket = runtime.join(unleash_process_host::HOST_SOCKET_FILENAME);
    assert!(
        !manifest.exists(),
        "aucun manifeste ne doit exister après un refus au démarrage"
    );
    assert!(
        !socket.exists(),
        "aucun socket de contrôle ne doit exister après un refus au démarrage"
    );
    fixture.finish("req-term-003 sortie précoce hôte").await?;
    Ok(())
}

// T-F011-003 / AC-F011-003 / REQ-TERM-003
// L'échec rendu au courtier conserve la cause typée d'un refus survenu avant toute mutation
// durable de l'intention (avant la consommation du permis). Une erreur survenue après la
// consommation du permis, ou à partir de l'envoi, laisse l'intention mutée : son issue exige une
// réconciliation et n'est jamais un refus certain.
#[test]
fn t_f011_003_effect_failure_keeps_the_cause_of_a_refusal_before_host_dispatch() {
    let dispatch = DispatchId::from_u128(0xf011_00a1);
    let refused = terminal_effect_failure(
        dispatch,
        "launch",
        TerminalEffectError::BeforePermit(ProcessHostError::RandomSourceUnavailable.into()),
    );
    assert!(
        matches!(
            refused,
            ActionExecutionFailure::ConfirmedFailureNoEffect { ref dispatch_id, ref reason }
                if *dispatch_id == dispatch
                    && reason.contains("Source d'aléa du système indisponible")
                    && reason.contains("before host dispatch")
        ),
        "un refus avant consommation du permis est un échec certain qui nomme sa cause typée"
    );
    let after_permit =
        terminal_effect_failure(dispatch, "control", TerminalEffectError::AfterPermit);
    assert!(
        matches!(
            after_permit,
            ActionExecutionFailure::OutcomeUnknown { ref dispatch_id, ref reason }
                if *dispatch_id == dispatch
                    && reason == "Terminal control requires reconciliation"
        ),
        "une erreur après consommation du permis n'est jamais un refus certain"
    );
    let unknown = terminal_effect_failure(dispatch, "input", TerminalEffectError::AfterSend);
    assert!(
        matches!(
            unknown,
            ActionExecutionFailure::OutcomeUnknown { ref dispatch_id, ref reason }
                if *dispatch_id == dispatch
                    && reason == "Terminal input requires reconciliation"
        ),
        "une erreur à partir de l'envoi reste une issue inconnue, jamais un refus certain"
    );
}

#[path = "terminal_socket_path_tests.rs"]
mod socket_path_tests;
