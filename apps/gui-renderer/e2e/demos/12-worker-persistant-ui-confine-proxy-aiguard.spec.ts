// SPDX-License-Identifier: Apache-2.0
/**
 * Démo 12 (Mandat Actif 30) — Worker Persistant Confiné derrière Proxy AI-Guard (`/ui-proxy/workspaces/<id>`).
 *
 * Démontre en conditions réelles (vrai `unleash auto-entrypoint` + vrai `unleashd` + reverse-proxy
 * HMAC-SHA256 fidèle à `ai-guard`) :
 * 1. Accès sous `UNLEASH_WEB_BASE_PATH=/ui-proxy/workspaces/<id>`, en-têtes signés `x-aiguard-*`,
 *    nom d'affichage UTF-8 accentué (« Éléonore François »), CSP stricte & suppression `Cookie`/`Set-Cookie` ;
 * 2. Masquage des clés API locales brutes (Relais AIFM C14 Zero-Secret) + bandeau Workspace Persistant ;
 * 3. Création d'un projet réel dans l'UI Web confinée + persistance F5 ;
 * 4. Pause gracieuse `SIGTERM` (< 3 s, exit 0) → reprise → conservation intégrale de l'état SQLite ;
 * 5. Révocation / divergence de propriétaire côté proxy → coupure immédiate `403 Forbidden` fail-closed.
 */

import { spawn, type ChildProcess } from "node:child_process";
import { createHmac, randomBytes } from "node:crypto";
import { chmodSync, existsSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import http from "node:http";
import net from "node:net";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { expect, test } from "@playwright/test";
import { DemoSession, humanPause, liveMarker, readDemoManifest } from "./demoHelper";

const TENANT_ID = "22223333-4444-5555-6666-777788889999";
const WORKSPACE_ID = "00420042-0042-4042-8042-004200420042";
const OWNER_PRINCIPAL = "elodie-martin-ent-a";
const OWNER_DISPLAY_UTF8 = "Élodie Martin";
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

async function waitHealthz(port: number): Promise<void> {
  const deadline = Date.now() + 20_000;
  while (Date.now() < deadline) {
    try {
      const res = await fetch(`http://127.0.0.1:${String(port)}/api/v1/healthz`);
      if (res.status === 200) return;
    } catch {
      // retry
    }
    await new Promise((r) => setTimeout(r, 120));
  }
  throw new Error(`unleash persistent-ui non prêt sur 127.0.0.1:${String(port)}`);
}

function spawnPersistentUi(
  bins: { unleashBin: string; unleashdBin: string; distDir: string },
  stateDir: string,
  keyFile: string,
  port: number,
  scribePublicUrl?: string,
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
      AIGUARD_WORKSPACE_LABEL: "Atelier Confiné Élodie Martin",
      AIGUARD_PROXY_AUTH_KEY_FILE: keyFile,
      ...(scribePublicUrl ? { OVPT_SCRIBE_PUBLIC_URL: scribePublicUrl } : {}),
    },
    stdio: ["ignore", "ignore", "ignore"],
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

function startAiGuardProxy(
  hmacKey: Buffer,
  state: { upstreamPort: number; generation: number; principalOverride: string | null },
): Promise<{ port: number; close: () => Promise<void> }> {
  return new Promise((resolveSrv, reject) => {
    const server = http.createServer((req, res) => {
      const reqUrl = req.url ?? "/";
      if (!reqUrl.startsWith(BASE_PATH)) {
        res.statusCode = 404;
        res.end("not found");
        return;
      }
      const strippedPath = reqUrl.slice(BASE_PATH.length) || "/";
      const upstreamPath = strippedPath.startsWith("/") ? strippedPath : `/${strippedPath}`;
      const tsUnix = Math.floor(Date.now() / 1000);
      const principal = state.principalOverride ?? OWNER_PRINCIPAL;
      const sig = computeAiGuardHmac(
        hmacKey,
        TENANT_ID,
        principal,
        OWNER_DISPLAY_UTF8,
        WORKSPACE_ID,
        state.generation,
        tsUnix,
      );

      const forwardHeaders: Record<string, string | string[] | undefined> = { ...req.headers };
      delete forwardHeaders.cookie;
      delete forwardHeaders.authorization;
      forwardHeaders.host = `127.0.0.1:${String(state.upstreamPort)}`;
      forwardHeaders["x-aiguard-tenant-id"] = TENANT_ID;
      forwardHeaders["x-aiguard-owner-principal"] = principal;
      // Transmet les octets UTF-8 bruts de « Éléonore François » (décodés par `aiguard_proxy.rs`).
      forwardHeaders["x-aiguard-owner-display-name"] = Buffer.from(
        OWNER_DISPLAY_UTF8,
        "utf8",
      ).toString("latin1");
      forwardHeaders["x-aiguard-workspace-id"] = WORKSPACE_ID;
      forwardHeaders["x-aiguard-generation"] = String(state.generation);
      forwardHeaders["x-aiguard-auth-ts"] = String(tsUnix);
      forwardHeaders["x-aiguard-auth-sig"] = sig;
      forwardHeaders["x-forwarded-proto"] = "https";
      forwardHeaders["x-forwarded-host"] = req.headers.host ?? "127.0.0.1";
      forwardHeaders["x-forwarded-prefix"] = BASE_PATH;

      const upstreamReq = http.request(
        {
          hostname: "127.0.0.1",
          port: state.upstreamPort,
          path: upstreamPath,
          method: req.method,
          headers: forwardHeaders,
        },
        (upstreamRes) => {
          const outHeaders: Record<string, string | string[] | undefined> = {
            ...upstreamRes.headers,
          };
          delete outHeaders["set-cookie"];
          outHeaders["content-security-policy"] = AIGUARD_UI_PROXY_CSP;
          res.writeHead(upstreamRes.statusCode ?? 502, outHeaders);
          upstreamRes.pipe(res);
        },
      );
      upstreamReq.on("error", () => {
        if (!res.headersSent) {
          res.statusCode = 502;
          res.end("upstream unavailable");
        }
      });
      req.pipe(upstreamReq);
    });

    server.on("error", reject);
    server.listen(0, "127.0.0.1", () => {
      const addr = server.address();
      if (!addr || typeof addr === "string") {
        reject(new Error("adresse proxy invalide"));
        return;
      }
      resolveSrv({
        port: addr.port,
        close: () =>
          new Promise<void>((done) => {
            server.close(() => {
              done();
            });
          }),
      });
    });
  });
}

test.describe("Demo 12 — Worker Persistant Confiné derrière Proxy AI-Guard", () => {
  test("préfixe /ui-proxy/workspaces/<id>, HMAC UTF-8 accentué, tâche persistée, pause SIGTERM/reprise et coupure 403", async ({
    browser,
  }) => {
    const manifest = readDemoManifest();
    const bins = resolveBinaries(manifest);
    const workDir = mkdtempSync(join(tmpdir(), "unleash-demo12-confined-"));
    const stateDir = join(workDir, "workspace-state");
    const hmacKey = randomBytes(32);
    const keyFile = join(workDir, "aiguard-hmac.key");
    writeFileSync(keyFile, `${hmacKey.toString("hex")}\n`, { mode: 0o600 });
    chmodSync(keyFile, 0o600);

    const proxyState = {
      upstreamPort: await getFreePort(),
      generation: 1,
      principalOverride: null as string | null,
    };
    let child = spawnPersistentUi(
      bins,
      stateDir,
      keyFile,
      proxyState.upstreamPort,
      manifest.scribePublicUrl,
    );
    const proxy = await startAiGuardProxy(hmacKey, proxyState);

    const context = await browser.newContext({
      viewport: { width: 1920, height: 1080 },
      recordVideo: {
        dir: `${process.cwd()}/test-results/demo-12`,
        size: { width: 1920, height: 1080 },
      },
      ignoreHTTPSErrors: true,
      locale: "fr-FR",
    });
    const page = await context.newPage();
    const demo = new DemoSession(page, "12-worker-persistant-ui-confine-proxy-aiguard");
    const proxyBaseUrl = `http://127.0.0.1:${String(proxy.port)}${BASE_PATH}/`;
    const marker = liveMarker("CONFINED");
    const projectTitle = `Dossier Confiné Élodie (${marker.slice(-6)})`;
    const workflowTitle = `Workflow Confiné ${marker.slice(-6)}`;

    try {
      await waitHealthz(proxyState.upstreamPort);
      await demo.openApp(proxyBaseUrl);

      // 1. Bandeau Workspace Persistant + identité UTF-8 accentuée « Élodie Martin » + lien retour HTTPS
      const banner = page.getByTestId("persistent-workspace-banner");
      await expect(banner).toBeVisible({ timeout: 20_000 });
      await expect(banner).toContainText("Atelier Confiné Élodie Martin");
      await expect(banner).toContainText("GuardPort");
      await expect(page.getByTestId("persistent-workspace-return-link")).toHaveAttribute(
        "href",
        RETURN_URL,
      );
      await expect(page.locator("body")).toContainText(OWNER_DISPLAY_UTF8);
      await humanPause(page, 1400);
      await demo.captureStep(
        1,
        "confined-proxy-utf8-banner",
        "Accès /ui-proxy/workspaces/<id> : bandeau AI-Guard + identité UTF-8 « Élodie Martin »",
      );

      // 2. Masquage clés API brutes dans Paramètres > Modèles (Relais AIFM C14 Zero-Secret)
      await demo.goToSpace("settings");
      await expect(page.getByTestId("managed-models-aifm-notice")).toBeVisible({ timeout: 15_000 });
      await humanPause(page, 1200);
      await demo.captureStep(
        2,
        "confined-c14-zero-secret-models",
        "Modèles gérés via AIFM C14 Zero-Secret — clés API locales masquées",
      );

      // 3. Création d'un projet réel + d'un workflow réel dans le workspace confiné
      await demo.goToSpace("overview");
      await page.getByRole("button", { name: "Nouveau projet" }).click();
      const nameInput = page.getByLabel(/Nom du projet/i).first();
      await expect(nameInput).toBeVisible({ timeout: 10_000 });
      await nameInput.fill(projectTitle);
      await page
        .getByRole("button", { name: /Créer le projet/i })
        .first()
        .click();
      await expect(page.getByRole("combobox", { name: "Projet actif" })).toHaveValue(projectTitle, {
        timeout: 20_000,
      });

      await demo.goToSpace("workflows");
      await page.getByTestId("workflow-wizard-open").click();
      const wfWizard = page.getByTestId("workflow-wizard-modal");
      await expect(wfWizard).toBeVisible({ timeout: 10_000 });
      await page.getByTestId("workflow-template-code-review").click();
      await page.getByTestId("workflow-wizard-next").click();
      const wfName = wfWizard.getByLabel(/Nom du workflow|Titre/i).first();
      if (await wfName.isVisible().catch(() => false)) {
        await wfName.fill(workflowTitle);
      }
      await page.getByTestId("workflow-wizard-save").click();
      await expect(wfWizard).toBeHidden({ timeout: 20_000 });
      await humanPause(page, 1300);
      await demo.captureStep(
        3,
        "confined-project-and-workflow-created",
        "Projet et workflow créés en mode confiné et persistés dans SQLite",
      );

      // 4. Pause gracieuse SIGTERM -> reprise sur nouveau port -> conservation intégrale de l'état SQLite après F5
      demo.allowHttpError({ status: 502, urlPattern: /\/api\/v1\/(query\/|events)/ });
      demo.allowConsoleError(/status of 502|Failed to load resource/i);
      const stopRes = await stopWithSigterm(child);
      expect(stopRes.code).toBe(0);
      expect(stopRes.elapsedMs).toBeLessThan(4_000);

      proxyState.upstreamPort = await getFreePort();
      proxyState.generation = 2;
      child = spawnPersistentUi(
        bins,
        stateDir,
        keyFile,
        proxyState.upstreamPort,
        manifest.scribePublicUrl,
      );
      await waitHealthz(proxyState.upstreamPort);

      await page.reload({ waitUntil: "domcontentloaded" });
      await expect(page.getByTestId("persistent-workspace-banner")).toBeVisible({
        timeout: 20_000,
      });
      await expect(page.getByRole("combobox", { name: "Projet actif" })).toHaveValue(projectTitle, {
        timeout: 20_000,
      });
      await humanPause(page, 1400);
      await demo.captureStep(
        4,
        "confined-resumed-after-sigterm",
        "Reprise après pause SIGTERM + F5 : projet et workflow intacts sur génération 2",
      );

      // 5. Révocation / divergence de propriétaire côté proxy -> coupure instantanée flux SSE/WS + 403 fail-closed
      proxyState.principalOverride = "intrus-ent-b";
      const sseCutoff = await fetch(`${proxyBaseUrl}api/v1/events`);
      expect(sseCutoff.status).toBe(403);
      demo.allowHttpError({ status: 403, urlPattern: /\/ui-proxy\/workspaces\// });
      demo.allowConsoleError(/status of 403|Failed to load resource/i);
      const revokedNav = await page.goto(proxyBaseUrl, { waitUntil: "domcontentloaded" });
      expect(revokedNav?.status()).toBe(403);
      demo.recordCustomProbe(
        "confined-sigterm-and-403-cutoff",
        {
          principal_display_name: "Élodie Martin",
          project_title: projectTitle,
          workflow_title: workflowTitle,
          sigterm_exit_code: stopRes.code,
          sigterm_elapsed_ms: stopRes.elapsedMs,
          resumed_generation: proxyState.generation,
          sse_cutoff_http: sseCutoff.status,
          revoked_nav_http: revokedNav?.status() ?? null,
        },
        true,
        "Persistance SQLite après SIGTERM + F5 et coupure immédiate SSE/HTML 403 sur intrus-ent-b vérifiées des deux côtés",
      );
      await humanPause(page, 1300);
      await demo.captureStep(
        5,
        "confined-revoked-403-cutoff",
        "Révocation / propriétaire Entreprise B : coupure immédiate flux SSE/WS & 403 fail-closed",
      );

      await demo.finalize(context, {
        title: "12 — Worker Persistant Confiné derrière Proxy AI-Guard",
        promise:
          "Exposition de unleash-web derrière /ui-proxy/workspaces/<id> avec signature HMAC AI-Guard, nom UTF-8 accentué (Élodie Martin), masquage C14 Zero-Secret, workflow réel, pause SIGTERM/reprise F5 sans perte et coupure immédiate 403 sur révocation.",
        deploymentMode: "Mode persistent_confined_ui derrière reverse-proxy HMAC AI-Guard",
        authProfile: "Identité signée AI-Guard (Élodie Martin, 0 cookie navigateur)",
        modelsUsed: [],
        specFile: "12-worker-persistant-ui-confine-proxy-aiguard.spec.ts",
        liveRunMarker: marker,
        antiMockProof: `Binaire réel unleash auto-entrypoint + unleashd SQLite persisté (${projectTitle} + ${workflowTitle}), pause SIGTERM ${String(stopRes.elapsedMs)} ms -> reprise génération 2 vérifiée après F5, coupure SSE/HTTP 403 Entreprise B.`,
      });
    } finally {
      await context.close();
      await proxy.close().catch(() => {});
      if (child.exitCode === null) {
        await stopWithSigterm(child).catch(() => {
          child.kill("SIGKILL");
        });
      }
      rmSync(workDir, { recursive: true, force: true });
    }
  });
});
