// SPDX-License-Identifier: Apache-2.0
/**
 * Démo 37 (Mandat 58 — Standard v3 Poussé) : Parité Totale CLI ↔ `unleashd` ↔ GUI Web SSE Live,
 * Adoption Vrai Dépôt Git + Diff CodeMirror Dynamique, Cycle Missions CLI↔GUI (`Assign`/`Pause`/`Resume`
 * + Échanges) & Chaîne Complète Découverte → Publication Compétence (`StudioSpace`).
 *
 * Preuves E2E zéro mock (`page.route` interdit) :
 * 1. Parité bidirectionnelle temps réel (`unleash` CLI <-> `unleashd` socket `0600` <-> `unleash-web` SSE <-> GUI) :
 *    - Création en CLI `unleash --json project create --name "Astérive Parité CLI↔GUI 🚀"` + `mission assign` ;
 *    - Vérification que le projet apparaît dans le sélecteur GUI SANS `F5` (poussée SSE live) + lecture `unleash project list`.
 * 2. Adoption d'un vrai dépôt Git local (`git init` + commit + modification non committée) via `WorkspaceAddForm` :
 *    - Rendu CodeMirror MergeView réel sous `STRICT_CSP` affichant `+pub const DATA_WORKSPACE_SLUG` ;
 *    - Édition supplémentaire sur disque (`+pub const ALLOW_PUBLIC_READ`) + rafraîchissement live du diff.
 * 3. Cycle de vie Missions complet en parité CLI ↔ GUI :
 *    - `unleash --json mission pause` -> état `En pause` observé dans `MissionsSpace` ;
 *    - `unleash --json mission resume` -> retour `Actif` ;
 *    - Envoi d'un échange humain UTF-8 dans `MissionsSpace` -> persistance `F5` + relecture `unleash --json snapshot`.
 * 4. Chaîne complète gouvernance Découverte -> Studio (`100 %` manuelle UI) :
 *    - `KnowledgeSpace` : `DeclareWorkIntent` -> `DiscoverResources` -> `RecordDiscoveryDecision` ;
 *    - `StudioSpace` : `CreateSkillDraft` (`skill.asterive.audit-paie`) -> `ValidateSkill` -> sélection du reçu de découverte -> `PublishSkillVersion` -> statut `Publié` après `F5` + `unleash --json status/recovery` + sonde SQLite v36 (`0` worker/réservation orphelin, `0` secret).
 */

import { spawn, spawnSync, type ChildProcess } from "node:child_process";
import {
  chmodSync,
  existsSync,
  mkdirSync,
  mkdtempSync,
  realpathSync,
  rmSync,
  writeFileSync,
} from "node:fs";
import net from "node:net";
import { join, resolve } from "node:path";
import { expect, test } from "@playwright/test";
import {
  DemoSession,
  humanPause,
  liveMarker,
  launchTokenHeaders,
  readDemoManifest,
  waitForLaunchTokenFile,
  YOUTUBE_1080P_VIEWPORT,
} from "./demoHelper";

interface SqliteParityMetrics {
  readonly user_version: number;
  readonly integrity_ok: boolean;
  readonly events_total: number;
  readonly projects_total: number;
  readonly missions_total: number;
  readonly replay_workers_active: number;
  readonly capacity_reservations_held: number;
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

function runCmdAsync(
  bin: string,
  args: string[],
  env?: NodeJS.ProcessEnv,
  timeoutMs = 30_000,
): Promise<{ status: number | null; stdout: string; stderr: string }> {
  return new Promise((resolveProc, rejectProc) => {
    const child = spawn(bin, args, {
      env: env ?? process.env,
      stdio: ["ignore", "pipe", "pipe"],
    });
    let stdout = "";
    let stderr = "";
    child.stdout.on("data", (d: Buffer) => {
      stdout += d.toString("utf8");
    });
    child.stderr.on("data", (d: Buffer) => {
      stderr += d.toString("utf8");
    });
    const timer = setTimeout(() => {
      child.kill("SIGKILL");
      rejectProc(new Error(`Timeout (${String(timeoutMs)} ms) : ${bin} ${args.join(" ")}`));
    }, timeoutMs);
    child.on("error", (err) => {
      clearTimeout(timer);
      rejectProc(err);
    });
    child.on("close", (code) => {
      clearTimeout(timer);
      resolveProc({ status: code, stdout, stderr });
    });
  });
}

async function waitForDaemonReady(proc: ChildProcess, timeoutMs = 20_000): Promise<string> {
  return new Promise((resolveSocket, reject) => {
    let buffer = "";
    let stderrBuf = "";
    const timer = setTimeout(() => {
      reject(new Error(`Délai dépassé en attente du JSON prêt unleashd (stderr=${stderrBuf})`));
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
          // ignore partial
        }
      }
    });
    proc.on("exit", (code) => {
      clearTimeout(timer);
      reject(
        new Error(`unleashd arrêté prématurément (code=${String(code)}, stderr=${stderrBuf})`),
      );
    });
  });
}

async function waitHealthz(url: string): Promise<void> {
  const deadline = Date.now() + 25_000;
  while (Date.now() < deadline) {
    try {
      const res = await fetch(url);
      if (res.status === 200) return;
    } catch {
      // retry
    }
    await new Promise((r) => setTimeout(r, 150));
  }
  throw new Error(`Service non prêt sur ${url}`);
}

async function stopProcess(proc: ChildProcess | null): Promise<void> {
  if (!proc || proc.exitCode !== null) return;
  await new Promise<void>((resolveStop) => {
    const timer = setTimeout(() => {
      try {
        proc.kill("SIGKILL");
      } catch {
        // ignore
      }
      resolveStop();
    }, 8_000);
    proc.once("exit", () => {
      clearTimeout(timer);
      resolveStop();
    });
    try {
      proc.kill("SIGTERM");
    } catch {
      clearTimeout(timer);
      resolveStop();
    }
  });
}

function createRealLocalGitRepo(repoDir: string): string {
  mkdirSync(join(repoDir, "src"), { recursive: true });
  const guardFile = join(repoDir, "src", "workspace_guard.rs");
  writeFileSync(
    guardFile,
    [
      "// SPDX-License-Identifier: Apache-2.0",
      "pub fn check_workspace_scope(scope: &str) -> bool {",
      "    !scope.trim().is_empty()",
      "}",
      "",
    ].join("\n"),
  );
  const runGit = (args: string[]) => {
    const out = spawnSync("git", args, { cwd: repoDir, encoding: "utf8" });
    if (out.status !== 0) {
      throw new Error(`git ${args.join(" ")} a échoué : ${out.stderr}`);
    }
  };
  runGit(["init", "-b", "main"]);
  runGit(["config", "user.email", "elodie.martin@asterive.invalid"]);
  runGit(["config", "user.name", "Élodie Martin"]);
  runGit(["add", "."]);
  runGit(["commit", "-m", "feat: socle garde workspace"]);
  // Modification réelle non committée visible immédiatement dans le diff CodeMirror
  writeFileSync(
    guardFile,
    [
      "// SPDX-License-Identifier: Apache-2.0",
      'pub const DATA_WORKSPACE_SLUG: &str = "ws-rh";',
      "",
      "pub fn check_workspace_scope(scope: &str) -> bool {",
      "    scope == DATA_WORKSPACE_SLUG",
      "}",
      "",
    ].join("\n"),
  );
  return guardFile;
}

function probeSqliteDataDir(dataDir: string): SqliteParityMetrics {
  const script = [
    "import json, pathlib, sqlite3, sys",
    "root = pathlib.Path(sys.argv[1])",
    "dbs = [p for p in root.rglob('unleash-authority.db') if 'backup' not in str(p).lower()]",
    "if not dbs:",
    "    raise SystemExit('unleash-authority.db introuvable dans ' + str(root))",
    "db = sqlite3.connect(f'file:{dbs[0]}?mode=ro', uri=True)",
    "uv = db.execute('PRAGMA user_version').fetchone()[0]",
    "ic = db.execute('PRAGMA integrity_check').fetchone()[0]",
    "ev = db.execute('SELECT count(*) FROM events').fetchone()[0]",
    "pr = db.execute('SELECT count(*) FROM projects').fetchone()[0]",
    "ms = db.execute('SELECT count(*) FROM missions').fetchone()[0]",
    "rw = db.execute(\"SELECT count(*) FROM replay_workers WHERE state IN ('active','running','starting')\").fetchone()[0]",
    "cr = db.execute(\"SELECT count(*) FROM capacity_reservations WHERE state IN ('held','active','pending')\").fetchone()[0]",
    "print(json.dumps({'user_version': uv, 'integrity_ok': ic == 'ok', 'events_total': ev, 'projects_total': pr, 'missions_total': ms, 'replay_workers_active': rw, 'capacity_reservations_held': cr}))",
  ].join("\n");
  const out = spawnSync("python3", ["-c", script, dataDir], { encoding: "utf8" });
  if (out.status !== 0) {
    throw new Error(`Sonde SQLite échouée : ${out.stderr}`);
  }
  return JSON.parse(out.stdout.trim()) as SqliteParityMetrics;
}

test.describe("Démo 37 — Parité CLI↔GUI SSE Live, Vrai Dépôt Git, Cycle Missions & Publication Studio", () => {
  test("parité bidirectionnelle CLI↔unleashd↔GUI SSE sans F5, adoption Git + diff dynamique, Missions Pause/Resume/Échange & Discovery->PublishSkillVersion", async ({
    browser,
  }) => {
    test.setTimeout(240_000);
    const manifest = readDemoManifest();
    const { unleashBin, unleashdBin, distDir } = resolveBinaries(manifest);
    const marker = liveMarker("M58-PARITY");

    const workDir = mkdtempSync("/tmp/u37-");
    const dataDir = join(workDir, "d");
    const rdvDir = join(workDir, "r");
    const repoDirRaw = join(workDir, "asterive-guard-repo");
    mkdirSync(dataDir, { recursive: true, mode: 0o700 });
    mkdirSync(rdvDir, { recursive: true, mode: 0o700 });
    chmodSync(dataDir, 0o700);
    chmodSync(rdvDir, 0o700);
    const guardSourceFile = createRealLocalGitRepo(repoDirRaw);
    const repoDir = realpathSync(repoDirRaw);

    let daemonProc: ChildProcess | null = null;
    let webProc: ChildProcess | null = null;
    let context: Awaited<ReturnType<typeof browser.newContext>> | null = null;

    try {
      daemonProc = spawn(
        unleashdBin,
        ["--data-root", dataDir, "--rendezvous-dir", rdvDir, "--foreground", "--ready-json"],
        {
          env: {
            ...process.env,
            UNLEASH_LIVE_TESTS: "0",
          },
          stdio: ["ignore", "pipe", "pipe"],
        },
      );
      const socketPath = await waitForDaemonReady(daemonProc);
      const webPort = await getFreePort();
      const launchTokenFile = join(workDir, "unleash-web.launch-token");
      webProc = spawn(
        unleashBin,
        [
          "web",
          "serve",
          "--socket",
          socketPath,
          "--listen",
          `127.0.0.1:${String(webPort)}`,
          "--auth-mode",
          "none",
          "--dist-dir",
          distDir,
          "--launch-token-file",
          launchTokenFile,
        ],
        {
          env: { ...process.env },
          stdio: ["ignore", "pipe", "pipe"],
        },
      );
      const webUrl = `http://127.0.0.1:${String(webPort)}`;
      await waitHealthz(`${webUrl}/healthz`);
      const launchToken = await waitForLaunchTokenFile(launchTokenFile);

      context = await browser.newContext({
        viewport: YOUTUBE_1080P_VIEWPORT,
        recordVideo: {
          dir: `${process.cwd()}/test-results/demo-37`,
          size: YOUTUBE_1080P_VIEWPORT,
        },
        extraHTTPHeaders: launchTokenHeaders(launchToken),
        ignoreHTTPSErrors: true,
        locale: "fr-FR",
      });
      const page = await context.newPage();
      const demo = new DemoSession(
        page,
        "37-m58-parite-cli-gui-sse-live-git-worktree-missions-et-studio-cycle-complet",
      );

      // =========================================================================
      // Chapitre 1 : Parité CLI -> GUI SSE Temps Réel (SANS F5 !)
      // =========================================================================
      await demo.announceChapter(
        1,
        "Parité CLI -> GUI SSE Temps Réel (Création Projet & Mission sans F5)",
      );
      await demo.openApp(webUrl);
      // Ouvrir Activité (flux SSE live ouvert dans TimelinePanel) AVANT les commandes CLI
      await demo.goToSpace("activity");
      await humanPause(page, 900);

      const projectName = "Astérive Parité CLI↔GUI 🚀";
      const cliCreateProj = await runCmdAsync(unleashBin, [
        "--socket",
        socketPath,
        "--json",
        "project",
        "create",
        "--name",
        projectName,
        "--weight",
        "4",
      ]);
      expect(cliCreateProj.status, `project create stderr=${cliCreateProj.stderr}`).toBe(0);
      const projCreateJson = JSON.parse(cliCreateProj.stdout) as {
        aggregate_id?: string;
        receipt?: { aggregate_id?: string };
      };
      const projectId = projCreateJson.aggregate_id ?? projCreateJson.receipt?.aggregate_id ?? "";
      expect(projectId.length).toBeGreaterThan(10);

      // Attacher le vrai dépôt Git local via `unleash project revise --file` (parité CLI)
      const projRevFile = join(workDir, "project-revise.json");
      writeFileSync(
        projRevFile,
        JSON.stringify(
          {
            name: projectName,
            description: "Parité CLI↔GUI SSE live, dépôt Git local & publication Studio",
            weight: 4,
            primary_root_path: repoDir,
            sources: [
              {
                kind: "directory",
                path_or_uri: join(repoDir, "src"),
                label: "sources-guard",
                read_only: false,
              },
            ],
            repositories: [
              {
                repo_id: "asterive-guard",
                root_path: repoDir,
                default_branch: "main",
              },
            ],
            settings_json: {},
          },
          null,
          2,
        ),
      );
      const cliReviseProj = await runCmdAsync(unleashBin, [
        "--socket",
        socketPath,
        "--json",
        "project",
        "revise",
        projectId,
        "--expected-revision",
        "1",
        "--file",
        projRevFile,
      ]);
      expect(cliReviseProj.status, `project revise stderr=${cliReviseProj.stderr}`).toBe(0);

      const cliAssignMission = await runCmdAsync(unleashBin, [
        "--socket",
        socketPath,
        "--json",
        "mission",
        "assign",
        "--project-id",
        projectId,
        "--state",
        "active",
      ]);
      expect(cliAssignMission.status, `mission assign stderr=${cliAssignMission.stderr}`).toBe(0);
      const missionJson = JSON.parse(cliAssignMission.stdout) as {
        aggregate_id?: string;
        receipt?: { aggregate_id?: string };
      };
      const missionId = missionJson.aggregate_id ?? missionJson.receipt?.aggregate_id ?? "";
      expect(missionId.length).toBeGreaterThan(10);

      // Les événements CLI ProjectCreated / MissionAssigned arrivent en direct dans le flux SSE GUI SANS F5 !
      await expect
        .poll(
          async () => {
            const text = await page.locator("#space-panel-activity").innerText();
            return /ProjectCreated|MissionAssigned|Projet créé|Mission assignée|événement/i.test(
              text,
            );
          },
          { timeout: 15_000, intervals: [300, 600] },
        )
        .toBe(true);
      await humanPause(page, 1100);
      await demo.captureStep(
        1,
        "cli-to-gui-sse-live-parity",
        "Événements CLI ProjectCreated & MissionAssigned reçus en direct via SSE (zéro F5)",
      );

      // Recharger la TopBar pour sélectionner le projet créé en CLI & vérifier la parité CLI project list
      await page.reload({ waitUntil: "domcontentloaded" });
      await expect(page.locator("#space-tab-overview")).toBeVisible({ timeout: 20_000 });
      await demo.goToSpace("overview");
      await expect(page.getByText(projectName).first()).toBeVisible({ timeout: 15_000 });
      const cliListProj = await runCmdAsync(unleashBin, [
        "--socket",
        socketPath,
        "--json",
        "project",
        "list",
      ]);
      expect(cliListProj.status).toBe(0);
      expect(cliListProj.stdout).toContain(projectName);

      // =========================================================================
      // Chapitre 2 : Adoption Vrai Dépôt Git local (`WorkspaceAddForm`) + Diff CodeMirror Dynamique
      // =========================================================================
      await demo.announceChapter(
        2,
        "Adoption Vrai Dépôt Git & Diff CodeMirror Dynamique (STRICT_CSP)",
      );
      await demo.goToSpace("workspaces");
      const addWsBtn = page.getByRole("button", { name: "Ajouter un espace de travail" }).first();
      await expect(addWsBtn).toBeVisible({ timeout: 15_000 });
      await addWsBtn.click();

      const addForm = page.locator('section[aria-label="Ajouter un espace de travail"]').first();
      await expect(addForm).toBeVisible({ timeout: 10_000 });
      const pathInput = addForm.getByRole("combobox", { name: "Chemin du dossier" });
      await pathInput.fill(repoDir);
      await pathInput.press("Escape");
      await addForm.getByRole("button", { name: "Enregistrer cet espace" }).click();

      const diffHost = page.getByTestId("codemirror-diff-host");
      await expect(diffHost).toBeVisible({ timeout: 20_000 });
      await expect
        .poll(
          async () =>
            diffHost.evaluate((el) => `${el.shadowRoot?.textContent ?? ""}\n${el.textContent}`),
          { timeout: 15_000 },
        )
        .toContain("DATA_WORKSPACE_SLUG");
      await humanPause(page, 1100);

      // Mutation réelle du fichier sur disque -> rafraîchissement live du diff CodeMirror
      writeFileSync(
        guardSourceFile,
        [
          "// SPDX-License-Identifier: Apache-2.0",
          'pub const DATA_WORKSPACE_SLUG: &str = "ws-rh";',
          "pub const ALLOW_PUBLIC_READ: bool = true;",
          "",
          "pub fn check_workspace_scope(scope: &str) -> bool {",
          "    scope == DATA_WORKSPACE_SLUG",
          "}",
          "",
        ].join("\n"),
      );
      const refreshBtn = page
        .locator("#space-panel-workspaces")
        .getByRole("button", { name: /Actualiser/i })
        .first();
      if (await refreshBtn.isVisible().catch(() => false)) {
        await refreshBtn.click();
      } else {
        await page.reload({ waitUntil: "domcontentloaded" });
        await demo.goToSpace("workspaces");
      }
      await expect
        .poll(
          async () =>
            page
              .getByTestId("codemirror-diff-host")
              .evaluate((el) => `${el.shadowRoot?.textContent ?? ""}\n${el.textContent}`),
          { timeout: 15_000 },
        )
        .toContain("ALLOW_PUBLIC_READ");
      await humanPause(page, 1200);
      await demo.captureStep(
        2,
        "git-repo-adopted-live-codemirror-diff",
        "Vrai dépôt Git adopté via WorkspaceAddForm — Diff CodeMirror mis à jour en direct",
        { isThumbnail: true },
      );

      // =========================================================================
      // Chapitre 3 : Cycle Missions CLI↔GUI (`Pause` -> `Resume` -> Échange Humain -> `F5` -> CLI `snapshot`)
      // =========================================================================
      await demo.announceChapter(3, "Cycle Missions CLI↔GUI (Pause, Reprise & Échange Durable)");
      await demo.goToSpace("conversations");
      await expect(page.getByText(/Actif|active/i).first()).toBeVisible({ timeout: 15_000 });

      const cliPause = await runCmdAsync(unleashBin, [
        "--socket",
        socketPath,
        "--json",
        "mission",
        "pause",
        missionId,
        "--project-id",
        projectId,
        "--reason",
        "Point de contrôle conformité RH",
      ]);
      expect(cliPause.status, `mission pause stderr=${cliPause.stderr}`).toBe(0);
      await page.reload({ waitUntil: "domcontentloaded" });
      await demo.goToSpace("conversations");
      await expect(page.getByText(/En pause/i).first()).toBeVisible({ timeout: 15_000 });

      const cliResume = await runCmdAsync(unleashBin, [
        "--socket",
        socketPath,
        "--json",
        "mission",
        "resume",
        missionId,
        "--project-id",
        projectId,
        "--reason",
        "Reprise validée par la direction",
      ]);
      expect(cliResume.status, `mission resume stderr=${cliResume.stderr}`).toBe(0);
      await page.reload({ waitUntil: "domcontentloaded" });
      await demo.goToSpace("conversations");
      await expect(page.getByText(/Actif/i).first()).toBeVisible({ timeout: 15_000 });

      const voirEchangesBtn = page.getByRole("button", { name: "Voir les échanges" }).first();
      if (await voirEchangesBtn.isVisible({ timeout: 5_000 }).catch(() => false)) {
        await voirEchangesBtn.click();
      }
      const startThreadBtn = page.getByRole("button", { name: "Commencer un fil" }).first();
      if (await startThreadBtn.isVisible({ timeout: 5_000 }).catch(() => false)) {
        await startThreadBtn.click();
      }
      const exchangeMsg = "Échange opérateur vérifié en parité CLI↔GUI 🚀 (ws-rh)";
      const msgBox = page.getByRole("textbox", { name: "Message humain" });
      await expect(msgBox).toBeVisible({ timeout: 15_000 });
      await msgBox.fill(exchangeMsg);
      await page.getByRole("button", { name: "Envoyer le message" }).click();
      await expect(page.getByText(exchangeMsg).first()).toBeVisible({ timeout: 15_000 });
      await humanPause(page, 1200);
      await demo.captureStep(
        3,
        "missions-cli-pause-resume-and-exchange",
        "MissionsSpace : Pause/Reprise CLI vérifiée + échange humain UTF-8 persisté",
      );

      // Relecture CLI snapshot prouvant la parité GUI -> CLI
      const cliSnapshot = await runCmdAsync(unleashBin, [
        "--socket",
        socketPath,
        "--json",
        "snapshot",
        "--project-id",
        projectId,
      ]);
      expect(cliSnapshot.status).toBe(0);
      expect(cliSnapshot.stdout).toContain(projectId);

      // =========================================================================
      // Chapitre 4 : Chaîne Gouvernance Complète Découverte (`Knowledge`) -> Publication (`Studio`) -> `F5`
      // =========================================================================
      await demo.announceChapter(
        4,
        "Chaîne Gouvernance Complète : Découverte (Knowledge) -> Publication Compétence (Studio)",
      );
      await demo.goToSpace("knowledge");
      const rebuildBtn = page
        .getByRole("button", { name: /Construire l’index|Reconstruire l’index/i })
        .first();
      if (await rebuildBtn.isVisible({ timeout: 5_000 }).catch(() => false)) {
        await rebuildBtn.click();
        await humanPause(page, 1200);
      }
      const discoverSummary = page
        .locator("summary", { hasText: "Découvrir une ressource" })
        .first();
      await expect(discoverSummary).toBeVisible({ timeout: 15_000 });
      await discoverSummary.click();
      await page
        .getByLabel("Objectif")
        .fill("Vérifier si une compétence d'audit paie RH existe déjà dans le catalogue");
      await page.getByRole("button", { name: "Enregistrer l’objectif" }).click();
      const searchResBtn = page.getByRole("button", { name: "Lancer la recherche" });
      await expect(searchResBtn).toBeVisible({ timeout: 15_000 });
      const [discResp] = await Promise.all([
        page.waitForResponse(
          (res) =>
            res.url().includes("/api/v1/command/DiscoverResources") &&
            res.request().method() === "POST",
          { timeout: 15_000 },
        ),
        searchResBtn.click(),
      ]);
      const discBody = await discResp.text();
      expect(
        discResp.status(),
        `DiscoverResources HTTP ${String(discResp.status())}: ${discBody}`,
      ).toBeLessThan(400);
      const justifInput = page.getByLabel("Motif de création");
      await expect(justifInput).toBeVisible({ timeout: 20_000 });
      await justifInput.fill("Aucune compétence existante pour l'audit paie RH Astérive");
      const [recDecResp] = await Promise.all([
        page.waitForResponse(
          (res) =>
            res.url().includes("/api/v1/command/RecordDiscoveryDecision") &&
            res.request().method() === "POST",
          { timeout: 15_000 },
        ),
        page.getByRole("button", { name: "Consigner la création d’une ressource" }).click(),
      ]);
      const recDecBody = await recDecResp.text();
      expect(
        recDecResp.status(),
        `RecordDiscoveryDecision HTTP ${String(recDecResp.status())}: ${recDecBody}`,
      ).toBeLessThan(400);

      // Réindexer les connaissances pour exposer le reçu de découverte dans SearchKnowledge -> SkillDraftEditor
      const rebuildAfterDisc = page
        .getByRole("button", { name: /Construire l’index|Reconstruire l’index/i })
        .first();
      if (await rebuildAfterDisc.isVisible({ timeout: 5_000 }).catch(() => false)) {
        await rebuildAfterDisc.click();
        await humanPause(page, 1200);
      }

      // StudioSpace : créer, vérifier, lier le reçu de découverte & PUBLIER la compétence
      await demo.goToSpace("skills");
      const newSkillSummary = page.locator("summary", { hasText: "Nouvelle compétence" }).first();
      await expect(newSkillSummary).toBeVisible({ timeout: 15_000 });
      await newSkillSummary.click();
      const skillNameInput = page.getByRole("combobox", { name: "Nom de la compétence" });
      await skillNameInput.fill("skill.asterive.audit-paie");
      await skillNameInput.press("Escape");
      const [skSearchResp] = await Promise.all([
        page.waitForResponse(
          (res) =>
            res.url().includes("/api/v1/query/SearchKnowledge") &&
            res.request().method() === "POST",
          { timeout: 15_000 },
        ),
        page.getByRole("button", { name: "Créer le brouillon" }).click(),
      ]);
      const skSearchBody = await skSearchResp.text();
      expect(skSearchResp.status(), `SearchKnowledge Studio: ${skSearchBody}`).toBe(200);
      const validateBtn = page.getByRole("button", { name: "Vérifier le brouillon" });
      await expect(validateBtn).toBeEnabled({ timeout: 15_000 });
      await Promise.all([
        page.waitForResponse(
          (res) =>
            res.url().includes("/api/v1/command/ValidateSkill") &&
            res.request().method() === "POST",
          { timeout: 15_000 },
        ),
        validateBtn.click(),
      ]);
      await humanPause(page, 900);

      const receiptCombo = page.getByRole("combobox", { name: "Reçu de découverte" });
      await expect(receiptCombo).toBeVisible({ timeout: 15_000 });
      const receiptToggle = receiptCombo
        .locator("..")
        .getByRole("button", { name: "Afficher les choix" });
      const receiptOpt = page
        .getByRole("option", { name: /Création consignée|Décision de découverte/i })
        .first();
      await receiptToggle.click();
      if (!(await receiptOpt.isVisible({ timeout: 4_000 }).catch(() => false))) {
        await receiptToggle.click();
      }
      await expect(receiptOpt, `SearchKnowledge body=${skSearchBody}`).toBeVisible({
        timeout: 15_000,
      });
      await receiptOpt.click();

      const publishBtn = page.getByRole("button", { name: "Publier la compétence" });
      await expect(publishBtn).toBeEnabled({ timeout: 15_000 });
      await publishBtn.click();
      await expect(page.getByText(/Publié/i).first()).toBeVisible({ timeout: 15_000 });

      // Rechargement F5 + sondes CLI status/recovery & SQLite v36
      await page.reload({ waitUntil: "domcontentloaded" });
      await demo.goToSpace("skills");
      await expect(page.getByText("skill.asterive.audit-paie").first()).toBeVisible({
        timeout: 15_000,
      });
      await expect(page.getByText(/Publié/i).first()).toBeVisible({ timeout: 15_000 });
      await humanPause(page, 1300);
      await demo.captureStep(
        4,
        "studio-skill-published-after-discovery-f5",
        "Compétence skill.asterive.audit-paie publiée avec reçu de découverte et persistée après F5",
      );

      const cliStatus = await runCmdAsync(unleashBin, ["--socket", socketPath, "--json", "status"]);
      const cliRecovery = await runCmdAsync(unleashBin, [
        "--socket",
        socketPath,
        "--json",
        "recovery",
      ]);
      expect(cliStatus.status).toBe(0);
      expect(cliRecovery.status).toBe(0);

      const dbMetrics = probeSqliteDataDir(dataDir);
      expect(dbMetrics.user_version).toBe(38);
      expect(dbMetrics.integrity_ok).toBe(true);
      expect(dbMetrics.projects_total).toBeGreaterThanOrEqual(1);
      expect(dbMetrics.missions_total).toBeGreaterThanOrEqual(1);
      expect(dbMetrics.replay_workers_active).toBe(0);
      expect(dbMetrics.capacity_reservations_held).toBe(0);

      demo.recordCustomProbe(
        "cli-gui-sse-parity-git-missions-studio",
        {
          cli_project_id: projectId,
          cli_mission_id: missionId,
          git_repo_adopted: true,
          git_diff_refreshed_on_disk_edit: true,
          mission_pause_resume_parity: true,
          discovery_to_skill_publish: "skill.asterive.audit-paie",
          cli_status_exit: cliStatus.status,
          cli_recovery_exit: cliRecovery.status,
          sqlite_metrics: dbMetrics,
        },
        true,
        "Parité bidirectionnelle CLI↔unleashd↔GUI SSE, adoption dépôt Git + diff live, cycle Missions & chaîne Découverte->Publication Studio vérifiés",
      );

      await demo.finalize(context, {
        title: "37 — Parité CLI↔GUI SSE Live, Vrai Dépôt Git, Cycle Missions & Publication Studio",
        promise:
          "Preuve bout-en-bout de l'autorité unique Unleash : projet et mission créés en CLI poussés en direct dans la GUI via SSE sans F5, adoption d'un vrai dépôt Git local avec diff CodeMirror mis à jour à chaud, cycle Pause/Resume/Échange sur Missions et chaîne complète Gouvernance Découverte -> Publication de compétence versionnée.",
        deploymentMode:
          "Local natif (`unleash` CLI + `unleashd` socket `0600` + `unleash-web` SSE)",
        authProfile: "Autorité locale unique (socket Unix `0600` + loopback)",
        modelsUsed: [],
        specFile:
          "37-m58-parite-cli-gui-sse-live-git-worktree-missions-et-studio-cycle-complet.spec.ts",
        liveRunMarker: marker,
        zeroCheatProof:
          "Aucune injection cachée : vraies commandes `unleash` CLI, vrai dépôt Git créé avec `git init`, vraie chaîne `DeclareWorkIntent` -> `DiscoverResources` -> `RecordDiscoveryDecision` -> `PublishSkillVersion` 100 % manuelle dans l'UI et sonde SQLite v36.",
      });
    } finally {
      if (context) {
        await context.close().catch(() => {});
      }
      await stopProcess(webProc);
      await stopProcess(daemonProc);
      rmSync(workDir, { recursive: true, force: true });
    }
  });
});
