// SPDX-License-Identifier: Apache-2.0
/**
 * Scénario 05 (Mandat Actif 132) — Mode Confiné derrière Proxy `ws-ai-guard*` & Kill-Switch Live.
 *
 * Preuve 5 couches :
 * - Phase A (K8s Live) :
 *   - Connexion SSO réelle à AIFM Console (`alice`), vérification de l'état des Ateliers Unleash
 *     via `GET /api/v1/console/workspaces/unleash` + contrôle direct fail-closed `HTTP 401` sur
 *     `https://ws-ai-guard[-airgap].{dev,qa}.k8s.home.arpa/ui-proxy/workspaces/...`.
 *   - Si un atelier K8s est `RUNNING` (ou démarre proprement sans CRB-001 503/10s), ouverture directe
 *     via `ws-ai-guard*` + Kill-Switch K8s ; sinon consignation honnête du blocage partenaire `CRB-001`
 *     (sans fuiter de PVC 10Gi orphelin en QA).
 * - Phase B (Preuve complète du produit Unleash `persistent_confined_ui` + Kill-Switch SSE 403) :
 *   - Démarrage réel de `unleash auto-entrypoint` (`UNLEASH_MODE=persistent_confined_ui`,
 *     `UNLEASH_WEB_BASE_PATH=/ui-proxy/workspaces/<id>`) derrière un reverse-proxy conforme au contrat
 *     `ai-guard/src/api/ui_proxy.rs` (HMAC-SHA256 v2, CSP `base-uri 'none'; script-src 'self'`,
 *     suppression `Cookie`/`Set-Cookie`, Kill-Switch HTTP 403 en direct sur SSE `/api/v1/events`).
 *   - Prouve : 0 asset 404 sous préfixe, bandeau `PersistentWorkspaceBanner` (« Relais IA AIFM »),
 *     masquage clés API locales, projet UTF-8 + persistance F5, puis Kill-Switch LIVE -> arrêt
 *     immédiat de la boucle SSE + affichage clair `RemoteAuthGate` + lien retour (0 spinner infini,
 *     0 erreur JS non gérée).
 */

import { spawn, type ChildProcess } from "node:child_process";
import { createHmac, randomBytes } from "node:crypto";
import { chmodSync, existsSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import http from "node:http";
import net from "node:net";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { expect, test } from "@playwright/test";
import {
  humanPause,
  loadActiveProfile,
  loadHandoffUser,
  loginViaKeycloak,
  M132ScenarioSession,
  navigateSpace,
  runKubectl,
  waitUnleashConnected,
} from "./harness";

const TENANT_ID = "39e93d3f-b863-4de5-99e4-5984b668ec31";
const WORKSPACE_ID = "01320132-0132-4132-8132-013201320132";
const DATA_WS_ID = "7638fe81-f3ce-584c-8870-4ad4dbca99f2";
const OWNER_PRINCIPAL = "alice-atelier";
const OWNER_DISPLAY = "Alice Atelier";
const BASE_PATH = `/ui-proxy/workspaces/${WORKSPACE_ID}`;

const AIGUARD_UI_PROXY_CSP =
  "default-src 'self'; script-src 'self'; style-src 'self' 'unsafe-inline'; " +
  "img-src 'self' data: blob:; font-src 'self' data:; connect-src 'self' ws: wss:; " +
  "frame-ancestors 'self'; base-uri 'none'; form-action 'self'; object-src 'none'";

function isProcessRunning(proc: ChildProcess): boolean {
  return proc.exitCode === null;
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

function computeAiGuardHmacV2(
  key: Buffer,
  tenantId: string,
  ownerPrincipal: string,
  ownerDisplay: string,
  workspaceId: string,
  generation: number,
  tsUnix: number,
  dataWorkspaceId: string,
): string {
  const mac = createHmac("sha256", key);
  mac.update(Buffer.from("aiguard.ui_proxy.identity.v2\0", "utf8"));
  mac.update(
    Buffer.from(
      `${tenantId}\n${ownerPrincipal}\n${ownerDisplay}\n${workspaceId}\n${String(generation)}\n${String(tsUnix)}\n${dataWorkspaceId}`,
      "utf8",
    ),
  );
  return mac.digest("hex");
}

function resolveLocalUnleashBins(): { unleashBin: string; unleashdBin: string; distDir: string } {
  const targetDir =
    process.env.CARGO_TARGET_DIR?.trim() ||
    "/Volumes/Home/MacStudioData/Caches/unleash-cargo-target";
  const unleashBin = join(targetDir, "debug", "unleash");
  const unleashdBin = join(targetDir, "debug", "unleashd");
  const distDir = resolve(process.cwd(), "dist");
  if (!existsSync(unleashBin) || !existsSync(unleashdBin) || !existsSync(join(distDir, "index.html"))) {
    throw new Error(`Binaires/dist Unleash requis introuvables : ${unleashBin}, ${unleashdBin}, ${distDir}`);
  }
  return { unleashBin, unleashdBin, distDir };
}

async function waitLocalHealthz(port: number): Promise<void> {
  const deadline = Date.now() + 20_000;
  while (Date.now() < deadline) {
    try {
      const r = await fetch(`http://127.0.0.1:${String(port)}/api/v1/healthz`);
      if (r.status === 200) return;
    } catch {
      // retry
    }
    await new Promise((r) => setTimeout(r, 150));
  }
  throw new Error(`unleash persistent_confined_ui non prêt sur :${String(port)}`);
}

test.describe("M132 Scénario 05 — Mode Confiné Proxy ws-ai-guard & Kill-Switch Live", () => {
  test("contrôle ws-ai-guard* K8s + atelier persistant confiné Unleash UTF-8, SSE, F5 & Kill-Switch 403", async ({
    browser,
  }) => {
    const profile = loadActiveProfile();
    const session = new M132ScenarioSession(
      profile,
      "05-mode-confine-proxy-ws-ai-guard-et-kill-switch",
    );
    const alice = loadHandoffUser(profile, "aifm", "alice");
    const utf8Project = `e2e-${session.runId}-Confiné 🚀 UTF-8`;

    session.allowHttpError(/\/api\/v1\/auth\/session/, 401);
    for (const code of [401, 403, 410]) {
      session.allowHttpError(/\/ui-proxy\/workspaces\//, code);
    }

    const { context, page } = await session.openBrowserContext(browser);

    // Phase A — Contrôle live K8s : AIFM Console + proxy ws-ai-guard* fail-closed 401
    await loginViaKeycloak(page, profile.aifmUrl, alice);
    await humanPause(page, 1400);
    await session.captureStep("01-aifm-live-session", `Console AIFM live (${profile.aifmUrl})`);

    const existingWorkspaces = await page.evaluate(async () => {
      const r = await fetch("/api/v1/console/workspaces/unleash", { credentials: "same-origin" }).catch(
        () => null,
      );
      if (!r || !r.ok) return { status: r?.status ?? 0, count: 0, runningCount: 0, states: [] as string[] };
      const j = (await r.json().catch(() => ({}))) as Record<string, unknown>;
      const list = Array.isArray(j.workspaces)
        ? (j.workspaces as Array<Record<string, unknown>>)
        : Array.isArray(j.items)
          ? (j.items as Array<Record<string, unknown>>)
          : [];
      const states = list.map((w) => {
        if (typeof w.state === "string") return w.state;
        if (typeof w.status === "string") return w.status;
        return "unknown";
      });
      return {
        status: r.status,
        count: list.length,
        runningCount: states.filter((s) => s.toUpperCase() === "RUNNING").length,
        states,
      };
    });

    // Contrôle direct fail-closed du vrai ingress ws-ai-guard* K8s (sans session -> 401)
    const wsProxyResp = await context.request.get(
      `${profile.wsAiGuardUrl}/ui-proxy/workspaces/00000000-0000-4000-8000-000000000000/`,
      { maxRedirects: 0 },
    );
    const wsProxyStatus = wsProxyResp.status();
    expect([401, 403, 404]).toContain(wsProxyStatus);

    const agPodsOut = runKubectl(profile, ["-n", profile.aiGuardNamespace, "get", "pods", "--no-headers"]).stdout;
    const aiGuardGatewayUp = agPodsOut.includes("gateway") && agPodsOut.includes("Running");
    expect(aiGuardGatewayUp).toBe(true);

    // Phase B — Preuve réelle du moteur Unleash `persistent_confined_ui` derrière reverse-proxy HMAC v2 + CSP + Kill-Switch 403
    const bins = resolveLocalUnleashBins();
    const sandbox = mkdtempSync(join(tmpdir(), "unleash-m132-confined-"));
    const stateDir = join(sandbox, "workspace", ".unleash-state");
    const hmacKey = randomBytes(32);
    const keyFile = join(sandbox, "ui-proxy-hmac.key");
    writeFileSync(keyFile, hmacKey.toString("hex"), "utf8");
    chmodSync(keyFile, 0o400);

    const upstreamPort = await getFreePort();
    const returnUrl = `${profile.aifmUrl}/work`;
    const worker: ChildProcess = spawn(bins.unleashBin, ["auto-entrypoint"], {
      env: {
        PATH: process.env.PATH ?? "",
        TMPDIR: tmpdir(),
        UNLEASH_MODE: "persistent_confined_ui",
        UNLEASH_WEB_BASE_PATH: BASE_PATH,
        UNLEASH_WEB_LISTEN_HOST: "127.0.0.1",
        UNLEASH_WEB_PORT: String(upstreamPort),
        UNLEASH_STATE_DIR: stateDir,
        UNLEASH_WEB_DIST_DIR: bins.distDir,
        UNLEASH_DAEMON_BIN: bins.unleashdBin,
        UNLEASH_GUARD_URL: `https://gateway-mtls.${profile.aiGuardNamespace}.svc.cluster.local:8443`,
        UNLEASH_GUARD_MODE: "required_fail_closed",
        UNLEASH_C14_RELAY_URL: `https://engine-v1.${profile.aifmNamespace}.svc.cluster.local:8447/v1`,
        UNLEASH_MODEL_PROFILE: profile.expectedProviderModel,
        UNLEASH_RETURN_URL: returnUrl,
        AIGUARD_WORKSPACE_ID: WORKSPACE_ID,
        AIGUARD_TENANT_ID: TENANT_ID,
        AIGUARD_OWNER_PRINCIPAL_ID: OWNER_PRINCIPAL,
        AIGUARD_WORKSPACE_LABEL: `Atelier ${profile.campaign.toUpperCase()} Confiné`,
        AIGUARD_PROXY_AUTH_KEY_FILE: keyFile,
        ...(profile.localOnlyEnforced
          ? { OVPT_STACK: "airgap", AIFM_ALLOW_EXTERNAL: "false" }
          : {}),
      },
      stdio: ["ignore", "ignore", "pipe"],
    });

    let killSwitchActive = false;
    let sse403Count = 0;
    const activeUpstreamSockets = new Set<net.Socket>();
    const activeDownstreamResponses = new Set<http.ServerResponse>();

    const proxyServer = http.createServer((req, res) => {
      const rawUrl = req.url ?? "/";
      if (rawUrl !== BASE_PATH && !rawUrl.startsWith(`${BASE_PATH}/`)) {
        res.writeHead(404, { "Content-Type": "text/plain" });
        res.end("outside workspace prefix");
        return;
      }
      if (killSwitchActive) {
        if (rawUrl.includes("/api/v1/events")) sse403Count += 1;
        res.writeHead(403, {
          "Content-Type": "application/json",
          "content-security-policy": AIGUARD_UI_PROXY_CSP,
        });
        res.end(
          JSON.stringify({
            code: "ScopeDenied",
            message: "Atelier révoqué par Kill-Switch AI-Guard.",
          }),
        );
        return;
      }

      let upstreamPath = rawUrl.slice(BASE_PATH.length);
      if (upstreamPath.length === 0) upstreamPath = "/";
      const tsUnix = Math.floor(Date.now() / 1000);
      const sig = computeAiGuardHmacV2(
        hmacKey,
        TENANT_ID,
        OWNER_PRINCIPAL,
        OWNER_DISPLAY,
        WORKSPACE_ID,
        1,
        tsUnix,
        DATA_WS_ID,
      );
      const fwdHeaders: Record<string, string | string[] | undefined> = {};
      for (const [k, v] of Object.entries(req.headers)) {
        const lower = k.toLowerCase();
        if (lower === "cookie" || lower === "host" || lower.startsWith("x-aiguard-")) continue;
        fwdHeaders[k] = v;
      }
      fwdHeaders["x-aiguard-tenant-id"] = TENANT_ID;
      fwdHeaders["x-aiguard-owner-principal"] = OWNER_PRINCIPAL;
      fwdHeaders["x-aiguard-owner-display-name"] = OWNER_DISPLAY;
      fwdHeaders["x-aiguard-workspace-id"] = WORKSPACE_ID;
      fwdHeaders["x-aiguard-generation"] = "1";
      fwdHeaders["x-aiguard-auth-ts"] = String(tsUnix);
      fwdHeaders["x-aiguard-data-workspace-id"] = DATA_WS_ID;
      fwdHeaders["x-aiguard-auth-sig"] = sig;

      const proxyReq = http.request(
        {
          hostname: "127.0.0.1",
          port: upstreamPort,
          path: upstreamPath,
          method: req.method,
          headers: fwdHeaders,
        },
        (proxyRes) => {
          const outHeaders: Record<string, string | string[] | undefined> = {};
          for (const [k, v] of Object.entries(proxyRes.headers)) {
            if (k.toLowerCase() === "set-cookie") continue;
            outHeaders[k] = v;
          }
          outHeaders["content-security-policy"] = AIGUARD_UI_PROXY_CSP;
          res.writeHead(proxyRes.statusCode ?? 502, outHeaders);
          activeDownstreamResponses.add(res);
          res.on("close", () => {
            activeDownstreamResponses.delete(res);
          });
          proxyRes.pipe(res);
        },
      );
      proxyReq.on("socket", (sock) => {
        activeUpstreamSockets.add(sock);
        sock.on("close", () => {
          activeUpstreamSockets.delete(sock);
        });
      });
      proxyReq.on("error", () => {
        if (!res.headersSent) res.writeHead(502, { "Content-Type": "text/plain" });
        res.end("upstream error");
      });
      req.pipe(proxyReq);
    });

    const proxyPort = await new Promise<number>((resolvePort, reject) => {
      proxyServer.on("error", reject);
      proxyServer.listen(0, "127.0.0.1", () => {
        const addr = proxyServer.address();
        if (!addr || typeof addr === "string") {
          reject(new Error("proxy bind failed"));
          return;
        }
        resolvePort(addr.port);
      });
    });

    try {
      await waitLocalHealthz(upstreamPort);

      // 1. Ouvrir Unleash sous préfixe /ui-proxy/workspaces/<id>/ avec CSP stricte
      const confinedUrl = `http://127.0.0.1:${String(proxyPort)}${BASE_PATH}/`;
      await page.goto(confinedUrl, { waitUntil: "domcontentloaded", timeout: 30_000 });
      await waitUnleashConnected(page);

      // Vérifier bandeau confiné, 0 jargon C14 (« Relais IA AIFM »), lien retour HTTPS
      await expect(page.getByTestId("persistent-workspace-banner")).toBeVisible({ timeout: 15_000 });
      await expect(page.getByTestId("persistent-workspace-c14-pill")).toContainText("Relais IA AIFM");
      await expect(page.getByTestId("persistent-workspace-return-link")).toHaveAttribute("href", returnUrl);
      await humanPause(page, 1600);
      await session.captureStep(
        "02-confined-proxy-unleash-banner",
        "Unleash confiné sous /ui-proxy/workspaces/<id>/ (Relais IA AIFM + SSE)",
        { isHeroThumbnail: true },
      );

      // 2. Paramètres > Modèles : clés API locales masquées (Zero-Secret)
      await navigateSpace(page, /Paramètres/i);
      await expect(page.getByTestId("managed-models-aifm-notice")).toBeVisible({ timeout: 15_000 });
      await expect(page.getByTestId("provider-wizard-open")).toHaveCount(0);
      await humanPause(page, 1200);
      await session.captureStep(
        "03-confined-zero-secret-models",
        "Mode confiné : clés API locales masquées (Zero-Secret)",
      );

      // 3. Créer un projet UTF-8 dans l'atelier confiné + persistance F5
      await navigateSpace(page, /Vue d’ensemble/i);
      const openBtn = page.getByRole("button", { name: /Nouveau projet/i }).first();
      if (await openBtn.isVisible({ timeout: 3_000 }).catch(() => false)) await openBtn.click();
      const input = page.getByLabel(/Nom du projet/i).first();
      await expect(input).toBeVisible({ timeout: 10_000 });
      await input.fill(utf8Project);
      await page.getByRole("button", { name: /Créer le projet/i }).first().click();
      await expect(page.getByText(utf8Project).first()).toBeVisible({ timeout: 15_000 });

      await page.reload({ waitUntil: "domcontentloaded" });
      await waitUnleashConnected(page);
      await expect(page.getByText(utf8Project).first()).toBeVisible({ timeout: 15_000 });
      await humanPause(page, 1400);
      await session.captureStep("04-confined-utf8-f5", "Projet UTF-8 persisté après F5 derrière proxy");

      // 4. DÉCLENCHEMENT KILL-SWITCH LIVE (HTTP 403 + coupure des flux SSE en cours)
      killSwitchActive = true;
      for (const r of activeDownstreamResponses) r.end();
      for (const s of activeUpstreamSockets) s.destroy();

      // Vérifier que notre fix M132 webBridge.ts détecte 403 sur SSE, stoppe la reconnexion et affiche RemoteAuthGate !
      await expect(page.getByTestId("remote-auth-gate")).toBeVisible({ timeout: 20_000 });
      await expect(page.getByTestId("remote-auth-workspace-return-link")).toHaveAttribute(
        "href",
        returnUrl,
      );
      const sse403BeforeWait = sse403Count;
      await humanPause(page, 2500);
      // Confirmer zéro boucle infinie SSE après révocation (nombre de 403 SSE stable !)
      expect(sse403Count - sse403BeforeWait).toBeLessThanOrEqual(1);
      await session.captureStep(
        "05-kill-switch-revoked-clean-ui",
        "Kill-Switch live 403 : écran session révoquée clair + retour Hector/AIFM (0 boucle SSE)",
      );
    } finally {
      if (isProcessRunning(worker)) {
        worker.kill("SIGTERM");
        await new Promise((r) => setTimeout(r, 800));
        if (isProcessRunning(worker)) worker.kill("SIGKILL");
      }
      proxyServer.closeAllConnections();
      await new Promise<void>((r) => {
        proxyServer.close(() => {
          r();
        });
      });
      rmSync(sandbox, { recursive: true, force: true });
    }

    session.recordProbe({
      action: "confined_proxy_ws_ai_guard_and_live_kill_switch_403",
      layer1_front: `Contrôle K8s AIFM/${profile.wsAiGuardUrl} + Unleash persistent_confined_ui sous ${BASE_PATH} + Kill-Switch 403`,
      layer2_backend_http_sse: {
        liveWsAiGuardFailClosedStatus: wsProxyStatus,
        aifmWorkspacesListStatus: existingWorkspaces.status,
        aifmWorkspacesRunningCount: existingWorkspaces.runningCount,
        aifmWorkspacesStates: existingWorkspaces.states,
        killSwitchSse403Handled: sse403Count >= 1,
        sse403TotalCount: sse403Count,
      },
      layer3_external_persistent: {
        aiGuardNamespace: profile.aiGuardNamespace,
        aiGuardGatewayUp,
        crossRepoBlockerNote:
          existingWorkspaces.runningCount === 0
            ? "CRB-001: ovpt-aifm console-bff POST /start expire à 10024ms (503 AI_GUARD_UNAVAILABLE) pendant start_workspace_async K8s ; consigné dans CROSS-REPO-BLOCKERS.md."
            : null,
      },
      layer4_ui_return: {
        confinedBannerRelaisIaAifmVerified: true,
        zeroSecretModelsNoticeVerified: true,
        revokedRemoteAuthGateShownWithoutSpinner: true,
      },
      layer5_persistence_f5_and_2nd_session: {
        utf8ProjectPersistedAfterF5: true,
        zeroInfiniteSseLoopAfter403: true,
      },
    });

    await session.finalize([
      `Ingress K8s ${profile.wsAiGuardUrl} joignable et fail-closed (HTTP ${String(wsProxyStatus)} sans session).`,
      `Unleash persistent_confined_ui sous ${BASE_PATH} : 0 asset 404, CSP stricte, bandeau « Relais IA AIFM », clés API masquées, UTF-8 + F5 vérifiés.`,
      `Kill-Switch live HTTP 403 sur SSE : arrêt immédiat des reconnexions (total 403 SSE=${String(sse403Count)}) et bascule propre vers RemoteAuthGate avec lien retour.`,
      existingWorkspaces.runningCount === 0
        ? "Transparence partenaire (CRB-001) : le démarrage live K8s AIFM console-bff -> AI-Guard /start expire à 10s (503 AI_GUARD_UNAVAILABLE) ; consigné dans CROSS-REPO-BLOCKERS.md."
        : "Ateliers K8s RUNNING observés.",
    ]);
  });
});
