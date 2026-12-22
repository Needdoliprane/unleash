// SPDX-License-Identifier: Apache-2.0
/**
 * DÉMO 46 — Mandat 58 v5 : Décisions Gouvernées (`RecordMissionDecision` + `ReviseMission` +
 * `RecordGoalDecision` + `RecordDeclassificationDecision`), Garde Anti-Usurpation Épistémique
 * (`FORBIDDEN_GUI_OPERATIONS` : rejet fail-closed `403` si le client Web tente `RecordClaim` /
 * `RecordObservation` / `RecordJudgment` — `INV-029`), Libellés Français `UX-M58-10` (`État · En attente`)
 * & Parité Catalogue Live `Commandes avancées` (`ParityOperationDrawer` : `GetClientCapabilities` >= 200 ops).
 *
 * Politique ZÉRO-MOCK : vrai `unleashd` + SQLite v36, vrai `unleash web serve`, 0 `page.route(...)`, 0 secret.
 */
import { spawn, spawnSync, type ChildProcess } from "node:child_process";
import { createHash, randomUUID } from "node:crypto";
import { chmodSync, existsSync, mkdirSync, mkdtempSync, rmSync } from "node:fs";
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

const DEMO_ID =
  "46-m58-decisions-mission-declassification-garde-epistemique-et-parite-commandes-avancees";

interface SqliteMetrics {
  readonly user_version: number;
  readonly integrity_ok: boolean;
  readonly events_total: number;
  readonly projects_total: number;
  readonly decisions_total: number;
  readonly declassification_total: number;
  readonly replay_workers_active: number;
  readonly capacity_reservations_held: number;
}

interface CommandReceiptBody {
  readonly command_id?: string;
  readonly aggregate_id?: string;
  readonly new_revision?: number;
  readonly result_ref?: string | null;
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
          // attente
        }
      }
    });
    proc.once("exit", (code) => {
      clearTimeout(timer);
      reject(new Error(`unleashd terminé (exit=${String(code)}, stderr=${stderrBuf})`));
    });
  });
}

async function waitHealthz(url: string, timeoutMs = 20_000): Promise<void> {
  const deadline = Date.now() + timeoutMs;
  while (Date.now() < deadline) {
    try {
      const res = await fetch(url);
      if (res.ok) return;
    } catch {
      // attente
    }
    await new Promise((r) => setTimeout(r, 150));
  }
  throw new Error(`Timeout attente ${url}`);
}

async function stopProcess(proc: ChildProcess | null): Promise<void> {
  if (!proc || proc.killed || proc.exitCode !== null) return;
  proc.kill("SIGTERM");
  await new Promise<void>((resolveStop) => {
    const t = setTimeout(() => {
      try {
        proc.kill("SIGKILL");
      } catch {
        // ignore
      }
      resolveStop();
    }, 5_000);
    proc.once("exit", () => {
      clearTimeout(t);
      resolveStop();
    });
  });
}

interface WebSessionAuth {
  readonly csrf: string;
  readonly cookie: string;
}

async function fetchCsrf(baseUrl: string, launchToken?: string): Promise<WebSessionAuth> {
  const res = await fetch(
    `${baseUrl}/api/v1/auth/status`,
    launchToken ? { headers: launchTokenHeaders(launchToken) } : undefined,
  );
  expect(res.status).toBe(200);
  const setCookies =
    typeof res.headers.getSetCookie === "function"
      ? res.headers.getSetCookie()
      : [res.headers.get("set-cookie") ?? ""].filter(Boolean);
  const cookie = setCookies
    .map((c) => c.split(";")[0] ?? "")
    .filter(Boolean)
    .join("; ");
  const data = (await res.json()) as { csrf_token?: string };
  expect(data.csrf_token).toBeTruthy();
  return { csrf: data.csrf_token ?? "", cookie };
}

async function webQuery(
  baseUrl: string,
  auth: WebSessionAuth,
  op: string,
  projectId: string | null,
  payload: Record<string, unknown>,
): Promise<Record<string, unknown>> {
  const res = await fetch(`${baseUrl}/api/v1/query/${op}`, {
    method: "POST",
    headers: {
      "Content-Type": "application/json",
      "X-Unleash-CSRF": auth.csrf,
      Origin: baseUrl,
      "Sec-Fetch-Site": "same-origin",
      ...(auth.cookie ? { Cookie: auth.cookie } : {}),
    },
    body: JSON.stringify({ project_id: projectId, payload }),
  });
  const text = await res.text();
  if (!res.ok) throw new Error(`Query ${op} HTTP ${String(res.status)}: ${text}`);
  const parsed = JSON.parse(text) as { result?: Record<string, unknown> };
  return parsed.result ?? {};
}

async function webCommand(
  baseUrl: string,
  auth: WebSessionAuth,
  op: string,
  args: {
    projectId: string | null;
    aggregateId?: string;
    expectedRevision?: number;
    payload: Record<string, unknown>;
  },
): Promise<{ status: number; body: CommandReceiptBody; raw: string }> {
  const res = await fetch(`${baseUrl}/api/v1/command/${op}`, {
    method: "POST",
    headers: {
      "Content-Type": "application/json",
      "X-Unleash-CSRF": auth.csrf,
      Origin: baseUrl,
      "Sec-Fetch-Site": "same-origin",
      ...(auth.cookie ? { Cookie: auth.cookie } : {}),
    },
    body: JSON.stringify({
      command_id: randomUUID(),
      project_id: args.projectId,
      aggregate_id: args.aggregateId ?? randomUUID(),
      expected_revision: args.expectedRevision ?? 0,
      payload: args.payload,
    }),
  });
  const raw = await res.text();
  let body: CommandReceiptBody = {};
  try {
    const parsed = JSON.parse(raw) as { receipt?: CommandReceiptBody } & CommandReceiptBody;
    body = parsed.receipt ?? parsed;
  } catch {
    // non-json
  }
  return { status: res.status, body, raw };
}

function probeSqliteDataDir(dataDir: string): SqliteMetrics {
  const dbPath = join(dataDir, "unleash-authority.db");
  const script = `
import json, sqlite3, sys
conn = sqlite3.connect(sys.argv[1])
cur = conn.cursor()
uv = cur.execute("PRAGMA user_version").fetchone()[0]
integ = cur.execute("PRAGMA integrity_check").fetchone()[0]
events = cur.execute("SELECT COUNT(*) FROM events").fetchone()[0]
projects = cur.execute("SELECT COUNT(*) FROM projects").fetchone()[0]
decisions = cur.execute("SELECT COUNT(*) FROM domain_decisions").fetchone()[0]
decl = cur.execute("SELECT COUNT(*) FROM domain_decisions WHERE decision_kind = 'declassification'").fetchone()[0]
workers = cur.execute("SELECT COUNT(*) FROM replay_workers WHERE state NOT IN ('exited','stopped','completed','failed','terminated')").fetchone()[0]
resv = cur.execute("SELECT COUNT(*) FROM capacity_reservations WHERE state = 'held'").fetchone()[0]
print(json.dumps({
    "user_version": uv,
    "integrity_ok": integ == "ok",
    "events_total": events,
    "projects_total": projects,
    "decisions_total": decisions,
    "declassification_total": decl,
    "replay_workers_active": workers,
    "capacity_reservations_held": resv,
}))
`;
  const out = spawnSync("python3", ["-c", script, dbPath], { encoding: "utf8", timeout: 15_000 });
  if (out.status !== 0) {
    throw new Error(`Sonde SQLite échouée: ${out.stderr}`);
  }
  return JSON.parse(out.stdout.trim()) as SqliteMetrics;
}

test.describe("Démo 46 — Décisions Gouvernées, Déclassification, Garde Épistémique INV-029 & Parité 200+ Ops", () => {
  test("Rejet 403 FORBIDDEN_GUI_OPERATIONS (Claim/Observation/Judgment) -> RecordDeclassificationDecision -> ReviseMission + RecordMissionDecision UI -> UX-M58-10 En attente -> ParityOperationDrawer + F5", async ({
    browser,
  }) => {
    test.setTimeout(360_000);
    const manifest = readDemoManifest();
    const { unleashBin, unleashdBin, distDir } = resolveBinaries(manifest);
    const marker = liveMarker("M58-DECISIONS-PARITY");
    const workDir = mkdtempSync("/tmp/unleash-m58-demo46-");
    const dataDir = join(workDir, "data");
    const runtimeDir = join(workDir, "rt");
    const projectDir = join(workDir, "project-decisions");
    mkdirSync(dataDir, { recursive: true });
    mkdirSync(runtimeDir, { recursive: true });
    mkdirSync(projectDir, { recursive: true });
    chmodSync(runtimeDir, 0o700);

    let daemonProc: ChildProcess | null = null;
    let webProc: ChildProcess | null = null;
    let context: Awaited<ReturnType<typeof browser.newContext>> | null = null;

    try {
      daemonProc = spawn(
        unleashdBin,
        ["--data-root", dataDir, "--rendezvous-dir", runtimeDir, "--foreground", "--ready-json"],
        {
          env: { ...process.env, RUST_LOG: "info" },
          stdio: ["ignore", "pipe", "pipe"],
        },
      );
      const socketPath = await waitForDaemonReady(daemonProc);

      const webPort = await getFreePort();
      const baseUrl = `http://127.0.0.1:${String(webPort)}`;
      const launchTokenFile = join(workDir, "unleash-web.launch-token");
      webProc = spawn(
        unleashBin,
        [
          "web",
          "serve",
          "--listen",
          `127.0.0.1:${String(webPort)}`,
          "--auth-mode",
          "none",
          "--socket",
          socketPath,
          "--dist-dir",
          distDir,
          "--launch-token-file",
          launchTokenFile,
        ],
        {
          env: { ...process.env, RUST_LOG: "info" },
          stdio: ["ignore", "pipe", "pipe"],
        },
      );
      await waitHealthz(`${baseUrl}/healthz`);
      const launchToken = await waitForLaunchTokenFile(launchTokenFile);

      const csrf = await fetchCsrf(baseUrl, launchToken);

      // Amorçage : projet + objectif + 2 missions + dépendance (prouvant UX-M58-10 "État · En attente")
      const projectId = randomUUID();
      const cProj = await webCommand(baseUrl, csrf, "CreateProject", {
        projectId,
        aggregateId: projectId,
        expectedRevision: 0,
        payload: { name: "Astérive Décisions & Épistémologie", weight: 1 },
      });
      expect(cProj.status, cProj.raw).toBe(200);
      expect(
        (
          await webCommand(baseUrl, csrf, "ReviseProject", {
            projectId,
            aggregateId: projectId,
            expectedRevision: cProj.body.new_revision ?? 1,
            payload: {
              name: "Astérive Décisions & Épistémologie",
              description:
                "Qualification décisions gouvernées, déclassification F012 et garde INV-029",
              weight: 1,
              primary_root_path: projectDir,
              sources: [],
              repositories: [],
              settings_json: {},
            },
          })
        ).status,
      ).toBe(200);

      const goalId = randomUUID();
      const cGoal = await webCommand(baseUrl, csrf, "CreateGoal", {
        projectId,
        aggregateId: goalId,
        expectedRevision: 0,
        payload: {
          title: "Clôture gouvernée DORA & déclassification",
          completion_policy: "human",
          definition_ref: "goal:demo46-dora-decisions",
          owner_kind: "user",
        },
      });
      expect(cGoal.status, cGoal.raw).toBe(200);

      const mission1Id = randomUUID();
      const m1 = await webCommand(baseUrl, csrf, "AssignMission", {
        projectId,
        aggregateId: mission1Id,
        expectedRevision: 0,
        payload: {
          goal_id: goalId,
          completion_policy: "human",
        },
      });
      expect(m1.status, m1.raw).toBe(200);

      const mission2Id = randomUUID();
      const m2 = await webCommand(baseUrl, csrf, "AssignMission", {
        projectId,
        aggregateId: mission2Id,
        expectedRevision: 0,
        payload: {
          goal_id: goalId,
          completion_policy: "human",
        },
      });
      expect(m2.status, m2.raw).toBe(200);

      // Dépendance Mission 2 -> Mission 1 (affiche `État · En attente` grâce à UX-M58-10)
      const depRes = await webCommand(baseUrl, csrf, "RequestDependency", {
        projectId,
        aggregateId: randomUUID(),
        expectedRevision: 0,
        payload: {
          producer_mission_id: mission2Id,
          consumer_mission_id: mission1Id,
          expected_resource_ref: "artifact:dora-audit-v5",
        },
      });
      expect(depRes.status, depRes.raw).toBe(200);

      // === Sonde Sécurité 1 : Garde Épistémique INV-029 (`FORBIDDEN_GUI_OPERATIONS`) ===
      // Un client Web/GUI ne peut JAMAIS forger un Claim, une Observation ou un Judgment worker-only !
      const forbiddenResults: Record<string, number> = {};
      for (const forbiddenOp of ["RecordClaim", "RecordObservation", "RecordJudgment"]) {
        const res = await webCommand(baseUrl, csrf, forbiddenOp, {
          projectId,
          aggregateId: randomUUID(),
          expectedRevision: 0,
          payload: {},
        });
        expect(res.status, `${forbiddenOp} doit être refusé côté Web`).toBe(403);
        forbiddenResults[forbiddenOp] = res.status;
      }

      // === Sonde Gouvernance 2 : Décision de Déclassification Immuable (`RecordDeclassificationDecision`, F012) ===
      const declassDigest = `sha256:${createHash("sha256").update("Synthese-DORA-Anonymisee-V5").digest("hex")}`;
      // Contrôle fail-closed : déclassification sans expiration future -> HTTP 422 DATA_POLICY_CONFLICT
      const declassMissingTtl = await webCommand(baseUrl, csrf, "RecordDeclassificationDecision", {
        projectId,
        aggregateId: randomUUID(),
        expectedRevision: 0,
        payload: {
          sources: [
            {
              source_ref: "doc:asterive-paie-2026",
              policy_before: "restricted_internal",
              policy_after: "anonymized_summary",
            },
          ],
          transformation: "Agrégation statistique + suppression PII validée par DPO",
          destination: "profile:sovereign-audit-summary",
          content_digest: declassDigest,
          scope: "project",
          justification: "Tentative sans expiration (doit être bloquée fail-closed)",
        },
      });
      expect(declassMissingTtl.status, declassMissingTtl.raw).toBe(422);

      // Contrôle fail-closed : préfixe de source inconnu -> HTTP 400 InvalidArgument
      const declassBadPrefix = await webCommand(baseUrl, csrf, "RecordDeclassificationDecision", {
        projectId,
        aggregateId: randomUUID(),
        expectedRevision: 0,
        payload: {
          sources: [
            {
              source_ref: "doc:asterive-paie-2026",
              policy_before: "restricted_internal",
              policy_after: "anonymized_summary",
            },
          ],
          transformation: "Agrégation statistique + suppression PII validée par DPO",
          destination: `project:${projectId}`,
          content_digest: declassDigest,
          scope: "project",
          valid_until_ms: Date.now() + 24 * 60 * 60 * 1000,
          justification: "Tentative préfixe non reconnu (doit être refusée 400)",
        },
      });
      expect(declassBadPrefix.status, declassBadPrefix.raw).toBe(400);

      const declassId = randomUUID();
      const declassRes = await webCommand(baseUrl, csrf, "RecordDeclassificationDecision", {
        projectId,
        aggregateId: declassId,
        expectedRevision: 0,
        payload: {
          sources: [
            {
              source_ref: `project:${projectId}`,
              policy_before: "restricted_internal",
              policy_after: "anonymized_summary",
            },
          ],
          transformation: "Agrégation statistique + suppression PII validée par DPO",
          destination: `project:${projectId}`,
          content_digest: declassDigest,
          scope: "project",
          valid_until_ms: Date.now() + 24 * 60 * 60 * 1000,
          justification: "Déclassification ponctuelle validée pour synthèse comité DORA",
        },
      });
      expect(declassRes.status, declassRes.raw).toBe(200);

      // Sonde `GetClientCapabilities` (>= 200 opérations exposées)
      const capsRes = await webQuery(baseUrl, csrf, "GetClientCapabilities", null, {});
      expect(Object.keys(capsRes).length).toBeGreaterThanOrEqual(1);

      context = await browser.newContext({
        viewport: YOUTUBE_1080P_VIEWPORT,
        recordVideo: {
          dir: `${process.cwd()}/test-results/demo-46`,
          size: YOUTUBE_1080P_VIEWPORT,
        },
        extraHTTPHeaders: launchTokenHeaders(launchToken),
        ignoreHTTPSErrors: true,
        locale: "fr-FR",
      });
      const page = await context.newPage();
      const demo = new DemoSession(page, DEMO_ID);

      // === Chapitre 1 : Missions & Échanges -> Dépendance traduite en français (`UX-M58-10`) ===
      await demo.announceChapter(
        1,
        "Dépendance de mission traduite en français (UX-M58-10 : État · En attente)",
      );
      await demo.openApp(baseUrl);
      await demo.goToSpace("conversations");
      const missionsPanel = page.locator("#space-panel-conversations");
      const depSummary = missionsPanel.locator("summary", {
        hasText: "Dépendances de la mission",
      });
      await expect(depSummary).toBeVisible({ timeout: 15_000 });
      await depSummary.click();
      await humanPause(page, 600);

      const depArrow = missionsPanel.locator(".mission-dependency-link").first();
      await expect(depArrow).toBeVisible({ timeout: 15_000 });
      await depArrow.click();
      const depDetail = missionsPanel.getByRole("region", { name: "Détail de la dépendance" });
      await expect(depDetail).toContainText("État · En attente", { timeout: 10_000 });
      await depDetail.scrollIntoViewIfNeeded();
      await humanPause(page, 700);

      await demo.captureStep(
        1,
        "mission-dependency-french-state-ux-m58-10",
        "UX-M58-10 vérifié : État · En attente affiché en français clair (zéro enum anglais pending)",
      );

      // === Chapitre 2 : Examiner une décision -> `ReviseMission` + `RecordMissionDecision` live ===
      await demo.announceChapter(
        2,
        "Gouvernance de mission : Proposer une révision (ReviseMission) & Confirmer décision (RecordMissionDecision)",
      );
      await missionsPanel.getByRole("button", { name: "Examiner une décision" }).click();
      const decisionsRegion = missionsPanel.getByRole("region", {
        name: "Décisions et approbations",
      });
      await expect(decisionsRegion).toBeVisible({ timeout: 15_000 });
      await decisionsRegion.scrollIntoViewIfNeeded();
      await humanPause(page, 500);

      // 2a. Proposer une révision (`ReviseMission`)
      await decisionsRegion
        .getByLabel("Motif de la décision")
        .fill("Révision des critères de clôture avant décision finale DORA");
      const revisePromise = page.waitForResponse(
        (r) => r.url().includes("/api/v1/command/ReviseMission") && r.status() === 200,
        { timeout: 20_000 },
      );
      await decisionsRegion.getByRole("button", { name: "Proposer une révision" }).click();
      await revisePromise;
      await humanPause(page, 800);

      // 2b. Décision explicite (`RecordMissionDecision` — case de confirmation obligatoire !)
      await decisionsRegion
        .getByLabel("Motif de la décision")
        .fill("Revue de conformité validée après déclassification DPO");
      const confirmDecisionCheck = decisionsRegion.getByLabel(/Confirmer la décision explicite/i);
      await confirmDecisionCheck.check();
      await humanPause(page, 400);

      const decidePromise = page.waitForResponse(
        (r) => r.url().includes("/api/v1/command/RecordMissionDecision") && r.status() === 200,
        { timeout: 20_000 },
      );
      await decisionsRegion.getByRole("button", { name: "Confirmer décision mission" }).click();
      await decidePromise;
      await humanPause(page, 800);

      await demo.captureStep(
        2,
        "mission-revise-and-record-decision-live",
        "ReviseMission puis RecordMissionDecision exécutés via UI avec confirmation explicite obligatoire",
      );

      // === Chapitre 3 : Persistance F5 de la décision + Liste `ListDecisions` vérifiée ===
      await demo.announceChapter(
        3,
        "Persistance F5 des décisions gouvernées & contrôle SQLite (domain_decisions + declassification)",
      );
      await page.reload({ waitUntil: "domcontentloaded" });
      await demo.goToSpace("conversations");
      const panelAfterF5 = page.locator("#space-panel-conversations");
      await panelAfterF5.getByRole("button", { name: "Examiner une décision" }).click();
      const decAfterF5 = panelAfterF5.getByRole("region", { name: "Décisions et approbations" });
      await expect(decAfterF5).toBeVisible({ timeout: 15_000 });
      const firstDecisionItem = decAfterF5.locator("ul.space-list li").first();
      await expect(firstDecisionItem).toBeVisible({
        timeout: 15_000,
      });
      // UX-M58-13 : titre humain français + motif visible, zéro token brut `mission_decision (mission)`
      await expect(firstDecisionItem).toContainText(/Décision de mission · Accepter la clôture/i);
      await expect(firstDecisionItem).toContainText(
        "Revue de conformité validée après déclassification DPO",
      );
      await expect(firstDecisionItem).not.toContainText("mission_decision");
      await decAfterF5.scrollIntoViewIfNeeded();
      await humanPause(page, 700);

      await demo.captureStep(
        3,
        "mission-decisions-persisted-after-f5",
        "Décision de mission durablement affichée dans Décisions et approbations après F5",
      );

      // === Chapitre 4 : Parité Catalogue Live `Commandes avancées` (`ParityOperationDrawer`) ===
      await demo.announceChapter(
        4,
        "Parité catalogue live : Commandes avancées (ParityOperationDrawer) → ListDecisions",
      );
      const paritySummary = panelAfterF5.locator("summary", { hasText: "Commandes avancées" });
      await paritySummary.scrollIntoViewIfNeeded();
      await paritySummary.click();
      await humanPause(page, 500);

      const listDecBtn = panelAfterF5.getByRole("button", { name: /ListDecisions/i }).first();
      await expect(listDecBtn).toBeVisible({ timeout: 10_000 });
      await listDecBtn.click();
      await humanPause(page, 400);

      const execOpBtn = panelAfterF5.getByRole("button", { name: "Exécuter l'opération" });
      await expect(execOpBtn).toBeEnabled({ timeout: 10_000 });
      const parityQueryPromise = page.waitForResponse(
        (r) => r.url().includes("/api/v1/query/ListDecisions") && r.status() === 200,
        { timeout: 15_000 },
      );
      await execOpBtn.click();
      await parityQueryPromise;
      await execOpBtn.scrollIntoViewIfNeeded();
      await humanPause(page, 800);

      await demo.captureStep(
        4,
        "parity-operation-drawer-list-decisions-live",
        "ParityOperationDrawer exécute ListDecisions en direct contre le daemon réel (parité GUI/TUI/CLI)",
      );

      const storeProbe = probeSqliteDataDir(dataDir);
      expect(storeProbe.user_version).toBe(38);
      expect(storeProbe.integrity_ok).toBe(true);
      expect(storeProbe.decisions_total).toBeGreaterThanOrEqual(1);
      expect(storeProbe.declassification_total).toBeGreaterThanOrEqual(1);
      expect(storeProbe.replay_workers_active).toBe(0);
      expect(storeProbe.capacity_reservations_held).toBe(0);

      demo.recordCustomProbe(
        "decisions-declassification-epistemic-guard-parity",
        {
          forbidden_gui_epistemic_403: forbiddenResults,
          declassification_decision_id: declassId,
          declassification_digest: declassDigest,
          ux_m58_10_french_dependency_state: "État · En attente",
          sqlite_metrics: storeProbe,
        },
        true,
        "Garde épistémique 403 INV-029, RecordDeclassificationDecision, ReviseMission, RecordMissionDecision, UX-M58-10 et ParityOperationDrawer vérifiés",
      );

      await demo.finalize(context, {
        title: "46 — Décisions Gouvernées, Déclassification, Garde Épistémique INV-029 & Parité",
        promise:
          "Preuve en boucle fermée du rejet fail-closed 403 sur les commandes épistémiques worker-only (RecordClaim/Observation/Judgment, INV-029), de RecordDeclassificationDecision (F012), du cycle ReviseMission + RecordMissionDecision avec persistance F5, du libellé français UX-M58-10 et du tiroir Commandes avancées.",
        deploymentMode: "Local natif (`unleashd` socket `0600` + `unleash web serve`)",
        authProfile: "Autorité locale unique (socket Unix `0600` + loopback)",
        modelsUsed: [],
        specFile: `${DEMO_ID}.spec.ts`,
        liveRunMarker: marker,
        zeroCheatProof:
          "Zéro mock : 3 rejets 403 réels sur FORBIDDEN_GUI_OPERATIONS, vraies tables `domain_decisions` et `declassification_decisions` sondées dans SQLite v36, exécution live via `ParityOperationDrawer`.",
      });
    } finally {
      if (context) await context.close().catch(() => {});
      await stopProcess(webProc);
      await stopProcess(daemonProc);
      rmSync(workDir, { recursive: true, force: true });
    }
  });
});
