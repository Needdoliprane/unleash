// SPDX-License-Identifier: Apache-2.0
//! T-F012-006/015 / AC-F012-006 / AC-F012-015 / REQ-MODEL-006 REQ-MODEL-015 : témoin
//! d'intégration. Un vrai daemon place (`approved_remote`), admet avec réservation de budget,
//! dispatche par le courtier et observe une sonde de génération vers un serveur TLS de boucle
//! locale. Aucune clé réelle : un `SecretRef` de fixture. Rejoué après redémarrage, sans double
//! effet. Aucun réseau hors de la boucle locale.
#![expect(
    clippy::panic,
    reason = "Le vrai daemon et le serveur TLS de fixture doivent démarrer dans ce banc"
)]

use rusqlite::{Connection, OpenFlags};
use secrecy::SecretString;
use serde_json::{Value, json};
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::Notify;
use tokio::task::JoinHandle;
use tokio_rustls::{
    TlsAcceptor,
    rustls::{
        ServerConfig,
        crypto::aws_lc_rs,
        pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer},
    },
};
use unleash_client::{ClientConfig, ClientError, UnleashClient};
use unleash_daemon::{DaemonConfig, DaemonHandle, DaemonStartOutcome, UnleashDaemon};
use unleash_domain::{AccountId, ActorId, CommandId, MicrosAmount, RequestId, Revision, SecretRef};
use unleash_platform::KeyringPort;
use unleash_protocol::{
    ClientKind, CommandEnvelope, CommandReceipt, ErrorCode, ProtocolVersion, ReasonCode,
    ReceiptState, canonicalize_to_vec,
    provider_probe::{RemoteProbeDialect, remote_probe_body},
};
use unleash_testkit::local_test_dir;
use uuid::Uuid;

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error + Send + Sync>>;

const PROFILE: Uuid = Uuid::from_u128(0xf012_3001);
const PROBE: Uuid = Uuid::from_u128(0xf012_3002);
const GLOBAL: AccountId = AccountId::from_u128(0xf012_3003);
const SECRET_REF: &str = "secret://fixture/remote-provider";
const TOKEN: &str = "remote-probe-fixture-token-not-a-secret";
/// Prompt synthétique figé de la fixture `f012.synthetic_text.v1`.
const PROMPT: &str = "Reply with the word OK.";
const ALLOWANCE: i64 = 100_000;
const RESPONSE: &str =
    include_str!("../../unleash-model-router/fixtures/openai-responses-2026-11-18-text.sse");
/// Usage de la fixture (entrée 0, sortie 2) au tarif déclaré (1000, 2000) : 0,004 → 1 micro-USD.
const EXPECTED_COST_MICROS: i64 = 1;
/// Borne pire cas pré-dispatch calculée depuis la taille du corps et le tarif (1000, 2000).
const WORST_CASE_RESERVED_MICROS: i64 = 1;
const OBSERVER: &str = "system:provider-generation-placement";

fn limits() -> Value {
    json!({"timeout_ms": 5_000, "max_calls": 1, "max_output_tokens": 32,
           "max_cost_usd_micros": ALLOWANCE})
}

fn now_ms() -> TestResult<u64> {
    let millis = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|_| "horloge système avant l'époque")?
        .as_millis();
    Ok(u64::try_from(millis)?)
}

// Un argument préfixé par `@` désigne un fichier du répertoire éphémère de la fixture.
fn run_openssl(root: &Path, arguments: &[&str]) -> TestResult {
    let arguments: Vec<String> = arguments
        .iter()
        .map(|argument| {
            argument.strip_prefix('@').map_or_else(
                || (*argument).to_owned(),
                |name| root.join(name).display().to_string(),
            )
        })
        .collect();
    let status = Command::new("/usr/bin/openssl")
        .args(arguments)
        .output()?
        .status;
    if status.success() {
        Ok(())
    } else {
        Err("génération des certificats de fixture échouée".into())
    }
}

fn generate_tls_fixture_ca(root: &Path) -> TestResult {
    std::fs::write(
        root.join("fixture.cnf"),
        concat!(
            "[req]\ndistinguished_name=dn\n[dn]\n[ca]\n",
            "basicConstraints=critical,CA:TRUE\nkeyUsage=critical,keyCertSign,cRLSign\n",
            "[server]\nbasicConstraints=critical,CA:FALSE\n",
            "keyUsage=critical,digitalSignature\nextendedKeyUsage=serverAuth\n",
            "subjectAltName=DNS:localhost\n"
        ),
    )?;
    let steps = [
        vec![
            "ecparam",
            "-name",
            "prime256v1",
            "-genkey",
            "-noout",
            "-out",
            "@ca.key",
        ],
        vec![
            "req",
            "-new",
            "-x509",
            "-key",
            "@ca.key",
            "-out",
            "@ca.pem",
            "-days",
            "1",
            "-subj",
            "/CN=Unleash fixture CA",
            "-config",
            "@fixture.cnf",
            "-extensions",
            "ca",
        ],
        vec![
            "x509", "-in", "@ca.pem", "-outform", "DER", "-out", "@ca.der",
        ],
    ];
    for arguments in steps {
        run_openssl(root, &arguments)?;
    }
    Ok(())
}

fn generate_tls_fixture_server(root: &Path) -> TestResult {
    let steps = [
        vec![
            "ecparam",
            "-name",
            "prime256v1",
            "-genkey",
            "-noout",
            "-out",
            "@server.key",
        ],
        vec![
            "req",
            "-new",
            "-key",
            "@server.key",
            "-out",
            "@server.csr",
            "-subj",
            "/CN=localhost",
        ],
        vec![
            "x509",
            "-req",
            "-in",
            "@server.csr",
            "-CA",
            "@ca.pem",
            "-CAkey",
            "@ca.key",
            "-CAcreateserial",
            "-out",
            "@server.pem",
            "-days",
            "1",
            "-sha256",
            "-extfile",
            "@fixture.cnf",
            "-extensions",
            "server",
        ],
        vec![
            "x509",
            "-in",
            "@server.pem",
            "-outform",
            "DER",
            "-out",
            "@cert.der",
        ],
        vec![
            "pkcs8",
            "-topk8",
            "-nocrypt",
            "-in",
            "@server.key",
            "-outform",
            "DER",
            "-out",
            "@key.der",
        ],
    ];
    for arguments in steps {
        run_openssl(root, &arguments)?;
    }
    Ok(())
}

/// Génère une autorité et un certificat de fixture pour `localhost` ; clés éphémérales, jamais
/// une racine installée ni une clé de fournisseur.
fn tls_fixture() -> TestResult<(Vec<u8>, Arc<ServerConfig>)> {
    let directory = local_test_dir("f012-remote-probe-tls")?;
    let root = directory.path();
    generate_tls_fixture_ca(root)?;
    generate_tls_fixture_server(root)?;
    let server = ServerConfig::builder_with_provider(Arc::new(aws_lc_rs::default_provider()))
        .with_safe_default_protocol_versions()?
        .with_no_client_auth()
        .with_single_cert(
            vec![CertificateDer::from(std::fs::read(root.join("cert.der"))?)],
            PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(std::fs::read(
                root.join("key.der"),
            )?)),
        )?;
    Ok((std::fs::read(root.join("ca.der"))?, Arc::new(server)))
}

/// Requête complète (en-têtes et corps) reçue sur une connexion TLS.
async fn read_request<Stream>(stream: &mut Stream) -> Option<Vec<u8>>
where
    Stream: AsyncRead + Unpin,
{
    let mut bytes = Vec::new();
    let mut buffer = [0_u8; 1024];
    while bytes.len() < 131_072 {
        let read = tokio::time::timeout(Duration::from_secs(10), stream.read(&mut buffer)).await;
        let n = read.ok()?.ok()?;
        if n == 0 {
            return None;
        }
        bytes.extend_from_slice(buffer.get(..n)?);
        if let Some(end) = bytes.windows(4).position(|window| window == b"\r\n\r\n") {
            let header = String::from_utf8_lossy(bytes.get(..end)?);
            let length = header
                .lines()
                .find_map(|line| {
                    line.split_once(':')
                        .filter(|(name, _)| name.eq_ignore_ascii_case("content-length"))
                        .and_then(|(_, value)| value.trim().parse::<usize>().ok())
                })
                .unwrap_or(0);
            if bytes.len() >= end + 4 + length {
                return Some(bytes);
            }
        }
    }
    None
}

/// Serveur TLS de fixture : conserve chaque requête, retient la réponse jusqu'à libération.
async fn serve(
    listener: TcpListener,
    tls: Arc<ServerConfig>,
    arrived: Arc<Notify>,
    release: Arc<Notify>,
    seen: Arc<Mutex<Vec<Vec<u8>>>>,
    raw_http_response: Arc<String>,
) {
    while let Ok((socket, _)) = listener.accept().await {
        let acceptor = TlsAcceptor::from(Arc::clone(&tls));
        let arrived = Arc::clone(&arrived);
        let release = Arc::clone(&release);
        let seen = Arc::clone(&seen);
        let raw_http_response = Arc::clone(&raw_http_response);
        tokio::spawn(async move {
            let handshake =
                tokio::time::timeout(Duration::from_secs(10), acceptor.accept(socket)).await;
            let Ok(Ok(mut stream)) = handshake else {
                return;
            };
            let Some(request) = read_request(&mut stream).await else {
                return;
            };
            if let Ok(mut requests) = seen.lock() {
                requests.push(request);
            }
            arrived.notify_one();
            let released = tokio::time::timeout(Duration::from_secs(10), release.notified()).await;
            if released.is_err() {
                return;
            }
            let _ = stream.write_all(raw_http_response.as_bytes()).await;
            let _ = stream.shutdown().await;
        });
    }
}

/// État durable de la sonde, lu en base seule ; valable avant comme après sa création.
#[derive(Debug, PartialEq, Eq)]
struct Observation {
    probe: Option<String>,
    wait_reason: Option<String>,
    action: Option<String>,
    capacity: Vec<String>,
    leases: Vec<String>,
    budgets: Vec<(String, i64, Option<i64>)>,
    dispatches: i64,
    reserved: i64,
    spent: i64,
}

struct Bench {
    rendezvous: tempfile::TempDir,
    data: tempfile::TempDir,
    port: u16,
    ca_der: Vec<u8>,
    keyring: Arc<unleash_platform::keyring::LocalSecureKeyring>,
    arrived: Arc<Notify>,
    release: Arc<Notify>,
    seen: Arc<Mutex<Vec<Vec<u8>>>>,
    server: JoinHandle<()>,
    handle: Option<DaemonHandle>,
}

impl Bench {
    async fn open() -> TestResult<Self> {
        let default_response = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{RESPONSE}",
            RESPONSE.len()
        );
        Self::open_with_raw_response(default_response).await
    }

    async fn open_with_raw_response(raw_http_response: String) -> TestResult<Self> {
        let (ca_der, tls) = tls_fixture()?;
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let port = listener.local_addr()?.port();
        let arrived = Arc::new(Notify::new());
        let release = Arc::new(Notify::new());
        let seen = Arc::new(Mutex::new(Vec::new()));
        let server = tokio::spawn(serve(
            listener,
            tls,
            Arc::clone(&arrived),
            Arc::clone(&release),
            Arc::clone(&seen),
            Arc::new(raw_http_response),
        ));
        let rendezvous = local_test_dir("f012-remote-probe-rdv")?;
        std::fs::set_permissions(rendezvous.path(), std::fs::Permissions::from_mode(0o700))?;
        let data = local_test_dir("f012-remote-probe-data")?;
        let secret = SecretRef::new(SECRET_REF)?;
        let keyring = Arc::new(unleash_platform::keyring::LocalSecureKeyring::new());
        keyring
            .store(&secret, SecretString::from(TOKEN.to_owned()))
            .map_err(|error| format!("coffre de fixture indisponible : {error:?}"))?;
        let root = data.path().to_path_buf();
        tokio::task::spawn_blocking(move || seed(&root, secret)).await??;
        Ok(Self {
            rendezvous,
            data,
            port,
            ca_der,
            keyring,
            arrived,
            release,
            seen,
            server,
            handle: None,
        })
    }

    async fn start(&mut self) -> TestResult<UnleashClient> {
        let DaemonStartOutcome::Started(handle) = UnleashDaemon::start(DaemonConfig {
            data_root: Some(self.data.path().to_path_buf()),
            rendezvous_dir: Some(self.rendezvous.path().to_path_buf()),
            provider_fixture_tls_roots: vec![self.ca_der.clone()],
            provider_keyring: self.keyring.clone(),
            ..DaemonConfig::default()
        })
        .await?
        else {
            panic!("daemon attendu");
        };
        self.handle = Some(handle);
        self.connect().await
    }

    async fn connect(&self) -> TestResult<UnleashClient> {
        let handle = self.handle.as_ref().ok_or("daemon arrêté")?;
        Ok(UnleashClient::connect(ClientConfig::new(
            handle.socket_path().to_path_buf(),
            ClientKind::Cli,
            "remote-probe-witness",
        ))
        .await?)
    }

    async fn stop(&mut self) -> TestResult {
        if let Some(handle) = self.handle.take() {
            handle.shutdown_graceful("remote-probe-witness").await?;
        }
        Ok(())
    }

    fn db(&self) -> TestResult<Connection> {
        Ok(Connection::open_with_flags(
            self.data.path().join("unleash-authority.db"),
            OpenFlags::SQLITE_OPEN_READ_ONLY,
        )?)
    }

    fn observation(&self) -> TestResult<Observation> {
        let db = self.db()?;
        let list = |sql: &str| -> TestResult<Vec<String>> {
            let mut statement = db.prepare(sql)?;
            let rows = statement.query_map([PROBE.to_string()], |row| row.get(0))?;
            Ok(rows.collect::<Result<Vec<_>, _>>()?)
        };
        let (probe, wait_reason, action, reserved, spent): (
            Option<String>,
            Option<String>,
            Option<String>,
            i64,
            i64,
        ) = db.query_row(
            "SELECT
               (SELECT state FROM provider_probes WHERE probe_id=?1),
               (SELECT wait_reason FROM provider_probes WHERE probe_id=?1),
               (SELECT a.state FROM provider_probe_contexts c
                 JOIN actions a ON a.action_id=c.action_id WHERE c.probe_id=?1),
               (SELECT COALESCE(SUM(reserved_micros),0) FROM budget_accounts WHERE account_id=?2),
               (SELECT COALESCE(SUM(spent_micros),0) FROM budget_accounts WHERE account_id=?2)",
            [PROBE.to_string(), GLOBAL.to_string()],
            |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                ))
            },
        )?;
        let mut statement = db.prepare(
            "SELECT b.state,b.reserved_micros,b.settled_micros FROM budget_reservations b
             JOIN provider_probe_contexts c ON c.action_id=b.action_id WHERE c.probe_id=?1",
        )?;
        let budgets = statement
            .query_map([PROBE.to_string()], |row| {
                Ok((row.get(0)?, row.get(1)?, row.get(2)?))
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(Observation {
            probe,
            wait_reason,
            action,
            capacity: list(
                "SELECT r.state FROM capacity_reservations r
                 JOIN execution_reservation_owners o ON o.reservation_id=r.reservation_id
                 WHERE o.provider_probe_id=?1",
            )?,
            leases: list(
                "SELECT state FROM resource_leases WHERE owner_type='provider_probe' AND owner_id=?1",
            )?,
            budgets,
            dispatches: db.query_row(
                "SELECT COUNT(*) FROM action_dispatches d
                 JOIN provider_probe_contexts c ON c.action_id=d.action_id WHERE c.probe_id=?1",
                [PROBE.to_string()],
                |row| row.get(0),
            )?,
            reserved,
            spent,
        })
    }

    /// Preuve de placement engagée pour la sonde, lue dans son objet publié.
    fn placement_evidence(&self) -> TestResult<Value> {
        let relative: String = self.db()?.query_row(
            "SELECT o.relative_path FROM evidence e JOIN object_records o ON o.object_hash=e.object_hash
             JOIN provider_probe_contexts c ON c.action_id=e.action_id
             WHERE c.probe_id=?1 AND e.producer_id=?2
               AND e.snapshot_ref LIKE 'provider-generation-placement:v1:%'",
            [PROBE.to_string(), OBSERVER.to_owned()],
            |row| row.get(0),
        )?;
        Ok(serde_json::from_slice(&std::fs::read(
            self.data.path().join("artifacts").join(relative),
        )?)?)
    }

    fn requests(&self) -> TestResult<usize> {
        Ok(self
            .seen
            .lock()
            .map_err(|_| "journal du serveur de fixture indisponible")?
            .len())
    }
}

/// Référence secrète de fixture liée au profil et compte `USD` global ; aucune valeur secrète.
/// À exécuter hors du runtime asynchrone : la fermeture du writer du Store y bloque.
fn seed(root: &std::path::Path, secret: SecretRef) -> TestResult {
    seed_profiles(
        root,
        &[(PROFILE, "remote-probe-credential", secret, 0xf012_3004)],
    )
}

fn seed_profiles(root: &std::path::Path, entries: &[(Uuid, &str, SecretRef, u128)]) -> TestResult {
    seed_profiles_with_budget(root, entries, true)
}

fn seed_profiles_with_budget(
    root: &std::path::Path,
    entries: &[(Uuid, &str, SecretRef, u128)],
    with_global_budget: bool,
) -> TestResult {
    use unleash_store::{
        AggregateKind, BudgetScopeType, CallerAuthority, CallerRole, CommandMutation,
        CommitCommandRequest, SecretReferenceInput, StoreConfig, UnleashStore,
    };
    let store = UnleashStore::open(StoreConfig::new(root))?;
    let actor = ActorId::new(format!("uid:{}", unleash_platform::effective_uid()))?;
    store.register_principal(actor.as_str(), "user", actor.as_str())?;
    if with_global_budget {
        store.upsert_budget_account(
            GLOBAL,
            BudgetScopeType::Global,
            "global",
            "USD",
            MicrosAmount::new(1_000_000),
        )?;
    }
    for (profile_id, secret_ref_id, secret, cmd_num) in entries {
        store.commit_command(CommitCommandRequest {
            actor_id: actor.clone(),
            envelope: CommandEnvelope {
                protocol_version: ProtocolVersion,
                request_id: RequestId::from_u128(*cmd_num),
                command_id: CommandId::from_u128(*cmd_num),
                authority_generation: store.active_authority_generation()?,
                actor_ref: Some(actor.to_string()),
                project_id: None,
                aggregate_id: Uuid::from_u128(*cmd_num),
                expected_revision: Revision::INITIAL,
                command_type: "SetSecretReference".to_owned(),
                payload: serde_json::Map::new(),
            },
            target_aggregate: AggregateKind::SecretReference,
            operation_id: None,
            receipt_state: ReceiptState::Completed,
            result_ref: None,
            retention_days_override: None,
            fence_assertion: None,
            mutation: CommandMutation::SetSecretReference {
                input: SecretReferenceInput {
                    secret_ref_id: (*secret_ref_id).to_owned(),
                    secret_ref: secret.clone(),
                    namespace: "provider".to_owned(),
                    purpose: "api_key".to_owned(),
                    secret_kind: "bearer_token".to_owned(),
                    target_kind: "provider_profile".to_owned(),
                    target_id: profile_id.to_string(),
                    scope_kind: "user".to_owned(),
                    scope_id: "default".to_owned(),
                    backend_kind: "os_keychain".to_owned(),
                },
                caller: CallerAuthority {
                    actor_id: actor.clone(),
                    role: CallerRole::HumanOperator,
                },
            },
            events: vec![],
            capacity_reservations: vec![],
            budget_reservations: vec![],
        })?;
    }
    store.shutdown()?;
    Ok(())
}

fn envelope(
    client: &UnleashClient,
    id: u128,
    kind: &str,
    aggregate: Uuid,
    payload: Value,
) -> CommandEnvelope {
    let Value::Object(payload) = payload else {
        panic!("payload objet attendu");
    };
    CommandEnvelope {
        protocol_version: ProtocolVersion,
        request_id: RequestId::from_u128(id),
        command_id: CommandId::from_u128(id),
        authority_generation: client.hello().authority_generation,
        actor_ref: None,
        project_id: None,
        aggregate_id: aggregate,
        expected_revision: Revision::INITIAL,
        command_type: kind.to_owned(),
        payload,
    }
}

async fn configure(bench: &Bench, client: &mut UnleashClient) -> TestResult<CommandReceipt> {
    let payload = json!({
        "provider_kind":"openai","dialect":{"kind":"openai_responses","version":1},
        "endpoint":format!("https://localhost:{}/v1", bench.port),
        "model":"synthetic-remote-probe","locality":"approved_remote","server_management":"user_managed",
        "auth":{"kind":"secret_ref","secret_ref":SECRET_REF},
        "limits":{"max_inflight":1,"connect_timeout_ms":2_000,"queue_timeout_ms":1_000,
                  "load_timeout_ms":180_000,"first_token_timeout_ms":60_000,"generation_timeout_ms":60_000},
        "declared_capabilities":["text"],
        "pricing":{"kind":"user_declared","entry":{"currency":"USD","input_micros_per_million":1000,
                  "cached_input_micros_per_million":null,"cache_write_micros_per_million":null,
                  "output_micros_per_million":2000,"observed_at_ms":0,
                  "valid_until_ms":now_ms()? + 3_600_000,"source_url":null},"stale_policy":"block"}
    });
    Ok(client
        .send_command(&envelope(
            client,
            0xf012_3010,
            "SetProviderProfile",
            PROFILE,
            payload,
        ))
        .await?)
}

async fn issue(
    bench: &Bench,
    client: &mut UnleashClient,
    configured: &CommandReceipt,
) -> TestResult<CommandReceipt> {
    let principal: String = bench.db()?.query_row(
        "SELECT p.principal_id FROM principals p JOIN command_receipts c ON c.actor_id=p.actor_id
         WHERE c.receipt_id=?1 AND p.state='active'",
        [configured.receipt_id.to_string()],
        |row| row.get(0),
    )?;
    let mut request = envelope(
        client,
        0xf012_3011,
        "SetPolicy",
        client.hello().authority_generation.as_uuid(),
        json!({"scope_kind":"global","scope_id":"global","isolation_mode":"standard",
               "policy_version":"remote-probe-witness","reason":"fixture de sonde distante approuvée"}),
    );
    request.payload.insert(
        "provider_probe_mandate".into(),
        json!({"kind":"issue","principal_id":principal,"profile_id":PROFILE,"profile_version":1,
               "phase":"generation_probe","locality":"approved_remote","capability_set":["text"],
               "limits":limits(),"expires_at_ms":now_ms()? + 60_000}),
    );
    Ok(client.send_command(&request).await?)
}

fn probe_request(client: &UnleashClient, grant: &CommandReceipt) -> CommandEnvelope {
    envelope(
        client,
        PROBE.as_u128(),
        "TestProviderProfile",
        PROBE,
        json!({"profile_id":PROFILE,"profile_version":1,"phase":"generation_probe",
               "capability_set":["text"],"limits":limits(),"locality":"approved_remote",
               "mandate_ref":grant.receipt_id}),
    )
}

/// La place et la réservation de budget sont tenues pendant l'échange, après un seul dispatch.
fn held() -> Observation {
    Observation {
        probe: Some("admitted".to_owned()),
        wait_reason: None,
        action: Some("dispatching".to_owned()),
        capacity: vec!["held".to_owned()],
        leases: vec!["held".to_owned()],
        budgets: vec![("held".to_owned(), WORST_CASE_RESERVED_MICROS, None)],
        dispatches: 1,
        reserved: WORST_CASE_RESERVED_MICROS,
        spent: 0,
    }
}

/// Issue terminale : la place est rendue, le coût d'usage est réglé, le manifeste n'a bougé.
fn finished() -> Observation {
    Observation {
        probe: Some("ended".to_owned()),
        wait_reason: None,
        action: Some("observed_success".to_owned()),
        capacity: vec!["released".to_owned()],
        leases: vec!["released".to_owned()],
        budgets: vec![(
            "settled".to_owned(),
            WORST_CASE_RESERVED_MICROS,
            Some(EXPECTED_COST_MICROS),
        )],
        dispatches: 1,
        reserved: 0,
        spent: EXPECTED_COST_MICROS,
    }
}

async fn hold_until_request(bench: &Bench) -> TestResult<Vec<u8>> {
    if tokio::time::timeout(Duration::from_secs(10), bench.arrived.notified())
        .await
        .is_err()
    {
        return Err(format!(
            "aucune requête reçue : la sonde distante n'a jamais été dispatchée ; état observé : {:?}",
            bench.observation()?
        )
        .into());
    }
    let requests = bench
        .seen
        .lock()
        .map_err(|_| "journal du serveur de fixture indisponible")?;
    Ok(requests.first().cloned().ok_or("requête attendue")?)
}

async fn settle(bench: &Bench) -> TestResult<Observation> {
    let settled = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let observation = bench.observation()?;
            if observation.probe.as_deref() == Some("ended") {
                return Ok(observation);
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await;
    match settled {
        Ok(observation) => observation,
        Err(_) => Err(format!(
            "la sonde n'a pas atteint d'état terminal ; état observé : {:?}",
            bench.observation()
        )
        .into()),
    }
}

fn assert_request(bytes: &[u8], port: u16) -> TestResult {
    let text = String::from_utf8_lossy(bytes).to_ascii_lowercase();
    assert!(
        text.starts_with("post /v1/responses http/1.1\r\n"),
        "route inattendue : {text}"
    );
    assert!(text.contains(&format!("host: localhost:{port}")));
    assert!(text.contains(&format!("authorization: bearer {TOKEN}")));
    let body = canonicalize_to_vec(&remote_probe_body(
        RemoteProbeDialect::OpenaiResponses,
        "synthetic-remote-probe",
        PROMPT,
        32,
    ))?;
    assert!(
        bytes.ends_with(&body),
        "le corps envoyé n'est pas le corps natif figé"
    );
    Ok(())
}

fn assert_placement_evidence(bench: &Bench) -> TestResult {
    let evidence = bench.placement_evidence()?;
    let origin = format!("https://localhost:{}", bench.port);
    let destination = format!("{origin}/v1");
    let route = format!("{origin}/v1/responses");
    for (pointer, expected) in [
        ("/method", json!("approved_remote_endpoint")),
        ("/destination", json!(destination)),
        ("/host", json!("localhost")),
        ("/port", json!(bench.port)),
        ("/route", json!(route)),
        ("/dialect", json!("openai_responses")),
        ("/state", json!("verified")),
        ("/transport/tls", json!("https_required")),
        ("/transport/proxy", json!("none")),
        ("/transport/redirects", json!("none")),
    ] {
        assert_eq!(evidence.pointer(pointer), Some(&expected), "{pointer}");
    }
    assert!(
        evidence
            .pointer("/limits")
            .and_then(Value::as_array)
            .is_some_and(|limits| !limits.is_empty())
    );
    Ok(())
}

// T-F012-006/015 / AC-F012-006 / AC-F012-015 / REQ-MODEL-006 REQ-MODEL-015 : bout en bout par IPC.
#[tokio::test]
async fn t_f012_006_remote_probe_is_placed_admitted_dispatched_observed_then_replayed() -> TestResult
{
    let mut bench = Bench::open().await?;
    let mut client = bench.start().await?;
    let configured = configure(&bench, &mut client).await?;
    let grant = issue(&bench, &mut client, &configured).await?;
    let request = probe_request(&client, &grant);
    let accepted = client.send_command(&request).await?;
    assert_eq!(accepted.state, ReceiptState::Accepted);
    assert_eq!(accepted.result_ref, Some(format!("provider-probe:{PROBE}")));
    // Le contexte n'atteint le fournisseur qu'après réservation de la place et du budget.
    let sent = hold_until_request(&bench).await?;
    assert_request(&sent, bench.port)?;
    assert_eq!(bench.observation()?, held());
    assert_placement_evidence(&bench)?;
    bench.release.notify_one();
    let done = settle(&bench).await?;
    assert_eq!(done, finished());
    // F012-R04 : vérifier que l'événement ActionObserved persisté porte bien terminal_kind + reported_model.
    let observed_event_json: String = bench.db()?.query_row(
        "SELECT e.payload_json FROM events e
         JOIN provider_probe_contexts c ON c.action_id = e.aggregate_id
         WHERE c.probe_id = ?1 AND e.event_type = 'ActionObserved'
         ORDER BY e.sequence DESC LIMIT 1",
        [PROBE.to_string()],
        |row| row.get(0),
    )?;
    let observed_event: Value = serde_json::from_str(&observed_event_json)?;
    assert_eq!(
        observed_event.get("terminal_kind").and_then(Value::as_str),
        Some("complete")
    );
    assert!(
        observed_event
            .get("reported_model")
            .and_then(Value::as_str)
            .is_some_and(|m| !m.is_empty()),
        "reported_model attendu dans ActionObserved : {observed_event}"
    );
    // Redémarrage, puis rejeu de la même commande : même reçu, aucun second effet.
    bench.stop().await?;
    let mut client = bench.start().await?;
    let mut replay = probe_request(&client, &grant);
    replay.request_id = RequestId::from_u128(0xf012_3012);
    let answer = client.send_command(&replay).await?;
    assert_eq!(answer.receipt_id, accepted.receipt_id);
    assert_eq!(answer.state, ReceiptState::Accepted);
    assert_eq!(bench.observation()?, done);
    assert_eq!(bench.requests()?, 1);
    bench.stop().await?;
    bench.server.abort();
    Ok(())
}

// F012-R01 IPC : une enveloppe de 50 µUSD ne borne pas une sonde de 32 tokens à 2_000_000 µUSD/M
// (borne 64 µUSD) : le daemon la refuse avant admission, réservation ou requête HTTP.
#[tokio::test]
async fn t_f012_r01_remote_probe_ipc_refuses_envelope_below_worst_case_cost_before_dispatch()
-> TestResult {
    let mut bench = Bench::open().await?;
    let mut client = bench.start().await?;
    let profile_payload = json!({
        "provider_kind":"openai","dialect":{"kind":"openai_responses","version":1},
        "endpoint":format!("https://localhost:{}/v1", bench.port),
        "model":"synthetic-remote-probe","locality":"approved_remote","server_management":"user_managed",
        "auth":{"kind":"secret_ref","secret_ref":SECRET_REF},
        "limits":{"max_inflight":1,"connect_timeout_ms":2_000,"queue_timeout_ms":1_000,
                  "load_timeout_ms":180_000,"first_token_timeout_ms":60_000,"generation_timeout_ms":60_000},
        "declared_capabilities":["text"],
        "pricing":{"kind":"user_declared","entry":{"currency":"USD","input_micros_per_million":0,
                  "cached_input_micros_per_million":null,"cache_write_micros_per_million":null,
                  "output_micros_per_million":2_000_000,"observed_at_ms":0,
                  "valid_until_ms":now_ms()? + 3_600_000,"source_url":null},"stale_policy":"block"}
    });
    let configured = client
        .send_command(&envelope(
            &client,
            0xf012_3020,
            "SetProviderProfile",
            PROFILE,
            profile_payload,
        ))
        .await?;
    let principal: String = bench.db()?.query_row(
        "SELECT p.principal_id FROM principals p JOIN command_receipts c ON c.actor_id=p.actor_id
         WHERE c.receipt_id=?1 AND p.state='active'",
        [configured.receipt_id.to_string()],
        |row| row.get(0),
    )?;
    let insufficient_limits = json!({"timeout_ms": 5_000, "max_calls": 1, "max_output_tokens": 32,
           "max_cost_usd_micros": 50});
    let mut policy_req = envelope(
        &client,
        0xf012_3021,
        "SetPolicy",
        client.hello().authority_generation.as_uuid(),
        json!({"scope_kind":"global","scope_id":"global","isolation_mode":"standard",
               "policy_version":"remote-probe-witness","reason":"enveloppe sous la borne"}),
    );
    policy_req.payload.insert(
        "provider_probe_mandate".into(),
        json!({"kind":"issue","principal_id":principal,"profile_id":PROFILE,"profile_version":1,
               "phase":"generation_probe","locality":"approved_remote","capability_set":["text"],
               "limits":insufficient_limits,"expires_at_ms":now_ms()? + 60_000}),
    );
    let grant = client.send_command(&policy_req).await?;
    let probe_cmd = envelope(
        &client,
        0xf012_3022,
        "TestProviderProfile",
        PROBE,
        json!({"profile_id":PROFILE,"profile_version":1,"phase":"generation_probe",
               "capability_set":["text"],"limits":insufficient_limits,"locality":"approved_remote",
               "mandate_ref":grant.receipt_id}),
    );
    let err = client.send_command(&probe_cmd).await.unwrap_err();
    assert!(
        matches!(
            &err,
            ClientError::Remote(remote)
                if remote.code == ErrorCode::BudgetExceeded
                    && remote.reason_code == Some(ReasonCode::BudgetExhausted)
        ),
        "{err:?}"
    );
    let observed = bench.observation()?;
    assert!(observed.probe.is_none());
    assert!(observed.budgets.is_empty());
    assert!(observed.capacity.is_empty());
    assert_eq!(observed.dispatches, 0);
    assert_eq!(observed.reserved, 0);
    assert_eq!(bench.requests()?, 0);
    bench.stop().await?;
    bench.server.abort();
    Ok(())
}

async fn settle_action_state(bench: &Bench, expected_state: &str) -> TestResult<Observation> {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        let obs = bench.observation()?;
        if obs.action.as_deref() == Some(expected_state) {
            return Ok(obs);
        }
        if tokio::time::Instant::now() >= deadline {
            return Err(
                format!("état d'action attendu '{expected_state}' non atteint : {obs:?}").into(),
            );
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

// F012-R02 live daemon IPC : HTTP 401 -> ObservedFailure + libération budget/place ;
// HTTP 429 (`Retry-After: 301`, > 300 s) -> ObservedFailure (`provider_rate_limited`) +
// libération budget/place (le nom historique du test est conservé pour la traçabilité
// des preuves `EV-F003-009` / `EV-F012-007` / `EV-F012-012` / `EV-F012-017`).
#[tokio::test]
async fn t_f012_r02_live_daemon_remote_probe_401_refusal_and_429_rate_limited_unknown() -> TestResult
{
    // Cas 1 : refus HTTP 401 définitif -> ObservedFailure + libération budget & place.
    {
        let body_401 = r#"{"error":{"message":"invalid api key"}}"#;
        let raw_401 = format!(
            "HTTP/1.1 401 Unauthorized\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body_401}",
            body_401.len()
        );
        let mut bench = Bench::open_with_raw_response(raw_401).await?;
        let mut client = bench.start().await?;
        let configured = configure(&bench, &mut client).await?;
        let grant = issue(&bench, &mut client, &configured).await?;
        let accepted = client.send_command(&probe_request(&client, &grant)).await?;
        assert_eq!(accepted.state, ReceiptState::Accepted);
        let _ = hold_until_request(&bench).await?;
        bench.release.notify_one();
        let obs = settle_action_state(&bench, "observed_failure").await?;
        assert_eq!(obs.reserved, 0, "401 doit libérer la réservation budget");
        assert_eq!(obs.spent, 0, "401 ne doit facturer aucun coût");
        assert_eq!(obs.capacity, vec!["released".to_owned()]);
        assert_eq!(obs.leases, vec!["released".to_owned()]);
        let phase_payload: String = bench.db()?.query_row(
            "SELECT r.phase_json FROM broker_phase_records r
             JOIN provider_probe_contexts c ON c.action_id = r.action_id
             WHERE c.probe_id = ?1 AND r.phase_key LIKE 'observation:%'
             ORDER BY r.event_sequence DESC LIMIT 1",
            [PROBE.to_string()],
            |row| row.get(0),
        )?;
        assert!(
            phase_payload.contains("provider_authentication_refused"),
            "motif 401 attendu dans broker_phase_records : {phase_payload}"
        );
        bench.stop().await?;
        bench.server.abort();
    }

    // Cas 2 : HTTP 429 (`Retry-After: 301`, > 300 s) -> ObservedFailure (`provider_rate_limited`) + libération.
    {
        let body_429 = r#"{"error":{"message":"rate limit exceeded"}}"#;
        let raw_429 = format!(
            "HTTP/1.1 429 Too Many Requests\r\nRetry-After: 301\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body_429}",
            body_429.len()
        );
        let mut bench = Bench::open_with_raw_response(raw_429).await?;
        let mut client = bench.start().await?;
        let configured = configure(&bench, &mut client).await?;
        let grant = issue(&bench, &mut client, &configured).await?;
        let accepted = client.send_command(&probe_request(&client, &grant)).await?;
        assert_eq!(accepted.state, ReceiptState::Accepted);
        let _ = hold_until_request(&bench).await?;
        bench.release.notify_one();
        let obs = settle_action_state(&bench, "observed_failure").await?;
        assert_eq!(obs.reserved, 0, "429 terminal doit libérer le budget");
        assert_eq!(obs.spent, 0);
        let phase_payload: String = bench.db()?.query_row(
            "SELECT r.phase_json FROM broker_phase_records r
             JOIN provider_probe_contexts c ON c.action_id = r.action_id
             WHERE c.probe_id = ?1 AND r.phase_key LIKE 'observation:%'
             ORDER BY r.event_sequence DESC LIMIT 1",
            [PROBE.to_string()],
            |row| row.get(0),
        )?;
        assert!(
            phase_payload.contains("provider_rate_limited"),
            "motif 429 attendu dans broker_phase_records : {phase_payload}"
        );
        bench.stop().await?;
        bench.server.abort();
    }

    Ok(())
}

const SECRET_REF_B: &str = "unleash://test/f012/remote-probe-token-b";

struct SequenceServerSpec {
    tls: Arc<ServerConfig>,
    arrived: Arc<Notify>,
    seen: Arc<Mutex<Vec<Vec<u8>>>>,
    hold_first: Option<Arc<Notify>>,
    responses: Vec<String>,
}

async fn serve_sequence_tls(listener: TcpListener, spec: SequenceServerSpec) {
    let idx = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    while let Ok((socket, _)) = listener.accept().await {
        let acceptor = TlsAcceptor::from(Arc::clone(&spec.tls));
        let arrived = Arc::clone(&spec.arrived);
        let seen = Arc::clone(&spec.seen);
        let idx = Arc::clone(&idx);
        let hold = spec.hold_first.clone();
        let responses = spec.responses.clone();
        tokio::spawn(async move {
            let Ok(Ok(mut stream)) =
                tokio::time::timeout(Duration::from_secs(10), acceptor.accept(socket)).await
            else {
                return;
            };
            let Some(req) = read_request(&mut stream).await else {
                return;
            };
            let pos = idx.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            if let Ok(mut guard) = seen.lock() {
                guard.push(req);
            }
            arrived.notify_one();
            if pos == 0
                && let Some(hold) = hold
            {
                let _ = tokio::time::timeout(Duration::from_secs(10), hold.notified()).await;
            }
            let raw = responses
                .get(pos)
                .or_else(|| responses.last())
                .cloned()
                .unwrap_or_default();
            let _ = stream.write_all(raw.as_bytes()).await;
            let _ = stream.shutdown().await;
        });
    }
}

async fn open_sequence_bench(
    responses: Vec<String>,
    profile_b: Uuid,
    secret_ref_b: &str,
) -> TestResult<(Bench, Arc<Notify>)> {
    let (ca_der, tls) = tls_fixture()?;
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let port = listener.local_addr()?.port();
    let arrived = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let seen = Arc::new(Mutex::new(Vec::new()));
    let hold_first = Arc::new(Notify::new());
    let server = tokio::spawn(serve_sequence_tls(
        listener,
        SequenceServerSpec {
            tls,
            arrived: Arc::clone(&arrived),
            seen: Arc::clone(&seen),
            hold_first: Some(Arc::clone(&hold_first)),
            responses,
        },
    ));
    let rendezvous = local_test_dir("a01-202-rdv")?;
    std::fs::set_permissions(rendezvous.path(), std::fs::Permissions::from_mode(0o700))?;
    let data = local_test_dir("a01-202-data")?;
    let secret = SecretRef::new(SECRET_REF)?;
    let secret_b = SecretRef::new(secret_ref_b)?;
    let keyring = Arc::new(unleash_platform::keyring::LocalSecureKeyring::new());
    keyring
        .store(&secret, SecretString::from(TOKEN.to_owned()))
        .map_err(|error| format!("coffre de fixture indisponible : {error:?}"))?;
    keyring
        .store(&secret_b, SecretString::from(TOKEN.to_owned()))
        .map_err(|error| format!("coffre B de fixture indisponible : {error:?}"))?;
    let root = data.path().to_path_buf();
    tokio::task::spawn_blocking(move || {
        seed_profiles(
            &root,
            &[
                (PROFILE, "remote-probe-credential", secret, 0xf012_3004),
                (
                    profile_b,
                    "remote-probe-credential-b",
                    secret_b,
                    0xf012_3104,
                ),
            ],
        )
    })
    .await??;
    Ok((
        Bench {
            rendezvous,
            data,
            port,
            ca_der,
            keyring,
            arrived,
            release,
            seen,
            server,
            handle: None,
        },
        hold_first,
    ))
}

async fn launch_secondary_profile(
    bench: &Bench,
    client: &mut UnleashClient,
    profile_b: Uuid,
    probe_b: Uuid,
    secret_ref_b: &str,
) -> TestResult<CommandReceipt> {
    let conf_b = client
        .send_command(&envelope(
            client,
            0xf012_3110,
            "SetProviderProfile",
            profile_b,
            json!({
                "provider_kind":"openai","dialect":{"kind":"openai_responses","version":1},
                "endpoint":format!("https://localhost:{}/v1", bench.port),
                "model":"synthetic-remote-probe","locality":"approved_remote","server_management":"user_managed",
                "auth":{"kind":"secret_ref","secret_ref":secret_ref_b},
                "limits":{"max_inflight":1,"connect_timeout_ms":2_000,"queue_timeout_ms":5_000,
                          "load_timeout_ms":180_000,"first_token_timeout_ms":60_000,"generation_timeout_ms":60_000},
                "declared_capabilities":["text"],
                "pricing":{"kind":"user_declared","entry":{"currency":"USD","input_micros_per_million":1000,
                          "cached_input_micros_per_million":null,"cache_write_micros_per_million":null,
                          "output_micros_per_million":2000,"observed_at_ms":0,
                          "valid_until_ms":now_ms()? + 3_600_000,"source_url":null},"stale_policy":"block"}
            }),
        ))
        .await?;
    let principal_b: String = bench.db()?.query_row(
        "SELECT p.principal_id FROM principals p JOIN command_receipts c ON c.actor_id=p.actor_id WHERE c.receipt_id=?1",
        [conf_b.receipt_id.to_string()],
        |r| r.get(0),
    )?;
    let mut grant_b_cmd = envelope(
        client,
        0xf012_3111,
        "SetPolicy",
        client.hello().authority_generation.as_uuid(),
        json!({"scope_kind":"global","scope_id":"global","isolation_mode":"standard",
               "policy_version":"remote-probe-b","reason":"profil B"}),
    );
    grant_b_cmd.expected_revision = Revision::new(1);
    grant_b_cmd.payload.insert(
        "provider_probe_mandate".into(),
        json!({"kind":"issue","principal_id":principal_b,"profile_id":profile_b,"profile_version":1,
               "phase":"generation_probe","locality":"approved_remote","capability_set":["text"],
               "limits":limits(),"expires_at_ms":now_ms()? + 60_000}),
    );
    let grant_b = client.send_command(&grant_b_cmd).await?;
    Ok(client
        .send_command(&envelope(
            client,
            probe_b.as_u128(),
            "TestProviderProfile",
            probe_b,
            json!({"profile_id":profile_b,"profile_version":1,"phase":"generation_probe",
                   "capability_set":["text"],"limits":limits(),
                   "locality":"approved_remote","mandate_ref":grant_b.receipt_id}),
        ))
        .await?)
}

async fn wait_probe_observed_success(bench: &Bench, probe_id: Uuid) -> TestResult {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
    loop {
        let state: Option<String> = bench
            .db()?
            .query_row(
                "SELECT a.state FROM provider_probe_contexts c JOIN actions a ON a.action_id=c.action_id WHERE c.probe_id=?1",
                [probe_id.to_string()],
                |r| r.get(0),
            )
            .ok();
        if state.as_deref() == Some("observed_success") {
            return Ok(());
        }
        if tokio::time::Instant::now() >= deadline {
            return Err(format!("sonde {probe_id} bloquée : state={state:?}").into());
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

fn ok_sse_http_response() -> String {
    format!(
        "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{RESPONSE}",
        RESPONSE.len()
    )
}

#[tokio::test]
async fn t_a01_202_remote_probe_429_retry_exhaustion_reconcile_a() -> TestResult {
    let profile_b = Uuid::from_u128(0xf012_3101);
    let ok_resp = ok_sse_http_response();
    let r429 = "HTTP/1.1 429 Too Many Requests\r\nRetry-After: 0\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_owned();

    // Cas A : 429 (Retry-After: 0) suivi de 200 -> 2 requêtes + observed_success.
    let (mut bench, hold) =
        open_sequence_bench(vec![r429.clone(), ok_resp.clone()], profile_b, SECRET_REF_B).await?;
    let mut client = bench.start().await?;
    let configured = configure(&bench, &mut client).await?;
    let grant = issue(&bench, &mut client, &configured).await?;
    let accepted = client.send_command(&probe_request(&client, &grant)).await?;
    assert_eq!(accepted.state, ReceiptState::Accepted);
    tokio::time::timeout(Duration::from_secs(5), bench.arrived.notified()).await?;
    hold.notify_one();
    let obs = settle_action_state(&bench, "observed_success").await?;
    assert_eq!(bench.requests()?, 2);
    assert_eq!(obs.spent, EXPECTED_COST_MICROS);
    assert_eq!(obs.reserved, 0);
    assert_eq!(obs.capacity, vec!["released".to_owned()]);
    assert_eq!(obs.leases, vec!["released".to_owned()]);
    bench.stop().await?;
    bench.server.abort();

    // Cas B : 3 x 429 sur profil A -> ObservedFailure (`provider_rate_limited`), libération totale,
    // puis profil B en attente sur le même hôte (max_inflight=1) aboutit à `observed_success`.
    let (mut bench, hold) = open_sequence_bench(
        vec![r429.clone(), r429.clone(), r429, ok_resp],
        profile_b,
        SECRET_REF_B,
    )
    .await?;
    let mut client = bench.start().await?;
    let conf_a = configure(&bench, &mut client).await?;
    let grant_a = issue(&bench, &mut client, &conf_a).await?;
    let probe_b = Uuid::from_u128(0xf012_3102);

    let acc_a = client
        .send_command(&probe_request(&client, &grant_a))
        .await?;
    assert_eq!(acc_a.state, ReceiptState::Accepted);
    tokio::time::timeout(Duration::from_secs(5), bench.arrived.notified()).await?;

    let acc_b =
        launch_secondary_profile(&bench, &mut client, profile_b, probe_b, SECRET_REF_B).await?;
    assert_eq!(acc_b.state, ReceiptState::Accepted);

    hold.notify_one();
    let obs_a = settle_action_state(&bench, "observed_failure").await?;
    assert_eq!(obs_a.probe.as_deref(), Some("ended"));
    assert_eq!(obs_a.capacity, vec!["released".to_owned()]);
    assert_eq!(obs_a.leases, vec!["released".to_owned()]);
    assert_eq!(
        obs_a.budgets,
        vec![("released".to_owned(), WORST_CASE_RESERVED_MICROS, None)]
    );

    wait_probe_observed_success(&bench, probe_b).await?;
    assert_eq!(bench.requests()?, 4);
    bench.stop().await?;
    bench.server.abort();
    Ok(())
}

#[tokio::test]
async fn t_a01_202_remote_probe_503_reconcile_releases_and_unblocks_b() -> TestResult {
    let profile_b = Uuid::from_u128(0xf012_3101);
    let ok_resp = ok_sse_http_response();
    let r503 = "HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
        .to_owned();

    // Cas C : 503 sur A -> `outcome_unknown` (ressources tenues) ; B reste en attente ;
    // `ReconcileAction(confirmed_failure_no_effect)` libère place, bail et budget et débloque B.
    let (mut bench, hold) =
        open_sequence_bench(vec![r503, ok_resp], profile_b, SECRET_REF_B).await?;
    let mut client = bench.start().await?;
    let conf_a = configure(&bench, &mut client).await?;
    let grant_a = issue(&bench, &mut client, &conf_a).await?;
    let probe_b = Uuid::from_u128(0xf012_3103);

    let _ = client
        .send_command(&probe_request(&client, &grant_a))
        .await?;
    tokio::time::timeout(Duration::from_secs(5), bench.arrived.notified()).await?;
    hold.notify_one();
    let obs_503 = settle_action_state(&bench, "outcome_unknown").await?;
    assert_eq!(obs_503.reserved, WORST_CASE_RESERVED_MICROS);

    let acc_b =
        launch_secondary_profile(&bench, &mut client, profile_b, probe_b, SECRET_REF_B).await?;
    assert_eq!(acc_b.state, ReceiptState::Accepted);

    let (action_a_id, rev_a): (String, i64) = bench.db()?.query_row(
        "SELECT a.action_id, a.revision FROM provider_probe_contexts c JOIN actions a ON a.action_id=c.action_id WHERE c.probe_id=?1",
        [PROBE.to_string()],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    let action_a_uuid: Uuid = action_a_id.parse()?;
    let mut reconcile = envelope(
        &client,
        0xf012_3199,
        "ReconcileAction",
        action_a_uuid,
        json!({
            "action_id": action_a_uuid,
            "outcome": "confirmed_failure_no_effect",
            "reason": "opérateur confirme 503 sans effet"
        }),
    );
    reconcile.expected_revision = Revision::new(u64::try_from(rev_a)?);
    let rec_receipt = client.send_command(&reconcile).await?;
    assert_eq!(rec_receipt.state, ReceiptState::Completed);

    let obs_after = settle_action_state(&bench, "observed_failure").await?;
    assert_eq!(obs_after.probe.as_deref(), Some("ended"));
    assert_eq!(obs_after.capacity, vec!["released".to_owned()]);
    assert_eq!(obs_after.leases, vec!["released".to_owned()]);
    assert_eq!(obs_after.reserved, 0);
    assert_eq!(
        obs_after.budgets,
        vec![("released".to_owned(), WORST_CASE_RESERVED_MICROS, None)]
    );
    wait_probe_observed_success(&bench, probe_b).await?;
    assert_eq!(bench.requests()?, 2);
    bench.stop().await?;
    bench.server.abort();
    Ok(())
}

async fn open_no_budget_bench() -> TestResult<Bench> {
    let ok_resp = ok_sse_http_response();
    let (ca_der, tls) = tls_fixture()?;
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let port = listener.local_addr()?.port();
    let arrived = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let seen = Arc::new(Mutex::new(Vec::new()));
    let server = tokio::spawn(serve_sequence_tls(
        listener,
        SequenceServerSpec {
            tls,
            arrived: Arc::clone(&arrived),
            seen: Arc::clone(&seen),
            hold_first: None,
            responses: vec![ok_resp],
        },
    ));
    let rendezvous = local_test_dir("a01-204-rdv")?;
    std::fs::set_permissions(rendezvous.path(), std::fs::Permissions::from_mode(0o700))?;
    let data = local_test_dir("a01-204-data")?;
    let secret = SecretRef::new(SECRET_REF)?;
    let keyring = Arc::new(unleash_platform::keyring::LocalSecureKeyring::new());
    keyring
        .store(&secret, SecretString::from(TOKEN.to_owned()))
        .map_err(|error| format!("coffre de fixture indisponible : {error:?}"))?;
    let root = data.path().to_path_buf();
    tokio::task::spawn_blocking(move || {
        seed_profiles_with_budget(
            &root,
            &[(PROFILE, "remote-probe-credential", secret, 0xf012_3004)],
            false,
        )
    })
    .await??;

    Ok(Bench {
        rendezvous,
        data,
        port,
        ca_der,
        keyring,
        arrived,
        release,
        seen,
        server,
        handle: None,
    })
}

async fn expect_budget_exceeded_probe(
    client: &mut UnleashClient,
    probe_id: Uuid,
    mandate_ref: unleash_domain::ReceiptId,
) -> TestResult {
    let Err(err) = client
        .send_command(&envelope(
            client,
            probe_id.as_u128(),
            "TestProviderProfile",
            probe_id,
            json!({"profile_id":PROFILE,"profile_version":1,"phase":"generation_probe",
                   "capability_set":["text"],"limits":limits(),
                   "locality":"approved_remote","mandate_ref":mandate_ref}),
        ))
        .await
    else {
        return Err("sonde sans compte/budget épuisé doit échouer explicitement".into());
    };
    match err {
        ClientError::Remote(ref ipc) => {
            assert_eq!(ipc.code, ErrorCode::BudgetExceeded);
            assert_eq!(ipc.reason_code, Some(ReasonCode::BudgetExhausted));
            Ok(())
        }
        other => Err(format!("BudgetExceeded attendu, reçu {other:?}").into()),
    }
}

async fn upsert_global_usd_budget_via_ipc(
    client: &mut UnleashClient,
    cmd_seed: u128,
    expected_revision: u64,
    limit_micros: u64,
) -> TestResult {
    let mut cmd = envelope(
        client,
        cmd_seed,
        "SetSettings",
        client.hello().authority_generation.as_uuid(),
        json!({
            "scope_kind": "user",
            "scope_id": "default",
            "patch": {
                "budget_account": {
                    "scope_type": "global",
                    "scope_id": "global",
                    "currency": "USD",
                    "limit_micros": limit_micros
                }
            }
        }),
    );
    cmd.expected_revision = Revision::new(expected_revision);
    let receipt = client.send_command(&cmd).await?;
    assert_eq!(receipt.state, ReceiptState::Accepted);
    Ok(())
}

// A01-204 : sans compte budgétaire ou lorsque le budget global est épuisé, `TestProviderProfile`
// refuse explicitement avec `BudgetExceeded`/`BUDGET_EXHAUSTED` (jamais un état `queued` muet) ;
// `SetSettings` crée et ajuste le compte USD global sans amorçage par l'API store.
#[tokio::test]
async fn t_a01_204_set_settings_budget_account_and_missing_or_exhausted_budget_refusal()
-> TestResult {
    let mut bench = open_no_budget_bench().await?;
    let mut client = bench.start().await?;
    let configured = configure(&bench, &mut client).await?;
    let grant = issue(&bench, &mut client, &configured).await?;

    // 1. Aucun compte budgétaire en base -> refus explicite `BudgetExceeded`/`BUDGET_EXHAUSTED`.
    expect_budget_exceeded_probe(&mut client, Uuid::from_u128(0xf012_4001), grant.receipt_id)
        .await?;
    assert_eq!(bench.requests()?, 0);

    // 2. Création du compte global USD (limit=1 micro-USD) via IPC `SetSettings`.
    upsert_global_usd_budget_via_ipc(&mut client, 0xf012_4010, 0, 1).await?;

    // 3. Sonde #1 aboutit sans appel direct à `upsert_budget_account` et dépense 1 micro-USD.
    let probe_ok_1 = Uuid::from_u128(0xf012_4002);
    let acc_1 = client
        .send_command(&envelope(
            &client,
            probe_ok_1.as_u128(),
            "TestProviderProfile",
            probe_ok_1,
            json!({"profile_id":PROFILE,"profile_version":1,"phase":"generation_probe",
                   "capability_set":["text"],"limits":limits(),
                   "locality":"approved_remote","mandate_ref":grant.receipt_id}),
        ))
        .await?;
    assert_eq!(acc_1.state, ReceiptState::Accepted);
    wait_probe_observed_success(&bench, probe_ok_1).await?;

    // 4. Budget global épuisé (spent=1, limit=1) -> refus explicite `BudgetExceeded`/`BUDGET_EXHAUSTED`.
    expect_budget_exceeded_probe(&mut client, Uuid::from_u128(0xf012_4003), grant.receipt_id)
        .await?;
    assert_eq!(bench.requests()?, 1);

    // 5. Révision de la limite globale via `SetSettings` (expected_revision=1, limit=10) -> sonde #2 réussit.
    upsert_global_usd_budget_via_ipc(&mut client, 0xf012_4011, 1, 10).await?;

    let probe_ok_2 = Uuid::from_u128(0xf012_4004);
    let acc_2 = client
        .send_command(&envelope(
            &client,
            probe_ok_2.as_u128(),
            "TestProviderProfile",
            probe_ok_2,
            json!({"profile_id":PROFILE,"profile_version":1,"phase":"generation_probe",
                   "capability_set":["text"],"limits":limits(),
                   "locality":"approved_remote","mandate_ref":grant.receipt_id}),
        ))
        .await?;
    assert_eq!(acc_2.state, ReceiptState::Accepted);
    wait_probe_observed_success(&bench, probe_ok_2).await?;
    assert_eq!(bench.requests()?, 2);

    bench.stop().await?;
    bench.server.abort();
    Ok(())
}
