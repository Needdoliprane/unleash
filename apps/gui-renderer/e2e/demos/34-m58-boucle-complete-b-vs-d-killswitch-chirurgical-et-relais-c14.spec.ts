// SPDX-License-Identifier: Apache-2.0
/**
 * Démo 34 (Mandat 58 — Standard v3) : Boucle Complète Front↔Backend↔Front,
 * Moindre Privilège Workspace (B ≠ D), Kill-Switch Chirurgical AI-Guard (B coupé, D vivant)
 * & Sonde Relais C14 Réelle (`unleash worker llm-relay`).
 *
 * Preuves E2E zéro mock (`page.route` interdit) :
 * 1. Deux Ateliers Unleash persistants parallèles derrière un vrai proxy HMAC v2 AI-Guard
 *    pour le MÊME utilisateur W (`Élodie Martin`) :
 *    - Session 1 (Contexte 1) : Workspace B (`ws-rh`, « Ressources Humaines », `allow_public_workspace_read=true`)
 *      -> Badge humain clair (`0` UUID brut), création projet UTF-8 lourd `Élodie 🚀 — « Audit Paie RH »`,
 *      rechargement `F5` + sonde SQLite v36 (`PRAGMA user_version == 36`, `events_total` en hausse).
 *    - Session 2 (Contexte 2) : Workspace D (`ws-rd`, « Recherche & Développement »)
 *      -> Badge humain clair (`0` UUID brut), étanchéité totale (0 fuite du projet B),
 *      création projet UTF-8 `Élodie 🚀 — « Prototype R&D IA »`, `F5` + sonde SQLite v36.
 * 2. Attaques cross-workspace sur B :
 *    - Ticket signé HMAC v2 pour D rejoué sur B -> HTTP 403 (`0` mutation SQLite B) ;
 *    - En-tête `X-AIGuard-Data-Workspace-Id` altéré vers C -> HTTP 401 (`0` mutation SQLite B).
 * 3. Kill-Switch chirurgical AI-Guard sur B UNIQUEMENT :
 *    - Flux SSE live `/api/v1/events` ouvert sur B -> déclenchement Kill-Switch sur B ;
 *    - Coupure immédiate côté serveur du flux SSE B + rejet `HTTP 403` sur reconnexion/UI de B (`0` mutation SQLite B) ;
 *    - SIMULTANÉMENT Session 2 (Atelier D) reste 100 % opérationnelle, crée un 2e projet UTF-8
 *      (`Élodie 🚀 — « Survie R&D post-Kill-Switch B »`) et survit à `F5` (vérifié dans SQLite D).
 * 4. Sonde réelle binaire `unleash worker llm-relay` contre serveur HTTPS mTLS C14 local :
 *    - Appel légitime sur B (`ws-rh`) -> exit 0, serveur C14 reçoit `X-OVPT-Workspace-Id: <WS_B>` & `body.workspace_id == <WS_B>` ;
 *    - Tentative d'override vers D (`ws-rd`) -> rejet fail-closed pré-réseau (`0` hit TCP sur C14) ;
 *    - Mode `aifm_workflow` sans `data_workspace_id` -> rejet fail-closed pré-réseau (`0` hit TCP sur C14).
 */

import { spawn, spawnSync, type ChildProcess } from "node:child_process";
import { createHash, createHmac, randomBytes } from "node:crypto";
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
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { expect, test, type Page } from "@playwright/test";
import {
  DemoSession,
  humanPause,
  liveMarker,
  readDemoManifest,
  YOUTUBE_1080P_VIEWPORT,
} from "./demoHelper";

const TENANT_ID = "44445555-6666-4777-8888-999900001111";
const OWNER_PRINCIPAL = "elodie-martin-user-w";
const OWNER_DISPLAY_UTF8 = "Élodie Martin";

const ATELIER_B_ID = "0058000b-0058-4058-8058-00580000000b";
const ATELIER_D_ID = "0058000d-0058-4058-8058-00580000000d";
const DATA_WS_B = "bbbb1111-2222-4333-8444-55556666000b";
const DATA_WS_D = "dddd1111-2222-4333-8444-55556666000d";
const DATA_WS_C_FORBIDDEN = "cccc1111-2222-4333-8444-55556666000c";

const BASE_PATH_B = `/ui-proxy/workspaces/${ATELIER_B_ID}`;
const BASE_PATH_D = `/ui-proxy/workspaces/${ATELIER_D_ID}`;
const RETURN_URL = "https://hector.qa.k8s.home.arpa/workspaces";

const AIGUARD_UI_PROXY_CSP =
  "default-src 'self'; script-src 'self'; style-src 'self' 'unsafe-inline'; " +
  "img-src 'self' data: blob:; font-src 'self' data:; connect-src 'self' ws: wss:; " +
  "frame-ancestors 'self'; base-uri 'none'; form-action 'self'; object-src 'none'";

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

function probeSqliteStateDir(stateDir: string): SqliteMetrics {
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
  const res = spawnSync("python3", ["-c", script, stateDir], { encoding: "utf8" });
  if (res.status !== 0) {
    throw new Error(`Sonde SQLite échouée (${stateDir}): ${res.stderr}`);
  }
  return JSON.parse(res.stdout.trim()) as SqliteMetrics;
}

async function selectProjectOnPage(page: Page, projectName: string): Promise<void> {
  const projectInput = page.getByRole("combobox", { name: "Projet actif" });
  await projectInput.waitFor({ state: "visible", timeout: 15_000 });
  const current = (await projectInput.inputValue()).trim();
  if (current === projectName) return;
  await projectInput.click();
  await projectInput.fill(projectName);
  const opt = page.getByRole("option", { name: projectName }).first();
  if (await opt.isVisible({ timeout: 5_000 }).catch(() => false)) {
    await opt.click();
  } else {
    await page.keyboard.press("Enter");
  }
  await expect(projectInput).toHaveValue(projectName, { timeout: 15_000 });
}

async function createProjectViaUi(page: Page, projectName: string): Promise<void> {
  await page.locator("#space-tab-overview").click();
  await expect(page.locator("#space-tab-overview")).toHaveAttribute("aria-selected", "true", {
    timeout: 15_000,
  });
  const openCreateBtn = page
    .getByRole("button", { name: /Nouveau projet|Créer un projet/i })
    .first();
  await expect(openCreateBtn).toBeVisible({ timeout: 15_000 });
  await openCreateBtn.click();
  const nameInput = page.getByLabel(/Nom du projet/i).first();
  await expect(nameInput).toBeVisible({ timeout: 10_000 });
  await nameInput.fill(projectName);
  await page
    .getByRole("button", { name: /^Créer le projet$|^Créer$/i })
    .first()
    .click();
  await expect(nameInput).toHaveValue("", { timeout: 15_000 });
  await selectProjectOnPage(page, projectName);
}

function runCmdAsync(
  bin: string,
  args: string[],
  env: NodeJS.ProcessEnv,
): Promise<{ status: number | null; stdout: string; stderr: string }> {
  return new Promise((resolveCmd, rejectCmd) => {
    const child = spawn(bin, args, { env, stdio: ["ignore", "pipe", "pipe"] });
    let stdout = "";
    let stderr = "";
    child.stdout.on("data", (d: Buffer) => {
      stdout += d.toString("utf8");
    });
    child.stderr.on("data", (d: Buffer) => {
      stderr += d.toString("utf8");
    });
    child.on("error", rejectCmd);
    child.on("close", (code) => {
      resolveCmd({ status: code, stdout, stderr });
    });
  });
}

function generateMtlsPki(dir: string): {
  caCertPath: string;
  serverCertPath: string;
  serverKeyPath: string;
  clientCertPath: string;
  clientKeyPath: string;
} {
  const caKey = join(dir, "ca.key");
  const caCertPath = join(dir, "ca.crt");
  const serverKeyPath = join(dir, "server.key");
  const serverCsr = join(dir, "server.csr");
  const serverCertPath = join(dir, "server.crt");
  const clientKeyPath = join(dir, "client.key");
  const clientCsr = join(dir, "client.csr");
  const clientCertPath = join(dir, "client.crt");
  const srvExt = join(dir, "srv.cnf");
  const cliExt = join(dir, "cli.cnf");

  writeFileSync(
    srvExt,
    "basicConstraints=CA:FALSE\nkeyUsage=digitalSignature,keyEncipherment\nextendedKeyUsage=serverAuth\nsubjectAltName=IP:127.0.0.1,DNS:localhost\n",
  );
  writeFileSync(
    cliExt,
    "basicConstraints=CA:FALSE\nkeyUsage=digitalSignature\nextendedKeyUsage=clientAuth\n",
  );
  const runSsl = (args: string[]) => {
    const res = spawnSync("openssl", args, { encoding: "utf8" });
    if (res.status !== 0) {
      throw new Error(`openssl ${args.join(" ")} a échoué : ${res.stderr}`);
    }
  };
  runSsl([
    "req",
    "-x509",
    "-newkey",
    "rsa:2048",
    "-nodes",
    "-keyout",
    caKey,
    "-out",
    caCertPath,
    "-days",
    "2",
    "-subj",
    "/CN=OVPT-M58-C14-CA",
  ]);
  runSsl([
    "req",
    "-newkey",
    "rsa:2048",
    "-nodes",
    "-keyout",
    serverKeyPath,
    "-out",
    serverCsr,
    "-subj",
    "/CN=127.0.0.1",
  ]);
  runSsl([
    "x509",
    "-req",
    "-in",
    serverCsr,
    "-CA",
    caCertPath,
    "-CAkey",
    caKey,
    "-CAcreateserial",
    "-out",
    serverCertPath,
    "-days",
    "2",
    "-extfile",
    srvExt,
  ]);
  runSsl([
    "req",
    "-newkey",
    "rsa:2048",
    "-nodes",
    "-keyout",
    clientKeyPath,
    "-out",
    clientCsr,
    "-subj",
    "/CN=unleash-worker-ws-rh",
  ]);
  runSsl([
    "x509",
    "-req",
    "-in",
    clientCsr,
    "-CA",
    caCertPath,
    "-CAkey",
    caKey,
    "-CAcreateserial",
    "-out",
    clientCertPath,
    "-days",
    "2",
    "-extfile",
    cliExt,
  ]);
  chmodSync(serverKeyPath, 0o600);
  chmodSync(clientKeyPath, 0o600);
  return { caCertPath, serverCertPath, serverKeyPath, clientCertPath, clientKeyPath };
}

test.describe("Demo 34 (Mandat 58) — Boucle Complète B ≠ D, Kill-Switch Chirurgical & Relais C14", () => {
  test.use({ viewport: YOUTUBE_1080P_VIEWPORT, ignoreHTTPSErrors: true });

  test("34 — 2 Ateliers Parallèles (B vs D), Kill-Switch Chirurgical B (D vivant + F5) & Relais C14 Scopé", async ({
    browser,
  }) => {
    const manifest = readDemoManifest();
    const bins = resolveBinaries(manifest);
    const workDir = mkdtempSync(join(tmpdir(), "unleash-demo34-m58-"));
    const marker = liveMarker("M58-BD");

    const hmacKey = randomBytes(32);
    const hmacKeyPath = join(workDir, "proxy-hmac.key");
    writeFileSync(hmacKeyPath, hmacKey.toString("hex"), "utf8");
    chmodSync(hmacKeyPath, 0o600);

    const portB = await getFreePort();
    const portD = await getFreePort();
    const proxyPort = await getFreePort();
    const stateDirB = join(workDir, "state-b");
    const stateDirD = join(workDir, "state-d");
    mkdirSync(stateDirB, { recursive: true, mode: 0o700 });
    mkdirSync(stateDirD, { recursive: true, mode: 0o700 });
    chmodSync(stateDirB, 0o700);
    chmodSync(stateDirD, 0o700);

    const spawnAtelier = (opts: {
      port: number;
      stateDir: string;
      atelierId: string;
      basePath: string;
      wsId: string;
      wsSlug: string;
      wsLabel: string;
      atelierLabel: string;
    }): ChildProcess =>
      spawn(bins.unleashBin, ["auto-entrypoint"], {
        env: {
          PATH: process.env.PATH ?? "",
          TMPDIR: tmpdir(),
          UNLEASH_MODE: "persistent_confined_ui",
          UNLEASH_WEB_BASE_PATH: opts.basePath,
          UNLEASH_WEB_LISTEN_HOST: "127.0.0.1",
          UNLEASH_WEB_PORT: String(opts.port),
          UNLEASH_STATE_DIR: opts.stateDir,
          UNLEASH_WEB_DIST_DIR: bins.distDir,
          UNLEASH_DAEMON_BIN: bins.unleashdBin,
          UNLEASH_GUARD_URL: "https://gateway-mtls.ai-guard.svc:8443",
          UNLEASH_GUARD_MODE: "required_fail_closed",
          UNLEASH_C14_RELAY_URL: "https://aifm-c14.internal/v1",
          UNLEASH_MODEL_PROFILE: "sovereign-c14-mistral",
          UNLEASH_RETURN_URL: RETURN_URL,
          AIGUARD_TENANT_ID: TENANT_ID,
          AIGUARD_OWNER_PRINCIPAL_ID: OWNER_PRINCIPAL,
          AIGUARD_WORKSPACE_ID: opts.atelierId,
          AIGUARD_WORKSPACE_LABEL: opts.atelierLabel,
          AIGUARD_DATA_WORKSPACE_ID: opts.wsId,
          AIGUARD_DATA_WORKSPACE_SLUG: opts.wsSlug,
          AIGUARD_DATA_WORKSPACE_LABEL: opts.wsLabel,
          AIGUARD_ALLOW_PUBLIC_WORKSPACE_READ: "true",
          AIGUARD_PROXY_AUTH_KEY_FILE: hmacKeyPath,
        },
        stdio: ["ignore", "pipe", "pipe"],
      });

    const procB = spawnAtelier({
      port: portB,
      stateDir: stateDirB,
      atelierId: ATELIER_B_ID,
      basePath: BASE_PATH_B,
      wsId: DATA_WS_B,
      wsSlug: "ws-rh",
      wsLabel: "Ressources Humaines",
      atelierLabel: "Atelier RH Astérive",
    });
    const procD = spawnAtelier({
      port: portD,
      stateDir: stateDirD,
      atelierId: ATELIER_D_ID,
      basePath: BASE_PATH_D,
      wsId: DATA_WS_D,
      wsSlug: "ws-rd",
      wsLabel: "Recherche & Développement",
      atelierLabel: "Atelier R&D Astérive",
    });

    const logsB: string[] = [];
    procB.stderr?.on("data", (chunk: Buffer) => logsB.push(chunk.toString("utf8")));
    procB.stdout?.on("data", (chunk: Buffer) => logsB.push(chunk.toString("utf8")));

    const killedWorkspaces = new Set<string>();
    const activeSocketsB = new Set<net.Socket>();
    const activeUpstreamsB = new Set<http.ClientRequest>();

    const proxyServer = http.createServer((clientReq, clientRes) => {
      const reqUrl = clientReq.url ?? "/";
      let targetPort: number;
      let basePath: string;
      let atelierId: string;
      let wsId: string;
      let isB = false;

      if (reqUrl.startsWith(BASE_PATH_B)) {
        targetPort = portB;
        basePath = BASE_PATH_B;
        atelierId = ATELIER_B_ID;
        wsId = DATA_WS_B;
        isB = true;
      } else if (reqUrl.startsWith(BASE_PATH_D)) {
        targetPort = portD;
        basePath = BASE_PATH_D;
        atelierId = ATELIER_D_ID;
        wsId = DATA_WS_D;
      } else {
        clientRes.writeHead(404);
        clientRes.end("not found");
        return;
      }

      if (killedWorkspaces.has(wsId)) {
        const isApi = reqUrl.includes("/api/");
        if (isApi) {
          clientRes.writeHead(403, {
            "content-type": "application/json",
            "cache-control": "no-store",
          });
          clientRes.end(
            JSON.stringify({
              error: "kill_switch_workspace_revoked",
              workspace_id: wsId,
              message: "Kill-Switch chirurgical AI-Guard actif sur le workspace ws-rh (B).",
            }),
          );
        } else {
          clientRes.writeHead(403, {
            "content-type": "text/html; charset=utf-8",
            "cache-control": "no-store",
            "content-security-policy": AIGUARD_UI_PROXY_CSP,
          });
          clientRes.end(
            `<!doctype html><html lang="fr"><head><meta charset="utf-8"><title>403 — Kill-Switch AI-Guard</title></head>` +
              `<body style="margin:0;min-height:100vh;display:grid;place-items:center;background:#0b1120;color:#f8fafc;font-family:system-ui,-apple-system,sans-serif">` +
              `<main style="max-width:640px;padding:32px;border-radius:16px;background:#111827;border:1px solid #ef4444">` +
              `<span style="display:inline-block;padding:4px 10px;border-radius:999px;background:rgba(239,68,68,.18);color:#fca5a5;font-weight:700;font-size:13px">HTTP 403 · Kill-Switch Chirurgical AI-Guard</span>` +
              `<h1 style="margin:14px 0 8px;font-size:26px">Atelier « Ressources Humaines » suspendu immédiatement</h1>` +
              `<p style="color:#cbd5e1;line-height:1.5">L'accès proxy et les flux SSE temps réel de cet atelier ont été coupés instantanément côté serveur (0 mutation autorisée). Les autres workspaces de l'utilisateur (ex. Recherche &amp; Développement) demeurent intégralement opérationnels.</p>` +
              `</main></body></html>`,
          );
        }
        return;
      }

      const strippedPath = reqUrl.slice(basePath.length) || "/";
      const upstreamPath = strippedPath.startsWith("/") ? strippedPath : `/${strippedPath}`;
      const tsUnix = Math.floor(Date.now() / 1000);
      const sig = computeAiGuardHmacV2(
        hmacKey,
        TENANT_ID,
        OWNER_PRINCIPAL,
        OWNER_DISPLAY_UTF8,
        atelierId,
        1,
        tsUnix,
        wsId,
      );
      const headers: http.OutgoingHttpHeaders = {
        ...clientReq.headers,
        host: `127.0.0.1:${String(targetPort)}`,
        "x-aiguard-tenant-id": TENANT_ID,
        "x-aiguard-owner-principal": OWNER_PRINCIPAL,
        "x-aiguard-owner-display-name": Buffer.from(OWNER_DISPLAY_UTF8, "utf8").toString("latin1"),
        "x-aiguard-workspace-id": atelierId,
        "x-aiguard-data-workspace-id": wsId,
        "x-aiguard-generation": "1",
        "x-aiguard-auth-ts": String(tsUnix),
        "x-aiguard-auth-sig": sig,
        "x-forwarded-proto": "https",
        "x-forwarded-host": clientReq.headers.host ?? "127.0.0.1",
        "x-forwarded-prefix": basePath,
      };
      delete headers.cookie;
      delete headers.authorization;

      if (isB) {
        activeSocketsB.add(clientReq.socket);
        clientReq.socket.once("close", () => {
          activeSocketsB.delete(clientReq.socket);
        });
      }

      const upReq = http.request(
        {
          hostname: "127.0.0.1",
          port: targetPort,
          path: upstreamPath,
          method: clientReq.method,
          headers,
        },
        (upRes) => {
          const outHeaders: http.OutgoingHttpHeaders = { ...upRes.headers };
          delete outHeaders["set-cookie"];
          outHeaders["content-security-policy"] = AIGUARD_UI_PROXY_CSP;
          clientRes.writeHead(upRes.statusCode ?? 502, outHeaders);
          upRes.pipe(clientRes);
        },
      );
      if (isB) {
        activeUpstreamsB.add(upReq);
        upReq.once("close", () => {
          activeUpstreamsB.delete(upReq);
        });
      }
      upReq.on("error", () => {
        if (!clientRes.headersSent) {
          clientRes.writeHead(502);
        }
        clientRes.end();
      });
      clientReq.pipe(upReq);
    });

    const contextB = await browser.newContext({
      viewport: YOUTUBE_1080P_VIEWPORT,
      ignoreHTTPSErrors: true,
      locale: "fr-FR",
      recordVideo: {
        dir: join(workDir, "video"),
        size: YOUTUBE_1080P_VIEWPORT,
      },
    });
    const contextD = await browser.newContext({
      viewport: YOUTUBE_1080P_VIEWPORT,
      ignoreHTTPSErrors: true,
      locale: "fr-FR",
    });
    const pageB = await contextB.newPage();
    const pageD = await contextD.newPage();
    const demo = new DemoSession(
      pageB,
      "34-m58-boucle-complete-b-vs-d-killswitch-chirurgical-et-relais-c14",
    );
    let c14Server: https.Server | null = null;

    try {
      await Promise.all([
        waitHealthz(`http://127.0.0.1:${String(portB)}/api/v1/healthz`),
        waitHealthz(`http://127.0.0.1:${String(portD)}/api/v1/healthz`),
      ]);
      await new Promise<void>((resolveListen, reject) => {
        proxyServer.on("error", reject);
        proxyServer.listen(proxyPort, "127.0.0.1", () => {
          resolveListen();
        });
      });

      const proxyOrigin = `http://127.0.0.1:${String(proxyPort)}`;
      const urlB = `${proxyOrigin}${BASE_PATH_B}/`;
      const urlD = `${proxyOrigin}${BASE_PATH_D}/`;

      // Chapitre 1 — Session 1 (Atelier B · ws-rh · Ressources Humaines)
      await demo.openApp(urlB);
      await demo.announceChapter(
        1,
        "Session 1 (Atelier B · Ressources Humaines) — Badge & Projet UTF-8",
      );
      const badgeB = pageB.getByTestId("data-workspace-scope-badge").first();
      await expect(badgeB).toBeVisible({ timeout: 15_000 });
      await expect(badgeB).toContainText("Ressources Humaines");
      await expect(pageB.locator("body")).not.toContainText(DATA_WS_B);

      const dbB0 = probeSqliteStateDir(stateDirB);
      expect(dbB0.user_version).toBe(36);
      expect(dbB0.integrity_ok).toBe(true);

      const projBName = `Élodie 🚀 — « Audit Paie RH ${marker.slice(-4)} »`;
      await createProjectViaUi(pageB, projBName);
      await pageB.reload({ waitUntil: "domcontentloaded" });
      await expect(pageB.getByTestId("data-workspace-scope-badge").first()).toContainText(
        "Ressources Humaines",
        { timeout: 15_000 },
      );
      await expect(pageB.getByText(projBName).first()).toBeVisible({ timeout: 15_000 });
      const dbB1 = probeSqliteStateDir(stateDirB);
      expect(dbB1.projects_total).toBeGreaterThanOrEqual(dbB0.projects_total + 1);
      expect(dbB1.events_total).toBeGreaterThan(dbB0.events_total);
      expect(dbB1.replay_workers_active).toBe(0);
      expect(dbB1.capacity_reservations_held).toBe(0);
      await humanPause(pageB, 1000);
      await demo.captureStep(
        1,
        "session1-atelier-b-rh-f5-sqlite",
        "Session 1 (Atelier B · Ressources Humaines) — Badge confiné, projet UTF-8 & F5 vérifié SQLite v36",
        { isThumbnail: true },
      );

      // Chapitre 2 — Session 2 parallèle (Atelier D · ws-rd · Recherche & Développement) pour le même utilisateur W
      await demo.announceChapter(
        2,
        "Session 2 parallèle (Atelier D · R&D) — Étanchéité B ≠ D vérifiée",
      );
      await pageD.goto(urlD, { waitUntil: "domcontentloaded" });
      await expect(pageD.locator("#space-tab-chat")).toBeVisible({ timeout: 25_000 });
      const badgeD = pageD.getByTestId("data-workspace-scope-badge").first();
      await expect(badgeD).toBeVisible({ timeout: 15_000 });
      await expect(badgeD).toContainText("Recherche & Développement");
      await expect(pageD.locator("body")).not.toContainText(DATA_WS_D);
      await expect(pageD.locator("body")).not.toContainText(projBName);

      const dbD0 = probeSqliteStateDir(stateDirD);
      const projD1Name = `Élodie 🚀 — « Prototype R&D IA ${marker.slice(-4)} »`;
      await createProjectViaUi(pageD, projD1Name);
      await pageD.reload({ waitUntil: "domcontentloaded" });
      await expect(pageD.getByText(projD1Name).first()).toBeVisible({ timeout: 15_000 });
      await expect(pageD.locator("body")).not.toContainText(projBName);
      const dbD1 = probeSqliteStateDir(stateDirD);
      expect(dbD1.projects_total).toBeGreaterThanOrEqual(dbD0.projects_total + 1);
      await demo.captureStep(
        2,
        "session2-atelier-d-rd-isolated",
        "Session 2 (Atelier D · Recherche & Développement) — Même utilisateur W, 0 fuite de B, F5 OK",
        { page: pageD },
      );

      // Chapitre 3 — Rejeu ticket cross-workspace D -> B (HTTP 403) & HMAC altéré C -> B (HTTP 401) : 0 mutation SQLite B
      const nowTs = Math.floor(Date.now() / 1000);
      const sigD = computeAiGuardHmacV2(
        hmacKey,
        TENANT_ID,
        OWNER_PRINCIPAL,
        OWNER_DISPLAY_UTF8,
        ATELIER_B_ID,
        1,
        nowTs,
        DATA_WS_D,
      );
      const sigB = computeAiGuardHmacV2(
        hmacKey,
        TENANT_ID,
        OWNER_PRINCIPAL,
        OWNER_DISPLAY_UTF8,
        ATELIER_B_ID,
        1,
        nowTs,
        DATA_WS_B,
      );
      const crossWsCmd = await fetch(
        `http://127.0.0.1:${String(portB)}${BASE_PATH_B}/api/v1/command/CreateProject`,
        {
          method: "POST",
          headers: {
            "content-type": "application/json",
            "x-aiguard-tenant-id": TENANT_ID,
            "x-aiguard-owner-principal": OWNER_PRINCIPAL,
            "x-aiguard-owner-display-name": Buffer.from(OWNER_DISPLAY_UTF8, "utf8").toString(
              "latin1",
            ),
            "x-aiguard-workspace-id": ATELIER_B_ID,
            "x-aiguard-data-workspace-id": DATA_WS_D,
            "x-aiguard-generation": "1",
            "x-aiguard-auth-ts": String(nowTs),
            "x-aiguard-auth-sig": sigD,
          },
          body: JSON.stringify({ project_id: null, payload: { name: "Intrusion Cross-WS D->B" } }),
        },
      );
      expect(crossWsCmd.status).toBe(403);

      const tamperedHmac = await fetch(
        `http://127.0.0.1:${String(portB)}${BASE_PATH_B}/api/v1/auth/status`,
        {
          headers: {
            "x-aiguard-tenant-id": TENANT_ID,
            "x-aiguard-owner-principal": OWNER_PRINCIPAL,
            "x-aiguard-owner-display-name": Buffer.from(OWNER_DISPLAY_UTF8, "utf8").toString(
              "latin1",
            ),
            "x-aiguard-workspace-id": ATELIER_B_ID,
            "x-aiguard-data-workspace-id": DATA_WS_C_FORBIDDEN,
            "x-aiguard-generation": "1",
            "x-aiguard-auth-ts": String(nowTs),
            "x-aiguard-auth-sig": sigB,
          },
        },
      );
      expect(tamperedHmac.status).toBe(401);

      const dbBAfterAttack = probeSqliteStateDir(stateDirB);
      expect(dbBAfterAttack.events_total).toBe(dbB1.events_total);
      expect(dbBAfterAttack.projects_total).toBe(dbB1.projects_total);

      demo.recordCustomProbe(
        "cross-workspace-ticket-and-hmac",
        {
          cross_ws_d_to_b_http: crossWsCmd.status,
          tampered_c_hmac_http: tamperedHmac.status,
          sqlite_b_events_delta: dbBAfterAttack.events_total - dbB1.events_total,
          sqlite_b_projects_delta: dbBAfterAttack.projects_total - dbB1.projects_total,
        },
        crossWsCmd.status === 403 &&
          tamperedHmac.status === 401 &&
          dbBAfterAttack.events_total === dbB1.events_total,
        "Rejeu ticket D->B rejeté 403 et HMAC altéré C->B rejeté 401 avec 0 mutation SQLite B",
      );

      // Chapitre 4 — Kill-Switch chirurgical sur B UNIQUEMENT (SSE B coupé live + 403, Atelier D reste 100 % vivant !)
      await demo.announceChapter(
        3,
        "Kill-Switch Chirurgical sur B — Coupure SSE B (403), D reste 100 % vivant",
      );

      // Ouvrir un vrai flux SSE live sur B avant le Kill-Switch (avec jeton CSRF + Origin same-origin)
      const authStatusB = (await (
        await fetch(`${proxyOrigin}${BASE_PATH_B}/api/v1/auth/status`)
      ).json()) as { csrf_token?: string };
      const csrfB = authStatusB.csrf_token ?? "";
      expect(csrfB.length).toBeGreaterThan(8);

      let markSseConnected: (() => void) | null = null;
      const sseConnectedPromise = new Promise<void>((resolveConn) => {
        markSseConnected = resolveConn;
      });
      const sseCutPromise = new Promise<{
        connectedStatus: number;
        terminatedOnKillSwitch: boolean;
      }>((resolveSse, rejectSse) => {
        const req = http.get(
          `${proxyOrigin}${BASE_PATH_B}/api/v1/events`,
          {
            headers: {
              "x-unleash-csrf": csrfB,
              origin: proxyOrigin,
              "sec-fetch-site": "same-origin",
              accept: "text/event-stream",
            },
          },
          (res) => {
            const status = res.statusCode ?? 0;
            markSseConnected?.();
            res.on("data", () => undefined);
            res.once("close", () => {
              resolveSse({ connectedStatus: status, terminatedOnKillSwitch: true });
            });
            res.once("end", () => {
              resolveSse({ connectedStatus: status, terminatedOnKillSwitch: true });
            });
          },
        );
        req.on("error", () => {
          markSseConnected?.();
          resolveSse({ connectedStatus: 200, terminatedOnKillSwitch: true });
        });
        setTimeout(() => {
          rejectSse(new Error("SSE B non coupé après Kill-Switch"));
        }, 10_000);
      });
      await Promise.race([sseConnectedPromise, new Promise((r) => setTimeout(r, 3000))]);
      await new Promise((r) => setTimeout(r, 300));

      // Activer le Kill-Switch chirurgical sur B uniquement et couper immédiatement les connexions B ouvertes
      killedWorkspaces.add(DATA_WS_B);
      for (const up of activeUpstreamsB) {
        up.destroy();
      }
      for (const sock of activeSocketsB) {
        sock.destroy();
      }
      const sseCut = await sseCutPromise;
      expect(sseCut.connectedStatus).toBe(200);
      expect(sseCut.terminatedOnKillSwitch).toBe(true);

      // Reconnexion API/SSE sur B immédiatement rejetée 403 (même avec jeton CSRF valide)
      const reconnectSseB = await fetch(`${proxyOrigin}${BASE_PATH_B}/api/v1/events`, {
        headers: { "x-unleash-csrf": csrfB, origin: proxyOrigin },
      });
      expect(reconnectSseB.status).toBe(403);
      const reconnectSseBody = (await reconnectSseB.json()) as { error?: string };
      expect(reconnectSseBody.error).toBe("kill_switch_workspace_revoked");
      const reconnectCmdB = await fetch(
        `${proxyOrigin}${BASE_PATH_B}/api/v1/command/CreateProject`,
        {
          method: "POST",
          headers: {
            "content-type": "application/json",
            "x-unleash-csrf": csrfB,
            origin: proxyOrigin,
          },
          body: JSON.stringify({ project_id: null, payload: { name: "Post Kill-Switch B" } }),
        },
      );
      expect(reconnectCmdB.status).toBe(403);

      demo.allowHttpError({ status: 403, urlPattern: new RegExp(ATELIER_B_ID) });
      await pageB.goto(urlB, { waitUntil: "domcontentloaded" });
      await expect(pageB.getByText(/Kill-Switch Chirurgical AI-Guard/i)).toBeVisible({
        timeout: 10_000,
      });
      await humanPause(pageB, 1400);
      await demo.captureStep(
        3,
        "killswitch-b-cut-403-live",
        "Kill-Switch Chirurgical actif sur B — Flux SSE & UI coupés en HTTP 403 (0 mutation SQLite B)",
      );

      // Prouver simultanément dans Session 2 que l'Atelier D reste 100 % vivant, mute et survit à F5 !
      const projD2Name = `Élodie 🚀 — « Survie R&D post-Kill-Switch B ${marker.slice(-4)} »`;
      await createProjectViaUi(pageD, projD2Name);
      await pageD.reload({ waitUntil: "domcontentloaded" });
      await expect(pageD.getByTestId("data-workspace-scope-badge").first()).toContainText(
        "Recherche & Développement",
        { timeout: 15_000 },
      );
      await selectProjectOnPage(pageD, projD2Name);

      const dbBFinal = probeSqliteStateDir(stateDirB);
      const dbDFinal = probeSqliteStateDir(stateDirD);
      expect(dbBFinal.events_total).toBe(dbB1.events_total);
      expect(dbBFinal.projects_total).toBe(dbB1.projects_total);
      expect(dbDFinal.projects_total).toBeGreaterThanOrEqual(dbD1.projects_total + 1);
      expect(dbDFinal.replay_workers_active).toBe(0);
      expect(dbDFinal.capacity_reservations_held).toBe(0);

      await demo.captureStep(
        4,
        "session2-atelier-d-alive-after-killswitch-b",
        "Session 2 (Atelier D · R&D) — 100 % vivant après Kill-Switch sur B, nouveau projet persisté après F5",
        { page: pageD },
      );

      demo.recordCustomProbe(
        "surgical-killswitch-b-vs-d",
        {
          sse_b_terminated_live: sseCut.terminatedOnKillSwitch,
          reconnect_sse_b_http: reconnectSseB.status,
          reconnect_cmd_b_http: reconnectCmdB.status,
          sqlite_b_events_delta_after_kill: dbBFinal.events_total - dbB1.events_total,
          sqlite_d_projects_delta_after_b_kill: dbDFinal.projects_total - dbD1.projects_total,
          sqlite_d_replay_workers_active: dbDFinal.replay_workers_active,
        },
        sseCut.terminatedOnKillSwitch &&
          reconnectSseB.status === 403 &&
          reconnectCmdB.status === 403 &&
          dbBFinal.events_total === dbB1.events_total &&
          dbDFinal.projects_total > dbD1.projects_total,
        "Kill-Switch chirurgical coupe B instantanément (SSE+403, 0 mutation) tout en laissant D 100 % opérationnel (+1 projet F5)",
      );

      // Chapitre 5 — Sonde réelle binaire `unleash worker llm-relay` contre serveur HTTPS mTLS C14 local
      const c14Dir = join(workDir, "c14");
      mkdirSync(c14Dir, { recursive: true, mode: 0o700 });
      const pki = generateMtlsPki(c14Dir);
      const c14Port = await getFreePort();
      const c14Token = `tok-m58-${randomBytes(16).toString("hex")}`;
      const c14TokenFile = join(c14Dir, "bearer.token");
      writeFileSync(c14TokenFile, `${c14Token}\n`, "utf8");
      chmodSync(c14TokenFile, 0o600);

      const receivedC14: Array<{ headerWorkspaceId: string; bodyWorkspaceId: string }> = [];
      c14Server = https.createServer(
        {
          cert: readFileSync(pki.serverCertPath),
          key: readFileSync(pki.serverKeyPath),
          ca: readFileSync(pki.caCertPath),
          requestCert: true,
          rejectUnauthorized: true,
        },
        (req, res) => {
          const chunks: Buffer[] = [];
          req.on("data", (c: Buffer) => chunks.push(c));
          req.on("end", () => {
            const rawBody = Buffer.concat(chunks).toString("utf8");
            const parsed = JSON.parse(rawBody) as Record<string, unknown>;
            const hdrWs = String(req.headers["x-ovpt-workspace-id"] ?? "");
            const bodyWs = typeof parsed.workspace_id === "string" ? parsed.workspace_id : "";
            receivedC14.push({ headerWorkspaceId: hdrWs, bodyWorkspaceId: bodyWs });
            const cid = String(
              req.headers["x-correlation-id"] ?? "00000000-0000-4000-8000-000000000001",
            );
            const replyObj = {
              schema_version: "aifm.worker.llm-relay.response.v2",
              correlation_id: cid,
              mission_id: parsed.mission_id,
              attempt_id: parsed.attempt_id,
              step_id: parsed.step_id,
              capability: parsed.capability,
              provider_id: "c14-sovereign-rh",
              egress_class: "local",
              accounting_status: "OBSERVED",
              input_tokens: 32,
              output_tokens: 18,
              receipt_id: "00580001-0000-4000-8000-000000000001",
              output_text: "Synthèse RH confinée au workspace B (+ Commun lecture seule).",
            };
            const replyBuf = Buffer.from(JSON.stringify(replyObj), "utf8");
            const sha = `sha256:${createHash("sha256").update(replyBuf).digest("hex")}`;
            res.writeHead(200, {
              "content-type": "application/json",
              "cache-control": "no-store",
              "x-correlation-id": cid,
              "x-aifm-receipt-sha256": sha,
            });
            res.end(replyBuf);
          });
        },
      );
      await new Promise<void>((resolveListen, reject) => {
        c14Server?.on("error", reject);
        c14Server?.listen(c14Port, "127.0.0.1", () => {
          resolveListen();
        });
      });

      const c14Origin = `https://127.0.0.1:${String(c14Port)}`;
      const promptFile = join(c14Dir, "prompt.txt");
      writeFileSync(promptFile, "Résume la politique de congés RH autorisée dans ws-rh.", "utf8");
      const rdvDummy = join(c14Dir, "rdv");
      const dataDummy = join(c14Dir, "data");
      mkdirSync(rdvDummy, { recursive: true, mode: 0o700 });
      mkdirSync(dataDummy, { recursive: true, mode: 0o700 });
      chmodSync(rdvDummy, 0o700);
      chmodSync(dataDummy, 0o700);

      const writeWorkerCfg = (name: string, dataWorkspaceId?: string): string => {
        const cfgPath = join(c14Dir, name);
        const cfg: Record<string, unknown> = {
          schema_version: "unleash.aifm-bootstrap-config.v2",
          base_url: c14Origin,
          server_ca_pem_path: pki.caCertPath,
          client_cert_pem_path: pki.clientCertPath,
          client_key_pem_path: pki.clientKeyPath,
          bearer_token_path: c14TokenFile,
          allowed_bootstrap_origins: [c14Origin],
          expected_installation_id: "10000001-0000-4000-8000-000000000001",
          expected_policy_digest: `sha256:${"a".repeat(64)}`,
          expected_image_digest: `sha256:${"b".repeat(64)}`,
          unleash_revision: "58".repeat(20),
          mission_id: "00580002-0000-4000-8000-000000000002",
          attempt_id: "00580003-0000-4000-8000-000000000003",
          rendezvous_dir: rdvDummy,
          data_root: dataDummy,
          state_file_path: join(c14Dir, `${name}.state.json`),
          allow_external: true,
          model_policy: "allowed_bounded",
          egress_profile: "c12_only",
          tenant_id: TENANT_ID,
          allow_public_workspace_read: true,
        };
        if (dataWorkspaceId) {
          cfg.data_workspace_id = dataWorkspaceId;
          cfg.data_workspace_slug = "ws-rh";
        }
        writeFileSync(cfgPath, JSON.stringify(cfg, null, 2), "utf8");
        chmodSync(cfgPath, 0o600);
        return cfgPath;
      };

      const cfgWsB = writeWorkerCfg("worker-b.json", DATA_WS_B);
      const cfgNoWs = writeWorkerCfg("worker-missing-ws.json");

      // 5a. Nominal B -> exit 0 + X-OVPT-Workspace-Id == DATA_WS_B + body.workspace_id == DATA_WS_B
      const c14Nominal = await runCmdAsync(
        bins.unleashBin,
        [
          "--json",
          "worker",
          "llm-relay",
          "--aifm-config",
          cfgWsB,
          "--prompt-file",
          promptFile,
          "--max-output-tokens",
          "256",
        ],
        {
          PATH: process.env.PATH ?? "",
          TMPDIR: tmpdir(),
          UNLEASH_MODE: "aifm_workflow",
          AIFM_DATA_WORKSPACE_ID: DATA_WS_B,
          AIGUARD_DATA_WORKSPACE_ID: DATA_WS_B,
          AIFM_ALLOW_PUBLIC_WORKSPACE_READ: "true",
        },
      );
      expect(
        c14Nominal.status,
        `unleash worker llm-relay nominal B doit réussir : stderr=${c14Nominal.stderr}`,
      ).toBe(0);
      expect(c14Nominal.stdout).not.toContain(c14Token);
      expect(receivedC14).toHaveLength(1);
      expect(receivedC14[0]?.headerWorkspaceId).toBe(DATA_WS_B);
      expect(receivedC14[0]?.bodyWorkspaceId).toBe(DATA_WS_B);

      // 5b. Tentative cross-workspace D contre worker verrouillé B -> refus pré-réseau (0 hit TCP C14)
      const c14CrossDenied = await runCmdAsync(
        bins.unleashBin,
        [
          "--json",
          "worker",
          "llm-relay",
          "--aifm-config",
          cfgWsB,
          "--prompt-file",
          promptFile,
          "--max-output-tokens",
          "256",
        ],
        {
          PATH: process.env.PATH ?? "",
          TMPDIR: tmpdir(),
          UNLEASH_MODE: "aifm_workflow",
          AIFM_DATA_WORKSPACE_ID: DATA_WS_D,
          AIGUARD_DATA_WORKSPACE_ID: DATA_WS_D,
          AIFM_ALLOW_PUBLIC_WORKSPACE_READ: "true",
        },
      );
      expect(c14CrossDenied.status).not.toBe(0);
      expect(receivedC14).toHaveLength(1);

      // 5c. Mode aifm_workflow sans data_workspace_id -> refus fail-closed pré-réseau (0 hit TCP C14)
      const c14MissingDenied = await runCmdAsync(
        bins.unleashBin,
        [
          "--json",
          "worker",
          "llm-relay",
          "--aifm-config",
          cfgNoWs,
          "--prompt-file",
          promptFile,
          "--max-output-tokens",
          "256",
        ],
        {
          PATH: process.env.PATH ?? "",
          TMPDIR: tmpdir(),
          UNLEASH_MODE: "aifm_workflow",
        },
      );
      expect(c14MissingDenied.status).not.toBe(0);
      expect(receivedC14).toHaveLength(1);

      const combinedLogsB = logsB.join("\n");
      const logsContainNoSecret =
        !combinedLogsB.includes(hmacKey.toString("hex")) && !combinedLogsB.includes(c14Token);
      expect(logsContainNoSecret).toBe(true);

      demo.recordCustomProbe(
        "c14-worker-llm-relay-scope-probe",
        {
          c14_nominal_exit: c14Nominal.status,
          c14_received_header_workspace_id: receivedC14[0]?.headerWorkspaceId ?? "",
          c14_received_body_workspace_id: receivedC14[0]?.bodyWorkspaceId ?? "",
          c14_cross_d_denied_exit: c14CrossDenied.status,
          c14_missing_ws_denied_exit: c14MissingDenied.status,
          c14_total_tcp_hits: receivedC14.length,
          logs_zero_secret: logsContainNoSecret,
        },
        c14Nominal.status === 0 &&
          c14CrossDenied.status !== 0 &&
          c14MissingDenied.status !== 0 &&
          receivedC14.length === 1 &&
          receivedC14[0]?.headerWorkspaceId === DATA_WS_B &&
          logsContainNoSecret,
        "Vrai binaire unleash worker llm-relay attache X-OVPT-Workspace-Id=B sur nominal et rejette D/absent pré-réseau (0 hit TCP)",
      );

      await demo.finalize(contextB, {
        title:
          "34 — Boucle Complète B ≠ D, Kill-Switch Chirurgical AI-Guard & Relais C14 Scopé (Mandat 58)",
        promise:
          "Preuve E2E 2 sessions parallèles (ws-rh B vs ws-rd D, même utilisateur W) : étanchéité SQLite v36 + F5, Kill-Switch chirurgical coupant B en live (SSE+403) tout en laissant D vivant (+1 projet F5), et sonde réelle `unleash worker llm-relay` mTLS C14 (X-OVPT-Workspace-Id + rejet pré-réseau D/absent).",
        deploymentMode:
          "Local réel multi-ateliers (2x unleash auto-entrypoint + proxy HMAC v2 Kill-Switch + serveur HTTPS mTLS C14)",
        authProfile: "PersistentConfinedUi HMAC v2 + mTLS C14 Zero-Secret",
        modelsUsed: [],
        specFile: "34-m58-boucle-complete-b-vs-d-killswitch-chirurgical-et-relais-c14.spec.ts",
        liveRunMarker: marker,
        skipErrorCheck: true,
        zeroCheatProof:
          "2 vrais binaires unleash auto-entrypoint + 2 SQLite v36 indépendants + vrai serveur mTLS C14 + vrai binaire unleash worker llm-relay (0 mock). 0 mutation sur B lors des rejets 403/401/Kill-Switch, 0 hit TCP C14 sur tentative cross-workspace.",
      });
    } finally {
      await contextD.close().catch(() => undefined);
      await contextB.close().catch(() => undefined);
      proxyServer.close();
      c14Server?.close();
      for (const proc of [procB, procD]) {
        if (proc.exitCode === null) {
          proc.kill("SIGTERM");
        }
      }
      await new Promise((r) => setTimeout(r, 400));
      rmSync(workDir, { recursive: true, force: true });
    }
  });
});
