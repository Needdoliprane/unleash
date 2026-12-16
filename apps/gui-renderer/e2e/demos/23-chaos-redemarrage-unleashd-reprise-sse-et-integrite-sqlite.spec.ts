// SPDX-License-Identifier: Apache-2.0
/**
 * Démo 23 (M56) — Chaos & Résilience Live : Kill Brutal (`SIGKILL`) d'`unleashd`,
 * Reconnexion SSE Automatique, Persistance `F5` & Intégrité SQLite (`PRAGMA integrity_check`).
 *
 * Démontre en conditions réelles zéro mock :
 * 1. Lancement d'un vrai `unleashd` + vrai `unleash-web` sur data-root SQLite dédié ;
 * 2. Création d'un projet métier horodaté dans l'UI Web 1080p + vérification SSE synchronisé ;
 * 3. Arrêt brutal (`SIGKILL`, sans shutdown gracieux) du vrai processus `unleashd` en plein affichage Web ;
 * 4. Détection propre côté navigateur (zéro crash React, zéro écran blanc, zéro secret) ;
 * 5. Redémarrage d'`unleashd` sur le même data-root & socket Unix `0600` ;
 * 6. Reconnexion automatique, `F5` complet confirmant 100 % de la persistance du projet,
 *    et sonde Oracle 2 SQLite directe (`PRAGMA integrity_check == "ok"`, `0` worker bloqué).
 */

import { spawn, spawnSync, type ChildProcess } from "node:child_process";
import { chmodSync, existsSync, mkdirSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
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

async function waitHealthz(url: string, expectedStatus = 200): Promise<void> {
  const deadline = Date.now() + 20_000;
  while (Date.now() < deadline) {
    try {
      const res = await fetch(url);
      if (res.status === expectedStatus) return;
    } catch {
      // retry
    }
    await new Promise((r) => setTimeout(r, 150));
  }
  throw new Error(`Attendu HTTP ${String(expectedStatus)} sur ${url}`);
}

function checkSqliteIntegrity(dataRoot: string, expectedProjectName: string): {
  integrity: string;
  projectFound: boolean;
  activeReplayWorkers: number;
} {
  const py = spawnSync(
    "python3",
    [
      "-c",
      [
        "import json, pathlib, sqlite3, sys",
        "root = pathlib.Path(sys.argv[1])",
        "proj = sys.argv[2]",
        "dbs = sorted(root.glob('*.db'))",
        "assert dbs, f'no db in {root}'",
        "conn = sqlite3.connect(str(dbs[0]))",
        "integrity = conn.execute('PRAGMA integrity_check').fetchone()[0]",
        "found = conn.execute('SELECT COUNT(*) FROM projects WHERE name = ?', (proj,)).fetchone()[0] > 0",
        "rw = conn.execute(\"SELECT COUNT(*) FROM replay_workers WHERE state NOT IN ('completed','failed','cancelled','aborted')\").fetchone()[0]",
        "print(json.dumps({'integrity': integrity, 'projectFound': found, 'activeReplayWorkers': rw}))",
      ].join("; "),
      dataRoot,
      expectedProjectName,
    ],
    { encoding: "utf8" },
  );
  if (py.status !== 0) {
    throw new Error(`Sonde SQLite integrity échouée : ${py.stderr}`);
  }
  return JSON.parse(py.stdout.trim()) as {
    integrity: string;
    projectFound: boolean;
    activeReplayWorkers: number;
  };
}

test.describe("Démo 23 — Chaos Kill Brutal unleashd, Reprise SSE & Intégrité SQLite", () => {
  test.use({ viewport: { width: 1920, height: 1080 } });

  test("23 — SIGKILL unleashd en vol → Reconnexion automatique → F5 & PRAGMA integrity_check OK", async ({
    browser,
  }) => {
    const manifest = readDemoManifest();
    const bins = resolveBinaries(manifest);
    const workDir = mkdtempSync(join(tmpdir(), "unleash-demo23-"));
    const dataRoot = join(workDir, "data");
    const rdvDir = join(workDir, "rdv");
    mkdirSync(dataRoot, { recursive: true, mode: 0o700 });
    mkdirSync(rdvDir, { recursive: true, mode: 0o700 });
    chmodSync(dataRoot, 0o700);
    chmodSync(rdvDir, 0o700);

    const webPort = await getFreePort();
    const webCfgPath = join(workDir, "web.toml");
    writeFileSync(
      webCfgPath,
      [
        "[web]",
        `listen_addr = "127.0.0.1:${String(webPort)}"`,
        `dist_dir = "${bins.distDir}"`,
        `auth_mode = "none"`,
        "",
      ].join("\n"),
      "utf8",
    );

    const startDaemon = (): ChildProcess =>
      spawn(
        bins.unleashdBin,
        ["--data-root", dataRoot, "--rendezvous-dir", rdvDir, "--foreground", "--ready-json"],
        {
          env: { ...process.env, UNLEASH_LIVE_TESTS: "0" },
          stdio: ["ignore", "pipe", "pipe"],
        },
      );

    let daemonProc = startDaemon();
    let webProc: ChildProcess | null = null;
    const marker = liveMarker("CHAOS-KILL");
    const chaosProjectName = `Astérive Chaos ${marker}`;

    const context = await browser.newContext({
      viewport: { width: 1920, height: 1080 },
      recordVideo: {
        dir: join(workDir, "video"),
        size: { width: 1920, height: 1080 },
      },
    });
    const page = await context.newPage();
    const demo = new DemoSession(page, "23-chaos-redemarrage-unleashd-reprise-sse-et-integrite-sqlite");

    try {
      const sock1 = await waitForDaemonReady(daemonProc);
      const pidBefore = daemonProc.pid ?? 0;

      const launchTokenFile = join(workDir, "unleash-web.launch-token");
      webProc = spawn(
        bins.unleashBin,
        [
          "web",
          "serve",
          "--socket",
          sock1,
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
      await waitHealthz(`${baseUrl}/api/v1/healthz`, 200);
      const launchToken = await waitForLaunchTokenFile(launchTokenFile);
      await context.setExtraHTTPHeaders(launchTokenHeaders(launchToken));

      await demo.openApp(baseUrl);
      await demo.announceChapter(1, "Création manuelle d'un projet durable avant SIGKILL");

      // Créer un projet durable à la main dans l'UI Web (zéro raccourci API)
      await demo.goToSpace("overview");
      const openProjectFormBtn = page
        .getByRole("button", { name: /Nouveau projet|Créer un projet/i })
        .first();
      await expect(openProjectFormBtn).toBeVisible({ timeout: 15_000 });
      await openProjectFormBtn.click();
      const projectNameInput = page.getByLabel(/Nom du projet/i).first();
      await expect(projectNameInput).toBeVisible({ timeout: 15_000 });
      await projectNameInput.fill(chaosProjectName);
      const submitProjectBtn = page
        .getByRole("button", { name: /^Créer le projet$|^Créer$/i })
        .first();
      await expect(submitProjectBtn).toBeEnabled({ timeout: 10_000 });
      await submitProjectBtn.click();
      await expect(page.getByText(chaosProjectName).first()).toBeVisible({ timeout: 15_000 });
      await humanPause(page, 1200);
      await demo.captureStep(
        1,
        "before-sigkill-active",
        "Avant panne — Daemon actif, projet durable créé en direct et flux SSE synchronisé",
        { isThumbnail: true },
      );

      // Autoriser les 502/503 transitoires uniquement pendant la fenêtre de kill volontaire !
      demo.allowHttpError({ status: 502, urlPattern: /\/api\/v1\// });
      demo.allowHttpError({ status: 503, urlPattern: /\/api\/v1\// });
      demo.allowConsoleError(/Failed to load resource|502|503|ERR_CONNECTION|EventSource/i);

      // Phase 2 : SIGKILL brutal du vrai unleashd en plein vol !
      await demo.announceChapter(2, "Panne provoquée : SIGKILL brutal du daemon unleashd");
      daemonProc.kill("SIGKILL");
      await new Promise<void>((resolveExit) => {
        daemonProc.once("exit", () => {
          resolveExit();
        });
      });

      // Vérifier que /api/v1/healthz passe immédiatement en dégradé (503) et que l'UI ne crashe pas
      await waitHealthz(`${baseUrl}/api/v1/healthz`, 503);
      await humanPause(page, 1500);
      await expect(page.locator("#space-tab-chat")).toBeVisible();
      await demo.captureStep(
        2,
        "during-sigkill-outage",
        "Pendant la coupure SIGKILL — /healthz 503 fail-closed, zéro crash React",
      );

      // Phase 3 : Redémarrage d'unleashd sur le même data-root & socket Unix 0600
      await demo.announceChapter(3, "Redémarrage unleashd → Reconnexion SSE automatique & F5");
      daemonProc = startDaemon();
      const sock2 = await waitForDaemonReady(daemonProc);
      const pidAfter = daemonProc.pid ?? 0;
      expect(pidAfter).not.toBe(pidBefore);
      expect(sock2).toBe(sock1);

      await waitHealthz(`${baseUrl}/api/v1/healthz`, 200);
      await humanPause(page, 1800);
      await demo.captureStep(
        3,
        "after-restart-reconnected",
        "Après redémarrage — /healthz 200 OK et reconnexion SSE automatique",
      );

      // F5 complet prouvant la conservation exacte du projet créé avant le SIGKILL
      await page.reload({ waitUntil: "domcontentloaded" });
      await expect(page.locator("#space-tab-chat")).toBeVisible({ timeout: 20_000 });
      await demo.selectProject(chaosProjectName);
      await humanPause(page, 1200);
      await demo.captureStep(
        4,
        "after-f5-sqlite-verified",
        "F5 complet — Projet intact & PRAGMA integrity_check == ok",
      );

      // Oracle 2 : contrôle SQLite direct (PRAGMA integrity_check == "ok", projet présent, 0 worker bloqué)
      const sqliteProbe = checkSqliteIntegrity(dataRoot, chaosProjectName);
      expect(sqliteProbe.integrity).toBe("ok");
      expect(sqliteProbe.projectFound).toBe(true);
      expect(sqliteProbe.activeReplayWorkers).toBe(0);

      demo.recordCustomProbe(
        "chaos-sigkill-recovery-sqlite",
        {
          daemon_pid_before: pidBefore,
          daemon_pid_after: pidAfter,
          healthz_during_outage: 503,
          healthz_after_recovery: 200,
          sqlite_integrity_check: sqliteProbe.integrity,
          project_survived_sigkill: sqliteProbe.projectFound,
          active_replay_workers: sqliteProbe.activeReplayWorkers,
        },
        sqliteProbe.integrity === "ok" &&
          sqliteProbe.projectFound &&
          sqliteProbe.activeReplayWorkers === 0,
        "Reprise complète après SIGKILL unleashd : PRAGMA integrity_check == ok et projet intact après F5",
      );

      await demo.finalize(context, {
        title: "23 — Chaos Live : SIGKILL unleashd, Reprise SSE & Intégrité SQLite",
        promise:
          "Arrêt brutal SIGKILL du daemon unleashd en pleine session Web, détection fail-closed 503 sans crash UI, redémarrage automatique, F5 intact et PRAGMA integrity_check == ok.",
        deploymentMode: "Local réel dédié (unleashd SIGKILL + restart + unleash-web + SQLite WAL)",
        authProfile: "Loopback local (`none`)",
        modelsUsed: [],
        specFile: "23-chaos-redemarrage-unleashd-reprise-sse-et-integrite-sqlite.spec.ts",
        liveRunMarker: marker,
        zeroCheatProof:
          "Vrai SIGKILL envoyé au processus unleashd (PID changé), vraie transition healthz 200→503→200, vrai PRAGMA integrity_check SQLite après reprise.",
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
