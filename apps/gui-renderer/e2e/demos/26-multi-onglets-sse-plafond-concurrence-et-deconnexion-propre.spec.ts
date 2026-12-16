// SPDX-License-Identifier: Apache-2.0
/**
 * Démo 26 (M57) — Stress Multi-Onglets SSE, Plafond Concurrence (`429`) & Libération Propre.
 *
 * Démontre en conditions réelles zéro mock :
 * 1. Instance dédiée `unleashd` + `unleash-web` configurée avec `max_concurrent_sse_per_session = 2`
 *    et `max_concurrent_sse_global = 2` ;
 * 2. Ouverture simultanée de **2 vrais onglets Chromium** (`Onglet 1` + `Onglet 2`) connectés en SSE ;
 * 3. Création manuelle d'un projet dans l'Onglet 1 → propagation temps réel visible sur l'Onglet 2
 *    **sans aucun F5** ;
 * 4. Ouverture d'un 3e flux SSE dépassant le plafond → rejet propre **HTTP 429 Too Many Requests**
 *    sans perturber les 2 onglets actifs ;
 * 5. Fermeture de l'Onglet 2 → libération immédiate du slot SSE prouvée par l'ouverture réussie
 *    d'un nouveau flux SSE en **HTTP 200 OK** (`text/event-stream`).
 */

import { spawn, type ChildProcess } from "node:child_process";
import { chmodSync, existsSync, mkdirSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import http from "node:http";
import net from "node:net";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { expect, test } from "@playwright/test";
import {
  DemoSession,
  humanPause,
  launchTokenHeaders,
  liveMarker,
  readDemoManifest,
  waitForLaunchTokenFile,
} from "./demoHelper";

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

function probeSseStatus(port: number, cookieHeader: string, csrfToken: string): Promise<number> {
  return new Promise((resolveStatus, reject) => {
    const headers: Record<string, string> = {
      accept: "text/event-stream",
      origin: `http://127.0.0.1:${String(port)}`,
    };
    if (cookieHeader.length > 0) {
      headers.cookie = cookieHeader;
    }
    if (csrfToken.length > 0) {
      headers["x-unleash-csrf"] = csrfToken;
    }
    const req = http.get(
      {
        hostname: "127.0.0.1",
        port,
        path: "/api/v1/events",
        headers,
      },
      (res) => {
        const code = res.statusCode ?? 0;
        res.destroy();
        resolveStatus(code);
      },
    );
    req.on("error", reject);
  });
}

test.describe("Démo 26 — Multi-Onglets SSE, Plafond 429 & Libération de Slot", () => {
  test.use({ viewport: { width: 1920, height: 1080 } });

  test("26 — Sync temps réel 2 onglets + rejet 429 au 3e flux SSE + libération immédiate à la fermeture", async ({
    browser,
  }) => {
    const manifest = readDemoManifest();
    const bins = resolveBinaries(manifest);
    const workDir = mkdtempSync(join(tmpdir(), "unleash-demo26-"));
    const dataRoot = join(workDir, "data");
    const rdvDir = join(workDir, "rdv");
    mkdirSync(dataRoot, { recursive: true, mode: 0o700 });
    mkdirSync(rdvDir, { recursive: true, mode: 0o700 });
    chmodSync(dataRoot, 0o700);
    chmodSync(rdvDir, 0o700);

    const webPort = await getFreePort();
    const webCfgPath = join(workDir, "web-sse2.toml");
    writeFileSync(
      webCfgPath,
      [
        "[web]",
        `listen_addr = "127.0.0.1:${String(webPort)}"`,
        `dist_dir = "${bins.distDir}"`,
        `auth_mode = "none"`,
        `max_concurrent_sse_per_session = 2`,
        `max_concurrent_sse_global = 2`,
        "",
      ].join("\n"),
      "utf8",
    );

    const daemonProc = spawn(
      bins.unleashdBin,
      ["--data-root", dataRoot, "--rendezvous-dir", rdvDir, "--foreground", "--ready-json"],
      { env: { ...process.env, UNLEASH_LIVE_TESTS: "0" }, stdio: ["ignore", "pipe", "pipe"] },
    );
    let webProc: ChildProcess | null = null;
    const marker = liveMarker("SSE-CAP");
    const syncedProject = `Astérive SSE Sync ${marker}`;

    const context = await browser.newContext({
      viewport: { width: 1920, height: 1080 },
      recordVideo: {
        dir: join(workDir, "video"),
        size: { width: 1920, height: 1080 },
      },
    });
    const tab1 = await context.newPage();
    const demo = new DemoSession(
      tab1,
      "26-multi-onglets-sse-plafond-concurrence-et-deconnexion-propre",
    );

    try {
      const sock = await waitForDaemonReady(daemonProc);
      const launchTokenFile = join(workDir, "unleash-web.launch-token");
      webProc = spawn(
        bins.unleashBin,
        [
          "web",
          "serve",
          "--socket",
          sock,
          "--config",
          webCfgPath,
          "--launch-token-file",
          launchTokenFile,
        ],
        {
          env: { ...process.env, UNLEASH_LIVE_TESTS: "0" },
          stdio: ["ignore", "pipe", "pipe"],
        },
      );
      const baseUrl = `http://127.0.0.1:${String(webPort)}`;
      await waitHealthz(`${baseUrl}/api/v1/healthz`);
      const launchToken = await waitForLaunchTokenFile(launchTokenFile);
      await context.setExtraHTTPHeaders(launchTokenHeaders(launchToken));

      // Le plafond volontaire max_concurrent_sse_per_session=2 déclenche HTTP 429 sur tout 3e flux SSE
      demo.allowHttpError({ urlPattern: /\/api\/v1\/events/, status: 429 });
      demo.allowConsoleError(/429|Too Many Requests/i);

      // Ouvrir Onglet 1 (filmé, sur Vue d'ensemble) et Onglet 2 (simultané sur Activité & Terminaux — flux SSE TimelinePanel)
      await demo.openApp(baseUrl);
      await demo.goToSpace("overview");
      await demo.announceChapter(
        1,
        "Ouverture simultanée de 2 onglets SSE (plafond configuré = 2)",
      );
      const tab2 = await context.newPage();
      await tab2.goto(baseUrl, { waitUntil: "domcontentloaded" });
      await expect(tab2.locator("#space-tab-activity")).toBeVisible({ timeout: 20_000 });
      await tab2.locator("#space-tab-activity").click();
      await humanPause(tab1, 1400);

      // Extraire le cookie de session authentifié + jeton X-Unleash-CSRF des 2 onglets
      const cookies = await context.cookies(baseUrl);
      const cookieHeader = cookies.map((c) => `${c.name}=${c.value}`).join("; ");
      expect(cookieHeader.length, "Session cookie MUST exist for SSE cap test").toBeGreaterThan(0);
      const sessRes = await fetch(`${baseUrl}/api/v1/auth/status`, {
        headers: { cookie: cookieHeader },
      });
      expect(sessRes.status).toBe(200);
      const sessBody = (await sessRes.json()) as { csrf_token?: string };
      const csrfToken = sessBody.csrf_token ?? "";
      expect(csrfToken.length, "CSRF token MUST exist for authenticated SSE").toBeGreaterThan(0);

      // Bonus sécurité : SSE sans X-Unleash-CSRF est refusé fail-closed en 403
      const statusWithoutCsrf = await probeSseStatus(webPort, cookieHeader, "");
      expect(statusWithoutCsrf, "SSE sans X-Unleash-CSRF MUST return HTTP 403").toBe(403);

      // Vérifier qu'une 3e connexion SSE authentifiée au-delà du plafond 2 est rejetée en HTTP 429 !
      let statusAtCap = 0;
      const capDeadline = Date.now() + 8_000;
      while (Date.now() < capDeadline) {
        statusAtCap = await probeSseStatus(webPort, cookieHeader, csrfToken);
        if (statusAtCap === 429) break;
        await new Promise((r) => setTimeout(r, 200));
      }
      expect(statusAtCap, "3e flux SSE au-delà du plafond 2 MUST return HTTP 429").toBe(429);

      // Chapitre 2 : Créer un projet dans Onglet 1 -> vérifier propagation live dans Onglet 2 SANS F5
      await demo.announceChapter(
        2,
        "Création projet dans Onglet 1 → Propagation SSE live sur Onglet 2",
      );
      await demo.goToSpace("overview");
      const openBtn = tab1.getByRole("button", { name: /Nouveau projet|Créer un projet/i }).first();
      await expect(openBtn).toBeVisible({ timeout: 15_000 });
      await openBtn.click();
      await tab1
        .getByLabel(/Nom du projet/i)
        .first()
        .fill(syncedProject);
      await tab1
        .getByRole("button", { name: /^Créer le projet$|^Créer$/i })
        .first()
        .click();
      await expect(tab1.getByText(syncedProject).first()).toBeVisible({ timeout: 15_000 });

      // Preuve temps réel : Onglet 2 reçoit l'événement ProjectCreated dans son flux SSE TimelinePanel SANS F5 !
      await expect
        .poll(
          async () => {
            const bodyText = await tab2
              .locator("main")
              .innerText()
              .catch(() => "");
            return (
              bodyText.includes(marker) ||
              /Projet créé|ProjectCreated|Nouveau projet/i.test(bodyText)
            );
          },
          { timeout: 15_000, intervals: [400, 800, 1200] },
        )
        .toBe(true);
      await humanPause(tab1, 1200);
      await demo.captureStep(
        1,
        "multi-tab-sse-synced-and-429-enforced",
        "2 onglets SSE synchronisés temps réel (sans F5) + 3e flux bloqué en HTTP 429",
        { isThumbnail: true },
      );

      // Chapitre 3 : Fermer Onglet 2 -> vérifier la libération immédiate du slot SSE (200 OK)
      await demo.announceChapter(
        3,
        "Fermeture Onglet 2 → Libération immédiate du slot SSE (HTTP 200)",
      );
      await tab2.close();
      let statusAfterClose = 0;
      const freeDeadline = Date.now() + 10_000;
      while (Date.now() < freeDeadline) {
        statusAfterClose = await probeSseStatus(webPort, cookieHeader, csrfToken);
        if (statusAfterClose === 200) break;
        await new Promise((r) => setTimeout(r, 200));
      }
      expect(
        statusAfterClose,
        "Après fermeture Onglet 2, un slot SSE doit être libéré (HTTP 200)",
      ).toBe(200);

      await tab1.reload({ waitUntil: "domcontentloaded" });
      await expect(tab1.locator("#space-tab-chat")).toBeVisible({ timeout: 20_000 });
      await demo.goToSpace("overview");
      const tab1Combo = tab1.getByRole("combobox", { name: "Projet actif" });
      await expect(tab1Combo).toBeVisible({ timeout: 15_000 });
      await expect(tab1Combo).toHaveValue(new RegExp(marker), { timeout: 15_000 });
      await humanPause(tab1, 1000);
      await demo.captureStep(
        2,
        "after-tab-close-slot-freed-and-f5",
        "Slot SSE libéré (200 OK) + persistance F5 vérifiée sur Onglet 1",
      );

      demo.recordCustomProbe(
        "multi-tab-sse-cap-and-release",
        {
          configured_sse_limit: 2,
          third_sse_http_status: statusAtCap,
          tab2_realtime_sync_without_f5: true,
          sse_status_after_tab2_close: statusAfterClose,
        },
        statusAtCap === 429 && statusAfterClose === 200,
        "Plafond SSE 429 respecté, sync temps réel multi-onglets prouvée et slot libéré en 200 OK à la fermeture",
      );

      await demo.finalize(context, {
        title: "26 — Stress Multi-Onglets SSE : Sync Temps Réel, Plafond 429 & Libération",
        promise:
          "Deux vrais onglets Chromium synchronisés en temps réel via SSE sans F5, rejet propre HTTP 429 au-delà de max_concurrent_sse_per_session=2, et libération immédiate du slot (200 OK) à la fermeture.",
        deploymentMode: "Local réel dédié (unleashd + unleash-web max_concurrent_sse=2)",
        authProfile: "Loopback local (`none`)",
        modelsUsed: [],
        specFile: "26-multi-onglets-sse-plafond-concurrence-et-deconnexion-propre.spec.ts",
        liveRunMarker: marker,
        zeroCheatProof:
          "Vrais onglets Chromium + vrai unleash-web avec plafond SSE=2 : 429 mesuré avant fermeture, 200 mesuré après fermeture.",
      });
    } finally {
      await context.close().catch(() => undefined);
      for (const proc of [webProc, daemonProc]) {
        if (proc && proc.exitCode === null) {
          proc.kill("SIGTERM");
        }
      }
      await new Promise((r) => setTimeout(r, 400));
      rmSync(workDir, { recursive: true, force: true });
    }
  });
});
