// SPDX-License-Identifier: Apache-2.0
/**
 * Qualification Playwright réelle du mode `persistent_confined_ui` (`Mandat 42` /
 * `aifm.persistent-workspace.v1`) derrière un reverse-proxy fidèle à `ai-guard` :
 * - Préfixe `/ui-proxy/workspaces/<uuid>` (assets Vite, API JSON, flux SSE) ;
 * - Signature HMAC-SHA256 `aiguard.ui_proxy.identity.v1\0` + suppression `Cookie`/`Set-Cookie` ;
 * - CSP stricte `ai-guard` (`base-uri 'none'; script-src 'self'`) ;
 * - Zéro HTTP 404/5xx, zéro erreur console, zéro violation CSP ;
 * - Bandeau Workspace Persistant + lien retour HTTPS + masquage clés API locales ;
 * - Cycle pause `SIGTERM` (< 3 s, exit 0) → reprise → persistance SQLite intacte.
 */

import { spawn, type ChildProcess } from "node:child_process";
import { createHmac, randomBytes } from "node:crypto";
import { chmodSync, existsSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import http from "node:http";
import net from "node:net";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { expect, test } from "@playwright/test";

const TENANT_ID = "22223333-4444-5555-6666-777788889999";
const WORKSPACE_ID = "00420042-0042-0042-0042-004200420042";
const OWNER_PRINCIPAL = "alice-ent-a";
const OWNER_DISPLAY = "Alice Martin";
const BASE_PATH = `/ui-proxy/workspaces/${WORKSPACE_ID}`;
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
          reject(new Error("port introuvable"));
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

function computeAiGuardHmac(
  key: Buffer,
  tenantId: string,
  ownerPrincipal: string,
  ownerDisplay: string,
  workspaceId: string,
  generation: number,
  tsUnix: number,
): string {
  const mac = createHmac("sha256", key);
  mac.update(Buffer.from("aiguard.ui_proxy.identity.v1\0", "utf8"));
  mac.update(
    Buffer.from(
      `${tenantId}\n${ownerPrincipal}\n${ownerDisplay}\n${workspaceId}\n${String(generation)}\n${String(tsUnix)}`,
      "utf8",
    ),
  );
  return mac.digest("hex");
}

function resolveBinaries(): { unleashBin: string; unleashdBin: string; distDir: string } {
  const targetDir =
    process.env.CARGO_TARGET_DIR?.trim() ||
    "/Volumes/Home/MacStudioData/Caches/unleash-cargo-target";
  const unleashBin = process.env.UNLEASH_BIN?.trim() || join(targetDir, "debug", "unleash");
  const unleashdBin = process.env.UNLEASH_DAEMON_BIN?.trim() || join(targetDir, "debug", "unleashd");
  const distDir = process.env.UNLEASH_WEB_DIST_DIR?.trim() || resolve(process.cwd(), "dist");
  if (!existsSync(unleashBin)) {
    throw new Error(`binaire unleash introuvable : ${unleashBin}`);
  }
  if (!existsSync(unleashdBin)) {
    throw new Error(`binaire unleashd introuvable : ${unleashdBin}`);
  }
  if (!existsSync(join(distDir, "index.html"))) {
    throw new Error(`dist/index.html introuvable : ${distDir}`);
  }
  return { unleashBin, unleashdBin, distDir };
}

async function waitHealthz(port: number): Promise<void> {
  const deadline = Date.now() + 15_000;
  while (Date.now() < deadline) {
    try {
      const res = await fetch(`http://127.0.0.1:${String(port)}/api/v1/healthz`);
      if (res.status === 200) {
        return;
      }
    } catch {
      // retry
    }
    await new Promise((r) => setTimeout(r, 100));
  }
  throw new Error(`unleash persistent-ui non prêt sur 127.0.0.1:${String(port)}`);
}

function spawnPersistentUi(
  bins: { unleashBin: string; unleashdBin: string; distDir: string },
  stateDir: string,
  keyFile: string,
  port: number,
): ChildProcess {
  return spawn(bins.unleashBin, ["auto-entrypoint"], {
    env: {
      PATH: process.env.PATH ?? "",
      TMPDIR: tmpdir(),
      UNLEASH_MODE: "persistent_confined_ui",
      UNLEASH_WEB_BASE_PATH: BASE_PATH,
      UNLEASH_WEB_LISTEN_HOST: "127.0.0.1",
      UNLEASH_WEB_PORT: String(port),
      UNLEASH_STATE_DIR: stateDir,
      UNLEASH_WEB_DIST_DIR: bins.distDir,
      UNLEASH_DAEMON_BIN: bins.unleashdBin,
      UNLEASH_GUARD_URL: "https://gateway-mtls.ai-guard.svc:8443",
      UNLEASH_GUARD_MODE: "required_fail_closed",
      UNLEASH_C14_RELAY_URL: "https://aifm-c14.internal/v1",
      UNLEASH_MODEL_PROFILE: "sovereign-c14-mistral",
      UNLEASH_RETURN_URL: RETURN_URL,
      AIGUARD_WORKSPACE_ID: WORKSPACE_ID,
      AIGUARD_TENANT_ID: TENANT_ID,
      AIGUARD_OWNER_PRINCIPAL_ID: OWNER_PRINCIPAL,
      AIGUARD_WORKSPACE_LABEL: "Atelier Persistant Playwright",
      AIGUARD_PROXY_AUTH_KEY_FILE: keyFile,
    },
    stdio: ["ignore", "ignore", "pipe"],
  });
}

function stopWithSigterm(child: ChildProcess): Promise<{ code: number | null; elapsedMs: number }> {
  return new Promise((resolveExit, reject) => {
    const started = Date.now();
    const timer = setTimeout(() => {
      child.kill("SIGKILL");
      reject(new Error("timeout arrêt SIGTERM > 5 s"));
    }, 5_000);
    child.once("exit", (code) => {
      clearTimeout(timer);
      resolveExit({ code, elapsedMs: Date.now() - started });
    });
    child.kill("SIGTERM");
  });
}

function startAiGuardStyleProxy(
  hmacKey: Buffer,
  getUpstreamPort: () => number,
  getGeneration: () => number,
): Promise<{ server: http.Server; port: number }> {
  return new Promise((resolveSrv, reject) => {
    const server = http.createServer((req, res) => {
      const rawUrl = req.url ?? "/";
      if (rawUrl !== BASE_PATH && !rawUrl.startsWith(`${BASE_PATH}/`)) {
        res.writeHead(404, { "Content-Type": "text/plain" });
        res.end("outside workspace prefix");
        return;
      }
      // Reproduit exactement `ai-guard/src/api/ui_proxy.rs` : retire le préfixe avant upstream.
      let upstreamPath = rawUrl.slice(BASE_PATH.length);
      if (upstreamPath.length === 0) {
        upstreamPath = "/";
      }
      const tsUnix = Math.floor(Date.now() / 1000);
      const gen = getGeneration();
      const sig = computeAiGuardHmac(
        hmacKey,
        TENANT_ID,
        OWNER_PRINCIPAL,
        OWNER_DISPLAY,
        WORKSPACE_ID,
        gen,
        tsUnix,
      );

      const fwdHeaders: Record<string, string | string[] | undefined> = {};
      for (const [k, v] of Object.entries(req.headers)) {
        const lower = k.toLowerCase();
        if (lower === "cookie" || lower === "host" || lower.startsWith("x-aiguard-")) {
          continue;
        }
        fwdHeaders[k] = v;
      }
      fwdHeaders["x-aiguard-tenant-id"] = TENANT_ID;
      fwdHeaders["x-aiguard-owner-principal"] = OWNER_PRINCIPAL;
      fwdHeaders["x-aiguard-owner-display-name"] = OWNER_DISPLAY;
      fwdHeaders["x-aiguard-workspace-id"] = WORKSPACE_ID;
      fwdHeaders["x-aiguard-generation"] = String(gen);
      fwdHeaders["x-aiguard-auth-ts"] = String(tsUnix);
      fwdHeaders["x-aiguard-auth-sig"] = sig;

      const proxyReq = http.request(
        {
          hostname: "127.0.0.1",
          port: getUpstreamPort(),
          path: upstreamPath,
          method: req.method,
          headers: fwdHeaders,
        },
        (proxyRes) => {
          const outHeaders: Record<string, string | string[] | undefined> = {};
          for (const [k, v] of Object.entries(proxyRes.headers)) {
            if (k.toLowerCase() === "set-cookie") {
              continue;
            }
            outHeaders[k] = v;
          }
          // Impose exactement la CSP AI-Guard (`base-uri 'none'`, `script-src 'self'`).
          outHeaders["content-security-policy"] = AIGUARD_UI_PROXY_CSP;
          res.writeHead(proxyRes.statusCode ?? 502, outHeaders);
          proxyRes.pipe(res);
        },
      );
      proxyReq.on("error", () => {
        if (!res.headersSent) {
          res.writeHead(502, { "Content-Type": "text/plain" });
        }
        res.end("upstream error");
      });
      req.pipe(proxyReq);
    });

    server.on("error", reject);
    server.listen(0, "127.0.0.1", () => {
      const addr = server.address();
      if (!addr || typeof addr === "string") {
        reject(new Error("proxy bind failed"));
        return;
      }
      resolveSrv({ server, port: addr.port });
    });
  });
}

test.describe("Mandat 42 — Workspace Persistant Confiné sous préfixe /ui-proxy/workspaces/<uuid>", () => {
  test("sert assets, API, SSE, bandeau AI-Guard, masquage clés API et survit à pause/resume SIGTERM avec 0 404 et 0 erreur console", async ({
    page,
  }) => {
    const bins = resolveBinaries();
    const sandbox = mkdtempSync(join(tmpdir(), "unleash-m42-pw-"));
    const stateDir = join(sandbox, "workspace", ".unleash-state");
    const hmacKey = randomBytes(32);
    const keyFile = join(sandbox, "ui-proxy-hmac.key");
    writeFileSync(keyFile, hmacKey.toString("hex"), "utf8");
    chmodSync(keyFile, 0o400);

    let upstreamPort = await getFreePort();
    let generation = 1;
    let worker = spawnPersistentUi(bins, stateDir, keyFile, upstreamPort);
    const proxy = await startAiGuardStyleProxy(
      hmacKey,
      () => upstreamPort,
      () => generation,
    );

    const httpErrors: string[] = [];
    const consoleErrors: string[] = [];
    const pageErrors: string[] = [];
    const sseUrls: string[] = [];

    page.on("response", (response) => {
      const url = response.url();
      if (url.includes("/api/v1/events")) {
        sseUrls.push(url);
      }
      if (response.status() >= 400) {
        httpErrors.push(`${String(response.status())} ${url}`);
      }
    });
    page.on("console", (msg) => {
      if (msg.type() === "error") {
        consoleErrors.push(msg.text());
      }
    });
    page.on("pageerror", (err) => {
      pageErrors.push(err.message);
    });

    try {
      await waitHealthz(upstreamPort);

      const entryUrl = `http://127.0.0.1:${String(proxy.port)}${BASE_PATH}/`;
      await page.goto(entryUrl, { waitUntil: "domcontentloaded" });

      // 1. Bandeau workspace persistant + lien retour HTTPS + absence de <base> tag (CSP base-uri 'none').
      await expect(page.getByTestId("persistent-workspace-banner")).toBeVisible();
      await expect(page.getByTestId("persistent-workspace-badge")).toContainText(
        "Workspace persistant · Confiné par AI-Guard · Modèles via AIFM",
      );
      await expect(page.getByTestId("persistent-workspace-label")).toContainText(
        "Atelier Persistant Playwright",
      );
      await expect(page.getByTestId("persistent-workspace-return-link")).toHaveAttribute(
        "href",
        RETURN_URL,
      );
      await expect(page.getByTestId("remote-logout-button")).toHaveCount(0);

      const domChecks = await page.evaluate(() => ({
        baseTags: document.querySelectorAll("base").length,
        metaBasePath:
          document.querySelector('meta[name="unleash-base-path"]')?.getAttribute("content") ?? null,
      }));
      expect(domChecks.baseTags).toBe(0);
      expect(domChecks.metaBasePath).toBe(BASE_PATH);

      // 2. Connexion daemon + flux SSE actifs sous le préfixe.
      await expect(page.getByTestId("connection-status-badge")).toContainText("connecté");
      await expect.poll(() => sseUrls.length, { timeout: 10_000 }).toBeGreaterThan(0);
      expect(sseUrls.every((u) => u.includes(`${BASE_PATH}/api/v1/events`))).toBe(true);

      // 3. Ouvrir Paramètres → Profils de modèles : masquage clés API locales + profil C14 visible.
      await page.getByRole("tab", { name: /Paramètres/i }).click();
      await expect(page.getByTestId("managed-models-aifm-notice")).toBeVisible();
      await expect(page.getByTestId("managed-models-aifm-notice")).toContainText(
        "Modèles gérés par votre organisation via AIFM",
      );
      await expect(page.getByTestId("provider-wizard-open")).toHaveCount(0);
      await expect(
        page.getByRole("list", { name: "Profils configurés" }).getByText("sovereign-c14-mistral"),
      ).toBeVisible();

      // 4. Créer un projet via API préfixée (avec CSRF stateless) puis pause SIGTERM → resume → vérification UI !
      const createdProjectId = await page.evaluate(async (prefix) => {
        const statusRes = await fetch(`${prefix}/api/v1/auth/status`);
        const statusJson = (await statusRes.json()) as { csrf_token: string };
        const projectId = crypto.randomUUID();
        const cmdRes = await fetch(`${prefix}/api/v1/command/CreateProject`, {
          method: "POST",
          headers: {
            "Content-Type": "application/json",
            "X-Unleash-CSRF": statusJson.csrf_token,
          },
          body: JSON.stringify({
            command_id: crypto.randomUUID(),
            aggregate_id: projectId,
            project_id: null,
            expected_revision: 0,
            payload: { name: "Projet Persistant Playwright M42" },
          }),
        });
        if (!cmdRes.ok) {
          throw new Error(`CreateProject failed: ${String(cmdRes.status)}`);
        }
        return projectId;
      }, BASE_PATH);
      expect(createdProjectId).toBeTruthy();

      // Pause SIGTERM (< 3 s, exit 0)
      const stopRes = await stopWithSigterm(worker);
      expect(stopRes.code).toBe(0);
      expect(stopRes.elapsedMs).toBeLessThan(3_000);

      // Resume sur le même `/workspace/.unleash-state`
      upstreamPort = await getFreePort();
      generation = 2;
      worker = spawnPersistentUi(bins, stateDir, keyFile, upstreamPort);
      await waitHealthz(upstreamPort);

      // Rechargement navigateur après resume : projet toujours présent + 0 erreur !
      await page.goto(entryUrl, { waitUntil: "domcontentloaded" });
      await expect(page.getByTestId("persistent-workspace-banner")).toBeVisible();
      await expect(page.getByTestId("connection-status-badge")).toContainText("connecté");
      await expect(page.getByText("Projet Persistant Playwright M42").first()).toBeVisible();

      expect(httpErrors, `HTTP >= 400 observés: ${httpErrors.join(", ")}`).toEqual([]);
      expect(consoleErrors, `Erreurs console observées: ${consoleErrors.join(", ")}`).toEqual([]);
      expect(pageErrors, `Erreurs page observées: ${pageErrors.join(", ")}`).toEqual([]);
    } finally {
      if (worker.exitCode === null) {
        await stopWithSigterm(worker).catch(() => {
          worker.kill("SIGKILL");
        });
      }
      await new Promise<void>((r) => {
        proxy.server.close(() => {
          r();
        });
      });
      rmSync(sandbox, { recursive: true, force: true });
    }
  });
});
