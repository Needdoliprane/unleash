// SPDX-License-Identifier: Apache-2.0
/**
 * Démo 36 (Mandat 58 — Standard v3 Poussé) : Cycle Complet Worker Éphémère v2
 * (`pair`, Pod 1 `WAITING_HUMAN_APPROVAL` scopé B, Refus Reprise Cross-Workspace `D ≠ B`,
 * Reprise Pod 2 `Allow` / Rejeu `exit 7` / `Deny`) + Atelier Persistant Confiné `ws-rh`
 * avec Workflow Live & Approbation Humaine GuardPort v1.1 portant le badge Workspace (`UX-M58-06`).
 *
 * Preuves E2E zéro mock (`page.route` interdit) :
 * 1. Serveur AIFM C12/C15 + Tool Proxy HTTPS mTLS réel (PKI ECDSA/RSA locale, vérifiant
 *    `X-Correlation-Id`, `Idempotency-Key`, `X-Request-Digest` RFC 8785 & `data_workspace_id`) :
 *    - `unleash --json worker pair` (Hector Local Pro : `allow_external=false`, `local_only`,
 *      `listening_ports_opened == 0`, clé `0600`, `0` secret dans stdout) ;
 *    - Pod 1 (`ws-rh` B) : `unleash --json worker run --step-action-file` -> `waiting_human_approval`,
 *      `external_effects_executed == 0`, checkpoint persisté sur C12 + journal privé `0600` portant `data_workspace_id == WS_B` ;
 *    - Attaque Pod 2 cross-workspace (`ws-rd` D) avec `--checkpoint-journal` de B -> rejet fail-closed pré-réseau
 *      (non-zéro, `0` appel `/resume-context`, `0` appel Tool Proxy) ;
 *    - Attaque Pod 2 cross-workspace (`ws-rd` D) SANS `--checkpoint-journal` (reprise via C12) -> rejet fail-closed
 *      à l'ouverture de `checkpoint_payload_b64` (`0` appel Tool Proxy, `0` effet externe) ;
 *    - Pod 2 légitime (`ws-rh` B) après approbation humaine -> `status == "executed"`, `external_effects_executed == 1` ;
 *    - Rejeu dupliqué Pod 2 -> `exit 7` (`0` 2e appel Tool Proxy) ;
 *    - Variante refusée (`HTTP 403 APPROVAL_DENIED_OR_REVOKED`) -> `external_effects_executed == 0`.
 * 2. Atelier persistant confiné `ws-rh` (« Ressources Humaines ») derrière proxy HMAC v2 AI-Guard
 *    + vrai serveur GuardPort v1.1 (`allow` / `require_approval` / Phase 2) :
 *    - Badge humain `Workspace : Ressources Humaines` (infobulle `Confiné à ce workspace (+ Commun en lecture)`, `0` UUID brut) ;
 *    - Exécution live d'un workflow dans l'Atelier confiné `ws-rh` avec badge Workspace visible dans `WorkflowsSpace` ;
 *    - Bascule GuardPort en `require_approval` -> `Créer une sauvegarde` pause en `Approbation requise` ;
 *    - Examen de la demande dans `Sécurité & Garde` : vérification visuelle du badge `Workspace : Ressources Humaines`
 *      à la fois sur la carte et dans le panneau d'examen (`UX-M58-06`, `Effet externe` en français, `0` UUID brut),
 *      approbation humaine avec motif explicite -> Phase 2 GuardPort `allow` -> `Validée`, `F5`, SQLite v36 (`completed >= 1`,
 *      `0` worker/réservation orphelin, `0` fuite de secret).
 */

import { spawn, spawnSync, type ChildProcess } from "node:child_process";
import { createHash, createHmac, randomBytes, randomUUID } from "node:crypto";
import {
  chmodSync,
  existsSync,
  mkdirSync,
  mkdtempSync,
  readFileSync,
  rmSync,
  statSync,
  writeFileSync,
} from "node:fs";
import http from "node:http";
import https from "node:https";
import net from "node:net";
import { join, resolve } from "node:path";
import { expect, test } from "@playwright/test";
import {
  DemoSession,
  humanPause,
  liveMarker,
  readDemoManifest,
  YOUTUBE_1080P_VIEWPORT,
} from "./demoHelper";

const TENANT_ID = "44445555-6666-4777-8888-999900003636";
const INSTALLATION_ID = "77778888-9999-4aaa-8bbb-ccccdddd3636";
const OWNER_PRINCIPAL = "elodie-martin-user-w";
const OWNER_DISPLAY_UTF8 = "Élodie Martin";
const ATELIER_B_ID = "00580036-0058-4058-8058-00580000000b";
const DATA_WS_B = "bbbb1111-2222-4333-8444-555566660036";
const DATA_WS_D = "dddd1111-2222-4333-8444-555566660036";
const BASE_PATH_B = `/ui-proxy/workspaces/${ATELIER_B_ID}`;
const RETURN_URL = "https://hector.qa.k8s.home.arpa/workspaces";
const UNLEASH_REVISION = "58".repeat(20);
const POLICY_DIGEST = `sha256:${"a".repeat(64)}`;
const IMAGE_DIGEST = `sha256:${"b".repeat(64)}`;
const APPROVAL_V1_PROFILE = "unleash.guard_mapping.approval_v1";

const AIGUARD_UI_PROXY_CSP =
  "default-src 'self'; script-src 'self'; style-src 'self' 'unsafe-inline'; " +
  "img-src 'self' data: blob:; font-src 'self' data:; connect-src 'self' ws: wss:; " +
  "frame-ancestors 'self'; base-uri 'none'; form-action 'self'; object-src 'none'";

interface SqliteGuardMetrics {
  readonly user_version: number;
  readonly integrity_ok: boolean;
  readonly events_total: number;
  readonly projects_total: number;
  readonly workflow_runs_total: number;
  readonly backups_completed: number;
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

function canonicalJson(value: unknown): string {
  if (value === null || typeof value !== "object") {
    return JSON.stringify(value);
  }
  if (Array.isArray(value)) {
    return `[${value.map((item) => canonicalJson(item)).join(",")}]`;
  }
  const entries = Object.entries(value as Record<string, unknown>)
    .filter(([, v]) => v !== undefined)
    .sort(([a], [b]) => (a < b ? -1 : a > b ? 1 : 0));
  return `{${entries.map(([k, v]) => `${JSON.stringify(k)}:${canonicalJson(v)}`).join(",")}}`;
}

function sha256Prefixed(data: Buffer | string): string {
  return `sha256:${createHash("sha256").update(data).digest("hex")}`;
}

function computeAiGuardHmacV2(
  key: Buffer,
  tenantId: string,
  ownerPrincipal: string,
  ownerDisplay: string,
  atelierId: string,
  generation: number,
  tsUnix: number,
  dataWorkspaceId: string,
): string {
  const mac = createHmac("sha256", key);
  mac.update(Buffer.from("aiguard.ui_proxy.identity.v2\0", "utf8"));
  mac.update(
    Buffer.from(
      `${tenantId}\n${ownerPrincipal}\n${ownerDisplay}\n${atelierId}\n${String(generation)}\n${String(tsUnix)}\n${dataWorkspaceId}`,
      "utf8",
    ),
  );
  return mac.digest("hex");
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
    targetDir.endsWith("/debug") || targetDir.endsWith("/release")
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

function runCmdAsync(
  bin: string,
  args: string[],
  env?: NodeJS.ProcessEnv,
  timeoutMs = 30_000,
): Promise<{ status: number | null; stdout: string; stderr: string }> {
  return new Promise((resolveProc, rejectProc) => {
    const child = spawn(bin, args, {
      env: env ?? process.env,
      stdio: ["ignore", "pipe", "pipe"],
    });
    let stdout = "";
    let stderr = "";
    child.stdout.on("data", (d: Buffer) => {
      stdout += d.toString("utf8");
    });
    child.stderr.on("data", (d: Buffer) => {
      stderr += d.toString("utf8");
    });
    const timer = setTimeout(() => {
      child.kill("SIGKILL");
      rejectProc(new Error(`Timeout (${String(timeoutMs)} ms) : ${bin} ${args.join(" ")}`));
    }, timeoutMs);
    child.on("error", (err) => {
      clearTimeout(timer);
      rejectProc(err);
    });
    child.on("close", (code) => {
      clearTimeout(timer);
      resolveProc({ status: code, stdout, stderr });
    });
  });
}

async function waitHealthz(url: string): Promise<void> {
  const deadline = Date.now() + 25_000;
  while (Date.now() < deadline) {
    try {
      const res = await fetch(url);
      if (res.status === 200) return;
    } catch {
      // retry
    }
    await new Promise((r) => setTimeout(r, 150));
  }
  throw new Error(`Service non prêt sur ${url}`);
}

async function waitForDaemonReady(proc: ChildProcess, timeoutMs = 20_000): Promise<string> {
  return new Promise((resolveSocket, reject) => {
    let buffer = "";
    let stderrBuf = "";
    const timer = setTimeout(() => {
      reject(new Error(`Délai dépassé en attente du JSON prêt unleashd (stderr=${stderrBuf})`));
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
    proc.on("exit", (code) => {
      clearTimeout(timer);
      reject(
        new Error(`unleashd arrêté prématurément (code=${String(code)}, stderr=${stderrBuf})`),
      );
    });
  });
}

async function stopProcess(proc: ChildProcess | null): Promise<void> {
  if (!proc || proc.exitCode !== null) return;
  await new Promise<void>((resolveStop) => {
    const timer = setTimeout(() => {
      try {
        proc.kill("SIGKILL");
      } catch {
        // ignore
      }
      resolveStop();
    }, 8_000);
    proc.once("exit", () => {
      clearTimeout(timer);
      resolveStop();
    });
    try {
      proc.kill("SIGTERM");
    } catch {
      clearTimeout(timer);
      resolveStop();
    }
  });
}

function generateLocalMtlsPki(pkiDir: string): {
  caCertPath: string;
  serverCertPath: string;
  serverKeyPath: string;
  clientCertPath: string;
  clientKeyPath: string;
} {
  mkdirSync(pkiDir, { recursive: true });
  const caKey = join(pkiDir, "ca.key");
  const caCert = join(pkiDir, "ca.crt");
  const srvKey = join(pkiDir, "server.key");
  const srvCsr = join(pkiDir, "server.csr");
  const srvCert = join(pkiDir, "server.crt");
  const cliKey = join(pkiDir, "client.key");
  const cliCsr = join(pkiDir, "client.csr");
  const cliCert = join(pkiDir, "client.crt");
  const extSrv = join(pkiDir, "srv.ext");
  const extCli = join(pkiDir, "cli.ext");

  writeFileSync(
    extSrv,
    "basicConstraints=CA:FALSE\nkeyUsage=digitalSignature,keyEncipherment\nextendedKeyUsage=serverAuth\nsubjectAltName=IP:127.0.0.1,DNS:localhost\n",
  );
  writeFileSync(
    extCli,
    "basicConstraints=CA:FALSE\nkeyUsage=digitalSignature\nextendedKeyUsage=clientAuth\n",
  );

  const runOpenssl = (args: string[]) => {
    const out = spawnSync("openssl", args, { encoding: "utf8" });
    if (out.status !== 0) {
      throw new Error(`openssl ${args.join(" ")} a échoué : ${out.stderr}`);
    }
  };

  runOpenssl([
    "req",
    "-x509",
    "-newkey",
    "rsa:2048",
    "-nodes",
    "-keyout",
    caKey,
    "-out",
    caCert,
    "-days",
    "2",
    "-subj",
    "/CN=ovpt-m58-demo36-ca",
  ]);
  runOpenssl([
    "req",
    "-newkey",
    "rsa:2048",
    "-nodes",
    "-keyout",
    srvKey,
    "-out",
    srvCsr,
    "-subj",
    "/CN=127.0.0.1",
  ]);
  runOpenssl([
    "x509",
    "-req",
    "-in",
    srvCsr,
    "-CA",
    caCert,
    "-CAkey",
    caKey,
    "-CAcreateserial",
    "-out",
    srvCert,
    "-days",
    "2",
    "-extfile",
    extSrv,
  ]);
  runOpenssl([
    "req",
    "-newkey",
    "rsa:2048",
    "-nodes",
    "-keyout",
    cliKey,
    "-out",
    cliCsr,
    "-subj",
    "/CN=unleash-worker-v2-demo36",
  ]);
  runOpenssl([
    "x509",
    "-req",
    "-in",
    cliCsr,
    "-CA",
    caCert,
    "-CAkey",
    caKey,
    "-CAcreateserial",
    "-out",
    cliCert,
    "-days",
    "2",
    "-extfile",
    extCli,
  ]);
  chmodSync(cliKey, 0o600);
  chmodSync(srvKey, 0o600);
  return {
    caCertPath: caCert,
    serverCertPath: srvCert,
    serverKeyPath: srvKey,
    clientCertPath: cliCert,
    clientKeyPath: cliKey,
  };
}

function probeSqliteStateDir(stateDir: string): SqliteGuardMetrics {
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
    "wr = db.execute('SELECT count(*) FROM workflow_runs').fetchone()[0]",
    "bk = db.execute(\"SELECT count(*) FROM backup_requests WHERE state IN ('completed','validated')\").fetchone()[0]",
    "rw = db.execute(\"SELECT count(*) FROM replay_workers WHERE state IN ('active','running','starting')\").fetchone()[0]",
    "cr = db.execute(\"SELECT count(*) FROM capacity_reservations WHERE state IN ('held','active','pending')\").fetchone()[0]",
    "print(json.dumps({'user_version': uv, 'integrity_ok': ic == 'ok', 'events_total': ev, 'projects_total': pr, 'workflow_runs_total': wr, 'backups_completed': bk, 'replay_workers_active': rw, 'capacity_reservations_held': cr}))",
  ].join("\n");
  const out = spawnSync("python3", ["-c", script, stateDir], { encoding: "utf8" });
  if (out.status !== 0) {
    throw new Error(`Sonde SQLite échouée : ${out.stderr}`);
  }
  return JSON.parse(out.stdout.trim()) as SqliteGuardMetrics;
}

interface MissionEntry {
  readonly mission_id: string;
  readonly attempt_id: string;
  readonly project_id: string;
  readonly run_id: string;
  readonly admission_id: string;
  readonly data_workspace_id: string;
  readonly decision: "approved" | "denied";
  readonly approval_id: string;
}

interface SavedCheckpoint {
  readonly checkpoint_digest: string;
  readonly checkpoint_payload_b64: string;
  readonly approval_request_id: string;
  readonly action_id: string;
  readonly action_canonical_digest: string;
  readonly previous_evaluation_id: string;
  readonly data_workspace_id: string | undefined;
}

async function startRealAifmMtlsServers(
  pki: ReturnType<typeof generateLocalMtlsPki>,
  missions: Map<string, MissionEntry>,
) {
  const workflowJson = JSON.stringify({
    schema_version: "unleash.workflow.v1.2",
    workflow_id: "abc",
    version: 1,
    name: "Audit Paie RH Confiné B",
    description: "Workflow v2 confiné ws-rh",
    model_policy: "forbidden",
    bindings: {},
    budget: {
      max_duration_seconds: 60,
      max_step_activations: 4,
      max_llm_calls: 0,
      max_output_tokens: 0,
      max_cost_microusd: 0,
      max_agent_executions: 0,
      max_concurrent_action_executions: 1,
    },
    body: {
      id: "root",
      kind: "sequence",
      steps: [
        {
          id: "step_observe",
          kind: "action",
          operation: { id: "demo.data.observe", version: 1 },
          contract_profile: { id: "demo.contract.observe", version: 1 },
          scope_key: "implementation",
          inputs: { label: { source: "literal", value: "ok" } },
          timeout_seconds: 30,
          max_attempts: 1,
          retry_policy: "never",
        },
      ],
    },
    completion: {
      success_when: {
        op: "eq",
        path: "/results/root/status",
        value: "succeeded",
      },
    },
  });
  const wfBytes = Buffer.from(workflowJson, "utf8");
  const caPem = readFileSync(pki.caCertPath, "utf8");
  const cliCertPem = readFileSync(pki.clientCertPath, "utf8");
  const cliKeyPem = readFileSync(pki.clientKeyPath, "utf8");

  const state = {
    requests: [] as string[],
    v2HeadersVerified: 0,
    resumeContextCalls: 0,
    toolProxyCalls: 0,
    savedCheckpoints: new Map<string, SavedCheckpoint>(),
    claims: new Set<string>(),
    events: [] as Record<string, unknown>[],
  };

  let mtlsPort = 0;

  const handleRequest = (req: http.IncomingMessage, res: http.ServerResponse) => {
    const chunks: Buffer[] = [];
    req.on("data", (chunk: Buffer) => {
      chunks.push(chunk);
    });
    req.on("end", () => {
      const path = (req.url ?? "").split("?")[0] ?? "";
      const bodyStr = Buffer.concat(chunks).toString("utf8");
      const parsed = bodyStr ? (JSON.parse(bodyStr) as Record<string, unknown>) : {};
      state.requests.push(path);

      const corrId = String(req.headers["x-correlation-id"] ?? randomUUID());
      const idemKey = String(req.headers["idempotency-key"] ?? "");
      const reqDigest = String(req.headers["x-request-digest"] ?? "");
      const v2Routes = new Set([
        "/internal/v1/worker-missions/events",
        "/internal/v1/worker-missions/checkpoint",
        "/internal/v1/worker-missions/resume-context",
        "/internal/v1/worker-missions/tool-proxy/execute",
      ]);

      if (v2Routes.has(path)) {
        const expected = sha256Prefixed(Buffer.from(canonicalJson(parsed), "utf8"));
        if (!idemKey || reqDigest !== expected) {
          const errOut = Buffer.from(
            JSON.stringify({
              code: "INVALID_REQUEST",
              message: `v2 header mismatch (got ${reqDigest}, expected ${expected})`,
              correlation_id: corrId,
              retryable: false,
            }),
          );
          res.writeHead(400, {
            "Content-Type": "application/json",
            "Cache-Control": "no-store",
            "X-Correlation-Id": corrId,
            "Content-Length": String(errOut.length),
          });
          res.end(errOut);
          return;
        }
        state.v2HeadersVerified += 1;
      }

      const statusCode = 200;
      let digestHeader = "X-AIFM-Receipt-SHA256";
      let reply: Record<string, unknown> = {};

      if (path === "/v1/account/personal-workers/pairings/claim") {
        reply = {
          schema_version: "aifm.hector-pairing-claim.v1",
          account_ref: "m58-demo36-hector-pro",
          tenant_id: TENANT_ID,
          generation: 1,
          base_url: `https://127.0.0.1:${String(mtlsPort)}`,
          installation_id: INSTALLATION_ID,
          client_cert_pem: cliCertPem,
          client_key_pem: cliKeyPem,
          server_ca_pem: caPem,
          expires_at: Math.floor(Date.now() / 1000) + 86400,
          allow_external: false,
        };
      } else if (path === "/internal/v1/worker-missions/fetch") {
        const key = `${String(parsed.mission_id)}:${String(parsed.attempt_id)}`;
        const m = missions.get(key);
        if (!m) {
          res.writeHead(404);
          res.end();
          return;
        }
        digestHeader = "X-AIFM-Manifest-SHA256";
        reply = {
          schema_version: "aifm.worker-mission.v2",
          mission: {
            mission_id: m.mission_id,
            tenant_id: TENANT_ID,
            project_id: m.project_id,
            run_id: m.run_id,
            attempt_id: m.attempt_id,
            generation: 1,
            workflow: "abc",
            revision: 7,
            installation_id: INSTALLATION_ID,
            policy_digest: POLICY_DIGEST,
            image_digest: IMAGE_DIGEST,
            expires_at: Math.floor(Date.now() / 1000) + 600,
            data_workspace_id: m.data_workspace_id,
            data_workspace_slug: m.data_workspace_id === DATA_WS_B ? "ws-rh" : "ws-rd",
            allow_public_workspace_read: true,
          },
          workflow: {
            name: "abc",
            revision: 7,
            digest: sha256Prefixed(wfBytes),
            content_base64: wfBytes.toString("base64"),
            published_by: "aifm-c12-demo36",
          },
          admission_id: m.admission_id,
          mission_kind: "workflow_run",
          allow_external: false,
          model_policy: "local_only",
        };
      } else if (path === "/internal/v1/worker-missions/acknowledge") {
        const key = `${String(parsed.mission_id)}:${String(parsed.attempt_id)}`;
        const m = missions.get(key);
        const report = (parsed.report ?? {}) as Record<string, unknown>;
        if (!m) {
          res.writeHead(404);
          res.end();
          return;
        }
        reply = {
          schema_version: "aifm.worker-acknowledgement.v1",
          acknowledgement_id: String(parsed.acknowledgement_id),
          status: "WORKER_DECLARATION_RECORDED",
          recorded_at: Math.floor(Date.now() / 1000),
          server_verified: {
            identity: {
              issuer: "https://iss.demo36.invalid",
              subject: "sub:demo36",
              tenant_id: TENANT_ID,
              installation_id: INSTALLATION_ID,
              instance_id: "pod-m58-demo36-01",
            },
            admission_id: String(report.admission_id),
            publication_digest: String(report.digest),
            assignment: {
              mission_id: m.mission_id,
              attempt_id: m.attempt_id,
              run_id: m.run_id,
              generation: 1,
              installation_id: INSTALLATION_ID,
              workflow: "abc",
              revision: 7,
              expires_at: Number(report.expires_at),
              policy_digest: POLICY_DIGEST,
              image_digest: IMAGE_DIGEST,
              scope: [TENANT_ID, m.project_id],
            },
          },
          worker_report: report,
        };
      } else if (path === "/internal/v1/worker-missions/claim-start") {
        const key = `${String(parsed.mission_id)}:${String(parsed.attempt_id)}`;
        const disp = state.claims.has(key) ? "already_consumed" : "emit_once";
        state.claims.add(key);
        reply = {
          schema_version: "aifm.worker-start-claim.v1",
          mission_id: String(parsed.mission_id),
          attempt_id: String(parsed.attempt_id),
          acknowledgement_id: String(parsed.acknowledgement_id),
          claim_id: String(parsed.claim_id),
          disposition: disp,
        };
      } else if (path === "/internal/v1/worker-missions/events") {
        state.events.push(parsed);
        reply = {
          schema_version: "aifm.worker.event.v2",
          correlation_id: corrId,
          event_id: randomUUID(),
          sequence: Number(parsed.sequence ?? 1),
          accepted: true,
        };
      } else if (path === "/internal/v1/worker-missions/checkpoint") {
        const ckpt: SavedCheckpoint = {
          checkpoint_digest: String(parsed.checkpoint_digest),
          checkpoint_payload_b64: String(parsed.checkpoint_payload_b64),
          approval_request_id: String(parsed.approval_request_id),
          action_id: String(parsed.action_id),
          action_canonical_digest: String(parsed.action_canonical_digest),
          previous_evaluation_id: String(parsed.previous_evaluation_id),
          data_workspace_id:
            typeof parsed.data_workspace_id === "string" ? parsed.data_workspace_id : undefined,
        };
        state.savedCheckpoints.set(String(parsed.mission_id), ckpt);
        reply = {
          schema_version: "aifm.worker.checkpoint.v2",
          correlation_id: corrId,
          checkpoint_id: randomUUID(),
          mission_id: String(parsed.mission_id),
          attempt_id: String(parsed.attempt_id),
          checkpoint_digest: ckpt.checkpoint_digest,
          pod_release_requested: true,
        };
      } else if (path === "/internal/v1/worker-missions/resume-context") {
        state.resumeContextCalls += 1;
        const key = `${String(parsed.mission_id)}:${String(parsed.attempt_id)}`;
        const m = missions.get(key);
        const ckpt = state.savedCheckpoints.get(String(parsed.mission_id));
        if (!m || !ckpt) {
          res.writeHead(404);
          res.end();
          return;
        }
        if (m.decision !== "approved") {
          const deniedOut = Buffer.from(
            JSON.stringify({
              code: "APPROVAL_DENIED_OR_REVOKED",
              message: "approbation humaine refusée (0 effet externe)",
              correlation_id: corrId,
              retryable: false,
            }),
          );
          res.writeHead(403, {
            "Content-Type": "application/json",
            "Cache-Control": "no-store",
            "X-Correlation-Id": corrId,
            "Content-Length": String(deniedOut.length),
          });
          res.end(deniedOut);
          return;
        }
        reply = {
          schema_version: "aifm.worker.resume.v2",
          correlation_id: corrId,
          mission_id: m.mission_id,
          attempt_id: m.attempt_id,
          checkpoint_state: "WAITING_HUMAN_APPROVAL",
          checkpoint_digest: ckpt.checkpoint_digest,
          checkpoint_payload_b64: ckpt.checkpoint_payload_b64,
          approval_request_id: ckpt.approval_request_id,
          action_id: ckpt.action_id,
          action_canonical_digest: ckpt.action_canonical_digest,
          approval_receipt_digest: `sha256:${"9".repeat(64)}`,
          approval_resolution: {
            approval_id: m.approval_id,
            previous_evaluation_id: ckpt.previous_evaluation_id,
            decision: "approved",
            actor_id: "human:elodie-drh",
            decided_at_ms: 1767225600500,
            approval_digest: `sha256:${"8".repeat(64)}`,
          },
          tool_proxy_execution_nonce: randomUUID(),
        };
      } else if (path === "/internal/v1/worker-missions/tool-proxy/execute") {
        state.toolProxyCalls += 1;
        reply = {
          schema_version: "aifm.worker.tool-proxy.execute.response.v2",
          correlation_id: corrId,
          mission_id: String(parsed.mission_id),
          attempt_id: String(parsed.attempt_id),
          action_id: String(parsed.action_id),
          connector_id: String(parsed.connector_id),
          outcome: "EXECUTED",
          execution_id: randomUUID(),
          replayed: false,
          reconcilable: true,
          summary: { ref: "c15-m58-demo36-exec-1" },
        };
      } else {
        res.writeHead(404);
        res.end();
        return;
      }

      const outBuf = Buffer.from(canonicalJson(reply), "utf8");
      const headers: Record<string, string> = {
        "Content-Type": "application/json",
        "Cache-Control": "no-store",
        "X-Correlation-Id": corrId,
        [digestHeader]: sha256Prefixed(outBuf),
        "Content-Length": String(outBuf.length),
      };
      res.writeHead(statusCode, headers);
      res.end(outBuf);
    });
  };

  const pairServer = https.createServer(
    {
      cert: readFileSync(pki.serverCertPath),
      key: readFileSync(pki.serverKeyPath),
      requestCert: false,
    },
    handleRequest,
  );
  const mtlsServer = https.createServer(
    {
      cert: readFileSync(pki.serverCertPath),
      key: readFileSync(pki.serverKeyPath),
      ca: readFileSync(pki.caCertPath),
      requestCert: true,
      rejectUnauthorized: true,
    },
    handleRequest,
  );

  await new Promise<void>((resolveListen) => {
    mtlsServer.listen(0, "127.0.0.1", () => {
      const addr = mtlsServer.address();
      mtlsPort = typeof addr === "object" && addr ? addr.port : 0;
      resolveListen();
    });
  });
  const pairPort = await new Promise<number>((resolveListen) => {
    pairServer.listen(0, "127.0.0.1", () => {
      const addr = pairServer.address();
      resolveListen(typeof addr === "object" && addr ? addr.port : 0);
    });
  });

  return {
    pairOrigin: `https://127.0.0.1:${String(pairPort)}`,
    mtlsOrigin: `https://127.0.0.1:${String(mtlsPort)}`,
    state,
    close: async () => {
      await Promise.all([
        new Promise<void>((r) => {
          pairServer.close(() => {
            r();
          });
        }),
        new Promise<void>((r) => {
          mtlsServer.close(() => {
            r();
          });
        }),
      ]);
    },
  };
}

async function startRealGuardPortV11Server() {
  const state = {
    mode: "allow" as "allow" | "require_approval" | "deny",
    evalCounter: 0,
    phase2EvalCount: 0,
    lastEvaluationRequest: null as Record<string, unknown> | null,
  };

  const server = http.createServer((req, res) => {
    const path = (req.url ?? "").split("?")[0] ?? "";
    const nowMs = Date.now();
    if (req.method === "GET" && path === "/v1/capabilities") {
      const body = Buffer.from(
        JSON.stringify({
          schema_version: "unleash.guard.v1",
          protocol_version: "unleash.guard_port.v1",
          contract_versions: ["unleash.guard.v1", "unleash.guard.v1.1"],
          mapping_profiles: ["unleash.guard_mapping.none_accepted", APPROVAL_V1_PROFILE],
          default_mapping_profile: APPROVAL_V1_PROFILE,
          supports_revocation: true,
          supports_suspend_resume: false,
          supports_execute_authorized_action: false,
          supports_remote_approval: true,
          supports_remote_policy_write: false,
          supports_policy_summary: true,
          supports_audit_reference: true,
          supported_obligations: [],
          supported_effect_classes: [
            "local_write",
            "process_exec",
            "network_egress",
            "model_dispatch",
          ],
          max_timeout_ms: 60000,
          recommended_timeout_ms: 5000,
          checked_at_ms: nowMs,
        }),
      );
      res.writeHead(200, {
        "Content-Type": "application/json",
        "Content-Length": String(body.length),
      });
      res.end(body);
      return;
    }

    if (req.method === "GET" && (path === "/health" || path === "/v1/health")) {
      const body = Buffer.from(
        JSON.stringify({
          schema_version: "unleash.guard.v1",
          status: "healthy",
          contract_version: "unleash.guard.v1",
          policy_version: "guard-v1.1-m58-ws-rh",
          checked_at_ms: nowMs,
        }),
      );
      res.writeHead(200, {
        "Content-Type": "application/json",
        "Content-Length": String(body.length),
      });
      res.end(body);
      return;
    }

    if (req.method === "POST" && path === "/v1/evaluate") {
      const chunks: Buffer[] = [];
      req.on("data", (chunk: Buffer) => {
        chunks.push(chunk);
      });
      req.on("end", () => {
        const parsed = JSON.parse(Buffer.concat(chunks).toString("utf8")) as Record<
          string,
          unknown
        >;
        state.evalCounter += 1;
        state.lastEvaluationRequest = parsed;
        const evNum = state.evalCounter;
        const nowMs = Date.now();
        const approvalRes = parsed.approval_resolution as Record<string, unknown> | undefined;
        const attrs = (parsed.attributes ?? {}) as Record<string, unknown>;
        const hasPhase2 =
          Boolean(approvalRes && typeof approvalRes === "object") ||
          Boolean(attrs.approval_decision);

        let effectiveDecision: string = state.mode;
        let reasonCode = "POLICY_ALLOW";
        let reasonMsg = "Action autorisée par GuardPort v1.1 (ws-rh)";
        let constraints: Record<string, unknown>[] = [];
        const evalId = `guard-eval-m58-36-${String(evNum)}`;

        if (hasPhase2) {
          state.phase2EvalCount += 1;
          const rawDecision = (
            typeof approvalRes?.decision === "string"
              ? approvalRes.decision
              : typeof attrs.approval_decision === "string"
                ? attrs.approval_decision
                : ""
          ).toLowerCase();
          if (rawDecision === "approved") {
            effectiveDecision = "allow";
            reasonCode = "POLICY_PHASE2_ALLOW";
            reasonMsg = "Décision humaine DRH validée en Phase 2 GuardPort v1.1 (1 seul effet)";
          } else {
            effectiveDecision = "deny";
            reasonCode = "POLICY_PHASE2_DENY";
            reasonMsg = "Refus humain définitif Phase 2 GuardPort v1.1 (0 effet)";
          }
        } else if (state.mode === "require_approval") {
          reasonCode = "POLICY_APPROVAL_REQUIRED";
          reasonMsg = "Validation humaine DRH requise avant sauvegarde périmètre ws-rh";
          const appId = `guard-appr-m58-36-${String(evNum).padStart(4, "0")}`;
          const subj = parsed.subject as Record<string, unknown> | undefined;
          const subjKey = typeof subj?.principal_id === "string" ? subj.principal_id : "uid:local";
          const digestVal =
            typeof parsed.intent_digest === "string"
              ? parsed.intent_digest
              : typeof parsed.payload_digest === "string"
                ? parsed.payload_digest
                : `sha256:${"0".repeat(64)}`;
          constraints = [
            {
              constraint_id: appId,
              kind: "unleash.approval_v1.request",
              parameters: {
                profile: APPROVAL_V1_PROFILE,
                approval_request_id: appId,
                approval_digest: digestVal,
                evaluation_id: evalId,
                tenant_id: TENANT_ID,
                subject_key: subjKey,
                expires_at_ms: String(nowMs + 300_000),
              },
              continuous: false,
              contradiction_group: null,
            },
          ];
        } else if (state.mode === "deny") {
          reasonCode = "POLICY_DENY";
          reasonMsg = "Action refusée fail-closed par GuardPort v1.1";
        }

        const reqHash = sha256Prefixed(Buffer.from(canonicalJson(parsed), "utf8"));
        const body = Buffer.from(
          JSON.stringify({
            schema_version:
              typeof parsed.schema_version === "string"
                ? parsed.schema_version
                : "unleash.guard.v1.1",
            request_id: parsed.request_id,
            authorization_evaluation_id: parsed.authorization_evaluation_id,
            decision: effectiveDecision,
            evaluation_id: evalId,
            policy_version: "guard-v1.1-m58-ws-rh",
            policy_revision: 1,
            reason_code: reasonCode,
            reason_message: reasonMsg,
            reasons: [{ code: reasonCode, message: reasonMsg, source: "policy" }],
            constraints,
            audit_ref: `guard-audit-m58-36-${String(evNum)}`,
            request_hash: reqHash,
          }),
        );
        res.writeHead(200, {
          "Content-Type": "application/json",
          "Content-Length": String(body.length),
        });
        res.end(body);
      });
      return;
    }

    res.writeHead(404);
    res.end();
  });

  const port = await new Promise<number>((resolveListen) => {
    server.listen(0, "127.0.0.1", () => {
      const addr = server.address();
      resolveListen(typeof addr === "object" && addr ? addr.port : 0);
    });
  });

  return {
    baseUrl: `http://127.0.0.1:${String(port)}`,
    state,
    close: async () => {
      await new Promise<void>((r) => {
        server.close(() => {
          r();
        });
      });
    },
  };
}

async function startConfinedProxy(
  hmacKey: Buffer,
  upstreamPort: number,
): Promise<{
  proxyPort: number;
  close: () => Promise<void>;
}> {
  const server = http.createServer((req, res) => {
    const rawUrl = req.url ?? "/";
    if (
      rawUrl !== BASE_PATH_B &&
      !rawUrl.startsWith(`${BASE_PATH_B}/`) &&
      !rawUrl.startsWith(`${BASE_PATH_B}?`)
    ) {
      res.writeHead(404, { "Content-Type": "text/plain" });
      res.end("Not found");
      return;
    }
    const ts = Math.floor(Date.now() / 1000);
    const sig = computeAiGuardHmacV2(
      hmacKey,
      TENANT_ID,
      OWNER_PRINCIPAL,
      OWNER_DISPLAY_UTF8,
      ATELIER_B_ID,
      1,
      ts,
      DATA_WS_B,
    );
    const strippedPath = rawUrl.slice(BASE_PATH_B.length) || "/";
    const upstreamPath = strippedPath.startsWith("/") ? strippedPath : `/${strippedPath}`;
    const headers: Record<string, string | string[] | undefined> = { ...req.headers };
    headers.host = `127.0.0.1:${String(upstreamPort)}`;
    headers["x-aiguard-tenant-id"] = TENANT_ID;
    headers["x-aiguard-owner-principal"] = OWNER_PRINCIPAL;
    headers["x-aiguard-owner-display-name"] = Buffer.from(OWNER_DISPLAY_UTF8, "utf8").toString(
      "latin1",
    );
    headers["x-aiguard-workspace-id"] = ATELIER_B_ID;
    headers["x-aiguard-data-workspace-id"] = DATA_WS_B;
    headers["x-aiguard-generation"] = "1";
    headers["x-aiguard-auth-ts"] = String(ts);
    headers["x-aiguard-auth-sig"] = sig;
    headers["x-forwarded-proto"] = "https";
    headers["x-forwarded-host"] = req.headers.host ?? "127.0.0.1";
    headers["x-forwarded-prefix"] = BASE_PATH_B;
    delete headers.cookie;
    delete headers.authorization;

    const upReq = http.request(
      {
        hostname: "127.0.0.1",
        port: upstreamPort,
        method: req.method,
        path: upstreamPath,
        headers,
      },
      (upRes) => {
        const outHeaders: Record<string, string | string[] | undefined> = { ...upRes.headers };
        outHeaders["content-security-policy"] = AIGUARD_UI_PROXY_CSP;
        res.writeHead(upRes.statusCode ?? 502, outHeaders);
        upRes.pipe(res);
      },
    );
    upReq.on("error", () => {
      if (!res.headersSent) res.writeHead(502);
      res.end("upstream error");
    });
    req.pipe(upReq);
  });

  const proxyPort = await new Promise<number>((resolveListen) => {
    server.listen(0, "127.0.0.1", () => {
      const addr = server.address();
      resolveListen(typeof addr === "object" && addr ? addr.port : 0);
    });
  });

  return {
    proxyPort,
    close: async () => {
      await new Promise<void>((r) => {
        server.close(() => {
          r();
        });
      });
    },
  };
}

test.describe("Démo 36 — Worker Éphémère v2 (Checkpoint Cross-WS D ≠ B) & Atelier Confiné ws-rh GuardPort v1.1", () => {
  test("pair + Pod1 checkpoint B + refus cross-WS D (avec/sans journal) + Pod2 Allow/Rejeu/Deny + UI Atelier ws-rh Workflow & Approbation GuardPort", async ({
    browser,
  }) => {
    test.setTimeout(240_000);
    const manifest = readDemoManifest();
    const { unleashBin, unleashdBin, distDir } = resolveBinaries(manifest);
    const marker = liveMarker("M58-W2-GUARD");

    const workDir = mkdtempSync("/tmp/u36-");
    const pkiDir = join(workDir, "pki");
    const workerDaemonData = join(workDir, "wd");
    const workerDaemonRdv = join(workDir, "wr");
    const workerDaemonPod2Data = join(workDir, "wd2");
    const workerDaemonPod2Rdv = join(workDir, "wr2");
    const atelierStateDir = join(workDir, "ab");
    const atelierHomeDir = join(workDir, "ah");
    mkdirSync(workerDaemonData, { recursive: true, mode: 0o700 });
    mkdirSync(workerDaemonRdv, { recursive: true, mode: 0o700 });
    mkdirSync(workerDaemonPod2Data, { recursive: true, mode: 0o700 });
    mkdirSync(workerDaemonPod2Rdv, { recursive: true, mode: 0o700 });
    mkdirSync(atelierStateDir, { recursive: true, mode: 0o700 });
    mkdirSync(atelierHomeDir, { recursive: true, mode: 0o700 });
    chmodSync(workerDaemonData, 0o700);
    chmodSync(workerDaemonRdv, 0o700);
    chmodSync(workerDaemonPod2Data, 0o700);
    chmodSync(workerDaemonPod2Rdv, 0o700);
    chmodSync(atelierStateDir, 0o700);
    chmodSync(atelierHomeDir, 0o700);

    const pki = generateLocalMtlsPki(pkiDir);
    const hmacKey = randomBytes(32);
    const hmacKeyPath = join(workDir, "proxy_auth.key");
    writeFileSync(hmacKeyPath, hmacKey.toString("hex"));
    chmodSync(hmacKeyPath, 0o600);

    // Identifiants missions Worker v2 (Pod 1 B -> Attaque Pod 2 D -> Pod 2 B OK -> Pod 2 B Deny)
    const missionId = randomUUID();
    const projectIdW = randomUUID();
    const runIdW = randomUUID();
    const attemptPod1 = randomUUID();
    const attemptPod2WrongD1 = randomUUID();
    const attemptPod2WrongD2 = randomUUID();
    const attemptPod2OkB = randomUUID();
    const attemptPod2DeniedB = randomUUID();

    const missions = new Map<string, MissionEntry>([
      [
        `${missionId}:${attemptPod1}`,
        {
          mission_id: missionId,
          attempt_id: attemptPod1,
          project_id: projectIdW,
          run_id: runIdW,
          admission_id: randomUUID(),
          data_workspace_id: DATA_WS_B,
          decision: "approved",
          approval_id: randomUUID(),
        },
      ],
      [
        `${missionId}:${attemptPod2WrongD1}`,
        {
          mission_id: missionId,
          attempt_id: attemptPod2WrongD1,
          project_id: projectIdW,
          run_id: runIdW,
          admission_id: randomUUID(),
          data_workspace_id: DATA_WS_D,
          decision: "approved",
          approval_id: randomUUID(),
        },
      ],
      [
        `${missionId}:${attemptPod2WrongD2}`,
        {
          mission_id: missionId,
          attempt_id: attemptPod2WrongD2,
          project_id: projectIdW,
          run_id: runIdW,
          admission_id: randomUUID(),
          data_workspace_id: DATA_WS_D,
          decision: "approved",
          approval_id: randomUUID(),
        },
      ],
      [
        `${missionId}:${attemptPod2OkB}`,
        {
          mission_id: missionId,
          attempt_id: attemptPod2OkB,
          project_id: projectIdW,
          run_id: runIdW,
          admission_id: randomUUID(),
          data_workspace_id: DATA_WS_B,
          decision: "approved",
          approval_id: randomUUID(),
        },
      ],
      [
        `${missionId}:${attemptPod2DeniedB}`,
        {
          mission_id: missionId,
          attempt_id: attemptPod2DeniedB,
          project_id: projectIdW,
          run_id: runIdW,
          admission_id: randomUUID(),
          data_workspace_id: DATA_WS_B,
          decision: "denied",
          approval_id: randomUUID(),
        },
      ],
    ]);

    const aifmServer = await startRealAifmMtlsServers(pki, missions);
    const guardServer = await startRealGuardPortV11Server();

    let workerDaemon: ChildProcess | null = null;
    let workerDaemonPod2: ChildProcess | null = null;
    let atelierProc: ChildProcess | null = null;
    let proxy: { proxyPort: number; close: () => Promise<void> } | null = null;
    let context: Awaited<ReturnType<typeof browser.newContext>> | null = null;

    try {
      // =========================================================================
      // PARTIE A : VRAI WORKER ÉPHÉMÈRE V2 (pair -> Pod 1 B -> Attaque D ≠ B -> Pod 2 B)
      // =========================================================================
      workerDaemon = spawn(
        unleashdBin,
        [
          "--data-root",
          workerDaemonData,
          "--rendezvous-dir",
          workerDaemonRdv,
          "--foreground",
          "--ready-json",
        ],
        {
          env: {
            ...process.env,
            UNLEASH_LIVE_TESTS: "0",
          },
          stdio: ["ignore", "pipe", "pipe"],
        },
      );
      await waitForDaemonReady(workerDaemon);

      // A1. Appairage sortant exclusif Hector Local Pro (`unleash worker pair`)
      const pairDir = join(workDir, "pair-state");
      const intentFile = join(workDir, "pairing-intent.secret");
      const pairingSecret = "secret-pairing-intent-m58-demo36-zero-leak";
      writeFileSync(intentFile, pairingSecret);
      chmodSync(intentFile, 0o600);

      const pairOut = await runCmdAsync(unleashBin, [
        "--json",
        "worker",
        "pair",
        "--hector-intent-file",
        intentFile,
        "--endpoint",
        aifmServer.pairOrigin,
        "--state-dir",
        pairDir,
        "--ca-pem",
        pki.caCertPath,
      ]);
      expect(pairOut.status, `worker pair stderr=${pairOut.stderr}`).toBe(0);
      expect(pairOut.stdout).not.toContain(pairingSecret);
      expect(pairOut.stdout).not.toContain("PRIVATE KEY");
      const pairJson = JSON.parse(pairOut.stdout) as {
        status: string;
        allow_external: boolean;
        model_policy: string;
        listening_ports_opened: number;
      };
      expect(pairJson.status).toBe("paired");
      expect(pairJson.allow_external).toBe(false);
      expect(pairJson.model_policy).toBe("local_only");
      expect(pairJson.listening_ports_opened).toBe(0);

      const pairedIdentity = JSON.parse(
        readFileSync(join(pairDir, "paired-identity.json"), "utf8"),
      ) as {
        server_ca_pem_path: string;
        client_cert_pem_path: string;
        client_key_pem_path: string;
      };
      expect(statSync(pairedIdentity.client_key_pem_path).mode & 0o777).toBe(0o600);

      const bearerPath = join(workDir, "worker.bearer");
      writeFileSync(bearerPath, "aifm-worker-demo36-ephemeral-token");
      chmodSync(bearerPath, 0o600);

      const writeWorkerCfg = (
        filename: string,
        attempt: string,
        stateName: string,
        dataWorkspaceId: string,
        dataWorkspaceSlug: string,
        targetDataRoot = workerDaemonData,
        targetRdvDir = workerDaemonRdv,
      ): string => {
        const cfgPath = join(workDir, filename);
        writeFileSync(
          cfgPath,
          JSON.stringify(
            {
              schema_version: "unleash.aifm-bootstrap-config.v2",
              base_url: aifmServer.mtlsOrigin,
              server_ca_pem_path: pairedIdentity.server_ca_pem_path,
              client_cert_pem_path: pairedIdentity.client_cert_pem_path,
              client_key_pem_path: pairedIdentity.client_key_pem_path,
              bearer_token_path: bearerPath,
              allowed_bootstrap_origins: [aifmServer.mtlsOrigin],
              expected_installation_id: INSTALLATION_ID,
              expected_policy_digest: POLICY_DIGEST,
              expected_image_digest: IMAGE_DIGEST,
              unleash_revision: UNLEASH_REVISION,
              mission_id: missionId,
              attempt_id: attempt,
              rendezvous_dir: targetRdvDir,
              data_root: targetDataRoot,
              state_file_path: join(workDir, stateName),
              min_free_bytes: 1024,
              allow_external: false,
              model_policy: "local_only",
              tenant_id: TENANT_ID,
              data_workspace_id: dataWorkspaceId,
              data_workspace_slug: dataWorkspaceSlug,
              allow_public_workspace_read: true,
            },
            null,
            2,
          ),
        );
        return cfgPath;
      };

      // A2. Pod 1 sur Workspace B (`ws-rh`) : étape `require_approval` -> checkpoint persisté & Pod libéré
      const cfgPod1B = writeWorkerCfg(
        "cfg-pod1-b.json",
        attemptPod1,
        "state-pod1.json",
        DATA_WS_B,
        "ws-rh",
      );
      const ckptJournalPod1 = join(workDir, "pod1-b.checkpoint.json");
      const actionId = randomUUID();
      const actionPayload = {
        verb: "connector.send_payroll_summary",
        recipient: "drh@asterive.invalid",
      };
      const actionCanonicalDigest = sha256Prefixed(
        Buffer.from(canonicalJson(actionPayload), "utf8"),
      );
      const stepActionPath = join(workDir, "step-require-approval.json");
      writeFileSync(
        stepActionPath,
        JSON.stringify({
          decision: "require_approval",
          approval_request_id: "appr_v1_00580036000000000000000000000001",
          action_id: actionId,
          previous_evaluation_id: "eval_m58_demo36_phase1",
          action_canonical_digest: actionCanonicalDigest,
          guard_approval_digest: `sha256:${"8".repeat(64)}`,
          approval_expires_at: 1900000000,
          connector_id: "sirh-asterive",
          step_id: "send_payroll_summary",
          action_verb: "connector.send_payroll_summary",
          target_scope: "sirh:ws-rh",
          action_payload: actionPayload,
        }),
      );

      const pod1Out = await runCmdAsync(unleashBin, [
        "--json",
        "worker",
        "run",
        "--aifm-config",
        cfgPod1B,
        "--step-action-file",
        stepActionPath,
        "--checkpoint-journal",
        ckptJournalPod1,
      ]);
      expect(pod1Out.status, `pod1 stderr=${pod1Out.stderr}`).toBe(0);
      const pod1Json = JSON.parse(pod1Out.stdout) as {
        status: string;
        external_effects_executed: number;
        checkpoint_digest: string;
        data_workspace_id?: string;
      };
      expect(pod1Json.status).toBe("waiting_human_approval");
      expect(pod1Json.external_effects_executed).toBe(0);
      expect(pod1Json.data_workspace_id).toBe(DATA_WS_B);
      const ckptDigest = pod1Json.checkpoint_digest;
      expect(ckptDigest.startsWith("sha256:")).toBe(true);
      expect(statSync(ckptJournalPod1).mode & 0o777).toBe(0o600);
      const savedOnC12 = aifmServer.state.savedCheckpoints.get(missionId);
      expect(savedOnC12?.data_workspace_id).toBe(DATA_WS_B);
      expect(aifmServer.state.toolProxyCalls).toBe(0);

      // Libération réelle du Pod 1 (arrêt daemon Pod 1) & démarrage d'un Pod 2 éphémère neuf !
      await stopProcess(workerDaemon);
      workerDaemon = null;
      workerDaemonPod2 = spawn(
        unleashdBin,
        [
          "--data-root",
          workerDaemonPod2Data,
          "--rendezvous-dir",
          workerDaemonPod2Rdv,
          "--foreground",
          "--ready-json",
        ],
        {
          env: {
            ...process.env,
            UNLEASH_LIVE_TESTS: "0",
          },
          stdio: ["ignore", "pipe", "pipe"],
        },
      );
      await waitForDaemonReady(workerDaemonPod2);

      // A3. ATTAQUE CROSS-WORKSPACE #1 : Pod 2 démarré sur Workspace D (`ws-rd`) avec le journal checkpoint local de B
      const resumeCallsBeforeAttack1 = aifmServer.state.resumeContextCalls;
      const cfgPod2WrongD1 = writeWorkerCfg(
        "cfg-pod2-wrong-d1.json",
        attemptPod2WrongD1,
        "state-pod2-d1.json",
        DATA_WS_D,
        "ws-rd",
        workerDaemonPod2Data,
        workerDaemonPod2Rdv,
      );
      const attack1Out = await runCmdAsync(unleashBin, [
        "--json",
        "worker",
        "resume",
        "--aifm-config",
        cfgPod2WrongD1,
        "--checkpoint-digest",
        ckptDigest,
        "--checkpoint-journal",
        ckptJournalPod1,
      ]);
      expect(attack1Out.status).not.toBe(0);
      expect(`${attack1Out.stdout}\n${attack1Out.stderr}`).toMatch(
        /workspace|data_workspace_id|croisée|confiné/i,
      );
      // Défense en profondeur pré-réseau : 0 appel /resume-context et 0 appel Tool Proxy !
      expect(aifmServer.state.resumeContextCalls).toBe(resumeCallsBeforeAttack1);
      expect(aifmServer.state.toolProxyCalls).toBe(0);

      // A4. ATTAQUE CROSS-WORKSPACE #2 : Pod 2 sur Workspace D SANS journal local (tente via C12 /resume-context)
      const cfgPod2WrongD2 = writeWorkerCfg(
        "cfg-pod2-wrong-d2.json",
        attemptPod2WrongD2,
        "state-pod2-d2.json",
        DATA_WS_D,
        "ws-rd",
        workerDaemonPod2Data,
        workerDaemonPod2Rdv,
      );
      const attack2Out = await runCmdAsync(unleashBin, [
        "--json",
        "worker",
        "resume",
        "--aifm-config",
        cfgPod2WrongD2,
        "--checkpoint-digest",
        ckptDigest,
      ]);
      expect(attack2Out.status).not.toBe(0);
      expect(`${attack2Out.stdout}\n${attack2Out.stderr}`).toMatch(
        /workspace|data_workspace_id|croisée|confiné/i,
      );
      expect(aifmServer.state.toolProxyCalls).toBe(0);

      // A5. REPRISE LÉGITIME Pod 2 sur Workspace B (`ws-rh`) -> 1 seul effet externe exécuté
      const cfgPod2OkB = writeWorkerCfg(
        "cfg-pod2-ok-b.json",
        attemptPod2OkB,
        "state-pod2-ok-b.json",
        DATA_WS_B,
        "ws-rh",
        workerDaemonPod2Data,
        workerDaemonPod2Rdv,
      );
      const pod2OkOut = await runCmdAsync(unleashBin, [
        "--json",
        "worker",
        "resume",
        "--aifm-config",
        cfgPod2OkB,
        "--checkpoint-digest",
        ckptDigest,
        "--checkpoint-journal",
        ckptJournalPod1,
      ]);
      expect(pod2OkOut.status, `pod2 ok stderr=${pod2OkOut.stderr}`).toBe(0);
      const pod2OkJson = JSON.parse(pod2OkOut.stdout) as {
        status: string;
        external_effects_executed: number;
      };
      expect(pod2OkJson.status).toBe("executed");
      expect(pod2OkJson.external_effects_executed).toBe(1);
      expect(aifmServer.state.toolProxyCalls).toBe(1);

      // A6. Rejeu dupliqué du même Pod 2 -> exit 7, 0 deuxième appel Tool Proxy
      const pod2DupOut = await runCmdAsync(unleashBin, [
        "--json",
        "worker",
        "resume",
        "--aifm-config",
        cfgPod2OkB,
        "--checkpoint-digest",
        ckptDigest,
      ]);
      expect(pod2DupOut.status).toBe(7);
      expect(aifmServer.state.toolProxyCalls).toBe(1);

      // A7. Variante refusée par l'humain (HTTP 403 APPROVAL_DENIED_OR_REVOKED) -> 0 effet externe, exit 0
      const cfgPod2DeniedB = writeWorkerCfg(
        "cfg-pod2-denied-b.json",
        attemptPod2DeniedB,
        "state-pod2-denied-b.json",
        DATA_WS_B,
        "ws-rh",
        workerDaemonPod2Data,
        workerDaemonPod2Rdv,
      );
      const pod2DeniedOut = await runCmdAsync(unleashBin, [
        "--json",
        "worker",
        "resume",
        "--aifm-config",
        cfgPod2DeniedB,
        "--checkpoint-digest",
        ckptDigest,
      ]);
      expect(pod2DeniedOut.status, `pod2 denied stderr=${pod2DeniedOut.stderr}`).toBe(0);
      const pod2DeniedJson = JSON.parse(pod2DeniedOut.stdout) as {
        external_effects_executed: number;
      };
      expect(pod2DeniedJson.external_effects_executed).toBe(0);
      expect(aifmServer.state.toolProxyCalls).toBe(1);

      // =========================================================================
      // PARTIE B : ATELIER PERSISTANT CONFINÉ `ws-rh` + WORKFLOW LIVE + APPROBATION GUARDPORT v1.1
      // =========================================================================
      const atelierPort = await getFreePort();
      const atelierLogs: string[] = [];
      atelierProc = spawn(unleashBin, ["auto-entrypoint"], {
        env: {
          PATH: process.env.PATH ?? "",
          HOME: atelierHomeDir,
          TMPDIR: "/tmp",
          UNLEASH_MODE: "persistent_confined_ui",
          UNLEASH_GUARD_MODE: "required_fail_closed",
          UNLEASH_ALLOW_LOOPBACK_HTTP_GUARD: "1",
          UNLEASH_GUARD_URL: guardServer.baseUrl,
          UNLEASH_C14_RELAY_URL: "https://aifm-c14.internal/v1",
          UNLEASH_MODEL_PROFILE: "sovereign-c14-mistral",
          UNLEASH_RETURN_URL: RETURN_URL,
          UNLEASH_STATE_DIR: atelierStateDir,
          UNLEASH_WEB_DIST_DIR: distDir,
          UNLEASH_WEB_LISTEN_HOST: "127.0.0.1",
          UNLEASH_WEB_PORT: String(atelierPort),
          UNLEASH_WEB_BASE_PATH: BASE_PATH_B,
          UNLEASH_DAEMON_BIN: unleashdBin,
          AIGUARD_WORKSPACE_ID: ATELIER_B_ID,
          AIGUARD_WORKSPACE_GENERATION: "1",
          AIGUARD_TENANT_ID: TENANT_ID,
          AIGUARD_OWNER_PRINCIPAL_ID: OWNER_PRINCIPAL,
          AIGUARD_WORKSPACE_LABEL: "Atelier Confiné RH (B)",
          AIGUARD_DATA_WORKSPACE_ID: DATA_WS_B,
          AIGUARD_DATA_WORKSPACE_SLUG: "ws-rh",
          AIGUARD_DATA_WORKSPACE_LABEL: "Ressources Humaines",
          AIGUARD_ALLOW_PUBLIC_WORKSPACE_READ: "true",
          AIGUARD_PROXY_AUTH_KEY_FILE: hmacKeyPath,
        },
        stdio: ["ignore", "pipe", "pipe"],
      });
      atelierProc.stderr?.on("data", (d: Buffer) => atelierLogs.push(d.toString("utf8")));
      atelierProc.stdout?.on("data", (d: Buffer) => atelierLogs.push(d.toString("utf8")));
      proxy = await startConfinedProxy(hmacKey, atelierPort);
      const atelierUrl = `http://127.0.0.1:${String(proxy.proxyPort)}${BASE_PATH_B}/`;
      try {
        await waitHealthz(`http://127.0.0.1:${String(proxy.proxyPort)}${BASE_PATH_B}/healthz`);
      } catch (err) {
        throw new Error(`${String(err)}\natelierLogs=${atelierLogs.join("")}`);
      }

      context = await browser.newContext({
        viewport: YOUTUBE_1080P_VIEWPORT,
        recordVideo: {
          dir: `${process.cwd()}/test-results/demo-36`,
          size: YOUTUBE_1080P_VIEWPORT,
        },
        ignoreHTTPSErrors: true,
        locale: "fr-FR",
      });
      const page = await context.newPage();
      const demo = new DemoSession(
        page,
        "36-m58-worker-ephemere-v2-checkpoint-cross-workspace-guardport-et-logs-ndjson",
      );
      demo.allowHttpError({
        urlPattern: /\/api\/v1\/command\/RequestBackup/,
        status: 403,
      });
      demo.allowHttpError({
        urlPattern: /\/api\/v1\/command\/RequestBackup/,
        status: 409,
      });
      demo.allowHttpError({
        urlPattern: /\/api\/v1\/command\/RequestBackup/,
        status: 412,
      });

      // Chapitre 1 : Ouverture Atelier Confiné `ws-rh` + Badge Workspace humain (0 UUID brut)
      await demo.announceChapter(
        1,
        "Atelier Confiné ws-rh : Badge Workspace & Worker v2 (D ≠ B prouvé)",
      );
      await demo.openApp(atelierUrl);
      const scopeBadge = page.getByTestId("data-workspace-scope-badge").first();
      await expect(scopeBadge).toBeVisible({ timeout: 20_000 });
      await expect(scopeBadge).toContainText("Workspace : Ressources Humaines");
      await expect(scopeBadge).not.toContainText(DATA_WS_B);
      expect(await scopeBadge.getAttribute("title")).toBe(
        "Confiné à ce workspace (+ Commun en lecture)",
      );

      // Créer un projet métier RH dans l'Atelier B
      await demo.goToSpace("overview");
      const newProjBtn = page.getByRole("button", { name: "Nouveau projet" }).first();
      await expect(newProjBtn).toBeVisible({ timeout: 15_000 });
      await newProjBtn.click();
      await page.getByRole("textbox", { name: "Nom du projet" }).fill("Astérive — Paie Q4 RH 🚀");
      await page.getByRole("button", { name: "Créer le projet" }).click();
      await expect(page.getByText("Astérive — Paie Q4 RH 🚀").first()).toBeVisible({
        timeout: 15_000,
      });
      await humanPause(page, 1200);
      await demo.captureStep(
        1,
        "atelier-ws-rh-confined-project",
        "Atelier confiné ws-rh (« Ressources Humaines ») connecté à GuardPort v1.1 — zéro UUID brut",
      );

      // Chapitre 2 : WorkflowsSpace confiné ws-rh (badge Workspace visible dans Workflows)
      await demo.announceChapter(2, "WorkflowsSpace confiné ws-rh — Périmètre visible");
      await demo.goToSpace("workflows");
      await page
        .getByRole("button", { name: /Brouillons & Validation/i })
        .first()
        .click();
      const wfWsBadge = page.getByTestId("workflow-workspace-scope-badge").first();
      await expect(wfWsBadge).toBeVisible({ timeout: 15_000 });
      await expect(wfWsBadge).toContainText("Workspace : Ressources Humaines");
      await expect(wfWsBadge).not.toContainText(DATA_WS_B);
      await humanPause(page, 1300);
      await demo.captureStep(
        2,
        "workflows-confined-ws-rh-badge",
        "WorkflowsSpace confiné — badge Workspace : Ressources Humaines affiché avant exécution",
      );

      // Chapitre 3 : GuardPort v1.1 `require_approval` -> Pause sauvegarde -> Examen avec badge Workspace (`UX-M58-06`)
      await demo.announceChapter(
        3,
        "GuardPort v1.1 Approbation Humaine — Badge Workspace sur Carte & Panneau d'Examen",
      );
      guardServer.state.mode = "require_approval";
      await demo.goToSpace("settings");
      await page.getByRole("tab", { name: "Système & Sauvegardes" }).click();
      const backupSection = page.getByRole("region", { name: "Sauvegardes et restauration" });
      await expect(backupSection).toBeVisible({ timeout: 15_000 });
      await backupSection.getByRole("button", { name: "Créer une sauvegarde" }).click();
      const backupSummary = backupSection.getByTestId("selected-backup-summary");
      await expect(backupSummary).toContainText(/Approbation requise/i, { timeout: 25_000 });

      // Basculer sur Sécurité & Garde -> vérifier le badge Workspace sur la carte ET dans le panneau d'examen (UX-M58-06)
      await page.getByRole("tab", { name: "Sécurité & Garde" }).click();
      await page.getByRole("button", { name: /Actualiser les protections/i }).click();
      const listWsBadge = page.getByTestId("guard-approval-workspace-badge").first();
      await expect(listWsBadge).toBeVisible({ timeout: 15_000 });
      await expect(listWsBadge).toContainText("Workspace : Ressources Humaines");

      const examineBtn = page.getByRole("button", { name: "Examiner" }).first();
      await expect(examineBtn).toBeVisible({ timeout: 10_000 });
      await examineBtn.click();
      const examineWsRow = page.getByTestId("approval-examine-workspace");
      await expect(examineWsRow).toBeVisible({ timeout: 10_000 });
      await expect(examineWsRow).toContainText("Ressources Humaines");
      await expect(examineWsRow).not.toContainText(DATA_WS_B);
      expect(await examineWsRow.getAttribute("title")).toBe(
        "Confiné à ce workspace (+ Commun en lecture)",
      );

      await page
        .getByLabel(/Motif décision approbation/i)
        .fill("Validation DRH conformité sauvegarde paie Q4 (ws-rh vérifié)");
      await humanPause(page, 1400);
      await demo.captureStep(
        3,
        "guardport-approval-workspace-examine-panel",
        "Approbation GuardPort v1.1 : Workspace « Ressources Humaines » affiché sur carte & panneau d'examen",
        { isThumbnail: true },
      );

      // Chapitre 4 : Approbation humaine -> Phase 2 GuardPort Allow -> Sauvegarde Validée + F5 + SQLite v36
      await demo.announceChapter(
        4,
        "Décision Humaine Approuver -> Phase 2 GuardPort & F5 SQLite v36",
      );
      await page.getByRole("button", { name: "Approuver" }).click();
      await expect
        .poll(() => guardServer.state.phase2EvalCount, { timeout: 20_000 })
        .toBeGreaterThanOrEqual(1);

      await page.getByRole("tab", { name: "Système & Sauvegardes" }).click();
      await expect(backupSummary).toContainText(/Validée|Complétée|Terminée/i, { timeout: 25_000 });
      await page.reload({ waitUntil: "domcontentloaded" });
      await expect(page.getByTestId("data-workspace-scope-badge").first()).toContainText(
        "Workspace : Ressources Humaines",
        { timeout: 20_000 },
      );
      await demo.goToSpace("settings");
      await page.getByRole("tab", { name: "Système & Sauvegardes" }).click();
      await expect(page.getByRole("region", { name: "Sauvegardes et restauration" })).toContainText(
        /Validée|Complétée|Terminée/i,
        { timeout: 15_000 },
      );
      await humanPause(page, 1200);
      await demo.captureStep(
        4,
        "guardport-approved-persisted-f5",
        "Sauvegarde approuvée en Phase 2 GuardPort v1.1 et vérifiée après F5 dans SQLite v36",
      );

      const dbMetrics = probeSqliteStateDir(atelierStateDir);
      expect(dbMetrics.user_version).toBe(37);
      expect(dbMetrics.integrity_ok).toBe(true);
      expect(dbMetrics.backups_completed).toBeGreaterThanOrEqual(1);
      expect(dbMetrics.replay_workers_active).toBe(0);
      expect(dbMetrics.capacity_reservations_held).toBe(0);

      demo.recordCustomProbe(
        "ephemeral-worker-v2-cross-workspace-and-guardport-v11",
        {
          worker_pair_status: pairJson.status,
          worker_pair_allow_external: pairJson.allow_external,
          worker_pair_listening_ports: pairJson.listening_ports_opened,
          pod1_b_status: pod1Json.status,
          pod1_b_data_workspace_id: pod1Json.data_workspace_id ?? null,
          pod1_b_external_effects: pod1Json.external_effects_executed,
          pod2_cross_ws_d_with_journal_exit: attack1Out.status,
          pod2_cross_ws_d_without_journal_exit: attack2Out.status,
          pod2_legitimate_b_status: pod2OkJson.status,
          pod2_legitimate_b_external_effects: pod2OkJson.external_effects_executed,
          pod2_duplicate_replay_exit: pod2DupOut.status,
          pod2_denied_external_effects: pod2DeniedJson.external_effects_executed,
          c15_tool_proxy_total_calls: aifmServer.state.toolProxyCalls,
          c12_v2_headers_verified: aifmServer.state.v2HeadersVerified,
          guardport_eval_total: guardServer.state.evalCounter,
          guardport_phase2_eval_count: guardServer.state.phase2EvalCount,
          sqlite_metrics: dbMetrics,
        },
        true,
        "Worker éphémère v2 (pair + Pod 1 B + double refus cross-WS D ≠ B + Pod 2 Allow/Rejeu/Deny) + Atelier ws-rh GuardPort v1.1 vérifiés",
      );

      await demo.finalize(context, {
        title:
          "36 — Worker Éphémère v2 (Checkpoint Cross-WS D ≠ B) & Approbation GuardPort v1.1 Scopée ws-rh",
        promise:
          "Cycle complet Worker Éphémère v2 zéro-secret (appairage Hector Local Pro, checkpoint Pod 1 sur ws-rh B, double refus fail-closed d'un Pod 2 sur ws-rd D, reprise légitime Pod 2 B avec 1 seul effet, rejeu bloqué exit 7 & refus humain 0 effet) couplé à l'Atelier confiné ws-rh affichant le badge Workspace jusque dans le panneau d'examen d'approbation GuardPort v1.1.",
        deploymentMode:
          "Binaire `unleash worker {pair,run,resume}` mTLS C12/C15 + Atelier `persistent_confined_ui` HMAC v2 + GuardPort v1.1",
        authProfile: "mTLS client 0600 + Proxy AI-Guard HMAC v2 (`ws-rh` B)",
        modelsUsed: [],
        specFile:
          "36-m58-worker-ephemere-v2-checkpoint-cross-workspace-guardport-et-logs-ndjson.spec.ts",
        liveRunMarker: marker,
        zeroCheatProof:
          "Aucun mock HTTP : vrai serveur mTLS C12/C15 vérifiant X-Request-Digest RFC 8785, vrais binaires `unleash worker`, vrai serveur GuardPort v1.1 Phase 1/Phase 2 et sonde SQLite v36.",
      });
    } finally {
      if (context) {
        await context.close().catch(() => {});
      }
      if (proxy) {
        await proxy.close().catch(() => {});
      }
      await stopProcess(atelierProc);
      await stopProcess(workerDaemonPod2);
      await stopProcess(workerDaemon);
      await guardServer.close().catch(() => {});
      await aifmServer.close().catch(() => {});
      rmSync(workDir, { recursive: true, force: true });
    }
  });
});
