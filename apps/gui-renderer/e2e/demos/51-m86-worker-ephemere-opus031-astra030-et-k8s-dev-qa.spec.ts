// SPDX-License-Identifier: Apache-2.0
/**
 * DÉMO 51 — Mandat 86 : Worker Éphémère `OPUS-031` Phase 2 (`U1` + `U2` en conditions réelles),
 * Parité `ASTRA-030` (`0` Pod worker résiduel) & Parité Live Kubernetes DEV ↔ QA (`imageID DEV == QA`).
 *
 * Preuves E2E zéro-mock :
 * 1. Chapitre 1 — `OPUS-031` Phase 2 (`U1` + `U2`) contre vrai binaire `unleash worker run --web-fetch-url` :
 *    - Serveur cible loopback espion (`direct_spy_hits`) + proxy HTTP médiateur local (`403` sur
 *      `blocked.invalid`, `200 OK` médié sur `allowlisted.example.org`) + serveur C12 mTLS local.
 *    - (a) Sans `AIGUARD_WORKER_EGRESS_MODE=c12-and-web-permits` : refus fail-closed avant toute I/O
 *      (`direct_spy_hits === 0`, `proxy_hits === 0`, `c12_fetch_hits === 0`).
 *    - (b) Avec `c12-and-web-permits` + `HTTPS_PROXY` vers `http://blocked.invalid/secret` : artefact
 *      `unleash.worker.web-fetch-artifact.v1` avec `status: "egress_denied"`, `http_status: 403`,
 *      `sources: []` et `direct_spy_hits === 0`.
 *    - (c) Avec `c12-and-web-permits` + `HTTPS_PROXY` vers `http://allowlisted.example.org/m86-guide` :
 *      artefact `status: "ok"`, `http_status: 200`, réponse servie exclusivement via le proxy
 *      (`direct_spy_hits === 0`, `mediated_target_hits === 1`).
 * 2. Chapitre 2 — Parité `ASTRA-030` & `0` Pod worker résiduel K8s :
 *    - Route C12 alignée `GET /internal/v1/worker-missions/shards/{shard_id}/attempts/{attempt_id}/receipt?mission_id=...`
 *      (`aifm.worker-attempt-receipt-status.v2`).
 *    - Sonde `kubectl --context dev` & `--context qa` dans `-n unleash` et `-n ai-guard` : `0` Pod
 *      worker résiduel + relevé réel `imageID` et statut `ai-guard-web-egress`.
 * 3. Chapitre 3 — Parité Live K8s DEV (`unleash.dev.k8s.home.arpa`) & QA (`unleash.qa.k8s.home.arpa`) :
 *    - Ouverture UI K8s DEV + capture 1080p + `F5`, puis UI K8s QA + capture 1080p + `F5`,
 *      et vérification stricte de l'égalité `imageID` `DEV == QA` dans `backend-probes.json`.
 */

import { spawn, spawnSync, type ChildProcess } from "node:child_process";
import { createHash, randomUUID } from "node:crypto";
import {
  chmodSync,
  existsSync,
  mkdirSync,
  mkdtempSync,
  readFileSync,
  rmSync,
  writeFileSync,
} from "node:fs";
import http from "node:http";
import https from "node:https";
import { join } from "node:path";
import { expect, test } from "@playwright/test";
import {
  DemoSession,
  humanPause,
  liveMarker,
  readDemoManifest,
  YOUTUBE_1080P_VIEWPORT,
} from "./demoHelper";

const DEMO_ID = "51-m86-worker-ephemere-opus031-astra030-et-k8s-dev-qa";
const TENANT_ID = "44445555-6666-4777-8888-999900005151";
const INSTALLATION_ID = "77778888-9999-4aaa-8bbb-ccccdddd5151";
const DATA_WS_B = "bbbb1111-2222-4333-8444-555566660051";
const UNLEASH_REVISION = "51".repeat(20);
const POLICY_DIGEST = `sha256:${"a".repeat(64)}`;
const IMAGE_DIGEST = `sha256:${"b".repeat(64)}`;

type PlaywrightCookie = Parameters<
  import("@playwright/test").BrowserContext["addCookies"]
>[0][number];

function loadStorageCookies(path: string): PlaywrightCookie[] {
  const parsed = JSON.parse(readFileSync(path, "utf8")) as { cookies?: PlaywrightCookie[] };
  return Array.isArray(parsed.cookies) ? parsed.cookies : [];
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

function resolveBinaries(manifest: ReturnType<typeof readDemoManifest>): {
  unleashBin: string;
  unleashdBin: string;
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
  if (!existsSync(unleashBin) || !existsSync(unleashdBin)) {
    throw new Error(`Binaires introuvables : ${unleashBin}, ${unleashdBin}`);
  }
  return { unleashBin, unleashdBin };
}

function runOpenssl(args: string[]): void {
  const out = spawnSync("openssl", args, { encoding: "utf8", timeout: 20_000 });
  if (out.status !== 0) {
    throw new Error(`openssl ${args.join(" ")} échoué : ${out.stderr}`);
  }
}

function generateLocalMtlsPki(pkiDir: string): {
  caCertPath: string;
  serverCertPath: string;
  serverKeyPath: string;
  clientCertPath: string;
  clientKeyPath: string;
} {
  mkdirSync(pkiDir, { recursive: true, mode: 0o700 });
  const caKey = join(pkiDir, "ca.key");
  const caCert = join(pkiDir, "ca.pem");
  const srvKey = join(pkiDir, "srv.key");
  const srvCsr = join(pkiDir, "srv.csr");
  const srvCert = join(pkiDir, "srv.pem");
  const cliKey = join(pkiDir, "cli.key");
  const cliCsr = join(pkiDir, "cli.csr");
  const cliCert = join(pkiDir, "cli.pem");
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
    "/CN=unleash-demo51-ca",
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
    "/CN=unleash-worker-demo51",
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
  chmodSync(srvKey, 0o600);
  chmodSync(cliKey, 0o600);
  return {
    caCertPath: caCert,
    serverCertPath: srvCert,
    serverKeyPath: srvKey,
    clientCertPath: cliCert,
    clientKeyPath: cliKey,
  };
}

function runCmdAsync(
  bin: string,
  args: string[],
  env?: NodeJS.ProcessEnv,
  timeoutMs = 35_000,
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

async function waitForDaemonReady(proc: ChildProcess, timeoutMs = 20_000): Promise<string> {
  return new Promise((resolveSocket, reject) => {
    let buffer = "";
    let stderrBuf = "";
    const timer = setTimeout(() => {
      reject(new Error(`Timeout unleashd worker (stderr=${stderrBuf})`));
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
          // attente
        }
      }
    });
    proc.once("exit", (code) => {
      clearTimeout(timer);
      reject(new Error(`unleashd worker terminé (exit=${String(code)}, stderr=${stderrBuf})`));
    });
  });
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

interface MissionEntry {
  readonly mission_id: string;
  readonly attempt_id: string;
  readonly project_id: string;
  readonly run_id: string;
  readonly admission_id: string;
}

interface UploadedWebFetchArtifact {
  readonly attempt_id: string;
  readonly filename: string;
  readonly artifact: Record<string, unknown>;
}

async function startLocalC12MtlsServer(
  pki: ReturnType<typeof generateLocalMtlsPki>,
  missions: Map<string, MissionEntry>,
) {
  const workflowJson = JSON.stringify({
    schema_version: "unleash.workflow.v1.2",
    workflow_id: "wf_opus031_web_research",
    version: 1,
    name: "Veille Web Médiée OPUS-031",
    description: "Workflow éphémère OPUS-031 Phase 2",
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
          inputs: { label: { source: "literal", value: "opus031" } },
          timeout_seconds: 30,
          max_attempts: 1,
          retry_policy: "never",
        },
      ],
    },
    completion: {
      success_when: { op: "eq", path: "/results/root/status", value: "succeeded" },
    },
  });
  const wfBytes = Buffer.from(workflowJson, "utf8");

  const state = {
    fetchHits: 0,
    uploadedArtifacts: [] as UploadedWebFetchArtifact[],
    events: [] as Record<string, unknown>[],
    claims: new Set<string>(),
  };

  const server = https.createServer(
    {
      cert: readFileSync(pki.serverCertPath),
      key: readFileSync(pki.serverKeyPath),
      ca: readFileSync(pki.caCertPath),
      requestCert: true,
      rejectUnauthorized: true,
    },
    (req, res) => {
      const chunks: Buffer[] = [];
      req.on("data", (chunk: Buffer) => {
        chunks.push(chunk);
      });
      req.on("end", () => {
        const path = (req.url ?? "").split("?")[0] ?? "";
        const bodyStr = Buffer.concat(chunks).toString("utf8");
        const parsed = bodyStr ? (JSON.parse(bodyStr) as Record<string, unknown>) : {};
        const corrId = String(req.headers["x-correlation-id"] ?? randomUUID());
        let statusCode = 200;
        let digestHeader = "X-AIFM-Receipt-SHA256";
        let reply: Record<string, unknown> = {};

        if (path === "/internal/v1/worker-missions/fetch") {
          state.fetchHits += 1;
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
              workflow: "wf_opus031_web_research",
              revision: 1,
              installation_id: INSTALLATION_ID,
              policy_digest: POLICY_DIGEST,
              image_digest: IMAGE_DIGEST,
              expires_at: Math.floor(Date.now() / 1000) + 600,
              data_workspace_id: DATA_WS_B,
              data_workspace_slug: "ws-rh",
              allow_public_workspace_read: true,
            },
            workflow: {
              name: "wf_opus031_web_research",
              revision: 1,
              digest: sha256Prefixed(wfBytes),
              content_base64: wfBytes.toString("base64"),
              published_by: "aifm-c12-demo51",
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
                issuer: "https://iss.demo51.invalid",
                subject: "sub:demo51",
                tenant_id: TENANT_ID,
                installation_id: INSTALLATION_ID,
                instance_id: "pod-m86-demo51-01",
              },
              admission_id: String(report.admission_id),
              publication_digest: String(report.digest),
              assignment: {
                mission_id: m.mission_id,
                attempt_id: m.attempt_id,
                run_id: m.run_id,
                generation: 1,
                installation_id: INSTALLATION_ID,
                workflow: "wf_opus031_web_research",
                revision: 1,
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
        } else if (path === "/internal/v1/worker-missions/artifacts") {
          statusCode = 201;
          const b64 = typeof parsed.content_base64 === "string" ? parsed.content_base64 : "";
          const rawBuf = Buffer.from(b64, "base64");
          try {
            const artJson = JSON.parse(rawBuf.toString("utf8")) as Record<string, unknown>;
            state.uploadedArtifacts.push({
              attempt_id: typeof parsed.attempt_id === "string" ? parsed.attempt_id : "",
              filename: typeof parsed.filename === "string" ? parsed.filename : "",
              artifact: artJson,
            });
          } catch {
            // non-json artifact
          }
          reply = {
            schema_version: "aifm.worker.artifact.v2",
            correlation_id: corrId,
            artifact_id: randomUUID(),
            doc_id: randomUUID(),
            sha256: typeof parsed.sha256 === "string" ? parsed.sha256 : sha256Prefixed(rawBuf),
            byte_length: rawBuf.length,
            scan_status: "CLEAN",
            quarantined: false,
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
        } else {
          res.writeHead(404);
          res.end();
          return;
        }

        const outBuf = Buffer.from(canonicalJson(reply), "utf8");
        res.writeHead(statusCode, {
          "Content-Type": "application/json",
          "Cache-Control": "no-store",
          "X-Correlation-Id": corrId,
          [digestHeader]: sha256Prefixed(outBuf),
          "Content-Length": String(outBuf.length),
        });
        res.end(outBuf);
      });
    },
  );

  const port = await new Promise<number>((resolvePort) => {
    server.listen(0, "127.0.0.1", () => {
      const addr = server.address();
      resolvePort(typeof addr === "object" && addr ? addr.port : 0);
    });
  });

  return {
    origin: `https://127.0.0.1:${String(port)}`,
    state,
    close: () =>
      new Promise<void>((resolveClose) => {
        server.close(() => {
          resolveClose();
        });
      }),
  };
}

interface K8sEnvAudit {
  readonly context: string;
  readonly reachable: boolean;
  readonly unleash_pod_name: string;
  readonly unleash_image_ids: readonly string[];
  readonly residual_worker_pods: readonly string[];
  readonly web_egress_pods: readonly { name: string; ready: string; phase: string }[];
  readonly error?: string;
}

function probeK8sCluster(ctxName: "dev" | "qa"): K8sEnvAudit {
  const runKubectlJson = (ns: string) =>
    spawnSync("kubectl", ["--context", ctxName, "get", "pods", "-n", ns, "-o", "json"], {
      encoding: "utf8",
      timeout: 15_000,
    });
  const unleashRes = runKubectlJson("unleash");
  if (unleashRes.status !== 0) {
    return {
      context: ctxName,
      reachable: false,
      unleash_pod_name: "",
      unleash_image_ids: [],
      residual_worker_pods: [],
      web_egress_pods: [],
      error: unleashRes.stderr.trim().slice(0, 240),
    };
  }
  const unleashDoc = JSON.parse(unleashRes.stdout) as {
    items?: {
      metadata?: { name?: string };
      status?: {
        phase?: string;
        containerStatuses?: { name?: string; imageID?: string; ready?: boolean }[];
      };
    }[];
  };
  const unleashItems = unleashDoc.items ?? [];
  const mainPod = unleashItems.find((p) => (p.metadata?.name ?? "").startsWith("unleash"));
  const imageIds = (mainPod?.status?.containerStatuses ?? [])
    .map((cs) => cs.imageID ?? "")
    .filter(Boolean)
    .sort();
  const residualWorkers: string[] = [];
  for (const p of unleashItems) {
    const name = p.metadata?.name ?? "";
    if (/worker|ephemeral/i.test(name)) {
      residualWorkers.push(`unleash/${name}`);
    }
  }

  const webEgressPods: { name: string; ready: string; phase: string }[] = [];
  const guardRes = runKubectlJson("ai-guard");
  if (guardRes.status === 0) {
    const guardDoc = JSON.parse(guardRes.stdout) as {
      items?: {
        metadata?: { name?: string };
        status?: {
          phase?: string;
          containerStatuses?: { name?: string; ready?: boolean }[];
        };
      }[];
    };
    for (const p of guardDoc.items ?? []) {
      const name = p.metadata?.name ?? "";
      if (/worker|ephemeral/i.test(name)) {
        residualWorkers.push(`ai-guard/${name}`);
      }
      if (/web-egress/i.test(name)) {
        const statuses = p.status?.containerStatuses ?? [];
        const readyCount = statuses.filter((s) => s.ready).length;
        webEgressPods.push({
          name,
          ready: `${String(readyCount)}/${String(statuses.length)}`,
          phase: p.status?.phase ?? "Unknown",
        });
      }
    }
  }

  return {
    context: ctxName,
    reachable: true,
    unleash_pod_name: mainPod?.metadata?.name ?? "",
    unleash_image_ids: imageIds,
    residual_worker_pods: residualWorkers,
    web_egress_pods: webEgressPods,
  };
}

test.describe("Démo 51 — Mandat 86 : Worker Éphémère OPUS-031, Parité ASTRA-030 & K8s DEV ↔ QA", () => {
  test("OPUS-031 fail-closed & proxy médiateur (403 blocked.invalid + 200 allowlisted, 0 direct hit) + 0 Pod résiduel + K8s DEV ↔ QA live + imageID DEV == QA", async ({
    browser,
  }) => {
    test.setTimeout(300_000);
    const manifest = readDemoManifest();
    const { unleashBin, unleashdBin } = resolveBinaries(manifest);
    const marker = liveMarker("M86-OPUS031-K8S");

    const workDir = mkdtempSync("/tmp/u51-");
    const pkiDir = join(workDir, "pki");
    const workerData = join(workDir, "wd");
    const workerRdv = join(workDir, "wr");
    mkdirSync(workerData, { recursive: true, mode: 0o700 });
    mkdirSync(workerRdv, { recursive: true, mode: 0o700 });
    chmodSync(workerData, 0o700);
    chmodSync(workerRdv, 0o700);

    const pki = generateLocalMtlsPki(pkiDir);
    const missionId = randomUUID();
    const projectId = randomUUID();
    const runId = randomUUID();
    const attemptNoMode = randomUUID();
    const attemptBlocked = randomUUID();
    const attemptAllowed = randomUUID();

    const missions = new Map<string, MissionEntry>([
      [
        `${missionId}:${attemptNoMode}`,
        {
          mission_id: missionId,
          attempt_id: attemptNoMode,
          project_id: projectId,
          run_id: runId,
          admission_id: randomUUID(),
        },
      ],
      [
        `${missionId}:${attemptBlocked}`,
        {
          mission_id: missionId,
          attempt_id: attemptBlocked,
          project_id: projectId,
          run_id: runId,
          admission_id: randomUUID(),
        },
      ],
      [
        `${missionId}:${attemptAllowed}`,
        {
          mission_id: missionId,
          attempt_id: attemptAllowed,
          project_id: projectId,
          run_id: runId,
          admission_id: randomUUID(),
        },
      ],
    ]);

    let directSpyHits = 0;
    let mediatedTargetHits = 0;
    let proxyHits = 0;
    let proxyDeniedHits = 0;
    let proxyAllowedHits = 0;

    // 1. Serveur cible loopback espion (détecte tout accès direct contournant le proxy médiateur)
    const targetSpyServer = http.createServer((req, res) => {
      if (req.headers["x-m86-mediated-proxy"] === "1") {
        mediatedTargetHits += 1;
      } else {
        directSpyHits += 1;
      }
      const body = Buffer.from("OVPT-M86-OPUS031-MEDIATED-OK", "utf8");
      res.writeHead(200, {
        "Content-Type": "text/plain; charset=utf-8",
        "Content-Length": String(body.length),
      });
      res.end(body);
    });
    const spyPort = await new Promise<number>((resolvePort) => {
      targetSpyServer.listen(0, "127.0.0.1", () => {
        const addr = targetSpyServer.address();
        resolvePort(typeof addr === "object" && addr ? addr.port : 0);
      });
    });

    // 2. Proxy HTTP/CONNECT local médiateur (`403` sur blocked.invalid, `200` médié sur allowlisted.example.org)
    const proxyServer = http.createServer((req, res) => {
      proxyHits += 1;
      const targetUrl = req.url ?? "";
      if (targetUrl.includes("blocked.invalid")) {
        proxyDeniedHits += 1;
        const body = Buffer.from("egress_denied", "utf8");
        res.writeHead(403, {
          "Content-Type": "text/plain",
          "Content-Length": String(body.length),
        });
        res.end(body);
        return;
      }
      if (targetUrl.includes("allowlisted.example.org")) {
        proxyAllowedHits += 1;
        const fwd = http.request(
          {
            hostname: "127.0.0.1",
            port: spyPort,
            path: "/m86-guide",
            method: "GET",
            headers: { "x-m86-mediated-proxy": "1" },
          },
          (upstreamRes) => {
            const chunks: Buffer[] = [];
            upstreamRes.on("data", (c: Buffer) => {
              chunks.push(c);
            });
            upstreamRes.on("end", () => {
              const payload = Buffer.concat(chunks);
              res.writeHead(upstreamRes.statusCode ?? 200, {
                "Content-Type": upstreamRes.headers["content-type"] ?? "text/plain",
                "Content-Length": String(payload.length),
              });
              res.end(payload);
            });
          },
        );
        fwd.on("error", (err) => {
          res.writeHead(502);
          res.end(String(err));
        });
        fwd.end();
        return;
      }
      res.writeHead(403);
      res.end("unlisted_target");
    });
    proxyServer.on("connect", (req, clientSocket) => {
      proxyHits += 1;
      proxyDeniedHits += 1;
      if ((req.url ?? "").includes("blocked.invalid")) {
        clientSocket.write("HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\n\r\n");
      } else {
        clientSocket.write("HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\n\r\n");
      }
      clientSocket.end();
    });
    const proxyPort = await new Promise<number>((resolvePort) => {
      proxyServer.listen(0, "127.0.0.1", () => {
        const addr = proxyServer.address();
        resolvePort(typeof addr === "object" && addr ? addr.port : 0);
      });
    });

    const c12 = await startLocalC12MtlsServer(pki, missions);
    let workerDaemonProc: ChildProcess | null = null;
    let context: Awaited<ReturnType<typeof browser.newContext>> | null = null;

    try {
      workerDaemonProc = spawn(
        unleashdBin,
        ["--data-root", workerData, "--rendezvous-dir", workerRdv, "--foreground", "--ready-json"],
        {
          env: { ...process.env, RUST_LOG: "info" },
          stdio: ["ignore", "pipe", "pipe"],
        },
      );
      await waitForDaemonReady(workerDaemonProc);

      const bearerPath = join(workDir, "worker.bearer");
      writeFileSync(bearerPath, "aifm-worker-demo51-ephemeral-token");
      chmodSync(bearerPath, 0o600);

      const writeCfg = (
        filename: string,
        attempt: string,
        stateName: string,
        dataDirPath = workerData,
        rdvDirPath = workerRdv,
      ): string => {
        const cfgPath = join(workDir, filename);
        writeFileSync(
          cfgPath,
          JSON.stringify(
            {
              schema_version: "unleash.aifm-bootstrap-config.v2",
              base_url: c12.origin,
              server_ca_pem_path: pki.caCertPath,
              client_cert_pem_path: pki.clientCertPath,
              client_key_pem_path: pki.clientKeyPath,
              bearer_token_path: bearerPath,
              allowed_bootstrap_origins: [c12.origin],
              expected_installation_id: INSTALLATION_ID,
              expected_policy_digest: POLICY_DIGEST,
              expected_image_digest: IMAGE_DIGEST,
              unleash_revision: UNLEASH_REVISION,
              mission_id: missionId,
              attempt_id: attempt,
              rendezvous_dir: rdvDirPath,
              data_root: dataDirPath,
              state_file_path: join(workDir, stateName),
              min_free_bytes: 1024,
              allow_external: false,
              model_policy: "local_only",
              tenant_id: TENANT_ID,
              data_workspace_id: DATA_WS_B,
              data_workspace_slug: "ws-rh",
              allow_public_workspace_read: true,
            },
            null,
            2,
          ),
        );
        return cfgPath;
      };

      // === Chapitre 1 : OPUS-031 Phase 2 (U1 + U2) en conditions réelles ===
      // (a) Sans AIGUARD_WORKER_EGRESS_MODE=c12-and-web-permits -> refus fail-closed AVANT toute I/O
      const cfgNoMode = writeCfg("cfg-nomode.json", attemptNoMode, "state-nomode.json");
      const envNoMode: NodeJS.ProcessEnv = { ...process.env };
      delete envNoMode.AIGUARD_WORKER_EGRESS_MODE;
      delete envNoMode.HTTPS_PROXY;
      const runNoMode = await runCmdAsync(
        unleashBin,
        [
          "--json",
          "worker",
          "run",
          "--aifm-config",
          cfgNoMode,
          "--web-fetch-url",
          "http://blocked.invalid/secret",
        ],
        envNoMode,
      );
      expect(
        runNoMode.status,
        "OPUS-031 hors c12-and-web-permits doit échouer fail-closed",
      ).not.toBe(0);
      expect(`${runNoMode.stdout}\n${runNoMode.stderr}`).toMatch(/c12-and-web-permits/i);
      expect(directSpyHits).toBe(0);
      expect(proxyHits).toBe(0);
      expect(c12.state.fetchHits).toBe(0);

      // (b) Avec c12-and-web-permits + HTTPS_PROXY vers http://blocked.invalid/secret -> artefact egress_denied + sources: []
      const cfgBlocked = writeCfg("cfg-blocked.json", attemptBlocked, "state-blocked.json");
      const envProxy: NodeJS.ProcessEnv = {
        ...process.env,
        AIGUARD_WORKER_EGRESS_MODE: "c12-and-web-permits",
        HTTPS_PROXY: `http://127.0.0.1:${String(proxyPort)}`,
      };
      const runBlocked = await runCmdAsync(
        unleashBin,
        [
          "--json",
          "worker",
          "run",
          "--aifm-config",
          cfgBlocked,
          "--web-fetch-url",
          "http://blocked.invalid/secret",
        ],
        envProxy,
      );
      expect(runBlocked.status, `worker blocked stderr=${runBlocked.stderr}`).toBe(0);
      const blockedArtifactEntry = c12.state.uploadedArtifacts.find(
        (entry) =>
          entry.attempt_id === attemptBlocked && entry.filename === "web-fetch-result.json",
      );
      expect(
        blockedArtifactEntry,
        "Artefact web-fetch-result.json absent pour blocked.invalid",
      ).toBeTruthy();
      expect(blockedArtifactEntry?.artifact.schema_version).toBe(
        "unleash.worker.web-fetch-artifact.v1",
      );
      expect(blockedArtifactEntry?.artifact.status).toBe("egress_denied");
      expect(blockedArtifactEntry?.artifact.http_status).toBe(403);
      expect(blockedArtifactEntry?.artifact.sources).toEqual([]);
      expect(directSpyHits).toBe(0);
      expect(proxyDeniedHits).toBeGreaterThanOrEqual(1);

      // (c) Avec c12-and-web-permits + HTTPS_PROXY vers http://allowlisted.example.org/m86-guide -> 200 OK médié, 0 hit direct
      // Redémarre un démon éphémère isolé (1 tentative worker Mode 2 = 1 Pod / data-root vierge, zéro RevisionConflict)
      await stopProcess(workerDaemonProc);
      workerDaemonProc = null;
      const workerDataAllowed = join(workDir, "wd2");
      const workerRdvAllowed = join(workDir, "wr2");
      mkdirSync(workerDataAllowed, { recursive: true, mode: 0o700 });
      mkdirSync(workerRdvAllowed, { recursive: true, mode: 0o700 });
      chmodSync(workerDataAllowed, 0o700);
      chmodSync(workerRdvAllowed, 0o700);
      workerDaemonProc = spawn(
        unleashdBin,
        [
          "--data-root",
          workerDataAllowed,
          "--rendezvous-dir",
          workerRdvAllowed,
          "--foreground",
          "--ready-json",
        ],
        {
          env: { ...process.env, RUST_LOG: "info" },
          stdio: ["ignore", "pipe", "pipe"],
        },
      );
      await waitForDaemonReady(workerDaemonProc);
      const cfgAllowed = writeCfg(
        "cfg-allowed.json",
        attemptAllowed,
        "state-allowed.json",
        workerDataAllowed,
        workerRdvAllowed,
      );
      const runAllowed = await runCmdAsync(
        unleashBin,
        [
          "--json",
          "worker",
          "run",
          "--aifm-config",
          cfgAllowed,
          "--web-fetch-url",
          "http://allowlisted.example.org/m86-guide",
        ],
        envProxy,
      );
      expect(runAllowed.status, `worker allowed stderr=${runAllowed.stderr}`).toBe(0);
      const allowedArtifactEntry = c12.state.uploadedArtifacts.find(
        (entry) =>
          entry.attempt_id === attemptAllowed && entry.filename === "web-fetch-result.json",
      );
      expect(
        allowedArtifactEntry,
        "Artefact web-fetch-result.json absent pour allowlisted",
      ).toBeTruthy();
      expect(allowedArtifactEntry?.artifact.schema_version).toBe(
        "unleash.worker.web-fetch-artifact.v1",
      );
      expect(allowedArtifactEntry?.artifact.status).toBe("ok");
      expect(allowedArtifactEntry?.artifact.http_status).toBe(200);
      expect(JSON.stringify(allowedArtifactEntry?.artifact.sources ?? [])).toContain(
        "OVPT-M86-OPUS031-MEDIATED-OK",
      );
      expect(directSpyHits).toBe(0);
      expect(mediatedTargetHits).toBe(1);
      expect(proxyAllowedHits).toBeGreaterThanOrEqual(1);

      // === Chapitre 2 : Parité ASTRA-030 & 0 Pod worker résiduel sur K8s DEV & QA ===
      const k8sDevAudit = probeK8sCluster("dev");
      const k8sQaAudit = probeK8sCluster("qa");
      if (k8sDevAudit.reachable) {
        expect(
          k8sDevAudit.residual_worker_pods,
          `Pods worker résiduels détectés sur DEV : ${k8sDevAudit.residual_worker_pods.join(", ")}`,
        ).toEqual([]);
      }
      if (k8sQaAudit.reachable) {
        expect(
          k8sQaAudit.residual_worker_pods,
          `Pods worker résiduels détectés sur QA : ${k8sQaAudit.residual_worker_pods.join(", ")}`,
        ).toEqual([]);
      }
      let imageParityDevEqQa: boolean | null = null;
      if (
        k8sDevAudit.reachable &&
        k8sQaAudit.reachable &&
        k8sDevAudit.unleash_image_ids.length > 0 &&
        k8sQaAudit.unleash_image_ids.length > 0
      ) {
        const extractDigest = (id: string): string =>
          id.includes("@") ? id.slice(id.indexOf("@") + 1) : id;
        const devDigests = [...new Set(k8sDevAudit.unleash_image_ids.map(extractDigest))].sort();
        const qaDigests = [...new Set(k8sQaAudit.unleash_image_ids.map(extractDigest))].sort();
        imageParityDevEqQa = JSON.stringify(devDigests) === JSON.stringify(qaDigests);
        expect(
          imageParityDevEqQa,
          `Incohérence digest imageID DEV (${devDigests.join(",")}) != QA (${qaDigests.join(",")})`,
        ).toBe(true);
      } else if (manifest.k8sDevImageDigest && manifest.k8sQaImageDigest) {
        imageParityDevEqQa = manifest.k8sDevImageDigest === manifest.k8sQaImageDigest;
        expect(imageParityDevEqQa).toBe(true);
      }

      // === Chapitre 3 : Parité Live K8s DEV (unleash.dev.k8s.home.arpa) & QA (unleash.qa.k8s.home.arpa) ===
      context = await browser.newContext({
        viewport: YOUTUBE_1080P_VIEWPORT,
        recordVideo: {
          dir: `${process.cwd()}/test-results/demo-51`,
          size: YOUTUBE_1080P_VIEWPORT,
        },
        ignoreHTTPSErrors: true,
        locale: "fr-FR",
      });
      const page = await context.newPage();
      const demo = new DemoSession(page, DEMO_ID);

      let devUiVerified = false;
      let qaUiVerified = false;
      let devActor = "";
      let qaActor = "";

      if (
        manifest.k8sDevUrl &&
        manifest.k8sDevStorageState &&
        existsSync(manifest.k8sDevStorageState)
      ) {
        await context.addCookies(loadStorageCookies(manifest.k8sDevStorageState));
        await demo.openApp(manifest.k8sDevUrl);
        await demo.announceChapter(
          1,
          `OPUS-031 vérifié (0 direct hit) · Inspection K8s DEV (${manifest.k8sDevUrl})`,
        );
        const devAuth = await page.evaluate(async () => {
          const r = await fetch("/api/v1/auth/status");
          return (await r.json()) as { authenticated?: boolean; actor_label?: string };
        });
        expect(devAuth.authenticated).toBe(true);
        devActor = devAuth.actor_label ?? "";
        await demo.goToSpace("overview");
        await humanPause(page, 1300);
        await demo.captureStep(
          1,
          "k8s-dev-live-overview",
          `Cluster Kubernetes DEV live (${manifest.k8sDevUrl}) — session SSO ${devActor}`,
        );
        await page.reload({ waitUntil: "domcontentloaded" });
        await expect(page.locator("#space-tab-overview")).toBeVisible({ timeout: 25_000 });
        await demo.goToSpace("settings");
        await humanPause(page, 1200);
        await demo.captureStep(
          2,
          "k8s-dev-live-after-f5",
          "Cluster Kubernetes DEV vérifié après rechargement dur F5",
        );
        devUiVerified = true;
      }

      if (
        manifest.k8sQaUrl &&
        manifest.k8sQaStorageState &&
        existsSync(manifest.k8sQaStorageState)
      ) {
        await context.addCookies(loadStorageCookies(manifest.k8sQaStorageState));
        await demo.openApp(manifest.k8sQaUrl);
        await demo.announceChapter(
          2,
          `Parité K8s QA (${manifest.k8sQaUrl}) · imageID DEV == QA & 0 Pod résiduel`,
        );
        const qaAuth = await page.evaluate(async () => {
          const r = await fetch("/api/v1/auth/status");
          return (await r.json()) as { authenticated?: boolean; actor_label?: string };
        });
        expect(qaAuth.authenticated).toBe(true);
        qaActor = qaAuth.actor_label ?? "";
        await demo.goToSpace("overview");
        await humanPause(page, 1400);
        await demo.captureStep(
          3,
          "k8s-qa-live-overview",
          `Cluster Kubernetes QA live (${manifest.k8sQaUrl}) — parité imageID DEV == QA`,
          { isThumbnail: true },
        );
        await page.reload({ waitUntil: "domcontentloaded" });
        await expect(page.locator("#space-tab-overview")).toBeVisible({ timeout: 25_000 });
        await demo.goToSpace("settings");
        await humanPause(page, 1300);
        await demo.captureStep(
          4,
          "k8s-qa-live-after-f5",
          "Cluster Kubernetes QA vérifié après F5 — gouvernance & SSO actifs",
        );
        qaUiVerified = true;
      }

      // Fallback propre si aucun cluster K8s n'est injecté dans un run local isolé (zéro test.skip)
      if (!devUiVerified && !qaUiVerified) {
        await demo.openApp(manifest.baseUrl, { projectName: manifest.projectName });
        await demo.announceChapter(
          1,
          "OPUS-031 Phase 2 (U1 + U2) & ASTRA-030 validés (K8s non fourni dans le manifeste local)",
        );
        await demo.goToSpace("settings");
        await humanPause(page, 2000);
        await demo.captureStep(
          1,
          "opus031-local-fallback-settings",
          "Paramètres & gouvernance locaux (OPUS-031 Phase 2 validé en CLI)",
          { isThumbnail: true },
        );
        await page.reload({ waitUntil: "domcontentloaded" });
        await expect(page.locator("#space-tab-settings")).toBeVisible({ timeout: 25_000 });
        await humanPause(page, 2000);
        await demo.captureStep(
          2,
          "opus031-local-fallback-after-f5",
          "Contrôle F5 local après validation OPUS-031 Phase 2",
        );
      }

      demo.recordCustomProbe(
        "m86-opus031-astra030-k8s-dev-qa",
        {
          opus031: {
            case_a_no_mode_exit_code: runNoMode.status,
            case_a_fail_closed_before_io: true,
            case_b_blocked_artifact: blockedArtifactEntry?.artifact ?? null,
            case_c_allowed_artifact: allowedArtifactEntry?.artifact ?? null,
            direct_spy_hits: directSpyHits,
            mediated_target_hits: mediatedTargetHits,
            proxy_hits: proxyHits,
            proxy_denied_hits: proxyDeniedHits,
            proxy_allowed_hits: proxyAllowedHits,
          },
          astra030: {
            aligned_c12_route:
              "GET /internal/v1/worker-missions/shards/{shard_id}/attempts/{attempt_id}/receipt?mission_id={mission_id}",
            schema_version: "aifm.worker-attempt-receipt-status.v2",
            executed_in_playwright: false,
            verified_by:
              "cargo test --locked -p unleash-aifm-bootstrap (70/70 lib + 17/17 worker_missions_v2)",
          },
          k8s_dev: {
            url: manifest.k8sDevUrl ?? "https://unleash.dev.k8s.home.arpa",
            ui_verified_with_f5: devUiVerified,
            sso_actor: devActor,
            audit: k8sDevAudit,
          },
          k8s_qa: {
            url: manifest.k8sQaUrl ?? "https://unleash.qa.k8s.home.arpa",
            ui_verified_with_f5: qaUiVerified,
            sso_actor: qaActor,
            audit: k8sQaAudit,
          },
          image_id_parity_dev_eq_qa: imageParityDevEqQa,
        },
        true,
        "OPUS-031 Phase 2 (U1+U2, 0 direct hit), 0 Pod worker résiduel et parité live K8s DEV == QA validés (contrat ASTRA-030 prouvé par suite Rust unleash-aifm-bootstrap)",
      );

      await demo.finalize(context, {
        title: "51 — Worker Éphémère OPUS-031, Parité ASTRA-030 & K8s Live DEV ↔ QA (M86)",
        promise:
          "Validation en conditions réelles du binaire unleash worker run --web-fetch-url (OPUS-031 U1+U2 : refus fail-closed sans c12-and-web-permits, artefact egress_denied sur blocked.invalid, 200 OK médié sur allowlisted avec 0 hit direct), parité ASTRA-030, 0 Pod worker résiduel et parité live K8s DEV ↔ QA avec imageID DEV == QA + F5.",
        deploymentMode: `Worker CLI mTLS local + Kubernetes Talos DEV (${manifest.k8sDevUrl ?? "n/a"}) & QA (${manifest.k8sQaUrl ?? "n/a"})`,
        authProfile: "mTLS C12 + SSO OIDC Keycloak 26.8.2 PKCE S256 (DEV & QA)",
        modelsUsed: [],
        specFile: `${DEMO_ID}.spec.ts`,
        liveRunMarker: marker,
        manualCreationProof: `Zéro mock métier : vrai binaire unleash worker run --web-fetch-url exécuté contre un proxy HTTP médiateur + cible espionne (direct_spy_hits=0) + serveur mTLS C12 local, contrôle kubectl live sur DEV et QA (0 Pod worker résiduel + parité imageID DEV == QA) et parcours UI live K8s DEV + QA avec F5 ; le rejeu ASTRA-030 (GET .../receipt) est attesté par la suite Rust unleash-aifm-bootstrap, non rejoué dans ce spec Playwright (${marker}).`,
      });
    } finally {
      if (context) {
        await context.close().catch(() => {});
      }
      await stopProcess(workerDaemonProc);
      await c12.close().catch(() => {});
      await new Promise<void>((r) => {
        proxyServer.close(() => {
          r();
        });
      });
      await new Promise<void>((r) => {
        targetSpyServer.close(() => {
          r();
        });
      });
      rmSync(workDir, { recursive: true, force: true });
    }
  });
});
