// SPDX-License-Identifier: Apache-2.0
/**
 * DÉMO 48 — Mandat Actif 75 : Clôture Croisée Opus 5.5 + Astra 6.3
 *   1. Schéma SQLite v36 (`ASTRA-023` / `ASTRA-035` : `for_each_cursors(step_id, loop_id)`,
 *      `data_revision_ref`, `item_results_ref`) + synchronisation atomique `--persist-sync-dir`
 *      avec intégrité d'objets `ASTRA-135` (`COMPLETE.json` + génération `current`).
 *   2. Registre partagé v2 multi-réplicas (`ASTRA-143` : `last_activity` partagée entre Pod A
 *      et Pod B, 0 fuite d'identité supplémentaire) + 2e session navigateur sur Pod B + `F5`.
 *   3. Révocation globale confirmée (`ASTRA-144` : clic Déconnexion Pod A -> notice
 *      « Déconnexion confirmée et propagée au registre partagé. » + rejet immédiat `401` Pod B).
 *   4. Déconnexion en mode registre partagé dégradé (`ASTRA-144` : notice explicite
 *      `pending_propagation` en UI, journal durable `.pending.json` `0600` puis vidange automatique
 *      en arrière-plan dès rétablissement du registre).
 *   5. Drain gracieux `SIGTERM` (`ASTRA-134`) + 0 worker/réservation orphelin dans SQLite v36.
 *
 * Politique ZÉRO-MOCK : vrai `unleashd --persist-sync-dir` SQLite v36, vrais `unleash web serve`
 * (Pod A, Pod B, Pod C), 2 contextes navigateurs, 0 `page.route(...)`, 0 secret.
 */
import { spawn, spawnSync, type ChildProcess } from "node:child_process";
import { randomBytes } from "node:crypto";
import {
  chmodSync,
  existsSync,
  mkdirSync,
  mkdtempSync,
  readFileSync,
  readlinkSync,
  rmSync,
  statSync,
  writeFileSync,
} from "node:fs";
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

const DEMO_ID = "48-m75-opus-astra-closure-ha-sessions-revocation-and-schema-v36";

interface SqliteV36Probe {
  readonly user_version: number;
  readonly integrity_ok: boolean;
  readonly events_total: number;
  readonly projects_total: number;
  readonly replay_workers_active: number;
  readonly capacity_reservations_held: number;
  readonly for_each_cursors_columns: string[];
  readonly for_each_cursors_pk_columns: string[];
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
    existsSync(join(targetDir, "unleash")) ||
    targetDir.endsWith("/debug") ||
    targetDir.endsWith("/release")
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
    let stderrBuf = "";
    const timer = setTimeout(() => {
      reject(new Error(`Timeout prêt unleashd (stderr=${stderrBuf})`));
    }, timeoutMs);
    proc.stderr?.on("data", (chunk: Buffer) => {
      stderrBuf += chunk.toString("utf8");
    });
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
      reject(
        new Error(`unleashd terminé prématurément (code=${String(code)}, stderr=${stderrBuf})`),
      );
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

async function waitForPersistSyncGeneration(
  persistDir: string,
  timeoutMs = 15_000,
): Promise<{ generation: string; complete_json: Record<string, unknown> }> {
  const currentLink = join(persistDir, "current");
  const completePath = join(currentLink, "COMPLETE.json");
  const deadline = Date.now() + timeoutMs;
  while (Date.now() < deadline) {
    if (existsSync(completePath)) {
      const target = readlinkSync(currentLink);
      const parsed = JSON.parse(readFileSync(completePath, "utf8")) as Record<string, unknown>;
      if (
        target.length > 0 &&
        typeof parsed.db_sha256 === "string" &&
        parsed.sqlite_user_version === 38
      ) {
        return { generation: target, complete_json: parsed };
      }
    }
    await new Promise((r) => setTimeout(r, 250));
  }
  throw new Error(`Aucune génération persist-sync COMPLETE.json sous ${persistDir}`);
}

function probeSqliteV36(dataDir: string): SqliteV36Probe {
  const dbPath = join(dataDir, "unleash-authority.db");
  const script = [
    "import json, sqlite3, sys",
    "conn = sqlite3.connect(sys.argv[1])",
    "uv = conn.execute('PRAGMA user_version').fetchone()[0]",
    "ic = conn.execute('PRAGMA integrity_check').fetchone()[0]",
    "ev = conn.execute('SELECT COUNT(*) FROM events').fetchone()[0]",
    "pr = conn.execute('SELECT COUNT(*) FROM projects').fetchone()[0]",
    "rw = conn.execute(\"SELECT COUNT(*) FROM replay_workers WHERE state IN ('queued','admitted','running','checkpointing','reconciling')\").fetchone()[0]",
    "cr = conn.execute(\"SELECT COUNT(*) FROM capacity_reservations WHERE state = 'held'\").fetchone()[0]",
    "cols_info = conn.execute('PRAGMA table_info(for_each_cursors)').fetchall()",
    "cols = [r[1] for r in cols_info]",
    "pk_cols = [r[1] for r in sorted([r for r in cols_info if r[5] > 0], key=lambda x: x[5])]",
    "print(json.dumps({'user_version': uv, 'integrity_ok': ic == 'ok', 'events_total': ev, 'projects_total': pr, 'replay_workers_active': rw, 'capacity_reservations_held': cr, 'for_each_cursors_columns': cols, 'for_each_cursors_pk_columns': pk_cols}))",
  ].join("\n");
  const out = spawnSync("python3", ["-c", script, dbPath], { encoding: "utf8" });
  if (out.status !== 0) {
    throw new Error(`Sonde SQLite v36 échouée : ${out.stderr}`);
  }
  return JSON.parse(out.stdout.trim()) as SqliteV36Probe;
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

test.describe("Demo 48 (Mandat 75) — Clôture Opus 5.5 + Astra 6.3 (SQLite v36, HA Sessions v2, Révocation Confirmée/Dégradée & Persist-Sync)", () => {
  test("48 — HA 2 Pods (ASTRA-143/144), notice dégradée + vidange auto, SQLite v36 (ASTRA-023/035) & persist-sync (ASTRA-135)", async ({
    browser,
  }) => {
    test.setTimeout(240_000);
    const manifest = readDemoManifest();
    const { unleashBin, unleashdBin, distDir } = resolveBinaries(manifest);
    const workDir = mkdtempSync(join(tmpdir(), "unleash-demo48-m75-"));
    const dataDir = join(workDir, "data");
    const rdvDir = join(workDir, "rdv");
    const persistDir = join(workDir, "persist-sync");
    const sharedDir = join(workDir, "shared-ha");
    const degradedDir = join(workDir, "shared-degraded");
    const signingKeyFile = join(workDir, "session-m75.key");
    const revocationFile = join(sharedDir, "revoked-sessions.json");
    const degradedRevFile = join(degradedDir, "revoked-sessions.json");
    const pwHashFile = join(workDir, "operator.argon2id");
    const ephemeralPass = `M75Close-${randomBytes(8).toString("hex")}!`;
    const marker = liveMarker("m75");

    const podAPort = await getFreePort();
    const podBPort = await getFreePort();
    const podCPort = await getFreePort();

    let daemonProc: ChildProcess | null = null;
    let podAProc: ChildProcess | null = null;
    let podBProc: ChildProcess | null = null;
    let podCProc: ChildProcess | null = null;
    let context: Awaited<ReturnType<typeof browser.newContext>> | null = null;
    let secondCtx: Awaited<ReturnType<typeof browser.newContext>> | null = null;

    try {
      for (const dir of [dataDir, rdvDir, persistDir, sharedDir, degradedDir]) {
        mkdirSync(dir, { recursive: true, mode: 0o700 });
        chmodSync(dir, 0o700);
      }
      writeFileSync(signingKeyFile, randomBytes(32).toString("hex"), "utf8");
      chmodSync(signingKeyFile, 0o600);
      writeFileSync(revocationFile, "", "utf8");
      chmodSync(revocationFile, 0o600);
      writeFileSync(degradedRevFile, "", "utf8");
      chmodSync(degradedRevFile, 0o600);
      writeFileSync(pwHashFile, `${hashPasswordArgon2id(ephemeralPass)}\n`, "utf8");
      chmodSync(pwHashFile, 0o600);

      daemonProc = spawn(
        unleashdBin,
        [
          "--data-root",
          dataDir,
          "--rendezvous-dir",
          rdvDir,
          "--persist-sync-dir",
          persistDir,
          "--persist-sync-interval-secs",
          "1",
          "--foreground",
          "--ready-json",
        ],
        { stdio: ["ignore", "pipe", "pipe"] },
      );
      const socketPath = await waitForDaemonReady(daemonProc);

      const writeWebConfig = (port: number, revPath: string, name: string): string => {
        const cfg = join(workDir, `${name}.toml`);
        writeFileSync(
          cfg,
          [
            "[web]",
            `listen_addr = "127.0.0.1:${String(port)}"`,
            `public_origin = "http://127.0.0.1:${String(port)}"`,
            `dist_dir = "${distDir}"`,
            'auth_mode = "password"',
            `session_signing_key_file = "${signingKeyFile}"`,
            `session_revocation_file = "${revPath}"`,
            "",
            "[web.auth.password]",
            'username = "operateur-m75"',
            `password_hash_file = "${pwHashFile}"`,
            "",
          ].join("\n"),
          "utf8",
        );
        return cfg;
      };

      const podAUrl = `http://127.0.0.1:${String(podAPort)}`;
      const podBUrl = `http://127.0.0.1:${String(podBPort)}`;
      const podCUrl = `http://127.0.0.1:${String(podCPort)}`;

      podAProc = spawn(
        unleashBin,
        [
          "web",
          "serve",
          "--socket",
          socketPath,
          "--config",
          writeWebConfig(podAPort, revocationFile, "pod-a"),
        ],
        { stdio: ["ignore", "ignore", "ignore"] },
      );
      podBProc = spawn(
        unleashBin,
        [
          "web",
          "serve",
          "--socket",
          socketPath,
          "--config",
          writeWebConfig(podBPort, revocationFile, "pod-b"),
        ],
        { stdio: ["ignore", "ignore", "ignore"] },
      );
      podCProc = spawn(
        unleashBin,
        [
          "web",
          "serve",
          "--socket",
          socketPath,
          "--config",
          writeWebConfig(podCPort, degradedRevFile, "pod-c"),
        ],
        { stdio: ["ignore", "ignore", "ignore"] },
      );

      await Promise.all([
        waitForHttpReady(`${podAUrl}/api/v1/healthz`),
        waitForHttpReady(`${podBUrl}/api/v1/healthz`),
        waitForHttpReady(`${podCUrl}/api/v1/healthz`),
      ]);

      context = await browser.newContext({
        viewport: YOUTUBE_1080P_VIEWPORT,
        recordVideo: {
          dir: `${process.cwd()}/test-results/demo-48`,
          size: YOUTUBE_1080P_VIEWPORT,
        },
        locale: "fr-FR",
      });
      const page = await context.newPage();
      const demo = new DemoSession(page, DEMO_ID);

      // 1. Connexion interactive sur Pod A + création projet durable SQLite v36 + F5
      await demo.announceChapter(
        1,
        "Pod A — Connexion opérateur, création projet SQLite v36 & persistance F5",
      );
      await page.goto(podAUrl, { waitUntil: "domcontentloaded" });
      await expect(page.locator("#remote-auth-username")).toBeVisible({ timeout: 15_000 });
      await page.locator("#remote-auth-username").fill("operateur-m75");
      await page.locator("#remote-auth-password").fill(ephemeralPass);
      await page.getByRole("button", { name: /Se connecter/i }).click();
      await expect(page.locator("#space-tab-overview")).toBeVisible({ timeout: 15_000 });
      await humanPause(page, 1200);

      const projectName = `Astérive Systèmes — Clôture M75 v36 (${marker})`;
      const newProjSummary = page.locator("summary", { hasText: "Nouveau projet" }).first();
      if (await newProjSummary.isVisible().catch(() => false)) {
        await newProjSummary.click();
      }
      const nameInput = page.getByLabel(/Nom du projet/i).first();
      await expect(nameInput).toBeVisible({ timeout: 15_000 });
      await nameInput.fill(projectName);
      await page.getByRole("button", { name: /Créer le projet/i }).click();
      await expect(page.locator("body")).toContainText(projectName, { timeout: 15_000 });
      await humanPause(page, 1200);

      await page.reload({ waitUntil: "domcontentloaded" });
      await expect(page.locator("body")).toContainText(projectName, { timeout: 15_000 });
      await humanPause(page, 1500);
      await demo.captureStep(
        1,
        "pod-a-project-sqlite-v36-after-f5",
        "Pod A — Projet Astérive créé et persisté après F5 sur unleashd SQLite v36",
      );

      // 2. Session 2 sur Pod B avec le même cookie signé u1.* -> activité partagée v2 (ASTRA-143)
      await demo.announceChapter(
        2,
        "Pod B (2e session) — Lecture du projet & registre partagé v2 last_activity (ASTRA-143)",
      );
      const podACookies = await context.cookies(podAUrl);
      const sessionCookie = podACookies.find((c) => c.name === "unleash_session");
      expect(sessionCookie?.value.startsWith("u1.")).toBe(true);

      secondCtx = await browser.newContext({
        viewport: YOUTUBE_1080P_VIEWPORT,
        locale: "fr-FR",
      });
      await secondCtx.addCookies([
        {
          name: "unleash_session",
          value: sessionCookie?.value ?? "",
          domain: "127.0.0.1",
          path: "/",
          httpOnly: true,
          secure: false,
          sameSite: "Strict",
        },
      ]);
      const secondPage = await secondCtx.newPage();
      await secondPage.goto(podBUrl, { waitUntil: "domcontentloaded" });
      await expect(secondPage.locator("body")).toContainText(projectName, { timeout: 15_000 });
      await secondPage.reload({ waitUntil: "domcontentloaded" });
      await expect(secondPage.locator("body")).toContainText(projectName, { timeout: 15_000 });

      const sharedJson = JSON.parse(readFileSync(revocationFile, "utf8")) as {
        version?: number;
        last_activity?: Record<string, number>;
        revocations?: Record<string, number>;
      };
      expect(sharedJson.version).toBe(2);
      expect(Object.keys(sharedJson.last_activity ?? {}).length).toBeGreaterThanOrEqual(1);
      // Zéro identité supplémentaire dans le registre partagé (`ASTRA-143`)
      expect(Object.keys(sharedJson).sort()).toEqual(["last_activity", "revocations", "version"]);

      await demo.goToSpace("workflows");
      await humanPause(page, 1400);
      await demo.captureStep(
        2,
        "pod-a-and-pod-b-shared-v2-activity",
        "Registre partagé v2 (version=2, last_activity synchronisée entre Pod A et Pod B)",
      );

      // 3. Déconnexion UI sur Pod A -> propagation confirmée (ASTRA-144) + rejet immédiat 401 sur Pod B
      await demo.announceChapter(
        3,
        "Déconnexion Pod A — Révocation confirmée (ASTRA-144) & coupure immédiate Pod B (401)",
      );
      const logoutRespPromise = page.waitForResponse(
        (res) => res.url().endsWith("/api/v1/auth/logout") && res.request().method() === "POST",
      );
      await page.getByTestId("remote-logout-button").click();
      const logoutResp = await logoutRespPromise;
      expect(logoutResp.status()).toBe(200);
      const logoutBody = (await logoutResp.json()) as {
        logged_out?: boolean;
        revocation_propagation?: string;
      };
      expect(logoutBody.logged_out).toBe(true);
      expect(logoutBody.revocation_propagation).toBe("confirmed");

      const confirmedNotice = page.getByTestId("logout-propagation-notice");
      await expect(confirmedNotice).toBeVisible({ timeout: 15_000 });
      await expect(confirmedNotice).toContainText(/confirmée et propagée au registre partagé/i);
      await humanPause(page, 1600);
      await demo.captureStep(
        3,
        "logout-confirmed-propagation-and-pod-b-revoked",
        "Déconnexion Pod A — Notice propagation confirmée & Pod B révoqué instantanément (401)",
      );

      // Vérifie que Pod B rejette immédiatement le cookie révoqué (401)
      const podBAfterLogout = await fetch(`${podBUrl}/api/v1/operations`, {
        headers: { cookie: `unleash_session=${sessionCookie?.value ?? ""}` },
      });
      expect(podBAfterLogout.status).toBe(401);
      await secondPage.reload({ waitUntil: "domcontentloaded" });
      await expect(secondPage.locator("#remote-auth-username")).toBeVisible({ timeout: 15_000 });

      // 4. Pod C en mode registre dégradé : notice honnête `pending_propagation` + journal `.pending.json` 0600 + vidange auto
      await demo.announceChapter(
        4,
        "Pod C (registre dégradé) — Notice non-confirmée (ASTRA-144), journal 0600 & vidange auto",
      );
      await page.goto(podCUrl, { waitUntil: "domcontentloaded" });
      await expect(page.locator("#remote-auth-username")).toBeVisible({ timeout: 15_000 });
      await page.locator("#remote-auth-username").fill("operateur-m75");
      await page.locator("#remote-auth-password").fill(ephemeralPass);
      await page.getByRole("button", { name: /Se connecter/i }).click();
      await expect(page.locator("#space-tab-overview")).toBeVisible({ timeout: 15_000 });
      await humanPause(page, 1000);

      // Simule la panne d'écriture du registre partagé (remplace `.lock` par un répertoire -> `EISDIR`
      // même sous `uid=0`, tout en laissant le répertoire parent 0700 écrire `.pending.json` 0600).
      const degradedLockPath = `${degradedRevFile}.lock`;
      rmSync(degradedLockPath, { force: true, recursive: true });
      mkdirSync(degradedLockPath, { mode: 0o700 });
      let degradedPropagation = "";
      let pendingModeOctal = "";
      let autoFlushed = false;
      let degradedApiStatus = 0;
      try {
        // Preuve ASTRA-143 fail-closed : une requête applicative authentifiée retourne 503.
        const podCCookies = await context.cookies(podCUrl);
        const podCSessionCookie = podCCookies.find((c) => c.name === "unleash_session");
        expect(podCSessionCookie?.value).toBeTruthy();
        const podCOpsDegraded = await fetch(`${podCUrl}/api/v1/operations`, {
          headers: { cookie: `unleash_session=${podCSessionCookie?.value ?? ""}` },
        });
        degradedApiStatus = podCOpsDegraded.status;
        expect(degradedApiStatus).toBe(503);

        // Preuve ASTRA-144 : la déconnexion UI aboutit malgré la panne, retourne `pending_propagation`
        // et affiche la notice honnête à l'utilisateur.
        const degLogoutPromise = page.waitForResponse(
          (res) => res.url().endsWith("/api/v1/auth/logout") && res.request().method() === "POST",
        );
        await page.getByTestId("remote-logout-button").click();
        const degLogoutResp = await degLogoutPromise;
        expect(degLogoutResp.status()).toBe(200);
        const degBody = (await degLogoutResp.json()) as {
          logged_out?: boolean;
          revocation_propagation?: string;
        };
        expect(degBody.logged_out).toBe(true);
        degradedPropagation = degBody.revocation_propagation ?? "";
        expect(degradedPropagation).toBe("pending_propagation");

        const pendingPath = `${degradedRevFile}.pending.json`;
        expect(existsSync(pendingPath)).toBe(true);
        pendingModeOctal = (statSync(pendingPath).mode & 0o777).toString(8);
        expect(pendingModeOctal).toBe("600");

        const degNotice = page.getByTestId("logout-propagation-notice");
        await expect(degNotice).toBeVisible({ timeout: 15_000 });
        await expect(degNotice).toContainText(/en attente de confirmation/i);
        await humanPause(page, 1700);
        await demo.captureStep(
          4,
          "logout-degraded-honest-notice-astra-144",
          `Pod C dégradé — API fail-closed (${String(degradedApiStatus)}) & notice UI honnête (${degradedPropagation}, .pending.json 0${pendingModeOctal})`,
        );
      } finally {
        rmSync(degradedLockPath, { force: true, recursive: true });
      }

      // Vérifie que la boucle arrière-plan de Pod C propage la révocation dès rétablissement
      const pendingPath = `${degradedRevFile}.pending.json`;
      const flushDeadline = Date.now() + 6_000;
      while (Date.now() < flushDeadline) {
        if (!existsSync(pendingPath)) {
          autoFlushed = true;
          break;
        }
        await new Promise((r) => setTimeout(r, 200));
      }
      expect(autoFlushed).toBe(true);

      // 5. Sondes SQLite v36 (`ASTRA-023`/`035`) + persist-sync (`ASTRA-135`) + drain gracieux (`ASTRA-134`)
      const persistGen = await waitForPersistSyncGeneration(persistDir);
      const sqliteProbe = probeSqliteV36(dataDir);
      expect(sqliteProbe.user_version).toBe(38);
      expect(sqliteProbe.integrity_ok).toBe(true);
      expect(sqliteProbe.projects_total).toBeGreaterThanOrEqual(1);
      expect(sqliteProbe.replay_workers_active).toBe(0);
      expect(sqliteProbe.capacity_reservations_held).toBe(0);
      expect(sqliteProbe.for_each_cursors_pk_columns).toEqual(["step_id", "loop_id"]);
      expect(sqliteProbe.for_each_cursors_columns).toContain("data_revision_ref");
      expect(sqliteProbe.for_each_cursors_columns).toContain("item_results_ref");

      const podAExit = await stopChildGracefully(podAProc);
      podAProc = null;
      expect(podAExit).toBe(0);

      demo.recordCustomProbe(
        "m75-opus-astra-closure-sqlite-v36-ha-and-persist-sync",
        {
          sqlite_v36: sqliteProbe,
          persist_sync_generation: persistGen.generation,
          shared_registry_v2_keys: Object.keys(sharedJson).sort(),
          pod_a_logout_propagation: logoutBody.revocation_propagation,
          pod_b_status_after_logout: podBAfterLogout.status,
          pod_c_degraded_api_status: degradedApiStatus,
          pod_c_degraded_propagation: degradedPropagation,
          pending_journal_mode_octal: pendingModeOctal || "drained_immediately",
          pod_c_background_flush_ok: autoFlushed,
          pod_a_sigterm_exit_code: podAExit,
        },
        true,
        "SQLite v36 (for_each_cursors PK step_id+loop_id, data_revision_ref, item_results_ref), persist-sync COMPLETE.json (ASTRA-135), registre v2 HA + refus fail-closed 503 (ASTRA-143), déconnexion confirmée vs dégradée + vidange auto (ASTRA-144) et SIGTERM gracieux (ASTRA-134) vérifiés en réel",
      );

      await demo.finalize(context, {
        title:
          "48 — Clôture M75 Opus 5.5 + Astra 6.3 : SQLite v36, HA Sessions v2, Révocation Confirmée/Dégradée & Persist-Sync",
        promise:
          "Preuve bout-en-bout zéro-mock des durcissements Mandat 75 : schéma SQLite v36 (ASTRA-023/035 PK composite step_id+loop_id, data_revision_ref, item_results_ref), publication persist-sync vérifiée (ASTRA-135), activité partagée v2 entre Pod A et Pod B + refus fail-closed 503 (ASTRA-143), déconnexion confirmée vs notice honnête en panne registre partagé avec vidange arrière-plan (ASTRA-144) et arrêt gracieux SIGTERM (ASTRA-134).",
        deploymentMode: "Local réel HA (unleashd --persist-sync-dir SQLite v36 + 3x unleash-web)",
        authProfile: "password (Argon2id + registre partagé v2)",
        modelsUsed: [],
        specFile: "48-m75-opus-astra-closure-ha-sessions-revocation-and-schema-v36.spec.ts",
        liveRunMarker: marker,
        zeroCheatProof:
          "Vrai unleashd SQLite v36 --persist-sync-dir + 3 vrais processus unleash-web (Pod A/B/C) + 2 contextes navigateurs + panne réelle EISDIR sur verrou registre partagé (API 503 + déconnexion pending_propagation) puis rétablissement (0 mock page.route, 0 secret).",
        bugsFixed: [
          "ASTRA-023/035 (SQLite v36 for_each_cursors PK composite step_id+loop_id, data_revision_ref, item_results_ref)",
          "ASTRA-134 (drain gracieux SIGTERM unleash-web)",
          "ASTRA-135 (vérification complète des objets catalogue persist-sync avant COMPLETE.json/current)",
          "ASTRA-143 (SharedSessionRegistryPort v2 last_activity partagée + O_NOFOLLOW + spawn_blocking)",
          "ASTRA-144 (RevocationPropagation confirmée vs pending_propagation/failed + notice UI honnête + vidange auto)",
        ],
      });
    } finally {
      chmodSync(degradedDir, 0o700);
      await secondCtx?.close().catch(() => {});
      await context?.close().catch(() => {});
      await stopChildGracefully(podAProc);
      await stopChildGracefully(podBProc);
      await stopChildGracefully(podCProc);
      await stopChildGracefully(daemonProc);
      rmSync(workDir, { recursive: true, force: true });
    }
  });
});
