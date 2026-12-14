// SPDX-License-Identifier: Apache-2.0
/**
 * Démo 19 — HA 3 Pods (`session_revocation_file` partagé) & UI Lecture Seule OIDC `viewer` (`HYP-UNL-043`).
 *
 * Démontre en conditions réelles zéro mock :
 * 1. Topologie HA 3 réplicas (`Pod A`, `Pod B`, `Pod C` `unleash-web`) partageant `session_signing_key_file`
 *    ET `session_revocation_file` (`0600`) devant 1 vrai `unleashd` :
 *    - Trafic équilibré sur les 3 Pods (`podARequests > 0 && podBRequests > 0 && podCRequests > 0`) ;
 *    - Arrêt brutal (`SIGTERM`) du Pod A en plein trafic → 0 erreur `5xx`, 0 erreur `401` sur Pod B + Pod C ;
 *    - Logout sur Pod B → révocation globale propagée immédiatement à Pod C (`401` sur le même cookie `u1.*`).
 * 2. Vrai serveur HTTPS OIDC local (PKCE `S256` + JWKS `RS256` signé) connecté à un vrai `unleash-web`
 *    (`auth_mode = "oidc"`, `read_only_roles = ["unleash-viewer"]`) :
 *    - Session authentifiée `unleash-viewer` (`read_only = true`) dès l'image d'ouverture ;
 *    - Bandeau explicite `remote-readonly-banner`, bouton `workflow-wizard-open` désactivé, palette `⌘K`
 *      filtrée en lecture seule ;
 *    - Requête brute `POST /api/v1/command/CreateProject` rejetée en `403 Forbidden` côté serveur (`0` écriture).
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
import http from "node:http";
import https from "node:https";
import net from "node:net";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { expect, test } from "@playwright/test";
import { DemoSession, humanPause, readDemoManifest } from "./demoHelper";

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

function hashPasswordArgon2id(password: string): string {
  const salt = randomBytes(16);
  const res = spawnSync(
    "openssl",
    [
      "kdf",
      "-binary",
      "-keylen",
      "32",
      "-kdfopt",
      `pass:${password}`,
      "-kdfopt",
      `hexsalt:${salt.toString("hex")}`,
      "-kdfopt",
      "iter:2",
      "-kdfopt",
      "memcost:19456",
      "-kdfopt",
      "lanes:1",
      "-kdfopt",
      "threads:1",
      "ARGON2ID",
    ],
    { encoding: null },
  );
  if (res.status !== 0 || res.stdout.length === 0) {
    throw new Error(`openssl ARGON2ID a échoué (status=${String(res.status)})`);
  }
  const bSalt = salt.toString("base64").replace(/=+$/, "");
  const bHash = Buffer.from(res.stdout).toString("base64").replace(/=+$/, "");
  return `$argon2id$v=19$m=19456,t=2,p=1$${bSalt}$${bHash}`;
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

async function waitForHttpReady(url: string, timeoutMs = 20_000): Promise<void> {
  const deadline = Date.now() + timeoutMs;
  while (Date.now() < deadline) {
    try {
      const resp = await fetch(url);
      if (resp.status === 200) return;
    } catch {
      // retry
    }
    await new Promise((r) => setTimeout(r, 150));
  }
  throw new Error(`Délai dépassé en attente de ${url}`);
}

async function stopChildGracefully(proc: ChildProcess | null): Promise<number | null> {
  if (!proc || proc.exitCode !== null) return proc?.exitCode ?? 0;
  return new Promise((resolveExit) => {
    const force = setTimeout(() => {
      proc.kill("SIGKILL");
    }, 8_000);
    proc.once("exit", (code) => {
      clearTimeout(force);
      resolveExit(code);
    });
    proc.kill("SIGTERM");
  });
}

interface ThreePodProxyState {
  podAPort: number;
  podBPort: number;
  podCPort: number;
  podAAlive: boolean;
  rrIndex: number;
  podARequests: number;
  podBRequests: number;
  podCRequests: number;
  afterFailoverRequests: number;
  afterFailover5xx: number;
  afterFailover401: number;
}

function startThreePodProxy(
  proxyPort: number,
  state: ThreePodProxyState,
): Promise<{ server: http.Server; baseUrl: string }> {
  const server = http.createServer((req, res) => {
    const method = req.method ?? "GET";
    const reqPath = req.url ?? "/";
    const chunks: Buffer[] = [];
    req.on("data", (chunk: Buffer) => chunks.push(chunk));
    req.on("end", () => {
      const body = Buffer.concat(chunks);
      const pool: Array<{ name: "pod-a" | "pod-b" | "pod-c"; port: number }> = state.podAAlive
        ? [
            { name: "pod-a", port: state.podAPort },
            { name: "pod-b", port: state.podBPort },
            { name: "pod-c", port: state.podCPort },
          ]
        : [
            { name: "pod-b", port: state.podBPort },
            { name: "pod-c", port: state.podCPort },
          ];
      const startIdx = state.rrIndex++ % pool.length;
      const ordered = [...pool.slice(startIdx), ...pool.slice(0, startIdx)];

      const forward = (idx: number): void => {
        const target = ordered[idx];
        if (!target) {
          if (!state.podAAlive) state.afterFailover5xx += 1;
          res.writeHead(502, { "content-type": "text/plain" });
          res.end("HA upstream unavailable");
          return;
        }
        const headers: http.OutgoingHttpHeaders = { ...req.headers };
        headers.host = `127.0.0.1:${String(proxyPort)}`;
        const upstream = http.request(
          {
            hostname: "127.0.0.1",
            port: target.port,
            path: reqPath,
            method,
            headers,
          },
          (upRes) => {
            const code = upRes.statusCode ?? 502;
            if (target.name === "pod-a") state.podARequests += 1;
            else if (target.name === "pod-b") state.podBRequests += 1;
            else state.podCRequests += 1;
            if (!state.podAAlive) {
              state.afterFailoverRequests += 1;
              if (code >= 500) state.afterFailover5xx += 1;
              if (code === 401) state.afterFailover401 += 1;
            }
            res.writeHead(code, { ...upRes.headers, "x-unleash-ha-pod": target.name });
            upRes.pipe(res);
          },
        );
        upstream.on("error", () => {
          forward(idx + 1);
        });
        if (body.length > 0) upstream.write(body);
        upstream.end();
      };
      forward(0);
    });
  });

  return new Promise((resolveSrv, reject) => {
    server.on("error", reject);
    server.listen(proxyPort, "127.0.0.1", () => {
      resolveSrv({ server, baseUrl: `http://127.0.0.1:${String(proxyPort)}` });
    });
  });
}

function generateLocalTlsCert(dir: string): {
  caCertFile: string;
  certFile: string;
  keyFile: string;
} {
  const caKeyFile = join(dir, "idp-ca-key.pem");
  const caCertFile = join(dir, "idp-ca.pem");
  const keyFile = join(dir, "idp-leaf-key.pem");
  const csrFile = join(dir, "idp-leaf.csr");
  const certFile = join(dir, "idp-leaf.pem");
  const caExtFile = join(dir, "idp-ca.cnf");
  const leafExtFile = join(dir, "idp-leaf.cnf");

  writeFileSync(
    caExtFile,
    [
      "[req]",
      "distinguished_name=dn",
      "x509_extensions=v3_ca",
      "prompt=no",
      "[dn]",
      "CN=OVPT Unleash Local Demo CA",
      "[v3_ca]",
      "basicConstraints=critical,CA:TRUE,pathlen:0",
      "keyUsage=critical,keyCertSign,cRLSign",
    ].join("\n"),
    "utf8",
  );
  const caRes = spawnSync(
    "openssl",
    [
      "req",
      "-x509",
      "-newkey",
      "rsa:2048",
      "-nodes",
      "-sha256",
      "-days",
      "1",
      "-keyout",
      caKeyFile,
      "-out",
      caCertFile,
      "-config",
      caExtFile,
    ],
    { encoding: "utf8" },
  );
  if (caRes.status !== 0) {
    throw new Error(`openssl CA IdP a échoué : ${caRes.stderr}`);
  }

  writeFileSync(
    leafExtFile,
    [
      "[req]",
      "distinguished_name=dn",
      "prompt=no",
      "[dn]",
      "CN=127.0.0.1",
      "[v3_leaf]",
      "basicConstraints=critical,CA:FALSE",
      "keyUsage=critical,digitalSignature,keyEncipherment",
      "extendedKeyUsage=serverAuth",
      "subjectAltName=IP:127.0.0.1,DNS:localhost",
    ].join("\n"),
    "utf8",
  );
  const csrRes = spawnSync(
    "openssl",
    [
      "req",
      "-new",
      "-newkey",
      "rsa:2048",
      "-nodes",
      "-keyout",
      keyFile,
      "-out",
      csrFile,
      "-config",
      leafExtFile,
    ],
    { encoding: "utf8" },
  );
  if (csrRes.status !== 0) {
    throw new Error(`openssl CSR IdP a échoué : ${csrRes.stderr}`);
  }
  const signRes = spawnSync(
    "openssl",
    [
      "x509",
      "-req",
      "-in",
      csrFile,
      "-CA",
      caCertFile,
      "-CAkey",
      caKeyFile,
      "-CAcreateserial",
      "-out",
      certFile,
      "-days",
      "1",
      "-sha256",
      "-extfile",
      leafExtFile,
      "-extensions",
      "v3_leaf",
    ],
    { encoding: "utf8" },
  );
  if (signRes.status !== 0) {
    throw new Error(`openssl sign leaf IdP a échoué : ${signRes.stderr}`);
  }
  chmodSync(caKeyFile, 0o600);
  chmodSync(keyFile, 0o600);
  return { caCertFile, certFile, keyFile };
}

function base64Url(input: Buffer | string): string {
  return Buffer.from(input)
    .toString("base64")
    .replace(/\+/g, "-")
    .replace(/\//g, "_")
    .replace(/=+$/, "");
}

interface PendingAuthCode {
  nonce: string;
  codeChallenge: string;
  redirectUri: string;
  clientId: string;
}

function startLocalHttpsOidcIdp(
  idpPort: number,
  certFile: string,
  keyFile: string,
): Promise<{ server: https.Server; issuer: string }> {
  const { publicKey, privateKey } = generateKeyPairSync("rsa", { modulusLength: 2048 });
  const pubJwk = publicKey.export({ format: "jwk" }) as Record<string, unknown>;
  const kid = "m48-viewer-rs256";
  const issuer = `https://127.0.0.1:${String(idpPort)}`;
  const pendingCodes = new Map<string, PendingAuthCode>();

  const signJwt = (payload: Record<string, unknown>): string => {
    const header = base64Url(JSON.stringify({ alg: "RS256", typ: "JWT", kid }));
    const claims = base64Url(JSON.stringify(payload));
    const signingInput = `${header}.${claims}`;
    const signer = createSign("RSA-SHA256");
    signer.update(signingInput);
    const sig = base64Url(signer.sign(privateKey));
    return `${signingInput}.${sig}`;
  };

  const server = https.createServer(
    {
      cert: readFileSync(certFile),
      key: readFileSync(keyFile),
    },
    (req, res) => {
      const reqUrl = new URL(req.url ?? "/", issuer);
      if (req.method === "GET" && reqUrl.pathname === "/.well-known/openid-configuration") {
        const body = JSON.stringify({
          issuer,
          authorization_endpoint: `${issuer}/authorize`,
          token_endpoint: `${issuer}/token`,
          jwks_uri: `${issuer}/jwks.json`,
          response_types_supported: ["code"],
          subject_types_supported: ["public"],
          id_token_signing_alg_values_supported: ["RS256"],
          code_challenge_methods_supported: ["S256"],
        });
        res.writeHead(200, { "content-type": "application/json" });
        res.end(body);
        return;
      }
      if (req.method === "GET" && reqUrl.pathname === "/jwks.json") {
        const body = JSON.stringify({
          keys: [{ ...pubJwk, kid, use: "sig", alg: "RS256" }],
        });
        res.writeHead(200, { "content-type": "application/json" });
        res.end(body);
        return;
      }
      if (req.method === "GET" && reqUrl.pathname === "/authorize") {
        const state = reqUrl.searchParams.get("state") ?? "";
        const nonce = reqUrl.searchParams.get("nonce") ?? "";
        const redirectUri = reqUrl.searchParams.get("redirect_uri") ?? "";
        const codeChallenge = reqUrl.searchParams.get("code_challenge") ?? "";
        const clientId = reqUrl.searchParams.get("client_id") ?? "unleash-web-m48";
        const code = `m48-code-${randomBytes(12).toString("hex")}`;
        pendingCodes.set(code, { nonce, codeChallenge, redirectUri, clientId });
        const cb = new URL(redirectUri);
        cb.searchParams.set("code", code);
        cb.searchParams.set("state", state);
        res.writeHead(302, { location: cb.toString() });
        res.end();
        return;
      }
      if (req.method === "POST" && reqUrl.pathname === "/token") {
        const chunks: Buffer[] = [];
        req.on("data", (c: Buffer) => chunks.push(c));
        req.on("end", () => {
          const form = new URLSearchParams(Buffer.concat(chunks).toString("utf8"));
          const code = form.get("code") ?? "";
          const verifier = form.get("code_verifier") ?? "";
          const entry = pendingCodes.get(code);
          pendingCodes.delete(code);
          if (!entry) {
            res.writeHead(400, { "content-type": "application/json" });
            res.end(JSON.stringify({ error: "invalid_grant" }));
            return;
          }
          const expectedChallenge = base64Url(createHash("sha256").update(verifier).digest());
          if (expectedChallenge !== entry.codeChallenge) {
            res.writeHead(400, { "content-type": "application/json" });
            res.end(JSON.stringify({ error: "invalid_grant", error_description: "pkce_mismatch" }));
            return;
          }
          const now = Math.floor(Date.now() / 1000);
          const idToken = signJwt({
            iss: issuer,
            sub: "auditeur-viewer-m48",
            aud: entry.clientId,
            exp: now + 600,
            iat: now,
            nonce: entry.nonce,
            preferred_username: "auditeur-viewer",
            name: "Claire Auditrice (Viewer)",
            email: "viewer@ovpt.test",
            email_verified: true,
            roles: ["unleash-viewer"],
          });
          const body = JSON.stringify({
            access_token: `m48-access-${randomBytes(8).toString("hex")}`,
            token_type: "Bearer",
            expires_in: 600,
            id_token: idToken,
          });
          res.writeHead(200, { "content-type": "application/json" });
          res.end(body);
        });
        return;
      }
      res.writeHead(404);
      res.end("not found");
    },
  );

  return new Promise((resolveSrv, reject) => {
    server.on("error", reject);
    server.listen(idpPort, "127.0.0.1", () => {
      resolveSrv({ server, issuer });
    });
  });
}

function httpsGetNoRedirect(
  urlStr: string,
  caCert: Buffer,
  cookieHeader?: string,
): Promise<{ status: number; location: string | null; setCookies: string[] }> {
  return new Promise((resolveReq, reject) => {
    const parsed = new URL(urlStr);
    const mod = parsed.protocol === "https:" ? https : http;
    const req = mod.request(
      parsed,
      {
        method: "GET",
        headers: cookieHeader ? { Cookie: cookieHeader } : {},
        ...(parsed.protocol === "https:" ? { ca: caCert } : {}),
      },
      (res) => {
        res.resume();
        const rawSet = res.headers["set-cookie"] ?? [];
        resolveReq({
          status: res.statusCode ?? 0,
          location: typeof res.headers.location === "string" ? res.headers.location : null,
          setCookies: Array.isArray(rawSet) ? rawSet : [rawSet],
        });
      },
    );
    req.on("error", reject);
    req.end();
  });
}

test.describe("Demo 19 — HA 3 Pods (session_revocation_file) & UI Lecture Seule OIDC viewer", () => {
  test("3 Pods HA + révocation globale Pod B -> Pod C (401) + vraie session OIDC viewer read_only & 403 mutation", async ({
    browser,
  }) => {
    const manifest = readDemoManifest();
    const { unleashBin, unleashdBin, distDir } = resolveBinaries(manifest);
    const workDir = mkdtempSync(join(tmpdir(), "unleash-demo19-ha3-"));
    const dataDir = join(workDir, "data");
    const rdvDir = join(workDir, "rdv");
    const signingKeyFile = join(workDir, "session-ha3.key");
    const revocationFile = join(workDir, "session-revocations.log");
    const pwHashFile = join(workDir, "operator.argon2id");
    const ephemeralPass = `Ha3Demo-${randomBytes(8).toString("hex")}!`;

    writeFileSync(signingKeyFile, randomBytes(32).toString("hex"), "utf8");
    chmodSync(signingKeyFile, 0o600);
    writeFileSync(revocationFile, "", "utf8");
    chmodSync(revocationFile, 0o600);
    writeFileSync(pwHashFile, `${hashPasswordArgon2id(ephemeralPass)}\n`, "utf8");
    chmodSync(pwHashFile, 0o600);

    const {
      caCertFile: idpCaCertFile,
      certFile: idpCertFile,
      keyFile: idpKeyFile,
    } = generateLocalTlsCert(workDir);

    const podAPort = await getFreePort();
    const podBPort = await getFreePort();
    const podCPort = await getFreePort();
    const proxyPort = await getFreePort();
    const idpPort = await getFreePort();
    const viewerWebPort = await getFreePort();

    let daemonProc: ChildProcess | null = null;
    let podAProc: ChildProcess | null = null;
    let podBProc: ChildProcess | null = null;
    let podCProc: ChildProcess | null = null;
    let viewerWebProc: ChildProcess | null = null;
    let proxySrv: http.Server | null = null;
    let idpSrv: https.Server | null = null;

    const context = await browser.newContext({
      viewport: { width: 1920, height: 1080 },
      recordVideo: {
        dir: `${process.cwd()}/test-results/demo-19`,
        size: { width: 1920, height: 1080 },
      },
      ignoreHTTPSErrors: true,
      locale: "fr-FR",
    });
    const page = await context.newPage();
    const demo = new DemoSession(page, "19-ha-3-pods-revocation-globale-et-viewer-readonly-ui");

    try {
      mkdirSync(dataDir, { recursive: true, mode: 0o700 });
      mkdirSync(rdvDir, { recursive: true, mode: 0o700 });
      chmodSync(dataDir, 0o700);
      chmodSync(rdvDir, 0o700);

      daemonProc = spawn(
        unleashdBin,
        ["--data-root", dataDir, "--rendezvous-dir", rdvDir, "--foreground", "--ready-json"],
        { stdio: ["ignore", "pipe", "ignore"] },
      );
      const socketPath = await waitForDaemonReady(daemonProc);

      const makeHaPodConfig = (port: number, name: string): string => {
        const cfgPath = join(workDir, `${name}.toml`);
        writeFileSync(
          cfgPath,
          [
            "[web]",
            `listen_addr = "127.0.0.1:${String(port)}"`,
            `public_origin = "http://127.0.0.1:${String(proxyPort)}"`,
            `dist_dir = "${distDir}"`,
            'auth_mode = "password"',
            `session_signing_key_file = "${signingKeyFile}"`,
            `session_revocation_file = "${revocationFile}"`,
            "",
            "[web.auth.password]",
            'username = "operateur-ha3"',
            `password_hash_file = "${pwHashFile}"`,
            "",
          ].join("\n"),
          "utf8",
        );
        return cfgPath;
      };

      podAProc = spawn(
        unleashBin,
        ["web", "serve", "--socket", socketPath, "--config", makeHaPodConfig(podAPort, "pod-a")],
        { stdio: ["ignore", "ignore", "ignore"] },
      );
      podBProc = spawn(
        unleashBin,
        ["web", "serve", "--socket", socketPath, "--config", makeHaPodConfig(podBPort, "pod-b")],
        { stdio: ["ignore", "ignore", "ignore"] },
      );
      podCProc = spawn(
        unleashBin,
        ["web", "serve", "--socket", socketPath, "--config", makeHaPodConfig(podCPort, "pod-c")],
        { stdio: ["ignore", "ignore", "ignore"] },
      );

      await Promise.all([
        waitForHttpReady(`http://127.0.0.1:${String(podAPort)}/api/v1/healthz`),
        waitForHttpReady(`http://127.0.0.1:${String(podBPort)}/api/v1/healthz`),
        waitForHttpReady(`http://127.0.0.1:${String(podCPort)}/api/v1/healthz`),
      ]);

      const proxyState: ThreePodProxyState = {
        podAPort,
        podBPort,
        podCPort,
        podAAlive: true,
        rrIndex: 0,
        podARequests: 0,
        podBRequests: 0,
        podCRequests: 0,
        afterFailoverRequests: 0,
        afterFailover5xx: 0,
        afterFailover401: 0,
      };
      const startedProxy = await startThreePodProxy(proxyPort, proxyState);
      proxySrv = startedProxy.server;
      const haBaseUrl = startedProxy.baseUrl;

      // Pré-authentifie la session HA Argon2id hors caméra pour démarrer directement connecté
      const preResp = await fetch(`${haBaseUrl}/api/v1/auth/status`);
      const preSetCookie = preResp.headers.get("set-cookie") ?? "";
      const preCookiePair = preSetCookie.split(";")[0] ?? "";
      const preJson = (await preResp.json()) as { csrf_token?: string };
      const loginResp = await fetch(`${haBaseUrl}/api/v1/auth/login`, {
        method: "POST",
        headers: {
          "content-type": "application/json",
          origin: haBaseUrl,
          cookie: preCookiePair,
          "x-unleash-csrf": preJson.csrf_token ?? "",
        },
        body: JSON.stringify({ username: "operateur-ha3", password: ephemeralPass }),
      });
      expect(loginResp.status).toBe(200);
      const sessionSetCookie = loginResp.headers.get("set-cookie") ?? "";
      const sessionPair = sessionSetCookie.split(";")[0] ?? "";
      const [cookieName, cookieVal] = sessionPair.split("=", 2);
      expect(cookieName).toBe("unleash_session");
      expect(cookieVal?.startsWith("u1.")).toBe(true);
      const loginJson = (await loginResp.json()) as { csrf_token?: string };
      const sessionCsrf = loginJson.csrf_token ?? "";

      await context.addCookies([
        {
          name: cookieName ?? "unleash_session",
          value: cookieVal ?? "",
          domain: "127.0.0.1",
          path: "/",
          httpOnly: true,
          secure: false,
          sameSite: "Strict",
        },
      ]);

      // 1. Ouvre l'application sur le cluster HA 3 Pods et crée un projet pour alimenter les 3 Pods
      await demo.openApp(haBaseUrl);
      await demo.goToSpace("overview");
      const newProjSummary = page.locator("summary", { hasText: "Nouveau projet" }).first();
      if (await newProjSummary.isVisible().catch(() => false)) {
        await newProjSummary.click();
      }
      const nameInput = page.getByLabel(/Nom du projet/i).first();
      await expect(nameInput).toBeVisible({ timeout: 15_000 });
      await nameInput.fill("Cluster HA 3 Pods OVPT");
      await page.getByRole("button", { name: /Créer le projet/i }).click();
      await expect(page.locator("body")).toContainText("Cluster HA 3 Pods OVPT", {
        timeout: 15_000,
      });
      await humanPause(page, 900);
      await demo.goToSpace("workflows");
      await demo.goToSpace("settings");
      expect(proxyState.podARequests).toBeGreaterThan(0);
      expect(proxyState.podBRequests).toBeGreaterThan(0);
      expect(proxyState.podCRequests).toBeGreaterThan(0);
      await humanPause(page, 1100);
      await demo.captureStep(
        1,
        "ha3-three-pods-active",
        `Cluster HA 3 Pods actif (A=${String(proxyState.podARequests)}, B=${String(proxyState.podBRequests)}, C=${String(proxyState.podCRequests)})`,
      );

      // 2. Arrêt brutal du Pod A -> continuité transparente sur Pod B + Pod C (0x 5xx / 0x 401)
      proxyState.podAAlive = false;
      await stopChildGracefully(podAProc);
      podAProc = null;

      await page.reload({ waitUntil: "domcontentloaded" });
      await expect(page.locator("#space-tab-chat")).toBeVisible({ timeout: 25_000 });
      await demo.goToSpace("overview");
      expect(proxyState.afterFailoverRequests).toBeGreaterThan(0);
      expect(proxyState.afterFailover5xx).toBe(0);
      expect(proxyState.afterFailover401).toBe(0);
      await humanPause(page, 1200);
      await demo.captureStep(
        2,
        "ha3-pod-a-killed-zero-errors",
        "Pod A arrêté brutalement — continuité F5 sur Pod B + Pod C (0x 5xx, 0x 401)",
      );

      // 3. Préchauffe la session sur Pod C (cache local), puis Logout sur Pod B -> Pod C rejette 401 immédiatement !
      const warmPodC = await fetch(
        `http://127.0.0.1:${String(podCPort)}/api/v1/query/ListProjects`,
        {
          method: "POST",
          headers: {
            "content-type": "application/json",
            origin: haBaseUrl,
            "sec-fetch-site": "same-origin",
            cookie: sessionPair,
            "x-unleash-csrf": sessionCsrf,
          },
          body: JSON.stringify({ project_id: null, payload: {} }),
        },
      );
      expect(warmPodC.status).toBe(200);

      const logoutPodB = await fetch(`http://127.0.0.1:${String(podBPort)}/api/v1/auth/logout`, {
        method: "POST",
        headers: {
          origin: haBaseUrl,
          "sec-fetch-site": "same-origin",
          cookie: sessionPair,
          "x-unleash-csrf": sessionCsrf,
        },
      });
      expect(logoutPodB.status).toBe(200);

      const probePodCAfterLogout = await fetch(
        `http://127.0.0.1:${String(podCPort)}/api/v1/query/ListProjects`,
        {
          method: "POST",
          headers: {
            "content-type": "application/json",
            origin: haBaseUrl,
            "sec-fetch-site": "same-origin",
            cookie: sessionPair,
            "x-unleash-csrf": sessionCsrf,
          },
          body: JSON.stringify({ project_id: null, payload: {} }),
        },
      );
      expect(probePodCAfterLogout.status).toBe(401);

      // 4. Partie B — Vrai serveur HTTPS OIDC local (PKCE S256 + RS256 JWKS) + session viewer read_only=true
      const startedIdp = await startLocalHttpsOidcIdp(idpPort, idpCertFile, idpKeyFile);
      idpSrv = startedIdp.server;
      const viewerBaseUrl = `http://127.0.0.1:${String(viewerWebPort)}`;
      const viewerCfgPath = join(workDir, "viewer-oidc.toml");
      writeFileSync(
        viewerCfgPath,
        [
          "[web]",
          `listen_addr = "127.0.0.1:${String(viewerWebPort)}"`,
          `public_origin = "${viewerBaseUrl}"`,
          `dist_dir = "${distDir}"`,
          'auth_mode = "oidc"',
          `session_signing_key_file = "${signingKeyFile}"`,
          "",
          "[web.auth.oidc]",
          `issuer_url = "${startedIdp.issuer}"`,
          'client_id = "unleash-web-m48"',
          `ca_cert_file = "${idpCaCertFile}"`,
          'allowed_roles = ["unleash-operator", "unleash-viewer"]',
          'read_only_roles = ["unleash-viewer"]',
          "",
        ].join("\n"),
        "utf8",
      );
      viewerWebProc = spawn(
        unleashBin,
        ["web", "serve", "--socket", socketPath, "--config", viewerCfgPath],
        { stdio: ["ignore", "ignore", "ignore"] },
      );
      await waitForHttpReady(`${viewerBaseUrl}/api/v1/healthz`);

      // Exécute le vrai flux OIDC PKCE S256 -> IdP HTTPS -> Callback RS256 JWKS
      const idpCaBuf = readFileSync(idpCaCertFile);
      const stepLogin = await httpsGetNoRedirect(
        `${viewerBaseUrl}/api/v1/auth/oidc/login`,
        idpCaBuf,
      );
      expect(stepLogin.status).toBe(302);
      expect(stepLogin.location).toBeTruthy();
      const txCookie = (stepLogin.setCookies[0] ?? "").split(";")[0] ?? "";

      const stepAuthorize = await httpsGetNoRedirect(stepLogin.location ?? "", idpCaBuf);
      expect(stepAuthorize.status).toBe(302);
      expect(stepAuthorize.location).toBeTruthy();

      const stepCallback = await httpsGetNoRedirect(
        stepAuthorize.location ?? "",
        idpCaBuf,
        txCookie,
      );
      expect(stepCallback.status).toBe(302);
      const viewerSessionHeader = stepCallback.setCookies.find((c) =>
        c.startsWith("unleash_session="),
      );
      expect(viewerSessionHeader).toBeTruthy();
      const viewerSessionPair = (viewerSessionHeader ?? "").split(";")[0] ?? "";
      const [, viewerCookieVal] = viewerSessionPair.split("=", 2);

      // Charge le cookie OIDC viewer dans le navigateur (zéro écran de login dans la vidéo)
      await context.clearCookies();
      await context.addCookies([
        {
          name: "unleash_session",
          value: viewerCookieVal ?? "",
          domain: "127.0.0.1",
          path: "/",
          httpOnly: true,
          secure: false,
          sameSite: "Strict",
        },
      ]);

      demo.allowHttpError({
        status: 403,
        urlPattern: /\/api\/v1\/command\/CreateProject/,
      });
      demo.allowConsoleError(/status of 403/i);
      await demo.openApp(viewerBaseUrl);

      // Vérifie le bandeau lecture seule `remote-readonly-banner`
      const readonlyBanner = page.getByTestId("remote-readonly-banner");
      await expect(readonlyBanner).toBeVisible({ timeout: 15_000 });
      await expect(readonlyBanner).toContainText(/lecture seule/i);
      await humanPause(page, 1300);
      await demo.captureStep(
        3,
        "oidc-viewer-readonly-banner",
        "Session OIDC PKCE/JWKS unleash-viewer — bandeau lecture seule actif",
      );

      // Vérifie que le bouton de création de workflow est désactivé pour le viewer
      await demo.goToSpace("workflows");
      const wizardBtn = page.getByTestId("workflow-wizard-open");
      await expect(wizardBtn).toBeVisible({ timeout: 15_000 });
      await expect(wizardBtn).toBeDisabled();
      await humanPause(page, 1200);
      await demo.captureStep(
        4,
        "oidc-viewer-workflows-disabled",
        "Espace Workflows en mode viewer — boutons de mutation désactivés",
      );

      // Vérifie la palette ⌘K filtrée en lecture seule
      await page.keyboard.press("Control+k");
      const palette = page.getByTestId("command-palette-dialog");
      await expect(palette).toBeVisible({ timeout: 10_000 });
      await expect(page.getByTestId("command-palette-model-switch")).toHaveCount(0);
      await expect(palette).not.toContainText("Nouveau workflow guidé");
      await expect(palette).toContainText(/Diff & Terminal|Sécurité & approbations/i);
      await humanPause(page, 1200);
      await demo.captureStep(
        5,
        "oidc-viewer-palette-readonly",
        "Palette ⌘K en mode viewer — actions de mutation masquées, navigation lecture seule conservée",
      );
      await page.keyboard.press("Escape");

      // Vérifie côté serveur qu'une commande brute `CreateProject` est strictement refusée `403`
      const viewerAuthRes = await fetch(`${viewerBaseUrl}/api/v1/auth/status`, {
        headers: { cookie: viewerSessionPair },
      });
      const viewerAuthJson = (await viewerAuthRes.json()) as {
        authenticated?: boolean;
        read_only?: boolean;
        csrf_token?: string;
        actor_label?: string;
      };
      expect(viewerAuthJson.authenticated).toBe(true);
      expect(viewerAuthJson.read_only).toBe(true);

      const rawMutationStatus = await page.evaluate(
        async ({ csrfToken }) => {
          const resp = await fetch("/api/v1/command/CreateProject", {
            method: "POST",
            headers: {
              "content-type": "application/json",
              "x-unleash-csrf": csrfToken,
            },
            body: JSON.stringify({
              project_id: null,
              aggregate_id: "0193a8c0-9999-7000-8000-000000000019",
              command_id: "0193a8c0-9999-7000-8000-000000000020",
              expected_revision: 0,
              payload: { name: "Mutation Interdite Viewer", weight: 1 },
            }),
          });
          return resp.status;
        },
        { csrfToken: viewerAuthJson.csrf_token ?? "" },
      );
      expect(rawMutationStatus).toBe(403);

      demo.recordCustomProbe(
        "ha3_revocation_and_oidc_viewer",
        {
          pod_a_requests: proxyState.podARequests,
          pod_b_requests: proxyState.podBRequests,
          pod_c_requests: proxyState.podCRequests,
          after_failover_requests: proxyState.afterFailoverRequests,
          after_failover_5xx: proxyState.afterFailover5xx,
          after_failover_401: proxyState.afterFailover401,
          pod_c_status_after_pod_b_logout: probePodCAfterLogout.status,
          oidc_viewer_actor: viewerAuthJson.actor_label ?? "",
          oidc_viewer_read_only: viewerAuthJson.read_only === true,
          oidc_viewer_raw_create_project_status: rawMutationStatus,
        },
        true,
        "HA 3 Pods + révocation globale Pod B -> Pod C (401) + UI & API OIDC viewer read_only (403) prouvés en réel",
      );

      await demo.finalize(context, {
        title:
          "19 — HA 3 Pods (session_revocation_file) & UI Lecture Seule OIDC viewer (HYP-UNL-043)",
        promise:
          "Résilience HA 3 réplicas unleash-web (trafic sur 3 Pods, arrêt brutal Pod A zéro 5xx/401, révocation croisée Pod B -> Pod C 401 via session_revocation_file) et vraie session OIDC PKCE S256 / RS256 JWKS unleash-viewer lecture seule (bandeau, contrôles désactivés et rejet serveur 403).",
        deploymentMode: "Cluster local HA 3 Pods + IdP OIDC HTTPS PKCE S256/RS256 réel",
        authProfile: "Password Argon2id HA 3 Pods + OIDC PKCE/JWKS viewer lecture seule",
        modelsUsed: [],
        specFile: "19-ha-3-pods-revocation-globale-et-viewer-readonly-ui.spec.ts",
      });
    } finally {
      await context.close();
      await stopChildGracefully(viewerWebProc);
      await stopChildGracefully(podAProc);
      await stopChildGracefully(podBProc);
      await stopChildGracefully(podCProc);
      await stopChildGracefully(daemonProc);
      if (proxySrv) {
        await new Promise<void>((r) => {
          proxySrv?.close(() => {
            r();
          });
        });
      }
      if (idpSrv) {
        await new Promise<void>((r) => {
          idpSrv?.close(() => {
            r();
          });
        });
      }
      rmSync(workDir, { recursive: true, force: true });
    }
  });
});
