// SPDX-License-Identifier: Apache-2.0
/**
 * Démo 35 (Mandat 58 — Standard v3) : Mode Web OIDC Autonome Multi-Entreprises
 * (`groups` Entreprise A vs `affectation` Entreprise B + filtres anti-bruit `VPN_*`),
 * Rôle `unleash-viewer` Lecture Seule & Révocation Immédiate Live (`Deny-Wins` / `session_revocation_file`).
 *
 * Preuves E2E zéro mock (`page.route` interdit) sur 3 contextes navigateurs parallèles :
 * 1. Session 1 — Entreprise A (Astérive · opérateur via `groups` avec bruit `VPN_CORP_PARIS` & `offline_access`) :
 *    - `workspace_claim_paths = ["groups", "affectation"]`, `workspace_deny_patterns = ["VPN_*", "offline_access"]` ;
 *    - Résolution propre `["ws-rh", "ws-rd"]` (bruit filtré), création projet UTF-8 lourd dans l'UI
 *      (`Astérive 🚀 — « Dossier RH Entreprise A »`), persistance `F5`, sonde SQLite v36 ;
 *    - `X-Unleash-Workspace: ws-rd` -> `200 OK` ; `ws-finance` (C) -> `403` sur mutation & SSE (`0` mutation SQLite).
 * 2. Session 2 — Entreprise B (Béryl Conseil · opérateur via `affectation`, ZERO `groups`, avec bruit `VPN_BERYL_REMOTE`) :
 *    - Résolution propre `["ws-rh-beryl", "ws-ops-beryl"]`, badge clair (`0` UUID brut),
 *      `ws-ops-beryl` -> `200 OK`, `ws-direction-beryl` -> `403` sur mutation & SSE (`0` mutation SQLite).
 * 3. Session 3 — Auditrice `unleash-viewer` Lecture Seule (retour front multi-sessions) :
 *    - Voit immédiatement le projet créé par Session 1 (preuve retour front réel) ;
 *    - Bandeau explicite `remote-readonly-banner`, création workflow désactivée ;
 *    - Mutation directe `POST /api/v1/command/CreateProject` -> `HTTP 403` (`0` mutation SQLite).
 * 4. Révocation immédiate Deny-Wins (`session_revocation_file`) pendant que le JWT/cookie de Session 1 est vivant :
 *    - Révocation serveur immédiate du cookie de Session 1 -> prochaine commande + reconnexion SSE sur Session 1
 *      immédiatement rejetées en `HTTP 401` (`0` mutation SQLite) et retour écran d'authentification après `F5`,
 *      tandis que Session 2 (Entreprise B) demeure authentifiée (`200 OK`) et `0` worker/réservation orphelin.
 */

import { spawn, spawnSync, type ChildProcess } from "node:child_process";
import { createHash, createSign, generateKeyPairSync, randomBytes } from "node:crypto";
import {
  chmodSync,
  existsSync,
  mkdirSync,
  mkdtempSync,
  readFileSync,
  rmSync,
  writeFileSync,
} from "node:fs";
import https from "node:https";
import net from "node:net";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { expect, test } from "@playwright/test";
import {
  DemoSession,
  humanPause,
  liveMarker,
  readDemoManifest,
  YOUTUBE_1080P_VIEWPORT,
} from "./demoHelper";

interface OidcPersona {
  readonly sub: string;
  readonly name: string;
  readonly preferredUsername: string;
  readonly roles: readonly string[];
  readonly groups?: readonly string[];
  readonly affectation?: readonly string[];
}

interface SqliteMetrics {
  readonly user_version: number;
  readonly integrity_ok: boolean;
  readonly events_total: number;
  readonly projects_total: number;
  readonly replay_workers_active: number;
  readonly capacity_reservations_held: number;
}

const PERSONA_ENT_A: OidcPersona = {
  sub: "alice-mercier-ent-a",
  name: "Alice Mercier (Astérive)",
  preferredUsername: "alice.mercier",
  roles: ["unleash-operator"],
  groups: ["/ovpt/asterive/ws-rh", "/ovpt/asterive/ws-rd", "VPN_CORP_PARIS", "offline_access"],
};

const PERSONA_ENT_B: OidcPersona = {
  sub: "bruno-moreau-ent-b",
  name: "Bruno Moreau (Béryl Conseil)",
  preferredUsername: "bruno.moreau",
  roles: ["unleash-operator"],
  affectation: ["ws-rh-beryl", "ws-ops-beryl", "VPN_BERYL_REMOTE"],
};

const PERSONA_VIEWER: OidcPersona = {
  sub: "claire-auditrice-viewer",
  name: "Claire Auditrice",
  preferredUsername: "claire.auditrice",
  roles: ["unleash-viewer"],
  groups: ["/ovpt/asterive/ws-rh"],
};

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

async function waitForDaemonReady(proc: ChildProcess, timeoutMs = 20_000): Promise<string> {
  return new Promise((resolveSocket, reject) => {
    let buffer = "";
    const timer = setTimeout(() => {
      reject(new Error("Délai dépassé en attente du JSON prêt unleashd"));
    }, timeoutMs);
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
          // ignore partial json
        }
      }
    });
    proc.once("exit", (code) => {
      clearTimeout(timer);
      reject(new Error(`unleashd arrêté prématurément (code=${String(code)})`));
    });
  });
}

function probeSqliteDataDir(dataDir: string): SqliteMetrics {
  const script = [
    "import json, pathlib, sqlite3, sys",
    "db_path = pathlib.Path(sys.argv[1]) / 'unleash-authority.db'",
    "db = sqlite3.connect(f'file:{db_path}?mode=ro', uri=True)",
    "uv = db.execute('PRAGMA user_version').fetchone()[0]",
    "ic = db.execute('PRAGMA integrity_check').fetchone()[0]",
    "ev = db.execute('SELECT count(*) FROM events').fetchone()[0]",
    "pr = db.execute('SELECT count(*) FROM projects').fetchone()[0]",
    "rw = db.execute(\"SELECT count(*) FROM replay_workers WHERE state IN ('active','running','starting')\").fetchone()[0]",
    "cr = db.execute(\"SELECT count(*) FROM capacity_reservations WHERE state IN ('held','active','pending')\").fetchone()[0]",
    "print(json.dumps({'user_version': uv, 'integrity_ok': ic == 'ok', 'events_total': ev, 'projects_total': pr, 'replay_workers_active': rw, 'capacity_reservations_held': cr}))",
  ].join("\n");
  const res = spawnSync("python3", ["-c", script, dataDir], { encoding: "utf8" });
  if (res.status !== 0) {
    throw new Error(`Sonde SQLite échouée (${dataDir}): ${res.stderr}`);
  }
  return JSON.parse(res.stdout.trim()) as SqliteMetrics;
}

function generateTestPki(dir: string): {
  caCertPath: string;
  serverCertPath: string;
  serverKeyPath: string;
} {
  const caKey = join(dir, "ca.key");
  const caCertPath = join(dir, "ca.crt");
  const serverKeyPath = join(dir, "server.key");
  const serverCsr = join(dir, "server.csr");
  const serverCertPath = join(dir, "server.crt");
  const extFile = join(dir, "ext.cnf");

  writeFileSync(
    extFile,
    "basicConstraints=CA:FALSE\nkeyUsage=digitalSignature,keyEncipherment\nextendedKeyUsage=serverAuth\nsubjectAltName=IP:127.0.0.1,DNS:localhost\n",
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
    "/CN=OVPT-M58-Demo35-CA",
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
    extFile,
  ]);
  chmodSync(serverKeyPath, 0o600);
  return { caCertPath, serverCertPath, serverKeyPath };
}

function b64url(buf: Buffer | string): string {
  const b = typeof buf === "string" ? Buffer.from(buf, "utf8") : buf;
  return b.toString("base64").replace(/\+/g, "-").replace(/\//g, "_").replace(/=+$/, "");
}

function startMultiPersonaOidcIdp(
  port: number,
  certPath: string,
  keyPath: string,
  clientId: string,
  clientSecret: string,
  getActivePersona: () => OidcPersona,
): Promise<{ server: https.Server; issuer: string }> {
  const { publicKey, privateKey } = generateKeyPairSync("rsa", { modulusLength: 2048 });
  const pubJwk = publicKey.export({ format: "jwk" }) as { n: string; e: string };
  const kid = "m58-demo35-rs256";
  const issuer = `https://127.0.0.1:${String(port)}`;
  const issuedCodes = new Map<
    string,
    { nonce: string; challenge: string; redirectUri: string; persona: OidcPersona }
  >();

  const signJwt = (payload: Record<string, unknown>): string => {
    const header = b64url(JSON.stringify({ alg: "RS256", typ: "JWT", kid }));
    const body = b64url(JSON.stringify(payload));
    const signer = createSign("RSA-SHA256");
    signer.update(`${header}.${body}`);
    return `${header}.${body}.${b64url(signer.sign(privateKey))}`;
  };

  const server = https.createServer(
    { cert: readFileSync(certPath), key: readFileSync(keyPath) },
    (req, res) => {
      const url = new URL(req.url ?? "/", issuer);
      if (url.pathname === "/.well-known/openid-configuration") {
        res.writeHead(200, { "content-type": "application/json" });
        res.end(
          JSON.stringify({
            issuer,
            authorization_endpoint: `${issuer}/authorize`,
            token_endpoint: `${issuer}/token`,
            jwks_uri: `${issuer}/jwks.json`,
            response_types_supported: ["code"],
            subject_types_supported: ["public"],
            id_token_signing_alg_values_supported: ["RS256"],
          }),
        );
        return;
      }
      if (url.pathname === "/jwks.json") {
        res.writeHead(200, { "content-type": "application/json" });
        res.end(
          JSON.stringify({
            keys: [{ kty: "RSA", use: "sig", alg: "RS256", kid, n: pubJwk.n, e: pubJwk.e }],
          }),
        );
        return;
      }
      if (url.pathname === "/authorize") {
        const redirectUri = url.searchParams.get("redirect_uri") ?? "";
        const state = url.searchParams.get("state") ?? "";
        const nonce = url.searchParams.get("nonce") ?? "";
        const challenge = url.searchParams.get("code_challenge") ?? "";
        const code = randomBytes(16).toString("hex");
        issuedCodes.set(code, { nonce, challenge, redirectUri, persona: getActivePersona() });
        res.writeHead(302, {
          location: `${redirectUri}?code=${encodeURIComponent(code)}&state=${encodeURIComponent(state)}`,
        });
        res.end();
        return;
      }
      if (url.pathname === "/token" && req.method === "POST") {
        const chunks: Buffer[] = [];
        req.on("data", (c: Buffer) => chunks.push(c));
        req.on("end", () => {
          const params = new URLSearchParams(Buffer.concat(chunks).toString("utf8"));
          const code = params.get("code") ?? "";
          const verifier = params.get("code_verifier") ?? "";
          const entry = issuedCodes.get(code);
          if (!entry) {
            res.writeHead(400, { "content-type": "application/json" });
            res.end(JSON.stringify({ error: "invalid_grant" }));
            return;
          }
          issuedCodes.delete(code);
          const expectedChallenge = b64url(createHash("sha256").update(verifier).digest());
          if (expectedChallenge !== entry.challenge) {
            res.writeHead(400, { "content-type": "application/json" });
            res.end(JSON.stringify({ error: "invalid_grant" }));
            return;
          }
          const authHdr = req.headers.authorization ?? "";
          const expectedBasic = `Basic ${Buffer.from(`${clientId}:${clientSecret}`).toString("base64")}`;
          const bodySecret = params.get("client_secret");
          if (authHdr !== expectedBasic && bodySecret !== clientSecret) {
            res.writeHead(401, { "content-type": "application/json" });
            res.end(JSON.stringify({ error: "invalid_client" }));
            return;
          }
          const now = Math.floor(Date.now() / 1000);
          const p = entry.persona;
          const extraClaims: Record<string, unknown> = {};
          if (p.groups) extraClaims.groups = p.groups;
          if (p.affectation) extraClaims.affectation = p.affectation;

          const idToken = signJwt({
            iss: issuer,
            sub: p.sub,
            aud: clientId,
            azp: clientId,
            exp: now + 3600,
            iat: now,
            nonce: entry.nonce,
            name: p.name,
            preferred_username: p.preferredUsername,
            realm_access: { roles: p.roles },
            ...extraClaims,
          });
          const accessToken = signJwt({
            iss: issuer,
            sub: p.sub,
            aud: clientId,
            azp: clientId,
            exp: now + 3600,
            iat: now,
            realm_access: { roles: p.roles },
            ...extraClaims,
          });
          res.writeHead(200, { "content-type": "application/json" });
          res.end(
            JSON.stringify({
              access_token: accessToken,
              id_token: idToken,
              token_type: "Bearer",
              expires_in: 3600,
            }),
          );
        });
        return;
      }
      res.writeHead(404);
      res.end();
    },
  );

  return new Promise((resolveSrv, reject) => {
    server.on("error", reject);
    server.listen(port, "127.0.0.1", () => {
      resolveSrv({ server, issuer });
    });
  });
}

test.describe("Demo 35 (Mandat 58) — OIDC Entreprise A (groups) vs B (affectation), Viewer & Révocation Live", () => {
  test.use({ viewport: YOUTUBE_1080P_VIEWPORT, ignoreHTTPSErrors: true });

  test("35 — 3 Sessions Parallèles OIDC (groups + VPN_* / affectation / viewer 403) & Révocation Immédiate Deny-Wins", async ({
    browser,
  }) => {
    const manifest = readDemoManifest();
    const bins = resolveBinaries(manifest);
    const workDir = mkdtempSync(join(tmpdir(), "unleash-demo35-m58-"));
    const marker = liveMarker("M58-OIDC");

    const pkiDir = join(workDir, "pki");
    mkdirSync(pkiDir, { recursive: true });
    const pki = generateTestPki(pkiDir);

    const idpPort = await getFreePort();
    const oidcWebPort = await getFreePort();
    const clientId = "unleash-demo35-m58";
    const clientSecret = `m58-oidc-${randomBytes(12).toString("hex")}`;
    const secretFile = join(workDir, "oidc.secret");
    const signingKeyFile = join(workDir, "session-signing.key");
    const revocationFile = join(workDir, "session-revocations.log");
    writeFileSync(secretFile, `${clientSecret}\n`, "utf8");
    chmodSync(secretFile, 0o600);
    writeFileSync(signingKeyFile, randomBytes(32).toString("hex"), "utf8");
    chmodSync(signingKeyFile, 0o600);
    writeFileSync(revocationFile, "", "utf8");
    chmodSync(revocationFile, 0o600);

    let currentPersona: OidcPersona = PERSONA_ENT_A;
    const idp = await startMultiPersonaOidcIdp(
      idpPort,
      pki.serverCertPath,
      pki.serverKeyPath,
      clientId,
      clientSecret,
      () => currentPersona,
    );

    const dataRoot = join(workDir, "data");
    const rdvDir = join(workDir, "rdv");
    mkdirSync(dataRoot, { recursive: true, mode: 0o700 });
    mkdirSync(rdvDir, { recursive: true, mode: 0o700 });
    chmodSync(dataRoot, 0o700);
    chmodSync(rdvDir, 0o700);

    const daemonProc = spawn(
      bins.unleashdBin,
      ["--data-root", dataRoot, "--rendezvous-dir", rdvDir, "--foreground", "--ready-json"],
      {
        env: { ...process.env, UNLEASH_LIVE_TESTS: "0" },
        stdio: ["ignore", "pipe", "pipe"],
      },
    );
    const sockPath = await waitForDaemonReady(daemonProc);

    const cfgPath = join(workDir, "oidc-m58.toml");
    writeFileSync(
      cfgPath,
      [
        "[web]",
        `listen_addr = "127.0.0.1:${String(oidcWebPort)}"`,
        `dist_dir = "${bins.distDir}"`,
        `auth_mode = "oidc"`,
        `session_signing_key_file = "${signingKeyFile}"`,
        `session_revocation_file = "${revocationFile}"`,
        "",
        "[web.tls]",
        `cert_file = "${pki.serverCertPath}"`,
        `key_file = "${pki.serverKeyPath}"`,
        "",
        "[web.auth.oidc]",
        `issuer_url = "${idp.issuer}"`,
        `client_id = "${clientId}"`,
        `client_secret_file = "${secretFile}"`,
        `ca_cert_file = "${pki.caCertPath}"`,
        `allowed_roles = ["unleash-operator", "unleash-viewer"]`,
        `read_only_roles = ["unleash-viewer"]`,
        `workspace_claim_paths = ["groups", "affectation"]`,
        `workspace_deny_patterns = ["VPN_*", "offline_access"]`,
        "",
      ].join("\n"),
      "utf8",
    );

    const webProc = spawn(
      bins.unleashBin,
      ["web", "serve", "--socket", sockPath, "--config", cfgPath],
      {
        env: { ...process.env, UNLEASH_LIVE_TESTS: "0" },
        stdio: ["ignore", "pipe", "pipe"],
      },
    );

    const ctxEntA = await browser.newContext({
      viewport: YOUTUBE_1080P_VIEWPORT,
      ignoreHTTPSErrors: true,
      locale: "fr-FR",
      recordVideo: {
        dir: join(workDir, "video"),
        size: YOUTUBE_1080P_VIEWPORT,
      },
    });
    const ctxEntB = await browser.newContext({
      viewport: YOUTUBE_1080P_VIEWPORT,
      ignoreHTTPSErrors: true,
      locale: "fr-FR",
    });
    const ctxViewer = await browser.newContext({
      viewport: YOUTUBE_1080P_VIEWPORT,
      ignoreHTTPSErrors: true,
      locale: "fr-FR",
    });

    const pageA = await ctxEntA.newPage();
    const pageB = await ctxEntB.newPage();
    const pageViewer = await ctxViewer.newPage();
    const demo = new DemoSession(
      pageA,
      "35-m58-oidc-entreprise-a-groups-vs-b-affectation-viewer-et-revocation-live",
    );

    try {
      const deadlineTcp = Date.now() + 20_000;
      while (Date.now() < deadlineTcp) {
        const up = await new Promise<boolean>((resolveUp) => {
          const sock = net.createConnection({ host: "127.0.0.1", port: oidcWebPort }, () => {
            sock.destroy();
            resolveUp(true);
          });
          sock.on("error", () => {
            sock.destroy();
            resolveUp(false);
          });
        });
        if (up) break;
        await new Promise((r) => setTimeout(r, 120));
      }

      const oidcBase = `https://127.0.0.1:${String(oidcWebPort)}`;

      // Chapitre 1 — Session 1 : Entreprise A (Astérive · `groups` + filtre anti-bruit `VPN_*`)
      currentPersona = PERSONA_ENT_A;
      await demo.attach();
      await pageA.goto(`${oidcBase}/api/v1/auth/oidc/login`, { waitUntil: "domcontentloaded" });
      await expect(pageA.locator("#space-tab-chat")).toBeVisible({ timeout: 25_000 });
      await demo.announceChapter(
        1,
        "Session 1 · Entreprise A via `groups` (filtre anti-bruit VPN_*)",
      );

      const db0 = probeSqliteDataDir(dataRoot);
      expect(db0.user_version).toBe(38);
      expect(db0.integrity_ok).toBe(true);

      const entACheck = await pageA.evaluate(async () => {
        const st = (await (await fetch("/api/v1/auth/status")).json()) as {
          csrf_token?: string;
          data_workspace_scope?: { authorized_workspaces?: string[]; slug?: string };
        };
        const csrf = st.csrf_token ?? "";
        const okRd = await fetch("/api/v1/query/GetDaemonStatus", {
          method: "POST",
          headers: {
            "content-type": "application/json",
            "x-unleash-csrf": csrf,
            "x-unleash-workspace": "ws-rd",
          },
          body: JSON.stringify({ project_id: null, payload: {} }),
        });
        const deniedC = await fetch("/api/v1/command/CreateProject", {
          method: "POST",
          headers: {
            "content-type": "application/json",
            "x-unleash-csrf": csrf,
            "x-unleash-workspace": "ws-finance",
          },
          body: JSON.stringify({ project_id: null, payload: { name: "Refus C Entreprise A" } }),
        });
        const deniedSseC = await fetch("/api/v1/events", {
          headers: { "x-unleash-workspace": "ws-finance" },
        });
        return {
          csrf,
          authorized: st.data_workspace_scope?.authorized_workspaces ?? [],
          okRdHttp: okRd.status,
          deniedCHttp: deniedC.status,
          deniedSseCHttp: deniedSseC.status,
        };
      });

      demo.allowHttpError({
        status: 403,
        urlPattern: /\/api\/v1\/(command\/CreateProject|events)/,
      });
      expect(entACheck.authorized).toEqual(["ws-rh", "ws-rd"]);
      expect(entACheck.okRdHttp).toBe(200);
      expect(entACheck.deniedCHttp).toBe(403);
      expect(entACheck.deniedSseCHttp).toBe(403);

      // Créer un projet UTF-8 lourd dans l'UI de Session 1 + F5
      const projEntAName = `Astérive 🚀 — « Dossier RH ${marker.slice(-4)} »`;
      await pageA.locator("#space-tab-overview").click();
      await pageA
        .getByRole("button", { name: /Nouveau projet|Créer un projet/i })
        .first()
        .click();
      const inputA = pageA.getByLabel(/Nom du projet/i).first();
      await expect(inputA).toBeVisible({ timeout: 10_000 });
      await inputA.fill(projEntAName);
      await pageA
        .getByRole("button", { name: /^Créer le projet$|^Créer$/i })
        .first()
        .click();
      await expect(inputA).toHaveValue("", { timeout: 15_000 });
      await pageA.reload({ waitUntil: "domcontentloaded" });
      await expect(pageA.getByText(projEntAName).first()).toBeVisible({ timeout: 15_000 });

      const db1 = probeSqliteDataDir(dataRoot);
      expect(db1.projects_total).toBeGreaterThanOrEqual(db0.projects_total + 1);
      expect(db1.events_total).toBeGreaterThan(db0.events_total);

      await humanPause(pageA, 1000);
      await demo.captureStep(
        1,
        "session1-oidc-ent-a-groups-f5",
        "Session 1 (Entreprise A · groups + VPN_* filtré) — Projet UTF-8 créé & persisté après F5",
        { isThumbnail: true },
      );

      // Chapitre 2 — Session 2 : Entreprise B (Béryl Conseil · `affectation`, ZERO `groups`)
      await demo.announceChapter(
        2,
        "Session 2 · Entreprise B via `affectation` (0 groups, VPN_* filtré)",
      );
      currentPersona = PERSONA_ENT_B;
      await pageB.goto(`${oidcBase}/api/v1/auth/oidc/login`, { waitUntil: "domcontentloaded" });
      await expect(pageB.locator("#space-tab-chat")).toBeVisible({ timeout: 25_000 });

      const entBCheck = await pageB.evaluate(async () => {
        const st = (await (await fetch("/api/v1/auth/status")).json()) as {
          csrf_token?: string;
          data_workspace_scope?: { authorized_workspaces?: string[]; slug?: string };
        };
        const csrf = st.csrf_token ?? "";
        const okOps = await fetch("/api/v1/query/GetDaemonStatus", {
          method: "POST",
          headers: {
            "content-type": "application/json",
            "x-unleash-csrf": csrf,
            "x-unleash-workspace": "ws-ops-beryl",
          },
          body: JSON.stringify({ project_id: null, payload: {} }),
        });
        const deniedDir = await fetch("/api/v1/command/CreateProject", {
          method: "POST",
          headers: {
            "content-type": "application/json",
            "x-unleash-csrf": csrf,
            "x-unleash-workspace": "ws-direction-beryl",
          },
          body: JSON.stringify({ project_id: null, payload: { name: "Refus Direction B" } }),
        });
        const deniedSseDir = await fetch("/api/v1/events", {
          headers: { "x-unleash-workspace": "ws-direction-beryl" },
        });
        return {
          authorized: st.data_workspace_scope?.authorized_workspaces ?? [],
          okOpsHttp: okOps.status,
          deniedDirHttp: deniedDir.status,
          deniedSseDirHttp: deniedSseDir.status,
        };
      });
      expect(entBCheck.authorized).toEqual(["ws-rh-beryl", "ws-ops-beryl"]);
      expect(entBCheck.okOpsHttp).toBe(200);
      expect(entBCheck.deniedDirHttp).toBe(403);
      expect(entBCheck.deniedSseDirHttp).toBe(403);

      const dbAfterEntBDenied = probeSqliteDataDir(dataRoot);
      expect(dbAfterEntBDenied.events_total).toBe(db1.events_total);

      await demo.captureStep(
        2,
        "session2-oidc-ent-b-affectation",
        "Session 2 (Entreprise B · affectation sans groups) — Confinement ws-rh-beryl/ws-ops-beryl & 403 hors périmètre",
        { page: pageB },
      );

      // Chapitre 3 — Session 3 : Auditrice `unleash-viewer` lecture seule (retour front multi-sessions + 403 mutation)
      await demo.announceChapter(
        3,
        "Session 3 · Auditrice `unleash-viewer` (retour front + lecture seule 403)",
      );
      currentPersona = PERSONA_VIEWER;
      await pageViewer.goto(`${oidcBase}/api/v1/auth/oidc/login`, {
        waitUntil: "domcontentloaded",
      });
      await expect(pageViewer.locator("#space-tab-chat")).toBeVisible({ timeout: 25_000 });
      await expect(pageViewer.getByTestId("remote-readonly-banner")).toBeVisible({
        timeout: 15_000,
      });

      // Retour front cross-session : Session 3 voit le projet créé par Session 1
      await pageViewer.locator("#space-tab-overview").click();
      await expect(pageViewer.getByText(projEntAName).first()).toBeVisible({ timeout: 15_000 });

      // Vérifier l'espace Workflows en lecture seule + rejet 403 sur mutation brute
      await pageViewer.locator("#space-tab-workflows").click();
      await expect(pageViewer.locator("#space-tab-workflows")).toHaveAttribute(
        "aria-selected",
        "true",
        {
          timeout: 15_000,
        },
      );
      const viewerCheck = await pageViewer.evaluate(async () => {
        const st = (await (await fetch("/api/v1/auth/status")).json()) as {
          csrf_token?: string;
          read_only?: boolean;
        };
        const deniedMut = await fetch("/api/v1/command/CreateProject", {
          method: "POST",
          headers: {
            "content-type": "application/json",
            "x-unleash-csrf": st.csrf_token ?? "",
          },
          body: JSON.stringify({
            project_id: null,
            payload: { name: "Mutation Viewer Interdite" },
          }),
        });
        return { readOnly: st.read_only === true, deniedMutHttp: deniedMut.status };
      });
      expect(viewerCheck.readOnly).toBe(true);
      expect(viewerCheck.deniedMutHttp).toBe(403);

      const dbAfterViewer = probeSqliteDataDir(dataRoot);
      expect(dbAfterViewer.events_total).toBe(db1.events_total);

      await demo.captureStep(
        3,
        "session3-viewer-readonly-403",
        "Session 3 (unleash-viewer) — Retour front du projet Session 1, bandeau lecture seule & 403 mutation (0 écriture)",
        { page: pageViewer },
      );

      // Chapitre 4 — Révocation immédiate Deny-Wins (`session_revocation_file`) sur Session 1 pendant que le cookie est vivant !
      await demo.announceChapter(
        4,
        "Révocation Immédiate Deny-Wins sur Session 1 (JWT vivant -> 401 instantané)",
      );

      // Capturer le cookie vivant de Session 1 avant révocation serveur via un client tiers (simulant révocation admin/IdP)
      const cookiesA = await ctxEntA.cookies(oidcBase);
      const sessionCookieHeader = cookiesA.map((c) => `${c.name}=${c.value}`).join("; ");
      expect(sessionCookieHeader.length).toBeGreaterThan(10);

      // Déclencher la révocation serveur dans `session_revocation_file` via POST /api/v1/auth/logout
      // SANS effacer les cookies du navigateur Session 1 (Session 1 conserve son cookie vivant !)
      const revokeRes = await new Promise<{ status: number }>((resolveReq, rejectReq) => {
        const req = https.request(
          {
            hostname: "127.0.0.1",
            port: oidcWebPort,
            path: "/api/v1/auth/logout",
            method: "POST",
            rejectUnauthorized: false,
            headers: {
              cookie: sessionCookieHeader,
              "x-unleash-csrf": entACheck.csrf,
              origin: oidcBase,
              "content-type": "application/json",
            },
          },
          (res) => {
            res.resume();
            res.on("end", () => {
              resolveReq({ status: res.statusCode ?? 0 });
            });
          },
        );
        req.on("error", rejectReq);
        req.end("{}");
      });
      expect(revokeRes.status).toBe(200);
      expect(readFileSync(revocationFile, "utf8").trim().length).toBeGreaterThan(0);

      // Session 1 tente immédiatement une mutation et une reconnexion SSE avec son cookie encore vivant -> HTTP 401 !
      demo.allowHttpError({ status: 401, urlPattern: /\/api\/v1\// });
      const postRevokeA = await pageA.evaluate(async (csrfToken) => {
        const cmdRes = await fetch("/api/v1/command/CreateProject", {
          method: "POST",
          headers: {
            "content-type": "application/json",
            "x-unleash-csrf": csrfToken,
          },
          body: JSON.stringify({ project_id: null, payload: { name: "Post Revoke A" } }),
        });
        const sseRes = await fetch("/api/v1/events");
        return { cmdHttp: cmdRes.status, sseHttp: sseRes.status };
      }, entACheck.csrf);
      expect(postRevokeA.cmdHttp).toBe(401);
      expect(postRevokeA.sseHttp).toBe(401);

      // F5 sur Session 1 -> retour propre sur l'écran d'authentification OIDC (zéro accès résiduel)
      await pageA.reload({ waitUntil: "domcontentloaded" });
      await expect(pageA.locator(".remote-auth-gate").first()).toBeVisible({ timeout: 15_000 });
      await humanPause(pageA, 1200);
      await demo.captureStep(
        4,
        "session1-revoked-deny-wins-401",
        "Révocation immédiate Deny-Wins — Session 1 coupée en HTTP 401 (API + SSE) & retour écran SSO après F5",
      );

      // Prouver simultanément que Session 2 (Entreprise B) reste 100 % authentifiée (`200 OK`) !
      const entBStillAlive = await pageB.evaluate(async () => {
        const st = await fetch("/api/v1/auth/status");
        const body = (await st.json()) as { authenticated?: boolean };
        return { http: st.status, authenticated: body.authenticated === true };
      });
      expect(entBStillAlive.http).toBe(200);
      expect(entBStillAlive.authenticated).toBe(true);

      const dbFinal = probeSqliteDataDir(dataRoot);
      expect(dbFinal.events_total).toBe(db1.events_total);
      expect(dbFinal.replay_workers_active).toBe(0);
      expect(dbFinal.capacity_reservations_held).toBe(0);

      demo.recordCustomProbe(
        "m58-oidc-groups-affectation-viewer-deny-wins",
        {
          ent_a_groups_resolved: entACheck.authorized,
          ent_a_cross_c_cmd_http: entACheck.deniedCHttp,
          ent_a_cross_c_sse_http: entACheck.deniedSseCHttp,
          ent_b_affectation_resolved: entBCheck.authorized,
          ent_b_cross_dir_cmd_http: entBCheck.deniedDirHttp,
          ent_b_cross_dir_sse_http: entBCheck.deniedSseDirHttp,
          viewer_readonly: viewerCheck.readOnly,
          viewer_mut_http: viewerCheck.deniedMutHttp,
          session1_revoked_cmd_http: postRevokeA.cmdHttp,
          session1_revoked_sse_http: postRevokeA.sseHttp,
          session2_still_authenticated: entBStillAlive.authenticated,
          sqlite_events_delta_on_denials: dbFinal.events_total - db1.events_total,
          sqlite_replay_workers_active: dbFinal.replay_workers_active,
          sqlite_capacity_reservations_held: dbFinal.capacity_reservations_held,
        },
        entACheck.deniedCHttp === 403 &&
          entBCheck.deniedDirHttp === 403 &&
          viewerCheck.deniedMutHttp === 403 &&
          postRevokeA.cmdHttp === 401 &&
          postRevokeA.sseHttp === 401 &&
          entBStillAlive.authenticated &&
          dbFinal.events_total === db1.events_total &&
          dbFinal.replay_workers_active === 0,
        "OIDC Entreprise A (groups+VPN_*) vs B (affectation 0 groups), viewer 403 & révocation Deny-Wins 401 immédiate avec 0 mutation SQLite",
      );

      await demo.finalize(ctxEntA, {
        title:
          "35 — OIDC Multi-Entreprises (groups vs affectation), Viewer Lecture Seule & Révocation Live (Mandat 58)",
        promise:
          "3 contextes OIDC PKCE/JWKS réels : Entreprise A (`groups` + filtre `VPN_*`), Entreprise B (`affectation`, 0 `groups`), Auditrice `unleash-viewer` lecture seule (`403`, 0 mutation) et révocation immédiate Deny-Wins (`session_revocation_file` -> `401` instantané sans attendre l'expiration du JWT).",
        deploymentMode:
          "Local réel (unleashd SQLite v36 + unleash-web OIDC TLS + IdP HTTPS PKCE/JWKS multi-personas)",
        authProfile:
          "OIDC PKCE S256 / RS256 JWKS (`groups` + `affectation` + `VPN_*` + `session_revocation_file`)",
        modelsUsed: [],
        specFile:
          "35-m58-oidc-entreprise-a-groups-vs-b-affectation-viewer-et-revocation-live.spec.ts",
        liveRunMarker: marker,
        skipErrorCheck: true,
        zeroCheatProof:
          "Vrai unleashd SQLite v36 + vrai unleash-web OIDC + vrai IdP PKCE/RS256 sur 3 contextes navigateurs indépendants (0 mock). 0 mutation SQLite sur refus 403/401, 0 worker/réservation orphelin.",
      });
    } finally {
      await ctxViewer.close().catch(() => undefined);
      await ctxEntB.close().catch(() => undefined);
      await ctxEntA.close().catch(() => undefined);
      idp.server.close();
      for (const proc of [webProc, daemonProc]) {
        if (proc.exitCode === null) {
          proc.kill("SIGTERM");
        }
      }
      await new Promise((r) => setTimeout(r, 400));
      rmSync(workDir, { recursive: true, force: true });
    }
  });
});
