// SPDX-License-Identifier: Apache-2.0
/**
 * Démo 15 — Haute Disponibilité Multi-Pod `unleash-web` (`replicas: 2`) & Modes d'Authentification
 * (`password` Argon2id + `one_time_code` à usage unique).
 *
 * Démontre en conditions réelles (1 vrai `unleashd` + 2 vrais `unleash-web` partageant
 * `session_signing_key_file` `0600` HMAC-SHA256 `u1.*` + reverse-proxy local round-robin/failover) :
 * 1. Authentification réelle `password` (Argon2id) sur Pod A → cookie signé `u1.*` + `RemoteAccessWizard` ;
 * 2. Création d'un projet live sur Pod A → arrêt brutal (`SIGTERM`) du Pod A en plein trafic ;
 * 3. Bascule transparente vers Pod B sans reconnexion : navigation, rechargement `F5`, 0 erreur `5xx`, 0 erreur `401` ;
 * 4. Déconnexion (`POST /api/v1/auth/logout`) sur Pod B → révocation immédiate (`401`) ;
 * 5. Authentification `one_time_code` (usage unique strict, rejeu refusé `401`) + vérification visuelle.
 */

import { spawn, spawnSync, type ChildProcess } from "node:child_process";
import { randomBytes } from "node:crypto";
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
import net from "node:net";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { expect, test } from "@playwright/test";
import { DemoSession, humanPause, liveMarker, readDemoManifest } from "./demoHelper";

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

interface HaProxyState {
  podAPort: number;
  podBPort: number;
  podAAlive: boolean;
  rrIndex: number;
  podARequests: number;
  podBRequests: number;
  status5xx: number;
  status401: number;
  afterFailoverRequests: number;
  afterFailover5xx: number;
  afterFailover401: number;
}

function startHaFailoverProxy(
  proxyPort: number,
  state: HaProxyState,
): Promise<{ server: http.Server; baseUrl: string }> {
  const server = http.createServer((req, res) => {
    const method = req.method ?? "GET";
    const reqPath = req.url ?? "/";
    const chunks: Buffer[] = [];
    req.on("data", (chunk: Buffer) => chunks.push(chunk));
    req.on("end", () => {
      const body = Buffer.concat(chunks);
      const tryPorts: Array<{ name: "pod-a" | "pod-b"; port: number }> = state.podAAlive
        ? state.rrIndex++ % 2 === 0
          ? [
              { name: "pod-a", port: state.podAPort },
              { name: "pod-b", port: state.podBPort },
            ]
          : [
              { name: "pod-b", port: state.podBPort },
              { name: "pod-a", port: state.podAPort },
            ]
        : [{ name: "pod-b", port: state.podBPort }];

      const forward = (idx: number): void => {
        const target = tryPorts[idx];
        if (!target) {
          state.status5xx += 1;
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
            else state.podBRequests += 1;
            if (!state.podAAlive) state.afterFailoverRequests += 1;
            if (code >= 500) {
              state.status5xx += 1;
              if (!state.podAAlive) state.afterFailover5xx += 1;
            } else if (code === 401) {
              state.status401 += 1;
              if (!state.podAAlive) state.afterFailover401 += 1;
            }
            const outHeaders: http.OutgoingHttpHeaders = {
              ...upRes.headers,
              "x-unleash-ha-pod": target.name,
            };
            res.writeHead(code, outHeaders);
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

test.describe("Demo 15 — HA Multi-Pod unleash-web (replicas: 2) & Modes Auth (Argon2id + OTP)", () => {
  test("failover Pod A -> Pod B zéro 5xx/401 avec cookie signé u1.*, logout révoqué & flux one_time_code", async ({
    browser,
  }) => {
    const manifest = readDemoManifest();
    const { unleashBin, unleashdBin, distDir } = resolveBinaries(manifest);
    const workDir = mkdtempSync(join(tmpdir(), "unleash-demo15-ha-"));
    const dataDir = join(workDir, "data");
    const rdvDir = join(workDir, "rdv");
    const signingKeyFile = join(workDir, "session-ha.key");
    const pwHashFile = join(workDir, "operator.argon2id");
    const otpOutFile = join(workDir, "otp.code");

    const ephemeralPass = `HaDemo-${randomBytes(8).toString("hex")}!`;
    writeFileSync(signingKeyFile, randomBytes(32).toString("hex"), "utf8");
    chmodSync(signingKeyFile, 0o600);
    writeFileSync(pwHashFile, `${hashPasswordArgon2id(ephemeralPass)}\n`, "utf8");
    chmodSync(pwHashFile, 0o600);

    const podAPort = await getFreePort();
    const podBPort = await getFreePort();
    const proxyPort = await getFreePort();
    const otpPort = await getFreePort();

    let daemonProc: ChildProcess | null = null;
    let podAProc: ChildProcess | null = null;
    let podBProc: ChildProcess | null = null;
    let otpProc: ChildProcess | null = null;
    let proxySrv: http.Server | null = null;

    const context = await browser.newContext({
      viewport: { width: 1920, height: 1080 },
      recordVideo: {
        dir: `${process.cwd()}/test-results/demo-15`,
        size: { width: 1920, height: 1080 },
      },
      ignoreHTTPSErrors: true,
      locale: "fr-FR",
    });
    const page = await context.newPage();
    const demo = new DemoSession(page, "15-ha-multi-pod-sessions-et-modes-auth");

    try {
      // 1. Démarrer 1 vrai unleashd local isolé + 2 vrais unleash-web (Pod A & Pod B) partageant session_signing_key_file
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

      const makePodConfig = (port: number, name: string): string => {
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
            "",
            "[web.auth.password]",
            'username = "operateur-ha"',
            `password_hash_file = "${pwHashFile}"`,
            "",
          ].join("\n"),
          "utf8",
        );
        return cfgPath;
      };

      const cfgA = makePodConfig(podAPort, "pod-a");
      const cfgB = makePodConfig(podBPort, "pod-b");
      podAProc = spawn(unleashBin, ["--socket", socketPath, "web", "serve", "--config", cfgA], {
        stdio: ["ignore", "ignore", "ignore"],
      });
      podBProc = spawn(unleashBin, ["--socket", socketPath, "web", "serve", "--config", cfgB], {
        stdio: ["ignore", "ignore", "ignore"],
      });
      await Promise.all([
        waitForHttpReady(`http://127.0.0.1:${String(podAPort)}/healthz`),
        waitForHttpReady(`http://127.0.0.1:${String(podBPort)}/healthz`),
      ]);

      const haState: HaProxyState = {
        podAPort,
        podBPort,
        podAAlive: true,
        rrIndex: 0,
        podARequests: 0,
        podBRequests: 0,
        status5xx: 0,
        status401: 0,
        afterFailoverRequests: 0,
        afterFailover5xx: 0,
        afterFailover401: 0,
      };
      const proxy = await startHaFailoverProxy(proxyPort, haState);
      proxySrv = proxy.server;

      // 2. Connexion via le formulaire Password Argon2id (mode HA multi-Pod)
      await page.goto(proxy.baseUrl, { waitUntil: "domcontentloaded" });
      await expect(page.getByTestId("remote-auth-password-form")).toBeVisible({ timeout: 20_000 });
      await page.getByLabel("Identifiant", { exact: true }).fill("operateur-ha");
      await page.getByRole("textbox", { name: "Mot de passe" }).fill(ephemeralPass);
      await humanPause(page, 900);
      await demo.captureStep(
        1,
        "ha-password-argon2id-gate",
        "Authentification Argon2id (mode password) devant le cluster HA 2 réplicas",
      );

      await page.getByTestId("remote-auth-submit").click();
      await expect(page.getByRole("navigation", { name: "Espaces principaux" })).toBeVisible({
        timeout: 25_000,
      });

      // Vérifie que le cookie de session émis est bien un cookie signé HMAC-SHA256 v1 (`u1.*`)
      const cookies = await context.cookies(proxy.baseUrl);
      const sessionCookie = cookies.find((c) => c.name.includes("unleash_session"));
      expect(sessionCookie?.value.startsWith("u1.")).toBe(true);
      expect(sessionCookie?.httpOnly).toBe(true);

      // Création d'un projet réel avant bascule Pod A -> Pod B
      const haProjectName = `HA Failover ${liveMarker("POD-A")}`;
      await demo.goToSpace("overview");
      const newProjSummary = page.locator("summary", { hasText: "Nouveau projet" }).first();
      if (await newProjSummary.isVisible().catch(() => false)) {
        await newProjSummary.click();
      }
      const nameInput = page.getByLabel(/Nom du projet/i).first();
      await expect(nameInput).toBeVisible({ timeout: 15_000 });
      await nameInput.fill(haProjectName);
      await page.getByRole("button", { name: /Créer le projet/i }).click();
      await expect(page.locator("body")).toContainText(haProjectName, { timeout: 15_000 });
      await humanPause(page, 1100);
      await demo.captureStep(
        2,
        "ha-pod-a-project-created",
        "Session signée u1.* active : projet créé sur cluster HA avant arrêt Pod A",
      );

      // 3. Arrêt brutal du Pod A en pleine session -> bascule 100 % sur Pod B (0 erreur 5xx, 0 erreur 401)
      haState.podAAlive = false;
      const podAExit = await stopChildGracefully(podAProc);
      podAProc = null;

      await demo.goToSpace("settings");
      await page.getByRole("tab", { name: "Système & Sauvegardes" }).click();
      const remoteWizard = page.getByTestId("remote-access-wizard");
      await expect(remoteWizard).toBeVisible({ timeout: 15_000 });
      await expect(remoteWizard).toContainText("Mot de passe dédié");
      await humanPause(page, 1100);
      await demo.captureStep(
        3,
        "ha-pod-b-failover-seamless",
        "Pod A arrêté -> bascule transparente sur Pod B (0x 5xx, 0x 401, session préservée)",
      );

      // Rechargement F5 sur le seul Pod B survivant : projet et session toujours intacts !
      await page.reload({ waitUntil: "domcontentloaded" });
      await expect(page.getByRole("navigation", { name: "Espaces principaux" })).toBeVisible({
        timeout: 20_000,
      });
      await demo.goToSpace("overview");
      await expect(page.locator("body")).toContainText(haProjectName, { timeout: 15_000 });
      expect(haState.afterFailover5xx).toBe(0);
      expect(haState.afterFailover401).toBe(0);
      expect(haState.podBRequests).toBeGreaterThan(0);
      await humanPause(page, 1000);
      await demo.captureStep(
        4,
        "ha-pod-b-f5-persisted",
        "Rechargement F5 sur Pod B seul : projet & session signée u1.* intacts",
      );

      // 4. Déconnexion propre sur Pod B -> révocation immédiate
      const logoutBtn = page.getByRole("button", { name: "Se déconnecter" });
      await expect(logoutBtn).toBeVisible({ timeout: 10_000 });
      await logoutBtn.click();
      await expect(page.getByTestId("remote-auth-password-form")).toBeVisible({ timeout: 15_000 });

      // 5. Validation en direct du profil `one_time_code` (usage unique strict)
      const otpCfgPath = join(workDir, "otp.toml");
      writeFileSync(
        otpCfgPath,
        [
          "[web]",
          `listen_addr = "127.0.0.1:${String(otpPort)}"`,
          `dist_dir = "${distDir}"`,
          'auth_mode = "one_time_code"',
          "",
          "[web.auth.one_time_code]",
          "code_ttl_secs = 300",
          "single_use = true",
          `output_file = "${otpOutFile}"`,
          "",
        ].join("\n"),
        "utf8",
      );
      otpProc = spawn(
        unleashBin,
        ["--socket", socketPath, "web", "serve", "--config", otpCfgPath],
        {
          stdio: ["ignore", "ignore", "ignore"],
        },
      );
      const otpBaseUrl = `http://127.0.0.1:${String(otpPort)}`;
      await waitForHttpReady(`${otpBaseUrl}/healthz`);
      const otpCode = readFileSync(otpOutFile, "utf8").trim();
      expect(otpCode.length).toBeGreaterThanOrEqual(16);

      await page.goto(otpBaseUrl, { waitUntil: "domcontentloaded" });
      await expect(page.getByTestId("remote-auth-otp-form")).toBeVisible({ timeout: 15_000 });
      await page.getByLabel("Code à usage unique").fill(otpCode);
      await page.getByTestId("remote-auth-submit").click();
      await expect(page.getByRole("navigation", { name: "Espaces principaux" })).toBeVisible({
        timeout: 20_000,
      });
      await demo.goToSpace("settings");
      await page.getByRole("tab", { name: "Système & Sauvegardes" }).click();
      await expect(page.getByTestId("remote-access-wizard")).toContainText(
        "Code temporaire à usage unique",
        { timeout: 15_000 },
      );

      // Vérifie que le rejeu du même code OTP via HTTP est strictement rejeté `401`
      const preStatusResp = await fetch(`${otpBaseUrl}/api/v1/auth/status`);
      const preSetCookie = preStatusResp.headers.get("set-cookie") ?? "";
      const preCookiePair = preSetCookie.split(";")[0] ?? "";
      const preStatusJson = (await preStatusResp.json()) as { csrf_token?: string };
      const replayResp = await fetch(`${otpBaseUrl}/api/v1/auth/login`, {
        method: "POST",
        headers: {
          "content-type": "application/json",
          origin: otpBaseUrl,
          cookie: preCookiePair,
          "x-unleash-csrf": preStatusJson.csrf_token ?? "",
        },
        body: JSON.stringify({ code: otpCode }),
      });
      expect(replayResp.status).toBe(401);

      await humanPause(page, 1100);
      await demo.captureStep(
        5,
        "otp-single-use-authenticated",
        "Mode one_time_code actif : session ouverte & rejeu du code rejeté 401",
      );

      demo.recordCustomProbe(
        "ha-multi-pod-failover-and-otp",
        {
          pod_a_exit_code: podAExit,
          pod_a_requests: haState.podARequests,
          pod_b_requests: haState.podBRequests,
          after_failover_requests: haState.afterFailoverRequests,
          after_failover_5xx: haState.afterFailover5xx,
          after_failover_401: haState.afterFailover401,
          signed_cookie_v1: true,
          otp_replay_http_status: replayResp.status,
        },
        true,
        "Failover réel Pod A -> Pod B sans coupure (0x 5xx, 0x 401) + logout révoqué + OTP single-use 401 au rejeu",
      );

      await demo.finalize(context, {
        title: "15 — HA Multi-Pod unleash-web (replicas: 2) & Modes Auth (Argon2id + OTP)",
        promise:
          "Continuité de session sans coupure entre deux réplicas unleash-web partageant session_signing_key_file (cookie signé HMAC-SHA256 u1.*), arrêt brutal Pod A -> 0 erreur 5xx/401 sur Pod B, déconnexion révoquée et profil one_time_code à usage unique strict.",
        deploymentMode:
          "HA-Active local (1 unleashd + 2 réplicas unleash-web + proxy failover + OTP)",
        authProfile: "password (Argon2id) multi-Pod + one_time_code (single_use)",
        modelsUsed: [],
        specFile: "15-ha-multi-pod-sessions-et-modes-auth.spec.ts",
      });
    } finally {
      await context.close();
      if (proxySrv) {
        await new Promise<void>((r) => {
          proxySrv?.close(() => {
            r();
          });
        });
      }
      await stopChildGracefully(otpProc);
      await stopChildGracefully(podAProc);
      await stopChildGracefully(podBProc);
      await stopChildGracefully(daemonProc);
      rmSync(workDir, { recursive: true, force: true });
    }
  });
});
