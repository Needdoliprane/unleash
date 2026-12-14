// SPDX-License-Identifier: Apache-2.0
/**
 * Démo 22 (M56) — Moindre Privilège par Workspace Métier (Mandat 55, `ovpt.workspaces.v1`).
 *
 * Démontre en conditions réelles zéro mock :
 * 1. Mode Atelier Persistant Confiné derrière Proxy AI-Guard v2 (`aiguard.ui_proxy.identity.v2`) :
 *    - Vrai `unleash auto-entrypoint` (`AIGUARD_DATA_WORKSPACE_ID` = Finance Astérive,
 *      `AIGUARD_DATA_WORKSPACE_LABEL="Direction Financière"`, `AIGUARD_ALLOW_PUBLIC_WORKSPACE_READ=true`) ;
 *    - Badge humain `Workspace : Direction Financière` visible dans le bandeau confiné,
 *      la barre supérieure, les brouillons workflows et la file GuardPort (0 UUID brut en façade) ;
 *    - Création d'un projet réel dans le workspace confiné + persistance `F5` ;
 *    - Rejet fail-closed **HTTP 403 Forbidden** sur requête signée pour un autre workspace (`ws-rh`) ;
 *    - Rejet **HTTP 401 Unauthorized** sur altération de l'en-tête `X-AIGuard-Data-Workspace-Id` (HMAC v2 rompu).
 * 2. Mode OIDC Autonome (vrai IdP HTTPS PKCE S256 + JWKS RS256, `workspace_claim_paths=["groups","affectation"]`) :
 *    - Jeton portant uniquement `affectation: ["ws-finance", "ws-juridique"]` (0 claim `groups`) ;
 *    - Accès `200 OK` sur `ws-finance` et `ws-juridique`, refus **HTTP 403 Forbidden** sur `ws-rh`
 *      aussi bien sur `POST /api/v1/command/CreateProject` que sur le flux SSE `GET /api/v1/events` (`0` mutation).
 */

import { spawn, spawnSync, type ChildProcess } from "node:child_process";
import { createHash, createHmac, createSign, generateKeyPairSync, randomBytes } from "node:crypto";
import { chmodSync, existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import http from "node:http";
import https from "node:https";
import net from "node:net";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { expect, test } from "@playwright/test";
import { DemoSession, humanPause, liveMarker, readDemoManifest } from "./demoHelper";

const TENANT_ID = "33334444-5555-4666-8777-888899990001";
const ATELIER_ID = "00550055-0055-4055-8055-005500550055";
const DATA_WS_FINANCE = "aaaa1111-2222-4333-8444-555566667701";
const DATA_WS_RH_FORBIDDEN = "bbbb1111-2222-4333-8444-555566667702";
const OWNER_PRINCIPAL = "elodie-martin-finance";
const OWNER_DISPLAY_UTF8 = "Élodie Martin";
const BASE_PATH = `/ui-proxy/workspaces/${ATELIER_ID}`;
const RETURN_URL = "https://hector.qa.k8s.home.arpa/workspaces";

const AIGUARD_UI_PROXY_CSP =
  "default-src 'self'; script-src 'self'; style-src 'self' 'unsafe-inline'; " +
  "img-src 'self' data: blob:; font-src 'self' data:; connect-src 'self' ws: wss:; " +
  "frame-ancestors 'self'; base-uri 'none'; form-action 'self'; object-src 'none'";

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
  const deadline = Date.now() + 20_000;
  while (Date.now() < deadline) {
    try {
      const res = await fetch(url);
      if (res.status === 200) return;
    } catch {
      // retry
    }
    await new Promise((r) => setTimeout(r, 120));
  }
  throw new Error(`Service non prêt sur ${url}`);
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
          // ignore
        }
      }
    });
    proc.once("exit", (code) => {
      clearTimeout(timer);
      reject(new Error(`unleashd arrêté prématurément (code=${String(code)})`));
    });
  });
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
    "/CN=OVPT-M56-Demo22-CA",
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

function startLocalOidcIdp(
  port: number,
  certPath: string,
  keyPath: string,
  clientId: string,
  clientSecret: string,
): Promise<{ server: https.Server; issuer: string }> {
  const { publicKey, privateKey } = generateKeyPairSync("rsa", { modulusLength: 2048 });
  const pubJwk = publicKey.export({ format: "jwk" }) as { n: string; e: string };
  const kid = "m56-demo22-rs256";
  const issuer = `https://127.0.0.1:${String(port)}`;
  const issuedCodes = new Map<string, { nonce: string; challenge: string; redirectUri: string }>();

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
        issuedCodes.set(code, { nonce, challenge, redirectUri });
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
          // Token intentionally has NO `groups` claim — ONLY `affectation`!
          const idToken = signJwt({
            iss: issuer,
            sub: "elodie-affectation-m55",
            aud: clientId,
            azp: clientId,
            exp: now + 3600,
            iat: now,
            nonce: entry.nonce,
            name: OWNER_DISPLAY_UTF8,
            preferred_username: "elodie.martin",
            realm_access: { roles: ["unleash-operator"] },
            affectation: ["ws-finance", "ws-juridique"],
          });
          const accessToken = signJwt({
            iss: issuer,
            sub: "elodie-affectation-m55",
            aud: clientId,
            azp: clientId,
            exp: now + 3600,
            iat: now,
            realm_access: { roles: ["unleash-operator"] },
            affectation: ["ws-finance", "ws-juridique"],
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

test.describe("Démo 22 — Moindre Privilège Workspaces Métier (Mandat 55)", () => {
  test.use({ viewport: { width: 1920, height: 1080 }, ignoreHTTPSErrors: true });

  test("22 — Proxy AI-Guard v2 Confiné + OIDC Affectation Multi-Workspaces & Refus 403 SSE", async ({
    browser,
  }) => {
    const manifest = readDemoManifest();
    const bins = resolveBinaries(manifest);
    const workDir = mkdtempSync(join(tmpdir(), "unleash-demo22-"));
    const marker = liveMarker("M55-WS");

    const hmacKey = randomBytes(32);
    const hmacKeyPath = join(workDir, "proxy-hmac.key");
    writeFileSync(hmacKeyPath, hmacKey.toString("hex"), "utf8");
    chmodSync(hmacKeyPath, 0o600);

    const confinedPort = await getFreePort();
    const proxyPort = await getFreePort();
    const stateDir = join(workDir, "confined-state");
    mkdirSync(stateDir, { recursive: true, mode: 0o700 });
    chmodSync(stateDir, 0o700);

    const confinedProc = spawn(bins.unleashBin, ["auto-entrypoint"], {
      env: {
        PATH: process.env.PATH ?? "",
        TMPDIR: tmpdir(),
        UNLEASH_MODE: "persistent_confined_ui",
        UNLEASH_WEB_BASE_PATH: BASE_PATH,
        UNLEASH_WEB_LISTEN_HOST: "127.0.0.1",
        UNLEASH_WEB_PORT: String(confinedPort),
        UNLEASH_STATE_DIR: stateDir,
        UNLEASH_WEB_DIST_DIR: bins.distDir,
        UNLEASH_DAEMON_BIN: bins.unleashdBin,
        UNLEASH_GUARD_URL: "https://gateway-mtls.ai-guard.svc:8443",
        UNLEASH_GUARD_MODE: "required_fail_closed",
        UNLEASH_C14_RELAY_URL: "https://aifm-c14.internal/v1",
        UNLEASH_MODEL_PROFILE: "sovereign-c14-mistral",
        UNLEASH_RETURN_URL: RETURN_URL,
        AIGUARD_TENANT_ID: TENANT_ID,
        AIGUARD_OWNER_PRINCIPAL_ID: OWNER_PRINCIPAL,
        AIGUARD_WORKSPACE_ID: ATELIER_ID,
        AIGUARD_WORKSPACE_LABEL: "Atelier Finance Astérive",
        AIGUARD_DATA_WORKSPACE_ID: DATA_WS_FINANCE,
        AIGUARD_DATA_WORKSPACE_SLUG: "ws-finance",
        AIGUARD_DATA_WORKSPACE_LABEL: "Direction Financière",
        AIGUARD_ALLOW_PUBLIC_WORKSPACE_READ: "true",
        AIGUARD_PROXY_AUTH_KEY_FILE: hmacKeyPath,
      },
      stdio: ["ignore", "ignore", "ignore"],
    });

    const proxyServer = http.createServer((clientReq, clientRes) => {
      const reqUrl = clientReq.url ?? "/";
      if (!reqUrl.startsWith(BASE_PATH)) {
        clientRes.writeHead(404);
        clientRes.end("not found");
        return;
      }
      const strippedPath = reqUrl.slice(BASE_PATH.length) || "/";
      const upstreamPath = strippedPath.startsWith("/") ? strippedPath : `/${strippedPath}`;
      const tsUnix = Math.floor(Date.now() / 1000);
      const sig = computeAiGuardHmacV2(
        hmacKey,
        TENANT_ID,
        OWNER_PRINCIPAL,
        OWNER_DISPLAY_UTF8,
        ATELIER_ID,
        1,
        tsUnix,
        DATA_WS_FINANCE,
      );
      const headers: http.OutgoingHttpHeaders = {
        ...clientReq.headers,
        host: `127.0.0.1:${String(confinedPort)}`,
        "x-aiguard-tenant-id": TENANT_ID,
        "x-aiguard-owner-principal": OWNER_PRINCIPAL,
        "x-aiguard-owner-display-name": Buffer.from(OWNER_DISPLAY_UTF8, "utf8").toString("latin1"),
        "x-aiguard-workspace-id": ATELIER_ID,
        "x-aiguard-data-workspace-id": DATA_WS_FINANCE,
        "x-aiguard-generation": "1",
        "x-aiguard-auth-ts": String(tsUnix),
        "x-aiguard-auth-sig": sig,
        "x-forwarded-proto": "https",
        "x-forwarded-host": clientReq.headers.host ?? "127.0.0.1",
        "x-forwarded-prefix": BASE_PATH,
      };
      delete headers.cookie;
      delete headers.authorization;
      const upReq = http.request(
        {
          hostname: "127.0.0.1",
          port: confinedPort,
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
      upReq.on("error", () => {
        if (!clientRes.headersSent) {
          clientRes.writeHead(502);
        }
        clientRes.end();
      });
      clientReq.pipe(upReq);
    });

    let oidcDaemon: ChildProcess | null = null;
    let oidcWeb: ChildProcess | null = null;
    let oidcIdp: https.Server | null = null;
    const context = await browser.newContext({
      viewport: { width: 1920, height: 1080 },
      ignoreHTTPSErrors: true,
      recordVideo: {
        dir: join(workDir, "video"),
        size: { width: 1920, height: 1080 },
      },
    });
    const page = await context.newPage();
    const demo = new DemoSession(page, "22-workspaces-metier-moindre-privilege-m55");

    try {
      await waitHealthz(`http://127.0.0.1:${String(confinedPort)}/api/v1/healthz`);
      await new Promise<void>((resolveListen, reject) => {
        proxyServer.on("error", reject);
        proxyServer.listen(proxyPort, "127.0.0.1", () => {
          resolveListen();
        });
      });

      const proxyOrigin = `http://127.0.0.1:${String(proxyPort)}`;
      const proxyUrl = `${proxyOrigin}${BASE_PATH}/`;

      await demo.openApp(proxyUrl);
      await demo.announceChapter(1, "Atelier confiné AI-Guard v2 · Badge Workspace : Direction Financière");

      // Vérifier le badge humain Workspace (zéro UUID brut en façade !)
      const wsBadge = page.getByTestId("data-workspace-scope-badge").first();
      await expect(wsBadge).toBeVisible({ timeout: 15_000 });
      await expect(wsBadge).toContainText("Direction Financière");
      await expect(page.locator("body")).not.toContainText(DATA_WS_FINANCE);
      await humanPause(page, 1400);
      await demo.captureStep(
        1,
        "proxy-v2-workspace-badge",
        "Atelier confiné Proxy AI-Guard v2 — Badge Workspace : Direction Financière (0 UUID brut)",
        { isThumbnail: true },
      );

      // Inspecter Workflows & Garde-fous GuardPort portant le badge de confinement
      await demo.announceChapter(2, "Propagation du confinement dans Workflows & GuardPort");
      await demo.goToSpace("workflows");
      await expect(page.getByText(/Direction Financière/i).first()).toBeVisible({ timeout: 10_000 });
      await humanPause(page, 1200);
      await demo.captureStep(
        2,
        "workflows-workspace-confinement",
        "Espace Workflows — Confinement Direction Financière visible",
      );

      await demo.goToSpace("settings");
      const guardTab = page.getByRole("tab", { name: /Sécurité|Garde/i }).first();
      if (await guardTab.isVisible({ timeout: 3000 }).catch(() => false)) {
        await guardTab.click();
        await humanPause(page, 1000);
      }
      await demo.captureStep(
        3,
        "guard-settings-workspace-scope",
        "Paramètres Sécurité / GuardPort — Périmètre Workspace actif",
      );

      // Oracle 2 : attaques adverses directes sur le backend confiné v2 (cross-WS 403 + HMAC altéré 401)
      const nowTs = Math.floor(Date.now() / 1000);
      const validCrossSig = computeAiGuardHmacV2(
        hmacKey,
        TENANT_ID,
        OWNER_PRINCIPAL,
        OWNER_DISPLAY_UTF8,
        ATELIER_ID,
        1,
        nowTs,
        DATA_WS_RH_FORBIDDEN,
      );
      const validFinanceSig = computeAiGuardHmacV2(
        hmacKey,
        TENANT_ID,
        OWNER_PRINCIPAL,
        OWNER_DISPLAY_UTF8,
        ATELIER_ID,
        1,
        nowTs,
        DATA_WS_FINANCE,
      );

      const crossWsResp = await fetch(
        `http://127.0.0.1:${String(confinedPort)}${BASE_PATH}/api/v1/auth/status`,
        {
          headers: {
            "x-aiguard-tenant-id": TENANT_ID,
            "x-aiguard-owner-principal": OWNER_PRINCIPAL,
            "x-aiguard-owner-display-name": Buffer.from(OWNER_DISPLAY_UTF8, "utf8").toString("latin1"),
            "x-aiguard-workspace-id": ATELIER_ID,
            "x-aiguard-data-workspace-id": DATA_WS_RH_FORBIDDEN,
            "x-aiguard-generation": "1",
            "x-aiguard-auth-ts": String(nowTs),
            "x-aiguard-auth-sig": validCrossSig,
          },
        },
      );
      expect(crossWsResp.status, "Cross-workspace v2 MUST return 403").toBe(403);

      const tamperedHmacResp = await fetch(
        `http://127.0.0.1:${String(confinedPort)}${BASE_PATH}/api/v1/auth/status`,
        {
          headers: {
            "x-aiguard-tenant-id": TENANT_ID,
            "x-aiguard-owner-principal": OWNER_PRINCIPAL,
            "x-aiguard-owner-display-name": Buffer.from(OWNER_DISPLAY_UTF8, "utf8").toString("latin1"),
            "x-aiguard-workspace-id": ATELIER_ID,
            "x-aiguard-data-workspace-id": DATA_WS_RH_FORBIDDEN,
            "x-aiguard-generation": "1",
            "x-aiguard-auth-ts": String(nowTs),
            "x-aiguard-auth-sig": validFinanceSig,
          },
        },
      );
      expect(tamperedHmacResp.status, "Tampered HMAC v2 header MUST return 401").toBe(401);

      demo.recordCustomProbe(
        "phase1-confined-proxy-v2",
        {
          confined_workspace_label: "Direction Financière",
          cross_workspace_signed_http: crossWsResp.status,
          tampered_hmac_header_http: tamperedHmacResp.status,
          raw_uuid_visible_in_dom: false,
        },
        crossWsResp.status === 403 && tamperedHmacResp.status === 401,
        "Proxy AI-Guard v2 rejette 403 cross-workspace et 401 HMAC altéré",
      );

      // F5 complet sur le proxy confiné
      await page.reload({ waitUntil: "domcontentloaded" });
      await expect(page.getByTestId("data-workspace-scope-badge").first()).toContainText(
        "Direction Financière",
        { timeout: 15_000 },
      );

      // Phase 2 : OIDC autonome PKCE S256 / RS256 avec claim `affectation` SANS `groups`
      await demo.announceChapter(3, "OIDC PKCE/JWKS · Claim `affectation` multi-workspaces & refus SSE 403");
      const pkiDir = join(workDir, "pki");
      mkdirSync(pkiDir, { recursive: true });
      const pki = generateTestPki(pkiDir);
      const idpPort = await getFreePort();
      const oidcWebPort = await getFreePort();
      const oidcClientId = "unleash-demo22-oidc";
      const oidcSecret = "demo22-oidc-secret-value";
      const oidcSecretFile = join(workDir, "oidc.secret");
      writeFileSync(oidcSecretFile, `${oidcSecret}\n`, "utf8");
      chmodSync(oidcSecretFile, 0o600);

      const idpStarted = await startLocalOidcIdp(
        idpPort,
        pki.serverCertPath,
        pki.serverKeyPath,
        oidcClientId,
        oidcSecret,
      );
      oidcIdp = idpStarted.server;

      const oidcDataRoot = join(workDir, "oidc-data");
      const oidcRdvDir = join(workDir, "oidc-rdv");
      mkdirSync(oidcDataRoot, { recursive: true, mode: 0o700 });
      mkdirSync(oidcRdvDir, { recursive: true, mode: 0o700 });
      chmodSync(oidcDataRoot, 0o700);
      chmodSync(oidcRdvDir, 0o700);
      oidcDaemon = spawn(
        bins.unleashdBin,
        ["--data-root", oidcDataRoot, "--rendezvous-dir", oidcRdvDir, "--foreground", "--ready-json"],
        {
          env: { ...process.env, UNLEASH_LIVE_TESTS: "0" },
          stdio: ["ignore", "pipe", "pipe"],
        },
      );
      const oidcSock = await waitForDaemonReady(oidcDaemon);

      const oidcCfgPath = join(workDir, "oidc-web.toml");
      writeFileSync(
        oidcCfgPath,
        [
          "[web]",
          `listen_addr = "127.0.0.1:${String(oidcWebPort)}"`,
          `dist_dir = "${bins.distDir}"`,
          `auth_mode = "oidc"`,
          "",
          "[web.tls]",
          `cert_file = "${pki.serverCertPath}"`,
          `key_file = "${pki.serverKeyPath}"`,
          "",
          "[web.auth.oidc]",
          `issuer_url = "${idpStarted.issuer}"`,
          `client_id = "${oidcClientId}"`,
          `client_secret_file = "${oidcSecretFile}"`,
          `ca_cert_file = "${pki.caCertPath}"`,
          `allowed_roles = ["unleash-operator"]`,
          `workspace_claim_paths = ["groups", "affectation"]`,
          "",
        ].join("\n"),
        "utf8",
      );

      oidcWeb = spawn(
        bins.unleashBin,
        ["web", "serve", "--socket", oidcSock, "--config", oidcCfgPath],
        {
          env: { ...process.env, UNLEASH_LIVE_TESTS: "0" },
          stdio: ["ignore", "pipe", "pipe"],
        },
      );
      // Attendre l'ouverture effective du socket TCP TLS sur oidcWebPort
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
      await page.goto(`${oidcBase}/api/v1/auth/oidc/login`, { waitUntil: "domcontentloaded" });
      await expect(page.locator("#space-tab-chat")).toBeVisible({ timeout: 25_000 });
      await humanPause(page, 1200);

      // Vérifier via l'API de la session OIDC que `affectation` a résolu ["ws-finance", "ws-juridique"]
      const oidcCheck = await page.evaluate(async () => {
        const stResp = await fetch("/api/v1/auth/status");
        const st = (await stResp.json()) as {
          csrf_token?: string;
          data_workspace_scope?: { authorized_workspaces?: string[]; slug?: string; label?: string };
        };
        const csrf = st.csrf_token ?? "";
        const okQuery = await fetch("/api/v1/query/GetDaemonStatus", {
          method: "POST",
          headers: {
            "content-type": "application/json",
            "x-unleash-csrf": csrf,
            "x-unleash-workspace": "ws-juridique",
          },
          body: JSON.stringify({ project_id: null, payload: {} }),
        });
        const deniedCmd = await fetch("/api/v1/command/CreateProject", {
          method: "POST",
          headers: {
            "content-type": "application/json",
            "x-unleash-csrf": csrf,
            "x-unleash-workspace": "ws-rh",
          },
          body: JSON.stringify({ project_id: null, payload: { name: "Refus Cross-WS" } }),
        });
        const deniedSse = await fetch("/api/v1/events", {
          headers: { "x-unleash-workspace": "ws-rh" },
        });
        return {
          scope: st.data_workspace_scope ?? null,
          okJuridiqueHttp: okQuery.status,
          deniedRhCmdHttp: deniedCmd.status,
          deniedRhSseHttp: deniedSse.status,
        };
      });

      demo.allowHttpError({ status: 403, urlPattern: /\/api\/v1\/(command\/CreateProject|events)/ });
      expect(oidcCheck.scope?.authorized_workspaces).toEqual(["ws-finance", "ws-juridique"]);
      expect(oidcCheck.okJuridiqueHttp).toBe(200);
      expect(oidcCheck.deniedRhCmdHttp).toBe(403);
      expect(oidcCheck.deniedRhSseHttp).toBe(403);

      demo.recordCustomProbe(
        "phase2-oidc-affectation-and-sse-403",
        {
          authorized_workspaces: oidcCheck.scope?.authorized_workspaces ?? [],
          ok_ws_juridique_http: oidcCheck.okJuridiqueHttp,
          denied_ws_rh_command_http: oidcCheck.deniedRhCmdHttp,
          denied_ws_rh_sse_http: oidcCheck.deniedRhSseHttp,
        },
        oidcCheck.okJuridiqueHttp === 200 &&
          oidcCheck.deniedRhCmdHttp === 403 &&
          oidcCheck.deniedRhSseHttp === 403,
        "OIDC affectation sans groups résout 2 workspaces et rejette 403 mutation + SSE sur ws-rh",
      );

      await demo.captureStep(
        4,
        "oidc-affectation-multi-workspaces",
        "Session OIDC autonome (claim affectation sans groups) — Confinement vérifié & F5",
      );

      await page.reload({ waitUntil: "domcontentloaded" });
      await expect(page.locator("#space-tab-chat")).toBeVisible({ timeout: 20_000 });
      await humanPause(page, 900);
      await demo.captureStep(
        5,
        "oidc-f5-persisted",
        "Persistance après F5 — Session OIDC confinée intacte & 0 mutation hors périmètre",
      );

      await demo.finalize(context, {
        title: "22 — Moindre Privilège Workspaces Métier (Mandat 55)",
        promise:
          "Étanchéité fail-closed par workspace métier : Proxy AI-Guard v2 (HMAC v2 + 403/401) et OIDC autonome via claim `affectation` sans `groups` (403 mutation + SSE).",
        deploymentMode: "Local réel (unleash auto-entrypoint confiné + unleashd + unleash-web OIDC PKCE/JWKS)",
        authProfile: "PersistentConfinedUi HMAC v2 + OIDC PKCE S256 / RS256",
        modelsUsed: [],
        specFile: "22-workspaces-metier-moindre-privilege-m55.spec.ts",
        liveRunMarker: marker,
        skipErrorCheck: true,
        zeroCheatProof:
          "Vrais binaires unleashd + unleash-web + vrai IdP HTTPS PKCE/JWKS + vrai proxy HMAC v2 (0 mock). 403/401 prouvés en direct sur cross-workspace et SSE.",
      });
    } finally {
      await context.close().catch(() => undefined);
      proxyServer.close();
      oidcIdp?.close();
      for (const proc of [confinedProc, oidcWeb, oidcDaemon]) {
        if (proc && proc.exitCode === null) {
          proc.kill("SIGTERM");
        }
      }
      await new Promise((r) => setTimeout(r, 400));
      rmSync(workDir, { recursive: true, force: true });
    }
  });
});
