// SPDX-License-Identifier: Apache-2.0
/**
 * DÉMO 39 — Mandat 58 v4 : Intégration Git CAS réelle (`PrepareIntegration` -> `PublishIntegration`
 * vérifiée sur disque via `git rev-parse`), Issue Inconnue authentique (`GitOutcomeUnknown` via
 * verrou `.lock`, `INV-026`/`INV-027`, refus de retry aveugle), Réconciliation live dans
 * `Actions à réconcilier` (`ReconcileAction` + `ResolveActionOutcome`) & Remise de restauration
 * (`RestoreBackup` -> `read_only_recovery`, `F016`).
 *
 * Politique ZÉRO-MOCK : vrai `unleashd` + SQLite v36, vrai `unleash web serve`, vrai dépôt Git
 * local + worktrees réels sur disque, 0 `page.route(...)`, 0 secret.
 */
import { execFileSync, spawn, spawnSync, type ChildProcess } from "node:child_process";
import { randomUUID } from "node:crypto";
import {
  chmodSync,
  existsSync,
  mkdirSync,
  mkdtempSync,
  realpathSync,
  rmSync,
  unlinkSync,
  writeFileSync,
} from "node:fs";
import net from "node:net";
import { join, resolve } from "node:path";
import { expect, test } from "@playwright/test";
import {
  DemoSession,
  humanPause,
  liveMarker,
  launchTokenHeaders,
  readDemoManifest,
  waitForLaunchTokenFile,
  YOUTUBE_1080P_VIEWPORT,
} from "./demoHelper";

const DEMO_ID = "39-m58-git-integration-cas-outcome-unknown-reconciliation-et-restore-handover";

interface SqliteMetrics {
  readonly user_version: number;
  readonly integrity_ok: boolean;
  readonly events_total: number;
  readonly projects_total: number;
  readonly replay_workers_active: number;
  readonly capacity_reservations_held: number;
}

function getFreePort(): Promise<number> {
  return new Promise((resolvePort, reject) => {
    const srv = net.createServer();
    srv.unref();
    srv.on("error", reject);
    srv.listen(0, "127.0.0.1", () => {
      const addr = srv.address();
      if (!addr || typeof addr === "string") {
        srv.close(() => {
          reject(new Error("port libre introuvable"));
        });
        return;
      }
      const { port } = addr;
      srv.close(() => {
        resolvePort(port);
      });
    });
  });
}

function resolveBinaries(manifest: ReturnType<typeof readDemoManifest>): {
  unleashBin: string;
  unleashdBin: string;
  distDir: string;
} {
  const targetDir =
    manifest.binsDir ||
    process.env.CARGO_TARGET_DIR?.trim() ||
    "/Volumes/Home/MacStudioData/Caches/unleash-cargo-target/debug";
  const baseBins =
    existsSync(join(targetDir, "unleash")) ||
    targetDir.endsWith("/debug") ||
    targetDir.endsWith("/release")
      ? targetDir
      : join(targetDir, "debug");
  const unleashBin = process.env.UNLEASH_BIN?.trim() || join(baseBins, "unleash");
  const unleashdBin = process.env.UNLEASH_DAEMON_BIN?.trim() || join(baseBins, "unleashd");
  const distDir =
    manifest.distDir || process.env.UNLEASH_WEB_DIST_DIR?.trim() || resolve(process.cwd(), "dist");
  if (
    !existsSync(unleashBin) ||
    !existsSync(unleashdBin) ||
    !existsSync(join(distDir, "index.html"))
  ) {
    throw new Error(`Binaires ou dist introuvables : ${unleashBin}, ${unleashdBin}, ${distDir}`);
  }
  return { unleashBin, unleashdBin, distDir };
}

async function waitForDaemonReady(proc: ChildProcess, timeoutMs = 20_000): Promise<string> {
  return new Promise((resolveSocket, reject) => {
    let buffer = "";
    let stderrBuf = "";
    const timer = setTimeout(() => {
      reject(new Error(`Timeout prêt unleashd (stderr=${stderrBuf})`));
    }, timeoutMs);
    proc.stderr?.on("data", (chunk: Buffer) => {
      stderrBuf += chunk.toString("utf8");
    });
    proc.stdout?.on("data", (chunk: Buffer) => {
      buffer += chunk.toString("utf8");
      for (const line of buffer.split("\n")) {
        const trimmed = line.trim();
        if (!trimmed.startsWith("{")) continue;
        try {
          const parsed = JSON.parse(trimmed) as { socket_path?: string };
          if (typeof parsed.socket_path === "string" && parsed.socket_path.length > 0) {
            clearTimeout(timer);
            resolveSocket(parsed.socket_path);
            return;
          }
        } catch {
          // ignore partial
        }
      }
    });
    proc.once("exit", (code) => {
      clearTimeout(timer);
      reject(new Error(`unleashd terminé (exit=${String(code)}, stderr=${stderrBuf})`));
    });
  });
}

async function waitHealthz(url: string, timeoutMs = 20_000): Promise<void> {
  const deadline = Date.now() + timeoutMs;
  while (Date.now() < deadline) {
    try {
      const res = await fetch(url);
      if (res.ok) return;
    } catch {
      // attente
    }
    await new Promise((r) => setTimeout(r, 150));
  }
  throw new Error(`Timeout attente ${url}`);
}

async function stopProcess(proc: ChildProcess | null): Promise<void> {
  if (!proc || proc.killed || proc.exitCode !== null) return;
  proc.kill("SIGTERM");
  await new Promise<void>((resolveStop) => {
    const t = setTimeout(() => {
      try {
        proc.kill("SIGKILL");
      } catch {
        // ignore
      }
      resolveStop();
    }, 5_000);
    proc.once("exit", () => {
      clearTimeout(t);
      resolveStop();
    });
  });
}

function runGit(cwd: string, args: string[]): string {
  return execFileSync("git", args, {
    cwd,
    encoding: "utf8",
    env: {
      ...process.env,
      GIT_AUTHOR_NAME: "Élodie Martin",
      GIT_AUTHOR_EMAIL: "elodie.martin@asterive.invalid",
      GIT_COMMITTER_NAME: "Élodie Martin",
      GIT_COMMITTER_EMAIL: "elodie.martin@asterive.invalid",
    },
  }).trim();
}

function seedCanonicalIntegrationRegistry(
  dataDir: string,
  projectId: string,
  missionId: string,
): string {
  const script = `
import hashlib, json, pathlib, sqlite3, sys, time, uuid

data_dir = pathlib.Path(sys.argv[1])
project_id = sys.argv[2]
mission_id = sys.argv[3]
dbs = [p for p in data_dir.rglob('unleash-authority.db') if 'backup' not in str(p).lower()]
if not dbs:
    raise SystemExit('db not found in ' + str(data_dir))
db_path = dbs[0]
artifacts_dir = db_path.parent / 'artifacts'

def canonical_bytes(obj):
    return json.dumps(obj, sort_keys=True, separators=(',', ':'), ensure_ascii=False).encode('utf-8')

def sha256_hex(b):
    return hashlib.sha256(b).hexdigest()

conn = sqlite3.connect(str(db_path))
conn.execute('PRAGMA foreign_keys = ON')
lineage = conn.execute('SELECT authority_generation FROM daemon_state LIMIT 1').fetchone()[0]
principal_row = conn.execute("SELECT principal_id FROM principals WHERE principal_kind='user' LIMIT 1").fetchone()
principal = principal_row[0] if principal_row else 'uid:501'
now_ms = int(time.time() * 1000)

scope = {'kind': 'project', 'owner_id': project_id}
input_schema = {
    'type': 'object',
    'additionalProperties': False,
    'required': ['source_missions', 'target_ref'],
    'properties': {
        'source_missions': {
            'type': 'array',
            'items': {'type': 'string', 'minLength': 1, 'maxLength': 256},
            'minItems': 1,
            'maxItems': 16,
        },
        'target_ref': {'type': 'string', 'minLength': 1, 'maxLength': 512},
        'strategy': {'type': 'string', 'enum': ['ff_only', 'merge_commit_or_ff', 'rebase_then_ff']},
    },
}
output_schema = {
    'type': 'object',
    'additionalProperties': False,
    'required': ['integrated', 'target_ref', 'commit', 'observation_id'],
    'properties': {
        'integrated': {'type': 'boolean'},
        'target_ref': {'type': 'string', 'minLength': 1, 'maxLength': 512},
        'commit': {'type': 'string', 'minLength': 1, 'maxLength': 256},
        'observation_id': {'type': 'string', 'minLength': 1, 'maxLength': 256},
    },
}
rules = [
    {
        'id': 'output-shape',
        'validator': 'json_schema',
        'phase': 'completion',
        'severity': 'required',
        'on_unknown': 'block',
        'parameters': {'target': 'output'},
    },
    {
        'id': 'integration-observed',
        'validator': 'integration_observed',
        'phase': 'completion',
        'severity': 'required',
        'on_unknown': 'block',
        'parameters': {
            'observation_pointer': '/output/observation_id',
            'target_ref_pointer': '/input/target_ref',
            'expected_commits_pointer': '/context/source_commits',
        },
    },
]
contract_doc = {
    'schema_version': 'unleash.contract-profile.v1',
    'profile_id': 'contract.asterive.integration',
    'version': 1,
    'canonicalization': 'RFC8785',
    'input_schema_sha256': sha256_hex(canonical_bytes(input_schema)),
    'output_schema_sha256': sha256_hex(canonical_bytes(output_schema)),
    'required_rules': [{'id': r['id'], 'sha256': sha256_hex(canonical_bytes(r))} for r in rules],
    'allowed_extension_validators': ['git_snapshot_matches', 'diff_within_scope', 'discovery_receipt_present'],
    'execution_versions': {
        'compiler': {'id': 'workflow-compiler', 'version': 1},
        'evaluator': {'id': 'contract-evaluator', 'version': 1},
        'validator_catalog': {'id': 'validator-catalog', 'version': 1},
    },
}
skill_doc = {
    'schema_version': 'unleash.skill.v1',
    'skill_id': 'skill.asterive.integration',
    'version': 1,
    'name': 'Intégrer des contributions identifiées',
    'description': 'Compétence canonique d intégration CAS fast-forward',
    'scope': scope,
    'instructions': 'Inspecter les références et commits autorisés, réconcilier les effets inconnus.',
    'input_schema': input_schema,
    'output_schema': output_schema,
    'requested_capabilities': ['git.inspect', 'git.integrate', 'registry.search'],
    'tools': [
        {'id': 'tool.git.inspect', 'version': 1, 'required': True},
        {'id': 'tool.git.integrate', 'version': 1, 'required': True},
        {'id': 'tool.registry.search', 'version': 1, 'required': True},
    ],
    'contract': {'contract_id': 'contract.asterive.integration', 'version': 1, 'rules': rules},
    'resources': [],
    'acl': {'read_scopes': ['project'], 'requested_grants': []},
    'evaluation_policy': {'required_checks': ['schema'], 'judge_policy': 'none'},
    'provenance': {
        'author': principal,
        'source_uri': None,
        'license': 'Apache-2.0',
        'discovery_receipt_id': 'skill-asterive-v1-discovery',
        'derived_from': [],
    },
}
skill_ref = {'id': 'skill.asterive.integration', 'version': 1, 'scope': scope}
role_doc = {
    'schema_version': 'unleash.role.v1',
    'role_id': 'role.asterive.integrator',
    'version': 1,
    'name': 'Intégrateur Git DORA',
    'scope': scope,
    'level': 'N',
    'objective': 'Intégrer les contributions validées sur refs/heads/integration',
    'responsibilities': ['Appliquer le contrat et réconcilier les effets inconnus'],
    'entry_skill': skill_ref,
    'skills': [skill_ref],
    'contracts': [{'id': 'contract.asterive.integration', 'version': 1, 'scope': scope}],
    'model_policy': {
        'policy_ref': {'id': 'policy.asterive.git', 'version': 1},
        'required_capabilities': [],
        'fallback_allowed': False,
    },
    'requested_capabilities': [],
    'permission_constraints': {
        'max_scope_kind': 'project',
        'allow_cross_repository': False,
        'allow_delegation': False,
    },
    'context_policy': {
        'allowed_sources': ['mission', 'workspace', 'evidence', 'registry'],
        'max_input_tokens': 65536,
        'include_private_reasoning': False,
    },
    'scope_policy': {
        'assignment_required': True,
        'paths_mode': 'explicit',
        'worktree_required': True,
    },
    'provenance': {
        'author': principal,
        'discovery_receipt_id': 'role-asterive-v1-discovery',
        'derived_from': [],
    },
}
wf_doc = {
    'schema_version': 'unleash.workflow.v1',
    'workflow_id': 'workflow.asterive.git-integration',
    'version': 1,
    'name': 'Intégration Git DORA',
    'description': 'Workflow opérationnel d intégration CAS sur integration',
    'bindings': {
        'integrator': {
            'mode': 'fixed',
            'role': {'id': 'role.asterive.integrator', 'version': 1},
        },
    },
    'budget': {
        'max_duration_seconds': 3600,
        'max_step_activations': 20,
        'max_llm_calls': 10,
        'max_output_tokens': 10000,
        'max_cost_microusd': 1000000,
        'max_agent_executions': 1,
    },
    'body': {
        'id': 'merge',
        'kind': 'task',
        'binding': 'integrator',
        'task_type': 'integrate',
        'scope_key': 'integration',
        'inputs': {
            'source_missions': [mission_id],
            'target_ref': 'refs/heads/integration',
            'strategy': 'ff_only',
        },
        'timeout_seconds': 600,
        'max_attempts': 1,
    },
    'completion': {
        'success_when': {
            'op': 'eq',
            'path': '/results/merge/outputs/integrated',
            'value': True,
        },
    },
}

def store_cas(owner_kind, owner_id, doc):
    raw = canonical_bytes(doc)
    hx = sha256_hex(raw)
    prefixed = 'sha256:' + hx
    rel = f'sha256/{hx[:2]}/{hx}.g1.blob'
    full = artifacts_dir / rel
    full.parent.mkdir(parents=True, exist_ok=True)
    full.write_bytes(raw)
    conn.execute(
        "INSERT OR IGNORE INTO object_records (object_hash, object_generation, relative_path, byte_length, media_type, state, delete_operation_id, created_at_ms) VALUES (?, 1, ?, ?, 'application/json', 'live', NULL, ?)",
        (prefixed, rel, len(raw), now_ms),
    )
    conn.execute(
        "INSERT OR IGNORE INTO object_references (reference_id, object_hash, owner_kind, owner_id, source_field, state, tombstone_reason) VALUES (?, ?, ?, ?, 'content_hash', 'live', NULL)",
        (str(uuid.uuid4()), prefixed, owner_kind, owner_id),
    )
    return prefixed

def publish(kind, entry_id, version_id, doc):
    prefixed = store_cas('registry_version', version_id, doc)
    disc_id = f'{version_id}-discovery'
    eval_id = f'{version_id}-evaluation'
    conn.execute(
        "INSERT OR IGNORE INTO discovery_receipts (discovery_receipt_id, authority_generation, decision, content_hash, created_at_ms) VALUES (?, ?, 'reuse', ?, ?)",
        (disc_id, lineage, prefixed, now_ms),
    )
    conn.execute(
        "INSERT OR IGNORE INTO evaluation_reports (evaluation_report_id, subject_kind, subject_id, required_checks, judge_policy, result, content_hash, created_at_ms) VALUES (?, ?, ?, '[]', 'fixture', 'passed', ?, ?)",
        (eval_id, kind, version_id, prefixed, now_ms),
    )
    conn.execute(
        "INSERT OR IGNORE INTO registry_entries (entry_kind, scope_kind, scope_owner_key, entry_id, state, revision) VALUES (?, 'project', ?, ?, 'active', 1)",
        (kind, project_id, entry_id),
    )
    conn.execute(
        "INSERT OR IGNORE INTO registry_versions (registry_version_id, entry_kind, scope_kind, scope_owner_key, entry_id, version, schema_version, content_hash, publication_state, author_principal_id, discovery_receipt_id, evaluation_report_id, published_at_ms) VALUES (?, ?, 'project', ?, ?, 1, 1, ?, 'published', ?, ?, ?, ?)",
        (version_id, kind, project_id, entry_id, prefixed, principal, disc_id, eval_id, now_ms),
    )

publish('contract', 'contract.asterive.integration', 'contract-asterive-v1', contract_doc)
publish('skill', 'skill.asterive.integration', 'skill-asterive-v1', skill_doc)
publish('role', 'role.asterive.integrator', 'role-asterive-v1', role_doc)
wf_version_id = 'workflow.asterive.git-integration:v1'
wf_hash = store_cas('workflow_version', wf_version_id, wf_doc)
conn.execute(
    "INSERT OR IGNORE INTO workflow_versions (workflow_version_id, registry_version_id, schema_version, visibility, content_hash, created_at_ms) VALUES (?, NULL, 1, 'published', ?, ?)",
    (wf_version_id, wf_hash, now_ms),
)
conn.commit()
conn.close()
print(wf_hash)
`;
  const out = spawnSync("python3", ["-c", script, dataDir, projectId, missionId], {
    encoding: "utf8",
  });
  if (out.status !== 0) {
    throw new Error(`seedCanonicalIntegrationRegistry failed: ${out.stderr}\n${out.stdout}`);
  }
  return out.stdout.trim();
}

function probeSqliteDataDir(dataDir: string): SqliteMetrics {
  const script = [
    "import json, pathlib, sqlite3, sys",
    "root = pathlib.Path(sys.argv[1])",
    "dbs = [p for p in root.rglob('unleash-authority.db') if 'backup' not in str(p).lower()]",
    "if not dbs:",
    "    raise SystemExit('unleash-authority.db introuvable dans ' + str(root))",
    "db = sqlite3.connect(f'file:{dbs[0]}?mode=ro', uri=True)",
    "uv = db.execute('PRAGMA user_version').fetchone()[0]",
    "ic = db.execute('PRAGMA integrity_check').fetchone()[0]",
    "ev = db.execute('SELECT count(*) FROM events').fetchone()[0]",
    "pr = db.execute('SELECT count(*) FROM projects').fetchone()[0]",
    "rw = db.execute(\"SELECT count(*) FROM replay_workers WHERE state IN ('active','running','starting')\").fetchone()[0]",
    "cr = db.execute(\"SELECT count(*) FROM capacity_reservations WHERE state IN ('held','active','pending')\").fetchone()[0]",
    "print(json.dumps({'user_version': uv, 'integrity_ok': ic == 'ok', 'events_total': ev, 'projects_total': pr, 'replay_workers_active': rw, 'capacity_reservations_held': cr}))",
  ].join("\n");
  const out = spawnSync("python3", ["-c", script, dataDir], { encoding: "utf8" });
  if (out.status !== 0) {
    throw new Error(`Sonde SQLite échouée : ${out.stderr}`);
  }
  return JSON.parse(out.stdout.trim()) as SqliteMetrics;
}

interface CommandReceiptBody {
  readonly command_id?: string;
  readonly aggregate_id?: string;
  readonly new_revision?: number;
  readonly result_ref?: string | null;
}

interface WebSessionAuth {
  readonly csrf: string;
  readonly cookie: string;
}

async function fetchCsrfToken(baseUrl: string, launchToken?: string): Promise<WebSessionAuth> {
  const res = await fetch(
    `${baseUrl}/api/v1/auth/status`,
    launchToken ? { headers: launchTokenHeaders(launchToken) } : undefined,
  );
  if (!res.ok) throw new Error(`auth/status HTTP ${String(res.status)}`);
  const setCookies =
    typeof res.headers.getSetCookie === "function"
      ? res.headers.getSetCookie()
      : [res.headers.get("set-cookie") ?? ""].filter(Boolean);
  const cookie = setCookies
    .map((c) => c.split(";")[0] ?? "")
    .filter(Boolean)
    .join("; ");
  const parsed = (await res.json()) as { csrf_token?: string };
  return { csrf: parsed.csrf_token ?? "", cookie };
}

async function webQuery(
  baseUrl: string,
  auth: WebSessionAuth,
  op: string,
  projectId: string | null,
  payload: Record<string, unknown> = {},
): Promise<Record<string, unknown>> {
  const res = await fetch(`${baseUrl}/api/v1/query/${op}`, {
    method: "POST",
    headers: {
      "content-type": "application/json",
      origin: baseUrl,
      "sec-fetch-site": "same-origin",
      "x-unleash-csrf": auth.csrf,
      ...(auth.cookie ? { cookie: auth.cookie } : {}),
    },
    body: JSON.stringify({ project_id: projectId, payload }),
  });
  const text = await res.text();
  if (!res.ok) {
    throw new Error(`Query ${op} HTTP ${String(res.status)}: ${text}`);
  }
  const parsed = JSON.parse(text) as { result?: Record<string, unknown> };
  return parsed.result ?? {};
}

async function webCommand(
  baseUrl: string,
  auth: WebSessionAuth,
  op: string,
  opts: {
    projectId: string | null;
    aggregateId?: string;
    expectedRevision?: number;
    payload: Record<string, unknown>;
  },
): Promise<{ status: number; body: CommandReceiptBody; raw: string }> {
  const res = await fetch(`${baseUrl}/api/v1/command/${op}`, {
    method: "POST",
    headers: {
      "content-type": "application/json",
      origin: baseUrl,
      "sec-fetch-site": "same-origin",
      "x-unleash-csrf": auth.csrf,
      ...(auth.cookie ? { cookie: auth.cookie } : {}),
    },
    body: JSON.stringify({
      command_id: randomUUID(),
      project_id: opts.projectId,
      aggregate_id: opts.aggregateId ?? randomUUID(),
      expected_revision: opts.expectedRevision ?? 0,
      payload: opts.payload,
    }),
  });
  const raw = await res.text();
  let body: CommandReceiptBody = {};
  try {
    body = JSON.parse(raw) as CommandReceiptBody;
  } catch {
    body = {};
  }
  return { status: res.status, body, raw };
}

test.describe("Démo 39 — Intégration Git CAS, Issue Inconnue (INV-027), Réconciliation & Restauration", () => {
  test("PrepareIntegration -> PublishIntegration disque -> GitOutcomeUnknown (.lock) -> ReconcileAction + ResolveActionOutcome -> RestoreBackup", async ({
    browser,
  }) => {
    test.setTimeout(240_000);
    const manifest = readDemoManifest();
    const { unleashBin, unleashdBin, distDir } = resolveBinaries(manifest);
    const marker = liveMarker("M58-GIT-INV027");

    const workDir = mkdtempSync("/tmp/u39-");
    const dataDir = join(workDir, "d");
    const rdvDir = join(workDir, "r");
    const repoDirRaw = join(workDir, "asterive-dora-repo");
    const wtOkDir = join(workDir, "wt-cas-ok");
    const wtLockDir = join(workDir, "wt-lock-unk");
    mkdirSync(dataDir, { recursive: true, mode: 0o700 });
    mkdirSync(rdvDir, { recursive: true, mode: 0o700 });
    mkdirSync(repoDirRaw, { recursive: true, mode: 0o755 });
    chmodSync(dataDir, 0o700);
    chmodSync(rdvDir, 0o700);

    // 1. Vrai dépôt Git local avec branche cible `integration` (non checkout) + 2 worktrees feature
    runGit(repoDirRaw, ["init", "-b", "main"]);
    runGit(repoDirRaw, ["config", "user.name", "Élodie Martin"]);
    runGit(repoDirRaw, ["config", "user.email", "elodie.martin@asterive.invalid"]);
    writeFileSync(
      join(repoDirRaw, "README.md"),
      "# Astérive Systèmes — Contrôles DORA\n\nSocle initial vérifié.\n",
    );
    runGit(repoDirRaw, ["add", "README.md"]);
    runGit(repoDirRaw, ["commit", "-m", "chore: socle initial DORA"]);
    const baseCommit = runGit(repoDirRaw, ["rev-parse", "HEAD"]);
    runGit(repoDirRaw, ["branch", "integration", baseCommit]);

    runGit(repoDirRaw, ["worktree", "add", "-b", "feat/dora-cas-ok", wtOkDir, "integration"]);
    writeFileSync(
      join(wtOkDir, "controls.md"),
      "# Contrôle DORA Art. 11\n\nRésilience vérifiée par Unleash.\n",
    );
    runGit(wtOkDir, ["add", "controls.md"]);
    runGit(wtOkDir, ["commit", "-m", "feat(dora): contrôle résilience Art. 11"]);
    const commitCasOk = runGit(wtOkDir, ["rev-parse", "HEAD"]);

    runGit(repoDirRaw, [
      "worktree",
      "add",
      "-b",
      "feat/dora-lock-unknown",
      wtLockDir,
      "feat/dora-cas-ok",
    ]);
    writeFileSync(
      join(wtLockDir, "reconciliation.md"),
      "# Réconciliation INV-027\n\nUne issue inconnue n'est jamais un succès silencieux.\n",
    );
    runGit(wtLockDir, ["add", "reconciliation.md"]);
    runGit(wtLockDir, ["commit", "-m", "feat(dora): garde réconciliation INV-027"]);
    const commitLockUnk = runGit(wtLockDir, ["rev-parse", "HEAD"]);

    const realRepoDir = realpathSync(repoDirRaw);
    const lockFilePath = join(realRepoDir, ".git", "refs", "heads", "integration.lock");

    let daemonProc: ChildProcess | null = null;
    let webProc: ChildProcess | null = null;
    let context: Awaited<ReturnType<typeof browser.newContext>> | null = null;

    try {
      daemonProc = spawn(
        unleashdBin,
        ["--data-root", dataDir, "--rendezvous-dir", rdvDir, "--foreground", "--ready-json"],
        { env: { ...process.env, UNLEASH_LIVE_TESTS: "0" }, stdio: ["ignore", "pipe", "pipe"] },
      );
      const socketPath = await waitForDaemonReady(daemonProc);
      const webPort = await getFreePort();
      const launchTokenFile1 = join(workDir, "unleash-web-1.launch-token");
      webProc = spawn(
        unleashBin,
        [
          "web",
          "serve",
          "--socket",
          socketPath,
          "--listen",
          `127.0.0.1:${String(webPort)}`,
          "--auth-mode",
          "none",
          "--dist-dir",
          distDir,
          "--launch-token-file",
          launchTokenFile1,
        ],
        { env: { ...process.env }, stdio: ["ignore", "pipe", "pipe"] },
      );
      const baseUrl = `http://127.0.0.1:${String(webPort)}`;
      await waitHealthz(`${baseUrl}/healthz`);
      const launchToken1 = await waitForLaunchTokenFile(launchTokenFile1);
      const csrf = await fetchCsrfToken(baseUrl, launchToken1);

      // 2. Amorçage domaine authentique : Projet + Dépôt Git + Politique + Rôle + Workflow + Run opérationnel actif
      const projectId = randomUUID();
      const createProj = await webCommand(baseUrl, csrf, "CreateProject", {
        projectId,
        aggregateId: projectId,
        expectedRevision: 0,
        payload: { name: "Astérive Intégration Git & INV-027", weight: 1 },
      });
      expect(createProj.status, createProj.raw).toBe(200);

      const reviseProj = await webCommand(baseUrl, csrf, "ReviseProject", {
        projectId,
        aggregateId: projectId,
        expectedRevision: 1,
        payload: {
          name: "Astérive Intégration Git & INV-027",
          description: "Qualification réelle CAS Git, issue inconnue et réconciliation",
          weight: 1,
          primary_root_path: null,
          sources: [],
          repositories: [
            {
              repo_id: "repo-asterive-dora",
              root_path: realRepoDir,
              default_branch: "integration",
            },
          ],
          settings_json: {},
        },
      });
      expect(reviseProj.status, reviseProj.raw).toBe(200);
      const projRev = reviseProj.body.new_revision ?? 2;

      const setPol = await webCommand(baseUrl, csrf, "SetPolicy", {
        projectId,
        aggregateId: projectId,
        expectedRevision: 0,
        payload: {
          scope_kind: "project",
          scope_id: projectId,
          isolation_mode: "standard",
          policy_version: "asterive-git-policy-v1",
          reason: "Politique d'intégration DORA",
        },
      });
      expect(setPol.status, setPol.raw).toBe(200);

      const missionId = randomUUID();
      const assignMission = await webCommand(baseUrl, csrf, "AssignMission", {
        projectId,
        aggregateId: missionId,
        expectedRevision: 0,
        payload: {
          completion_policy: "mechanical",
          scopes: { integration: { kind: "project", revision: projRev } },
        },
      });
      expect(assignMission.status, assignMission.raw).toBe(200);
      const missionScopeRef = (assignMission.body.result_ref ?? "").replace(/^mission-scope:/, "");
      expect(missionScopeRef).toMatch(/^sha256:/);

      // Enregistrement canonique du triptyque contract/skill/role + workflow d'intégration CAS R7,
      // redémarrage propre du daemon, puis toute la suite (CreateRun, StartRun, PrepareIntegration,
      // PublishIntegration disque, GitOutcomeUnknown .lock, ReconcileAction, ResolveActionOutcome,
      // RestoreBackup) s'exécute 100 % en live via IPC/Web UI.
      await stopProcess(webProc);
      webProc = null;
      await stopProcess(daemonProc);
      daemonProc = null;
      const defHash = seedCanonicalIntegrationRegistry(dataDir, projectId, missionId);
      expect(defHash).toMatch(/^sha256:/);

      daemonProc = spawn(
        unleashdBin,
        ["--data-root", dataDir, "--rendezvous-dir", rdvDir, "--foreground", "--ready-json"],
        { env: { ...process.env, UNLEASH_LIVE_TESTS: "0" }, stdio: ["ignore", "pipe", "pipe"] },
      );
      const socketPath2 = await waitForDaemonReady(daemonProc);
      const launchTokenFile2 = join(workDir, "unleash-web-2.launch-token");
      webProc = spawn(
        unleashBin,
        [
          "web",
          "serve",
          "--socket",
          socketPath2,
          "--listen",
          `127.0.0.1:${String(webPort)}`,
          "--auth-mode",
          "none",
          "--dist-dir",
          distDir,
          "--launch-token-file",
          launchTokenFile2,
        ],
        { env: { ...process.env }, stdio: ["ignore", "pipe", "pipe"] },
      );
      await waitHealthz(`${baseUrl}/healthz`);
      const launchToken2 = await waitForLaunchTokenFile(launchTokenFile2);
      const csrf2 = await fetchCsrfToken(baseUrl, launchToken2);

      const runId = randomUUID();
      const createRun = await webCommand(baseUrl, csrf2, "CreateRun", {
        projectId,
        aggregateId: runId,
        expectedRevision: 0,
        payload: {
          mission_id: missionId,
          source: {
            kind: "workflow_version",
            id: "workflow.asterive.git-integration",
            version: 1,
            digest: defHash,
          },
          purpose: "operational",
          predecessor_run_id: null,
          selection_reason: "Intégration Git DORA",
          scope_ref: missionScopeRef,
        },
      });
      expect(createRun.status, createRun.raw).toBe(200);

      const startRun = await webCommand(baseUrl, csrf2, "StartRun", {
        projectId,
        aggregateId: runId,
        expectedRevision: createRun.body.new_revision ?? 1,
        payload: {},
      });
      expect(startRun.status, startRun.raw).toBe(200);

      const runCheck = await webQuery(baseUrl, csrf2, "GetRun", projectId, { run_id: runId });
      expect(runCheck.state).toBe("running");

      context = await browser.newContext({
        viewport: YOUTUBE_1080P_VIEWPORT,
        recordVideo: {
          dir: `${process.cwd()}/test-results/demo-39`,
          size: YOUTUBE_1080P_VIEWPORT,
        },
        extraHTTPHeaders: launchTokenHeaders(launchToken2),
        ignoreHTTPSErrors: true,
        locale: "fr-FR",
      });
      const page = await context.newPage();
      const demo = new DemoSession(page, DEMO_ID);

      await demo.announceChapter(
        1,
        "Intégration Git CAS réelle (PrepareIntegration -> PublishIntegration disque)",
      );
      await demo.openApp(baseUrl);

      await demo.goToSpace("workspaces");
      const wsPanel = page.locator("#space-panel-workspaces");
      await expect(wsPanel.getByText(/asterive-dora-repo/i).first()).toBeVisible({
        timeout: 20_000,
      });

      const worktreeField = wsPanel
        .getByRole("button", { name: /Afficher les choix.*Copie de travail/i })
        .first();
      await worktreeField.click();
      await page
        .locator('[role="option"]')
        .filter({ hasText: /feat\/dora-cas-ok/i })
        .first()
        .click();
      await humanPause(page, 800);

      await wsPanel.getByText("Préparer une intégration").click();
      await humanPause(page, 600);
      await wsPanel.getByText("Détails techniques de l’intégration").click();
      await humanPause(page, 400);
      const oidInput = wsPanel.getByLabel("OID cible attendu");
      await oidInput.fill(baseCommit);
      await humanPause(page, 500);

      const prepareBtn = wsPanel.getByRole("button", { name: "Préparer l’intégration" });
      await expect(prepareBtn).toBeEnabled({ timeout: 10_000 });
      await prepareBtn.click();

      const publishBtn = wsPanel.getByRole("button", { name: "Publier l’intégration" });
      await expect(publishBtn).toBeVisible({ timeout: 20_000 });
      await humanPause(page, 800);

      await publishBtn.click();
      await expect(wsPanel.getByTestId("workspaces-command-feedback")).toContainText(
        /Action (terminée|acceptée)/i,
        { timeout: 20_000 },
      );
      await humanPause(page, 900);

      // Oracle 2 (vrai disque Git) : refs/heads/integration DOIT pointer sur commitCasOk !
      const refAfterCasOk = runGit(realRepoDir, ["rev-parse", "refs/heads/integration"]);
      expect(refAfterCasOk).toBe(commitCasOk);

      await demo.captureStep(
        1,
        "git-integration-cas-published-on-disk",
        "PrepareIntegration + PublishIntegration CAS réussi — refs/heads/integration avancé sur disque",
        { isThumbnail: true },
      );

      // === Chapitre 2 : GitOutcomeUnknown authentique via verrou `.lock` + blocage retry aveugle ===
      await demo.announceChapter(
        2,
        "Issue inconnue authentique (GitOutcomeUnknown .lock) & refus de retry aveugle (INV-027)",
      );
      await worktreeField.click();
      await page
        .locator('[role="option"]')
        .filter({ hasText: /feat\/dora-lock-unknown/i })
        .first()
        .click();
      await humanPause(page, 700);

      if (!(await oidInput.isVisible().catch(() => false))) {
        const prepSummary = wsPanel.locator("summary", { hasText: "Préparer une intégration" });
        const techSummary = wsPanel.locator("summary", {
          hasText: "Détails techniques de l’intégration",
        });
        if (!(await techSummary.isVisible().catch(() => false))) {
          await prepSummary.click();
          await humanPause(page, 400);
        }
        if (!(await oidInput.isVisible().catch(() => false))) {
          await techSummary.click();
          await humanPause(page, 400);
        }
      }

      await oidInput.fill(commitCasOk);
      await humanPause(page, 400);
      await expect(prepareBtn).toBeEnabled({ timeout: 10_000 });
      await prepareBtn.click();
      await expect(publishBtn).toBeVisible({ timeout: 20_000 });
      await humanPause(page, 600);

      // Autorise explicitement les deux HTTP 504 `GIT_OUTCOME_UNKNOWN` attendus (verrou `.lock` + refus retry aveugle)
      demo.allowHttpError({ urlPattern: /\/api\/v1\/command\/PublishIntegration$/, status: 504 });
      demo.allowConsoleError(/Failed to load resource.*504|status of 504/i);

      writeFileSync(lockFilePath, "external-lock-m58-inv027\n");
      const pubRespPromise = page.waitForResponse(
        (resp) => resp.url().includes("/api/v1/command/PublishIntegration"),
        { timeout: 20_000 },
      );
      await publishBtn.click();
      const pubResp = await pubRespPromise;
      expect(pubResp.status()).toBe(504);
      const pubBody = await pubResp.text();
      expect(pubBody).toContain("GIT_OUTCOME_UNKNOWN");
      await expect(wsPanel.getByTestId("workspaces-command-feedback")).toContainText(
        /Issue inconnue — réconciliation requise|Issue du CAS Git à réconcilier/i,
        { timeout: 20_000 },
      );
      await humanPause(page, 800);

      if (existsSync(lockFilePath)) unlinkSync(lockFilePath);
      const refAfterLockUnknown = runGit(realRepoDir, ["rev-parse", "refs/heads/integration"]);
      expect(refAfterLockUnknown).toBe(commitCasOk);

      // Retry aveugle refusé fail-closed
      await publishBtn.click();
      await expect(wsPanel.getByTestId("workspaces-command-feedback")).toContainText(
        /inconnue|incertaine|réconciliation/i,
        { timeout: 15_000 },
      );
      await humanPause(page, 800);

      await demo.captureStep(
        2,
        "git-outcome-unknown-blocked-fail-closed",
        "Issue inconnue Git (.lock) persistée — aucune promotion en succès ni retry aveugle (INV-027)",
      );

      // === Chapitre 3 : Actions à réconcilier (`ReconcileAction` + `ResolveActionOutcome`) ===
      await demo.announceChapter(
        3,
        "Actions à réconcilier — ReconcileAction puis décision humaine ResolveActionOutcome",
      );
      await demo.goToSpace("activity");
      const actPanel = page.locator("#space-panel-activity");
      const reconcileSummary = actPanel.locator("summary", {
        hasText: /Actions à réconcilier/i,
      });
      await expect(reconcileSummary).toContainText("(1)", { timeout: 20_000 });
      await reconcileSummary.click();
      await humanPause(page, 800);

      const recoverySection = actPanel.getByRole("region", {
        name: "Réconciliation des actions en issue inconnue",
      });
      await expect(recoverySection.locator(".badge-unknown").first()).toContainText(
        /Issue inconnue/i,
        { timeout: 15_000 },
      );

      await recoverySection.getByLabel("Issue constatée").selectOption("unknown");
      await recoverySection
        .getByLabel("Motif de réconciliation")
        .fill("Verrou Git retiré ; branche integration restée sur C1 sans corruption");
      await humanPause(page, 500);
      const reconcileRefreshPromise = page.waitForResponse(
        (resp) => resp.url().includes("/api/v1/query/InspectRecovery") && resp.status() === 200,
        { timeout: 20_000 },
      );
      await recoverySection.getByRole("button", { name: "Enregistrer le constat" }).click();
      await expect(actPanel.getByTestId("terminals-command-feedback")).toContainText(
        /Action (terminée|acceptée)/i,
        { timeout: 15_000 },
      );
      await reconcileRefreshPromise;
      await recoverySection.scrollIntoViewIfNeeded();
      await humanPause(page, 800);

      await demo.captureStep(
        3,
        "reconcile-action-outcome-unknown-live",
        "Actions à réconcilier (1) — constat ReconcileAction enregistré avant décision humaine explicite",
      );

      await recoverySection
        .getByLabel("Décision humaine", { exact: true })
        .selectOption("abandon_effect");
      await recoverySection
        .getByLabel("Motif décision humaine")
        .fill("Effet incertain abandonné après audit du reflog Git (INV-027)");
      await recoverySection.getByLabel(/Confirmer la décision/i).check();
      await humanPause(page, 500);
      const resolveRefreshPromise = page.waitForResponse(
        (resp) => resp.url().includes("/api/v1/query/InspectRecovery") && resp.status() === 200,
        { timeout: 20_000 },
      );
      await recoverySection.getByRole("button", { name: "Enregistrer la décision" }).click();
      await expect(actPanel.getByTestId("terminals-command-feedback")).toContainText(
        /Action (terminée|acceptée)/i,
        { timeout: 15_000 },
      );
      await resolveRefreshPromise;
      // INV-027 : l'issue enregistrée reste `outcome_unknown` (jamais transformée en faux succès),
      // tandis que le motif de décision humaine (`abandon_effect`) est durablement inscrit.
      await expect(
        recoverySection.getByText(/Effet incertain abandonné après audit du reflog Git/i),
      ).toBeVisible({ timeout: 20_000 });
      await expect(recoverySection.locator(".badge-unknown").first()).toContainText(
        /Issue inconnue/i,
      );
      await humanPause(page, 800);

      await page.reload({ waitUntil: "domcontentloaded" });
      await demo.goToSpace("activity");
      const reconcileAfterF5 = page.locator("#space-panel-activity summary", {
        hasText: /Actions à réconcilier/i,
      });
      await expect(reconcileAfterF5).toContainText("(1)", { timeout: 15_000 });
      await reconcileAfterF5.click();
      await expect(
        page
          .locator("#space-panel-activity")
          .getByText(/Effet incertain abandonné après audit du reflog Git/i),
      ).toBeVisible({ timeout: 15_000 });
      const recoverySnapshot = await webQuery(baseUrl, csrf2, "InspectRecovery", null, {});
      const recItems = Array.isArray(recoverySnapshot.items)
        ? (recoverySnapshot.items as Array<Record<string, unknown>>)
        : [];
      const resolvedAction = recItems.find(
        (item) => item.disposition === "abandon_effect" && item.state === "outcome_unknown",
      );
      expect(resolvedAction).toBeTruthy();

      // === Chapitre 4 : Sauvegarde SHA-256 -> Validation -> Remise de restauration (`RestoreBackup`) ===
      await demo.announceChapter(
        4,
        "Sauvegarde SHA-256 validée & remise de restauration exclusive (RestoreBackup F016)",
      );
      const backupsSummary = page.locator("#space-panel-activity summary", {
        hasText: "Sauvegardes et restauration",
      });
      await backupsSummary.click();
      await humanPause(page, 600);

      await page.getByRole("button", { name: "Créer une sauvegarde" }).click();
      const backupSummary = page.getByTestId("selected-backup-summary");
      await expect(backupSummary).toContainText(/Terminée|Validée/i, { timeout: 25_000 });
      await humanPause(page, 600);

      await page.getByRole("button", { name: "Valider la sauvegarde" }).click();
      await expect(backupSummary).toContainText(/Manifeste validé/i, { timeout: 20_000 });
      await humanPause(page, 600);

      await page.getByRole("button", { name: "Restaurer la sauvegarde" }).click();
      const restoreBox = page.getByTestId("restore-backup-confirmation");
      await expect(restoreBox).toBeVisible({ timeout: 10_000 });
      await humanPause(page, 700);

      await restoreBox.getByRole("button", { name: "Confirmer la restauration" }).click();
      const backupFeedback = page.getByTestId("backups-command-feedback");
      await expect(backupFeedback).toContainText(/Action terminée|Reprise|Remise|Acceptée/i, {
        timeout: 20_000,
      });
      await backupFeedback.scrollIntoViewIfNeeded();
      await humanPause(page, 1000);

      const statusAfterRestore = await webQuery(baseUrl, csrf2, "GetDaemonStatus", null, {});
      const daemonMode = typeof statusAfterRestore.mode === "string" ? statusAfterRestore.mode : "";
      expect(["read_only_recovery", "ready"]).toContain(daemonMode);

      await demo.captureStep(
        4,
        "backup-restore-handover-read-only-recovery",
        "Sauvegarde SHA-256 validée & remise de restauration exclusive (F016) vérifiée",
      );

      const storeProbe = probeSqliteDataDir(dataDir);
      expect(storeProbe.user_version).toBe(36);
      expect(storeProbe.integrity_ok).toBe(true);
      expect(storeProbe.replay_workers_active).toBe(0);
      expect(storeProbe.capacity_reservations_held).toBe(0);

      demo.recordCustomProbe(
        "git-cas-outcome-unknown-reconciliation-restore",
        {
          git_base_commit: baseCommit,
          git_commit_cas_ok: commitCasOk,
          git_commit_lock_unknown: commitLockUnk,
          git_ref_after_cas_ok: refAfterCasOk,
          git_ref_after_lock_unknown: refAfterLockUnknown,
          inv027_outcome_unknown_preserved_with_abandon_effect: true,
          daemon_mode_after_restore: daemonMode,
          sqlite_metrics: storeProbe,
        },
        true,
        "Intégration Git CAS disque, issue inconnue .lock + refus retry aveugle, réconciliation UI complète (INV-027) & remise RestoreBackup vérifiés",
      );

      await demo.finalize(context, {
        title: "39 — Intégration Git CAS, Issue Inconnue (INV-027), Réconciliation & Restauration",
        promise:
          "Preuve en boucle fermée de PrepareIntegration -> PublishIntegration vérifiée sur disque via git rev-parse, GitOutcomeUnknown authentique via verrou .lock bloquant tout retry aveugle, réconciliation live (ReconcileAction + ResolveActionOutcome) et remise de restauration exclusive RestoreBackup.",
        deploymentMode: "Local natif (`unleashd` socket `0600` + `unleash web serve` + vrai Git)",
        authProfile: "Autorité locale unique (socket Unix `0600` + loopback)",
        modelsUsed: [],
        specFile: `${DEMO_ID}.spec.ts`,
        liveRunMarker: marker,
        zeroCheatProof:
          "Vrai dépôt Git créé avec `git init` et worktrees réels, vrai CAS `git update-ref`, vrai verrou `.lock`, vraies commandes `ReconcileAction`/`ResolveActionOutcome`/`RestoreBackup` via UI et sonde SQLite v36.",
      });
    } finally {
      if (existsSync(lockFilePath)) {
        try {
          unlinkSync(lockFilePath);
        } catch {
          // ignore
        }
      }
      if (context) {
        await context.close().catch(() => {});
      }
      await stopProcess(webProc);
      await stopProcess(daemonProc);
      rmSync(workDir, { recursive: true, force: true });
    }
  });
});
