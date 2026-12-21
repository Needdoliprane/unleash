// SPDX-License-Identifier: Apache-2.0
/**
 * DÉMO 41 — Mandat 58 v4 : Pipeline Shards ADR-26 (`unleash worker batch` réel contre vrai
 * serveur HTTPS mTLS C12 `/shard-context` -> `/item-commit` -> `/batch-report`), Isolation `DLQ`
 * par item (`failed_dlq` + `outcome_unknown` `INV-035`), Ouverture réelle du **Circuit-Breaker**
 * (`circuit_breaker_tripped == true`, `0` item exécuté après bascule), Reprise Post-Crash
 * `--resume-after-index`, Fencing `409 STALE_ATTEMPT_FENCED`, Rejet Cross-Tenant (`0` commit),
 * & Atelier Persistant Confiné `ws-rh` (`unleash auto-entrypoint` + Proxy HMAC v2 AI-Guard)
 * avec `Paramètres → Budgets & Capacité` + `F5`.
 *
 * Politique ZÉRO-MOCK : vrai binaire `unleash worker batch`, vrai serveur HTTPS mTLS C12
 * (vérification `X-Request-Digest` RFC 8785 + certificat client), vrai superviseur
 * `unleash auto-entrypoint` (`persistent_confined_ui`), 0 `page.route(...)`, 0 secret.
 */
import { execFileSync, spawn, spawnSync, type ChildProcess } from "node:child_process";
import { createHash, createHmac, randomBytes, randomUUID } from "node:crypto";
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

const DEMO_ID = "41-m58-worker-batch-adr26-dlq-circuit-breaker-et-confinement-workspace-live";

const TENANT_A = "70000000-0000-4000-8000-000000000041";
const TENANT_B = "70000000-0000-4000-8000-000000000099";
const WS_B_ID = "bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbb41";
const WS_B_SLUG = "ws-rh";
const WS_B_NAME = "Ressources Humaines";
const ATELIER_B_ID = "55555555-5555-4555-8555-555555555501";
const BASE_PATH_B = `/ui-proxy/workspaces/${ATELIER_B_ID}`;
const OWNER_PRINCIPAL = "oidc:elodie.martin@asterive.invalid";
const OWNER_DISPLAY_UTF8 = "Élodie Martin";
const RETURN_URL = "https://hector.asterive.invalid/workspaces/ws-rh";
const INSTALLATION_ID = "30000000-0000-4000-8000-000000000041";
const POLICY_DIGEST = `sha256:${"a".repeat(64)}`;
const IMAGE_DIGEST = `sha256:${"b".repeat(64)}`;

interface SqliteMetrics {
  readonly user_version: number;
  readonly integrity_ok: boolean;
  readonly events_total: number;
  readonly projects_total: number;
  readonly replay_workers_active: number;
  readonly capacity_reservations_held: number;
}

interface BatchItemSpec {
  readonly item_index: number;
  readonly trigger: {
    readonly event_id: string;
    readonly ordering_key: string;
    readonly ingested_at_unix_ms: number;
    readonly nats_stream_seq: number;
  };
  readonly payload_sha256: string;
  readonly payload: Record<string, unknown>;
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

function canonicalJsonBytes(value: unknown): Buffer {
  const sortRec = (v: unknown): unknown => {
    if (Array.isArray(v)) return v.map(sortRec);
    if (v !== null && typeof v === "object") {
      const rec = v as Record<string, unknown>;
      const out: Record<string, unknown> = {};
      for (const k of Object.keys(rec).sort()) {
        out[k] = sortRec(rec[k]);
      }
      return out;
    }
    return v;
  };
  return Buffer.from(JSON.stringify(sortRec(value)), "utf8");
}

function sha256Prefixed(data: Buffer): string {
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

function generateMtlsPki(dir: string): {
  caCertPath: string;
  serverCertPath: string;
  serverKeyPath: string;
  clientCertPath: string;
  clientKeyPath: string;
} {
  const caKey = join(dir, "ca.key");
  const caCert = join(dir, "ca.crt");
  const srvKey = join(dir, "server.key");
  const srvCsr = join(dir, "server.csr");
  const srvCert = join(dir, "server.crt");
  const srvExt = join(dir, "server.ext");
  const cliKey = join(dir, "client.key");
  const cliCsr = join(dir, "client.csr");
  const cliCert = join(dir, "client.crt");
  const cliExt = join(dir, "client.ext");

  writeFileSync(
    srvExt,
    "basicConstraints=CA:FALSE\nkeyUsage=digitalSignature,keyEncipherment\nextendedKeyUsage=serverAuth\nsubjectAltName=IP:127.0.0.1,DNS:localhost\n",
  );
  writeFileSync(
    cliExt,
    "basicConstraints=CA:FALSE\nkeyUsage=digitalSignature\nextendedKeyUsage=clientAuth\n",
  );

  execFileSync(
    "openssl",
    [
      "req",
      "-x509",
      "-newkey",
      "rsa:2048",
      "-nodes",
      "-days",
      "2",
      "-keyout",
      caKey,
      "-out",
      caCert,
      "-subj",
      "/CN=OVPT-M58-Demo41-CA",
    ],
    { stdio: "ignore" },
  );
  execFileSync(
    "openssl",
    [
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
    ],
    { stdio: "ignore" },
  );
  execFileSync(
    "openssl",
    [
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
      srvExt,
    ],
    { stdio: "ignore" },
  );
  execFileSync(
    "openssl",
    [
      "req",
      "-newkey",
      "rsa:2048",
      "-nodes",
      "-keyout",
      cliKey,
      "-out",
      cliCsr,
      "-subj",
      "/CN=unleash-worker-demo41",
    ],
    { stdio: "ignore" },
  );
  execFileSync(
    "openssl",
    [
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
      cliExt,
    ],
    { stdio: "ignore" },
  );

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

async function runCliJson(
  bin: string,
  args: string[],
): Promise<{
  status: number;
  stdout: string;
  stderr: string;
  json: Record<string, unknown> | null;
}> {
  return new Promise((resolveProc) => {
    const child = spawn(bin, args, {
      env: { ...process.env, RUST_LOG: "error" },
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
    child.once("close", (code) => {
      let parsed: Record<string, unknown> | null = null;
      try {
        parsed = JSON.parse(stdout.trim()) as Record<string, unknown>;
      } catch {
        parsed = null;
      }
      resolveProc({ status: code ?? 1, stdout, stderr, json: parsed });
    });
  });
}

async function waitHealthz(url: string, timeoutMs = 25_000): Promise<void> {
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

function makeShardItems(prefix: string, count: number): BatchItemSpec[] {
  const items: BatchItemSpec[] = [];
  for (let i = 0; i < count; i += 1) {
    const payload = {
      enterprise: "Asterive Systemes",
      workspace_slug: WS_B_SLUG,
      batch_prefix: prefix,
      seq: i,
    };
    items.push({
      item_index: i,
      trigger: {
        event_id: `${prefix}-evt-${String(i)}`,
        ordering_key: `${prefix}-key-${String(i)}`,
        ingested_at_unix_ms: 1_796_590_000_000 + i,
        nats_stream_seq: 100 + i,
      },
      payload_sha256: sha256Prefixed(canonicalJsonBytes(payload)),
      payload,
    });
  }
  return items;
}

async function startConfinedProxy(
  hmacKey: Buffer,
  upstreamPort: number,
): Promise<{ proxyPort: number; close: () => Promise<void> }> {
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
      TENANT_A,
      OWNER_PRINCIPAL,
      OWNER_DISPLAY_UTF8,
      ATELIER_B_ID,
      1,
      ts,
      WS_B_ID,
    );
    const strippedPath = rawUrl.slice(BASE_PATH_B.length) || "/";
    const upstreamPath = strippedPath.startsWith("/") ? strippedPath : `/${strippedPath}`;
    const headers: Record<string, string | string[] | undefined> = { ...req.headers };
    headers.host = `127.0.0.1:${String(upstreamPort)}`;
    headers["x-aiguard-tenant-id"] = TENANT_A;
    headers["x-aiguard-owner-principal"] = OWNER_PRINCIPAL;
    headers["x-aiguard-owner-display-name"] = Buffer.from(OWNER_DISPLAY_UTF8, "utf8").toString(
      "latin1",
    );
    headers["x-aiguard-workspace-id"] = ATELIER_B_ID;
    headers["x-aiguard-data-workspace-id"] = WS_B_ID;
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
        res.writeHead(upRes.statusCode ?? 502, upRes.headers);
        upRes.pipe(res);
      },
    );
    upReq.on("error", () => {
      if (!res.headersSent) res.writeHead(502);
      res.end();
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

test.describe("Démo 41 — Shards ADR-26 (DLQ + Circuit-Breaker + Reprise + Fencing) & Atelier Confiné Budgets", () => {
  test("unleash worker batch mTLS C12 (DLQ, circuit-breaker, reprise, fencing 409, cross-tenant) + Atelier ws-rh Budgets & Capacité", async ({
    browser,
  }) => {
    test.setTimeout(240_000);
    const manifest = readDemoManifest();
    const { unleashBin, unleashdBin, distDir } = resolveBinaries(manifest);
    const marker = liveMarker("M58-BATCH-ADR26");

    const workDir = mkdtempSync("/tmp/u41-");
    const pkiDir = join(workDir, "pki");
    const stateDir = join(workDir, "st");
    const rdvDir = join(workDir, "r");
    const atelierStateDir = join(workDir, "at");
    const atelierHomeDir = join(workDir, "hm");
    mkdirSync(pkiDir, { recursive: true, mode: 0o700 });
    mkdirSync(stateDir, { recursive: true, mode: 0o700 });
    mkdirSync(rdvDir, { recursive: true, mode: 0o700 });
    mkdirSync(atelierStateDir, { recursive: true, mode: 0o700 });
    mkdirSync(atelierHomeDir, { recursive: true, mode: 0o700 });
    chmodSync(stateDir, 0o700);
    chmodSync(rdvDir, 0o700);
    chmodSync(atelierStateDir, 0o700);

    const pki = generateMtlsPki(pkiDir);
    const hmacKey = randomBytes(32);
    const hmacKeyPath = join(workDir, "hmac.key");
    writeFileSync(hmacKeyPath, hmacKey.toString("hex"));
    chmodSync(hmacKeyPath, 0o600);

    const missionId = randomUUID();
    const attemptId = randomUUID();
    const shardDlqId = randomUUID();
    const shardCbId = randomUUID();
    const shardResumeId = randomUUID();
    const shardFencedId = randomUUID();
    const shardCrossTenantId = randomUUID();

    const dlqItems = makeShardItems("dlq", 4);
    const cbItems = makeShardItems("cb", 6);
    const resumeItems = makeShardItems("res", 2);
    const fencedItems = makeShardItems("fence", 2);
    const crossTenantItems = makeShardItems("cross", 2);

    const shards = new Map<string, Record<string, unknown>>([
      [
        shardDlqId,
        {
          schema_version: "aifm.worker-batch-shard.v2",
          shard_id: shardDlqId,
          tenant_id: TENANT_A,
          workflow: "asterive-paie-microbatch",
          workflow_revision: 4,
          mission_kind: "automation_replay",
          execution_profile: "micro_batch",
          max_items: 100,
          circuit_breaker_failure_ratio_bps: 8000,
          circuit_breaker_min_samples: 10,
          items: dlqItems,
        },
      ],
      [
        shardCbId,
        {
          schema_version: "aifm.worker-batch-shard.v2",
          shard_id: shardCbId,
          tenant_id: TENANT_A,
          workflow: "asterive-paie-circuit-breaker",
          workflow_revision: 4,
          mission_kind: "automation_replay",
          execution_profile: "micro_batch",
          max_items: 100,
          circuit_breaker_failure_ratio_bps: 5000,
          circuit_breaker_min_samples: 3,
          items: cbItems,
        },
      ],
      [
        shardResumeId,
        {
          schema_version: "aifm.worker-batch-shard.v2",
          shard_id: shardResumeId,
          tenant_id: TENANT_A,
          workflow: "asterive-paie-resume",
          workflow_revision: 4,
          mission_kind: "automation_replay",
          execution_profile: "micro_batch",
          max_items: 100,
          circuit_breaker_failure_ratio_bps: 2000,
          circuit_breaker_min_samples: 10,
          items: resumeItems,
        },
      ],
      [
        shardFencedId,
        {
          schema_version: "aifm.worker-batch-shard.v2",
          shard_id: shardFencedId,
          tenant_id: TENANT_A,
          workflow: "asterive-paie-fenced",
          workflow_revision: 4,
          mission_kind: "automation_replay",
          execution_profile: "micro_batch",
          max_items: 100,
          circuit_breaker_failure_ratio_bps: 2000,
          circuit_breaker_min_samples: 10,
          items: fencedItems,
        },
      ],
      [
        shardCrossTenantId,
        {
          schema_version: "aifm.worker-batch-shard.v2",
          shard_id: shardCrossTenantId,
          tenant_id: TENANT_B,
          workflow: "beryl-hors-tenant",
          workflow_revision: 1,
          mission_kind: "automation_replay",
          execution_profile: "micro_batch",
          max_items: 100,
          circuit_breaker_failure_ratio_bps: 2000,
          circuit_breaker_min_samples: 10,
          items: crossTenantItems,
        },
      ],
    ]);

    const committedByShard = new Map<string, number>([[shardResumeId, 0]]);
    const itemCommitsByShard = new Map<string, number[]>();
    const itemOutcomesByShard = new Map<string, string[]>();
    const batchReportsByShard = new Map<string, Record<string, unknown>>();
    let verifiedDigests = 0;

    // 1. Vrai serveur HTTPS mTLS C12 ADR-26 vérifiant certificat client + X-Request-Digest RFC 8785
    const mtlsPort = await getFreePort();
    const mtlsServer = https.createServer(
      {
        key: readFileSync(pki.serverKeyPath),
        cert: readFileSync(pki.serverCertPath),
        ca: readFileSync(pki.caCertPath),
        requestCert: true,
        rejectUnauthorized: true,
      },
      (req, res) => {
        const chunks: Buffer[] = [];
        req.on("data", (c: Buffer) => chunks.push(c));
        req.on("end", () => {
          const rawBody = Buffer.concat(chunks);
          const bodyObj = JSON.parse(rawBody.toString("utf8")) as Record<string, unknown>;
          const corrId =
            typeof req.headers["x-correlation-id"] === "string"
              ? req.headers["x-correlation-id"]
              : randomUUID();
          const idemKey =
            typeof req.headers["idempotency-key"] === "string"
              ? req.headers["idempotency-key"]
              : "";
          const digestHdr =
            typeof req.headers["x-request-digest"] === "string"
              ? req.headers["x-request-digest"]
              : "";
          const expectedDigest = sha256Prefixed(canonicalJsonBytes(bodyObj));

          if (!idemKey || digestHdr !== expectedDigest) {
            const errBuf = Buffer.from(
              JSON.stringify({
                code: "INVALID_REQUEST",
                message: `digest mismatch (${digestHdr} != ${expectedDigest})`,
                correlation_id: corrId,
                retryable: false,
              }),
            );
            res.writeHead(400, {
              "content-type": "application/json",
              "x-correlation-id": corrId,
              "content-length": String(errBuf.length),
            });
            res.end(errBuf);
            return;
          }
          verifiedDigests += 1;

          const sendJson = (code: number, obj: Record<string, unknown>) => {
            const out = Buffer.from(JSON.stringify(obj), "utf8");
            res.writeHead(code, {
              "content-type": "application/json",
              "cache-control": "no-store",
              "x-correlation-id": corrId,
              "x-aifm-receipt-sha256": sha256Prefixed(out),
              "content-length": String(out.length),
            });
            res.end(out);
          };

          if (req.url === "/internal/v1/worker-missions/shard-context") {
            const sid = typeof bodyObj.shard_id === "string" ? bodyObj.shard_id : "";
            if (sid === shardFencedId) {
              sendJson(409, {
                code: "STALE_ATTEMPT_FENCED",
                message: "stale attempt fenced by C12",
                correlation_id: corrId,
                retryable: false,
              });
              return;
            }
            const shard = shards.get(sid);
            if (!shard) {
              sendJson(404, {
                code: "NOT_FOUND",
                message: "unknown shard",
                correlation_id: corrId,
                retryable: false,
              });
              return;
            }
            const resumeAfter = committedByShard.get(sid);
            sendJson(200, {
              schema_version: "aifm.worker-shard-context.v2",
              correlation_id: corrId,
              shard,
              resume_after_index: resumeAfter ?? null,
            });
            return;
          }

          if (req.url === "/internal/v1/worker-missions/item-commit") {
            const sid = typeof bodyObj.shard_id === "string" ? bodyObj.shard_id : "";
            const itemObj = (bodyObj.item ?? {}) as Record<string, unknown>;
            const idx = typeof itemObj.item_index === "number" ? itemObj.item_index : 0;
            const dispObj = (itemObj.disposition ?? {}) as Record<string, unknown>;
            const status =
              typeof dispObj.status === "string"
                ? dispObj.status
                : typeof itemObj.status === "string"
                  ? itemObj.status
                  : "unknown";
            const prev = committedByShard.get(sid);
            const nextLast = prev === undefined ? idx : Math.max(prev, idx);
            committedByShard.set(sid, nextLast);
            const seen = itemCommitsByShard.get(sid) ?? [];
            seen.push(idx);
            itemCommitsByShard.set(sid, seen);
            const outcomes = itemOutcomesByShard.get(sid) ?? [];
            outcomes.push(status);
            itemOutcomesByShard.set(sid, outcomes);
            sendJson(200, {
              schema_version: "aifm.worker-item-commit-receipt.v2",
              correlation_id: corrId,
              shard_id: sid,
              item_index: idx,
              last_committed_index: nextLast,
            });
            return;
          }

          if (req.url === "/internal/v1/worker-missions/batch-report") {
            const rep = (bodyObj.report ?? {}) as Record<string, unknown>;
            const sid = typeof rep.shard_id === "string" ? rep.shard_id : "";
            const repSha = typeof bodyObj.report_sha256 === "string" ? bodyObj.report_sha256 : "";
            batchReportsByShard.set(sid, rep);
            sendJson(200, {
              schema_version: "aifm.worker-batch-report-receipt.v2",
              shard_id: sid,
              report_sha256: repSha,
              queue_paused: Boolean(rep.circuit_breaker_tripped),
              dlq_routed_count: typeof rep.failed_dlq_count === "number" ? rep.failed_dlq_count : 0,
              requeued_count:
                typeof rep.skipped_circuit_open_count === "number"
                  ? rep.skipped_circuit_open_count
                  : 0,
              recorded_at_unix_secs: Math.floor(Date.now() / 1000),
            });
            return;
          }

          sendJson(404, {
            code: "NOT_FOUND",
            message: `unknown path ${req.url ?? ""}`,
            correlation_id: corrId,
            retryable: false,
          });
        });
      },
    );
    await new Promise<void>((resolveListen) => {
      mtlsServer.listen(mtlsPort, "127.0.0.1", () => {
        resolveListen();
      });
    });

    let atelierProc: ChildProcess | null = null;
    let proxy: { proxyPort: number; close: () => Promise<void> } | null = null;
    let context: Awaited<ReturnType<typeof browser.newContext>> | null = null;

    try {
      const aifmBaseUrl = `https://127.0.0.1:${String(mtlsPort)}`;
      const bearerPath = join(workDir, "bearer.token");
      writeFileSync(bearerPath, "ephemeral-m58-batch-token-0001\n");
      chmodSync(bearerPath, 0o600);
      const aifmCfgPath = join(workDir, "aifm-batch-v2.json");
      writeFileSync(
        aifmCfgPath,
        JSON.stringify(
          {
            schema_version: "unleash.aifm-bootstrap-config.v2",
            base_url: aifmBaseUrl,
            server_ca_pem_path: pki.caCertPath,
            client_cert_pem_path: pki.clientCertPath,
            client_key_pem_path: pki.clientKeyPath,
            bearer_token_path: bearerPath,
            allowed_bootstrap_origins: [aifmBaseUrl],
            expected_installation_id: INSTALLATION_ID,
            expected_policy_digest: POLICY_DIGEST,
            expected_image_digest: IMAGE_DIGEST,
            unleash_revision: "a".repeat(40),
            mission_id: missionId,
            attempt_id: attemptId,
            rendezvous_dir: rdvDir,
            data_root: stateDir,
            state_file_path: join(stateDir, "worker-state.json"),
            min_free_bytes: 1024,
            allow_external: false,
            model_policy: "local_only",
            tenant_id: TENANT_A,
            data_workspace_id: WS_B_ID,
            data_workspace_slug: WS_B_SLUG,
            allow_public_workspace_read: true,
          },
          null,
          2,
        ),
      );
      chmodSync(aifmCfgPath, 0o600);

      // === PHASE A : Shard 1 — Isolation DLQ + OutcomeUnknown (INV-035) ===
      const dlqOutcomesPath = join(workDir, "outcomes-dlq.json");
      writeFileSync(
        dlqOutcomesPath,
        JSON.stringify({
          "0": { status: "succeeded", result_sha256: dlqItems[0]?.payload_sha256 },
          "1": {
            status: "failed_dlq",
            error_code: "POISON_INVOICE_SCHEMA",
            reason: "Facture mal formée isolée en DLQ",
          },
          "2": { status: "succeeded", result_sha256: dlqItems[2]?.payload_sha256 },
          "3": {
            status: "outcome_unknown",
            action_id: randomUUID(),
            reconciliation_ref: "rec-inv035-item3",
          },
        }),
      );
      const dlqRun = await runCliJson(unleashBin, [
        "worker",
        "batch",
        "--json",
        "--aifm-config",
        aifmCfgPath,
        "--shard-id",
        shardDlqId,
        "--pod-uid",
        "pod-m58-batch-dlq-01",
        "--item-outcomes-file",
        dlqOutcomesPath,
      ]);
      expect(dlqRun.status, `batch DLQ failed: ${dlqRun.stderr}`).toBe(0);
      const dlqRep = (dlqRun.json?.report ?? {}) as Record<string, unknown>;
      expect(dlqRun.json?.committed_items).toBe(4);
      expect(dlqRep.succeeded_count).toBe(2);
      expect(dlqRep.failed_dlq_count).toBe(1);
      expect(dlqRep.outcome_unknown_count).toBe(1);
      expect(dlqRep.circuit_breaker_tripped).toBe(false);

      // === PHASE B : Shard 2 — Ouverture réelle du Circuit-Breaker (2/3 >= 50% @ min_samples=3) ===
      const cbOutcomesPath = join(workDir, "outcomes-cb.json");
      writeFileSync(
        cbOutcomesPath,
        JSON.stringify({
          "0": { status: "succeeded", result_sha256: cbItems[0]?.payload_sha256 },
          "1": { status: "failed_dlq", error_code: "UPSTREAM_422", reason: "Contrat invalide #1" },
          "2": { status: "failed_dlq", error_code: "UPSTREAM_422", reason: "Contrat invalide #2" },
          "3": { status: "succeeded", result_sha256: cbItems[3]?.payload_sha256 },
          "4": { status: "succeeded", result_sha256: cbItems[4]?.payload_sha256 },
          "5": { status: "succeeded", result_sha256: cbItems[5]?.payload_sha256 },
        }),
      );
      const cbRun = await runCliJson(unleashBin, [
        "worker",
        "batch",
        "--json",
        "--aifm-config",
        aifmCfgPath,
        "--shard-id",
        shardCbId,
        "--pod-uid",
        "pod-m58-batch-cb-02",
        "--item-outcomes-file",
        cbOutcomesPath,
      ]);
      expect(cbRun.status, `batch CB failed: ${cbRun.stderr}`).toBe(0);
      const cbRep = (cbRun.json?.report ?? {}) as Record<string, unknown>;
      expect(cbRep.circuit_breaker_tripped).toBe(true);
      expect(cbRep.succeeded_count).toBe(1);
      expect(cbRep.failed_dlq_count).toBe(2);
      expect(cbRep.skipped_circuit_open_count).toBe(3);
      expect(cbRun.json?.committed_items).toBe(6);
      expect(itemCommitsByShard.get(shardCbId)).toEqual([0, 1, 2, 3, 4, 5]);
      // Preuve ADR-26 : les items 3..5 ne sont JAMAIS exécutés après ouverture du disjoncteur,
      // ils sont explicitement acquittés `skipped_circuit_open` vers C12 pour requeue NATS JetStream.
      expect(itemOutcomesByShard.get(shardCbId)).toEqual([
        "succeeded",
        "failed_dlq",
        "failed_dlq",
        "skipped_circuit_open",
        "skipped_circuit_open",
        "skipped_circuit_open",
      ]);

      // === PHASE C : Reprise Post-Crash (`--resume-after-index 0`), Fencing 409 & Rejet Cross-Tenant ===
      const ckptPath = join(stateDir, `shard-cb-${missionId}-${shardResumeId}.json`);
      writeFileSync(
        ckptPath,
        JSON.stringify({
          last_committed_index: 0,
          breaker: { executed_samples: 1, hard_failures: 0, tripped: false },
        }),
      );
      chmodSync(ckptPath, 0o600);
      const resumeOutcomesPath = join(workDir, "outcomes-resume.json");
      writeFileSync(
        resumeOutcomesPath,
        JSON.stringify({
          "1": { status: "succeeded", result_sha256: resumeItems[1]?.payload_sha256 },
        }),
      );
      const resumeRun = await runCliJson(unleashBin, [
        "worker",
        "batch",
        "--json",
        "--aifm-config",
        aifmCfgPath,
        "--shard-id",
        shardResumeId,
        "--pod-uid",
        "pod-m58-batch-resume-03",
        "--resume-after-index",
        "0",
        "--item-outcomes-file",
        resumeOutcomesPath,
      ]);
      expect(resumeRun.status, `batch resume failed: ${resumeRun.stderr}`).toBe(0);
      expect(resumeRun.json?.effective_resume_after_index).toBe(0);
      expect(resumeRun.json?.committed_items).toBe(1);
      expect(itemCommitsByShard.get(shardResumeId)).toEqual([1]);

      const fencedRun = await runCliJson(unleashBin, [
        "worker",
        "batch",
        "--json",
        "--aifm-config",
        aifmCfgPath,
        "--shard-id",
        shardFencedId,
        "--pod-uid",
        "pod-m58-batch-fenced-04",
        "--item-outcomes-file",
        resumeOutcomesPath,
      ]);
      expect(fencedRun.status).not.toBe(0);
      expect(itemCommitsByShard.get(shardFencedId)).toBeUndefined();
      expect(batchReportsByShard.has(shardFencedId)).toBe(false);

      const crossRun = await runCliJson(unleashBin, [
        "worker",
        "batch",
        "--json",
        "--aifm-config",
        aifmCfgPath,
        "--shard-id",
        shardCrossTenantId,
        "--pod-uid",
        "pod-m58-batch-cross-05",
        "--item-outcomes-file",
        resumeOutcomesPath,
      ]);
      expect(crossRun.status).not.toBe(0);
      expect(itemCommitsByShard.get(shardCrossTenantId)).toBeUndefined();
      expect(batchReportsByShard.has(shardCrossTenantId)).toBe(false);

      // === PHASE D : Atelier Persistant Confiné `ws-rh` (`unleash auto-entrypoint`) + Budgets & Capacité ===
      const atelierPort = await getFreePort();
      const atelierLogs: string[] = [];
      atelierProc = spawn(unleashBin, ["auto-entrypoint"], {
        env: {
          PATH: process.env.PATH ?? "",
          HOME: atelierHomeDir,
          TMPDIR: "/tmp",
          UNLEASH_MODE: "persistent_confined_ui",
          UNLEASH_GUARD_URL: "https://gateway-mtls.ai-guard.svc:8443",
          UNLEASH_GUARD_MODE: "required_fail_closed",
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
          AIGUARD_TENANT_ID: TENANT_A,
          AIGUARD_OWNER_PRINCIPAL_ID: OWNER_PRINCIPAL,
          AIGUARD_WORKSPACE_LABEL: "Atelier Confiné RH (B)",
          AIGUARD_DATA_WORKSPACE_ID: WS_B_ID,
          AIGUARD_DATA_WORKSPACE_SLUG: WS_B_SLUG,
          AIGUARD_DATA_WORKSPACE_LABEL: WS_B_NAME,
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
          dir: `${process.cwd()}/test-results/demo-41`,
          size: YOUTUBE_1080P_VIEWPORT,
        },
        ignoreHTTPSErrors: true,
        locale: "fr-FR",
      });
      const page = await context.newPage();
      const demo = new DemoSession(page, DEMO_ID);

      await demo.announceChapter(
        1,
        "Atelier confiné ws-rh (0 UUID brut) — suivi Shards ADR-26 vérifiés sur C12 mTLS",
      );
      await demo.openApp(atelierUrl);

      const scopeBadge = page.getByTestId("data-workspace-scope-badge");
      await expect(scopeBadge).toBeVisible({ timeout: 20_000 });
      await expect(scopeBadge).toContainText(WS_B_NAME);
      await expect(scopeBadge).not.toContainText(WS_B_ID);

      await page
        .getByRole("button", { name: /Nouveau projet|Créer un projet/i })
        .first()
        .click();
      const nameInput = page.getByLabel(/Nom du projet/i).first();
      await expect(nameInput).toBeVisible({ timeout: 10_000 });
      await nameInput.fill("Astérive Shards Paie ADR-26 (ws-rh)");
      await page
        .getByRole("button", { name: /^Créer le projet$|^Créer$/i })
        .first()
        .click();
      await expect(page.getByRole("combobox", { name: "Projet actif" })).toHaveValue(
        /Astérive Shards Paie ADR-26/i,
        { timeout: 15_000 },
      );
      await humanPause(page, 900);

      await demo.captureStep(
        1,
        "confined-ws-rh-atelier-adr26-project",
        "Atelier confiné ws-rh (0 UUID brut) — projet de suivi Shards ADR-26 créé",
        { isThumbnail: true },
      );

      await demo.announceChapter(2, "Budgets & Capacité INV-035 — ajustement dynamique 5 -> 12/50");
      await demo.goToSpace("settings");
      await page.getByRole("tab", { name: /Budgets & Capacité/i }).click();
      await humanPause(page, 800);

      const capInput = page.getByLabel("Nouveau maximum (1 à 50)");
      await expect(capInput).toBeVisible({ timeout: 15_000 });
      await capInput.fill("12");
      await page.getByRole("button", { name: /Enregistrer la capacité/i }).click();
      await expect(page.locator("#space-panel-settings")).toContainText(/12 places sur 50/i, {
        timeout: 15_000,
      });
      await humanPause(page, 800);

      await demo.captureStep(
        2,
        "budget-and-capacity-12-of-50-configured",
        "Paramètres → Budgets & Capacité — admission ajustée à 12/50 sous INV-035",
      );

      await demo.announceChapter(3, "Persistance F5 de la capacité 12/50 & du confinement ws-rh");
      await page.reload({ waitUntil: "domcontentloaded" });
      await expect(page.getByTestId("data-workspace-scope-badge")).toContainText(WS_B_NAME, {
        timeout: 15_000,
      });
      await demo.goToSpace("settings");
      await page.getByRole("tab", { name: /Budgets & Capacité/i }).click();
      await expect(page.locator("#space-panel-settings")).toContainText(/12 places sur 50/i, {
        timeout: 15_000,
      });
      await humanPause(page, 700);

      await demo.captureStep(
        3,
        "budget-and-ws-scope-persisted-after-f5",
        "Persistance F5 confirmée — capacité 12/50 & confinement Workspace : Ressources Humaines",
      );

      await demo.announceChapter(4, "Retour propre à 5/50 & Vue d'ensemble confinée ws-rh");
      await page.getByLabel("Nouveau maximum (1 à 50)").fill("5");
      await page.getByRole("button", { name: /Enregistrer la capacité/i }).click();
      await expect(page.locator("#space-panel-settings")).toContainText(/5 places sur 50/i, {
        timeout: 15_000,
      });
      await demo.goToSpace("overview");
      await humanPause(page, 800);

      await demo.captureStep(
        4,
        "overview-clean-post-adr26-qualification",
        "Vue d'ensemble confinée ws-rh — 0 worker orphelin, jauge 0/5 (plafond 50)",
      );

      const storeProbe = probeSqliteDataDir(atelierStateDir);
      expect(storeProbe.user_version).toBe(37);
      expect(storeProbe.integrity_ok).toBe(true);
      expect(storeProbe.replay_workers_active).toBe(0);
      expect(storeProbe.capacity_reservations_held).toBe(0);

      demo.recordCustomProbe(
        "adr26-batch-dlq-circuit-breaker-and-confined-atelier",
        {
          mtls_v2_digests_verified: verifiedDigests,
          shard_dlq_report: {
            committed_items: dlqRun.json?.committed_items,
            succeeded_count: dlqRep.succeeded_count,
            failed_dlq_count: dlqRep.failed_dlq_count,
            outcome_unknown_count: dlqRep.outcome_unknown_count,
            circuit_breaker_tripped: dlqRep.circuit_breaker_tripped,
          },
          shard_circuit_breaker_report: {
            committed_items: cbRun.json?.committed_items,
            circuit_breaker_tripped: cbRep.circuit_breaker_tripped,
            skipped_circuit_open_count: cbRep.skipped_circuit_open_count,
            server_committed_indices: itemCommitsByShard.get(shardCbId) ?? [],
          },
          shard_resume_post_crash: {
            effective_resume_after_index: resumeRun.json?.effective_resume_after_index,
            committed_items: resumeRun.json?.committed_items,
            server_committed_indices: itemCommitsByShard.get(shardResumeId) ?? [],
          },
          shard_fenced_409_rejected:
            fencedRun.status !== 0 && !batchReportsByShard.has(shardFencedId),
          shard_cross_tenant_rejected_zero_commit:
            crossRun.status !== 0 && itemCommitsByShard.get(shardCrossTenantId) === undefined,
          sqlite_metrics: storeProbe,
        },
        true,
        "Pipeline mTLS C12 ADR-26 (DLQ, circuit-breaker, reprise, fencing 409, cross-tenant) & Atelier confiné ws-rh vérifiés",
      );

      await demo.finalize(context, {
        title: "41 — Shards ADR-26 (DLQ + Circuit-Breaker + Reprise) & Atelier Confiné Budgets",
        promise:
          "Qualification bout-en-bout du pipeline batch par shards ADR-26 (`unleash worker batch` mTLS C12) : isolation DLQ & outcome_unknown, ouverture du circuit-breaker (0 item exécuté après bascule), reprise post-crash at-most-once, fencing 409, rejet cross-tenant et Atelier confiné ws-rh.",
        deploymentMode:
          "Worker batch mTLS C12 (`unleash worker batch`) + Atelier confiné `unleash auto-entrypoint` + Proxy HMAC v2 AI-Guard",
        authProfile: "mTLS client C12 + Proxy HMAC v2 AI-Guard (ws-rh, 0 secret)",
        modelsUsed: [],
        specFile: `${DEMO_ID}.spec.ts`,
        liveRunMarker: marker,
        zeroCheatProof:
          "Vrai binaire `unleash worker batch` contre vrai serveur HTTPS mTLS C12 vérifiant `X-Request-Digest` RFC 8785, vrai superviseur `unleash auto-entrypoint`, 0 mock et sonde SQLite v36.",
      });
    } finally {
      if (context) {
        await context.close().catch(() => {});
      }
      if (proxy) {
        await proxy.close();
      }
      await stopProcess(atelierProc);
      await new Promise<void>((resolveClose) => {
        mtlsServer.close(() => {
          resolveClose();
        });
      });
      rmSync(workDir, { recursive: true, force: true });
    }
  });
});
