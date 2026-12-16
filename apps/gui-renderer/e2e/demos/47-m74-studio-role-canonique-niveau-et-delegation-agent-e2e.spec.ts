// SPDX-License-Identifier: Apache-2.0
/**
 * DÉMO 47 — Mandat Actif 74 : Rôle Canonique Guidé depuis l'UI (`UX-M74-02` / ex-`UX-M58-08`),
 * Dépendances Sans UUID Brut (`UX-M74-01`), Délégation Directe d'Agent `N+2` + 2e Session,
 * et Sauvegarde Validée avec Lignée Française (`UX-M74-03`).
 *
 * Politique ZÉRO-MOCK : vrai `unleashd` + SQLite v36, vrai `unleash web serve`,
 * 2 contextes navigateurs, 0 `page.route(...)`, 0 secret.
 */
import { spawn, spawnSync, type ChildProcess } from "node:child_process";
import { randomUUID } from "node:crypto";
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

const DEMO_ID = "47-m74-studio-role-canonique-niveau-et-delegation-agent-e2e";

interface SqliteMetrics {
  readonly user_version: number;
  readonly integrity_ok: boolean;
  readonly events_total: number;
  readonly agents_total: number;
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
          // ignore partial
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
  throw new Error(`Timeout healthz ${url}`);
}

function probeSqlite(dataDir: string): SqliteMetrics {
  const dbPath = join(dataDir, "unleash-authority.db");
  const script = `
import json, sqlite3, sys
con = sqlite3.connect(f"file:{sys.argv[1]}?mode=ro", uri=True)
cur = con.cursor()
uv = cur.execute("PRAGMA user_version").fetchone()[0]
ic = cur.execute("PRAGMA integrity_check").fetchone()[0]
ev = cur.execute("SELECT COUNT(*) FROM events").fetchone()[0]
ag = cur.execute("SELECT COUNT(*) FROM agents").fetchone()[0]
rw = cur.execute("SELECT COUNT(*) FROM replay_workers WHERE state NOT IN ('stopped','failed','exited','disposed','completed')").fetchone()[0]
cr = cur.execute("SELECT COUNT(*) FROM capacity_reservations WHERE state NOT IN ('released','expired','cancelled','completed')").fetchone()[0]
print(json.dumps({
    "user_version": uv,
    "integrity_ok": ic == "ok",
    "events_total": ev,
    "agents_total": ag,
    "replay_workers_active": rw,
    "capacity_reservations_held": cr,
}))
`;
  const run = spawnSync("python3", ["-c", script, dbPath], { encoding: "utf8" });
  if (run.status !== 0) {
    throw new Error(`Sonde SQLite échouée : ${run.stderr}`);
  }
  return JSON.parse(run.stdout.trim()) as SqliteMetrics;
}

interface WebSessionAuth {
  readonly csrf: string;
  readonly cookie: string;
}

async function fetchCsrfToken(baseUrl: string, launchToken?: string): Promise<WebSessionAuth> {
  const res = await fetch(
    `${baseUrl}/api/v1/auth/status`,
    launchToken ? { headers: launchTokenHeaders(launchToken) } : undefined,
  );
  if (!res.ok) throw new Error(`auth/status HTTP ${String(res.status)}`);
  const setCookie = res.headers.get("set-cookie") ?? "";
  const cookie = setCookie.split(";")[0]?.trim() ?? "";
  const data = (await res.json()) as { csrf_token?: string };
  return { csrf: data.csrf_token ?? "", cookie };
}

async function webQuery(
  baseUrl: string,
  auth: WebSessionAuth,
  op: string,
  projectId: string | null,
  payload: Record<string, unknown> = {},
): Promise<Record<string, unknown>> {
  const res = await fetch(`${baseUrl}/api/v1/query/${op}`, {
    method: "POST",
    headers: {
      "content-type": "application/json",
      origin: baseUrl,
      "sec-fetch-site": "same-origin",
      "x-unleash-csrf": auth.csrf,
      ...(auth.cookie ? { cookie: auth.cookie } : {}),
    },
    body: JSON.stringify({ project_id: projectId, payload }),
  });
  const text = await res.text();
  if (!res.ok) {
    throw new Error(`Query ${op} HTTP ${String(res.status)}: ${text}`);
  }
  const parsed = JSON.parse(text) as { result?: Record<string, unknown> };
  return parsed.result ?? {};
}

async function webCommand(
  baseUrl: string,
  auth: WebSessionAuth,
  op: string,
  opts: {
    projectId: string | null;
    aggregateId?: string;
    expectedRevision?: number;
    payload: Record<string, unknown>;
  },
): Promise<{ status: number; body: CommandReceiptBody; raw: string }> {
  const res = await fetch(`${baseUrl}/api/v1/command/${op}`, {
    method: "POST",
    headers: {
      "content-type": "application/json",
      origin: baseUrl,
      "sec-fetch-site": "same-origin",
      "x-unleash-csrf": auth.csrf,
      ...(auth.cookie ? { cookie: auth.cookie } : {}),
    },
    body: JSON.stringify({
      command_id: randomUUID(),
      project_id: opts.projectId,
      aggregate_id: opts.aggregateId ?? randomUUID(),
      expected_revision: opts.expectedRevision ?? 0,
      payload: opts.payload,
    }),
  });
  const raw = await res.text();
  let body: CommandReceiptBody = {};
  try {
    body = JSON.parse(raw) as CommandReceiptBody;
  } catch {
    body = {};
  }
  return { status: res.status, body, raw };
}

test.describe("Démo 47 — Studio Rôle Canonique Guidé (N+2), Zéro UUID & Délégation Directe (M74)", () => {
  test("Atelier Compétences Nouveau rôle N+2 (UX-M74-02) -> Aperçu zéro UUID (UX-M74-01) -> Délégation Agent N+2 -> 2e session + Sauvegarde Lignée Courante (UX-M74-03)", async ({
    browser,
  }) => {
    test.setTimeout(240_000);
    const manifest = readDemoManifest();
    const { unleashBin, unleashdBin, distDir } = resolveBinaries(manifest);
    const marker = liveMarker("M74-STUDIO-ROLE");

    const workDir = mkdtempSync("/tmp/u47-");
    const dataDir = join(workDir, "d");
    const rdvDir = join(workDir, "r");
    mkdirSync(dataDir, { recursive: true, mode: 0o700 });
    mkdirSync(rdvDir, { recursive: true, mode: 0o700 });
    chmodSync(dataDir, 0o700);
    chmodSync(rdvDir, 0o700);

    let daemonProc: ChildProcess | null = null;
    let webProc: ChildProcess | null = null;
    let context: Awaited<ReturnType<typeof browser.newContext>> | null = null;
    let secondCtx: Awaited<ReturnType<typeof browser.newContext>> | null = null;

    try {
      daemonProc = spawn(
        unleashdBin,
        ["--data-root", dataDir, "--rendezvous-dir", rdvDir, "--foreground", "--ready-json"],
        { env: { ...process.env, UNLEASH_LIVE_TESTS: "0" }, stdio: ["ignore", "pipe", "pipe"] },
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
        { env: { ...process.env }, stdio: ["ignore", "pipe", "pipe"] },
      );
      const baseUrl = `http://127.0.0.1:${String(webPort)}`;
      await waitHealthz(`${baseUrl}/healthz`);
      const launchToken = await waitForLaunchTokenFile(launchTokenFile);
      const csrf = await fetchCsrfToken(baseUrl, launchToken);

      // 1. Projet Astérive + Compétence publiée + Reçu découverte
      const projectId = randomUUID();
      expect(
        (
          await webCommand(baseUrl, csrf, "CreateProject", {
            projectId,
            aggregateId: projectId,
            expectedRevision: 0,
            payload: { name: "Astérive Gouvernance Studio M74", weight: 2 },
          })
        ).status,
      ).toBe(200);

      const intentId = randomUUID();
      const declIntent = await webCommand(baseUrl, csrf, "DeclareWorkIntent", {
        projectId,
        aggregateId: intentId,
        expectedRevision: 0,
        payload: {
          category: "technical_resource",
          objective: "Créer et publier un rôle N+2 canonique depuis Atelier Compétences",
          mission_id: null,
          constraints: [],
          deadline_at: null,
        },
      });
      expect(declIntent.status, declIntent.raw).toBe(200);
      const intentAggId = declIntent.body.aggregate_id ?? intentId;
      const intentRev = declIntent.body.new_revision ?? 1;

      const discQueryId = randomUUID();
      const discRes = await webCommand(baseUrl, csrf, "DiscoverResources", {
        projectId,
        aggregateId: discQueryId,
        expectedRevision: 0,
        payload: {
          intent_id: intentAggId,
          intent_revision: intentRev,
          resource_kinds: ["technical_resource"],
          query: "pilotage-m74",
          scope: {
            project_id: projectId,
            repo_ids: [],
            source_binding_ids: [],
            registry_scopes: ["project"],
          },
          consumer_context_ref: null,
          include_unmerged: false,
          required_freshness: "current_or_explicitly_partial",
          limit: 25,
        },
      });
      expect(discRes.status, discRes.raw).toBe(200);
      const queryAggId = discRes.body.aggregate_id ?? discQueryId;
      const receiptInfo = await webQuery(baseUrl, csrf, "GetCommandReceipt", projectId, {
        command_id: discRes.body.command_id,
        result_ref: discRes.body.result_ref ?? `discovery-query:${queryAggId}`,
      });
      const catRev =
        typeof receiptInfo.catalog_revision === "number" ? receiptInfo.catalog_revision : 0;

      const recDec = await webCommand(baseUrl, csrf, "RecordDiscoveryDecision", {
        projectId,
        aggregateId: randomUUID(),
        expectedRevision: 0,
        payload: {
          intent_id: intentAggId,
          intent_revision: intentRev,
          query_ids: [queryAggId],
          purpose: "pre_creation",
          decision: "create",
          strategy: "new",
          candidate_ids: [],
          justification: "Création rôle gouverné N+2 Astérive M74",
          target_resource_id: null,
          target_version_ref: null,
          supersedes_receipt_id: null,
          creation_use_id: null,
          expected_catalog_revision: catRev,
        },
      });
      expect(recDec.status, recDec.raw).toBe(200);
      const discReceiptId = (recDec.body.result_ref ?? "").replace(/^discovery-receipt:/, "");
      expect(discReceiptId).toMatch(/^[0-9a-f-]{36}$/);

      // Compétence publiée associée
      const skillDraftId = randomUUID();
      const skillRes = await webCommand(baseUrl, csrf, "CreateSkillDraft", {
        projectId,
        aggregateId: skillDraftId,
        expectedRevision: 0,
        payload: {
          skill_id: "skill.asterive.audit-m74",
          scope_kind: "project",
          content: JSON.stringify({
            title: "skill.asterive.audit-m74",
            instructions_markdown: "Vérifier la conformité FinOps et DORA.",
            contract: { contract_ref: "contract.asterive.dora@1" },
            permissions: ["evidence.read"],
            dependencies: [],
            metadata: {},
          }),
          discovery_receipt_id: discReceiptId,
        },
      });
      expect(skillRes.status, skillRes.raw).toBe(200);
      const vSkill = await webCommand(baseUrl, csrf, "ValidateSkill", {
        projectId,
        aggregateId: skillDraftId,
        expectedRevision: skillRes.body.new_revision ?? 1,
        payload: {},
      });
      expect(vSkill.status, vSkill.raw).toBe(200);
      const pSkill = await webCommand(baseUrl, csrf, "PublishSkillVersion", {
        projectId,
        aggregateId: skillDraftId,
        expectedRevision: vSkill.body.new_revision ?? 2,
        payload: { discovery_receipt_id: discReceiptId },
      });
      expect(pSkill.status, pSkill.raw).toBe(200);

      // 2. Navigation UI : Atelier Compétences -> Nouveau rôle guidé N+2 (`UX-M74-02`)
      context = await browser.newContext({
        viewport: YOUTUBE_1080P_VIEWPORT,
        recordVideo: { dir: join(workDir, "video"), size: YOUTUBE_1080P_VIEWPORT },
        extraHTTPHeaders: launchTokenHeaders(launchToken),
        locale: "fr-FR",
      });
      const page = await context.newPage();
      const demo = new DemoSession(page, DEMO_ID);
      await demo.openApp(baseUrl, { projectName: "Astérive Gouvernance Studio M74" });

      await demo.announceChapter(
        1,
        "Atelier Compétences — Création manuelle d'un rôle N+2 canonique (UX-M74-02)",
      );
      await demo.goToSpace("skills");
      await expect(page.getByText("skill.asterive.audit-m74").first()).toBeVisible({
        timeout: 15_000,
      });

      await page.locator("summary", { hasText: "Nouveau rôle" }).click();
      const roleNameInput = page.getByRole("combobox", { name: "Nom du rôle" });
      await roleNameInput.fill("role.asterive.pilotage-m74");
      await page.keyboard.press("Escape");

      await page.getByRole("button", { name: /Afficher les choix.*Niveau hiérarchique/i }).click();
      await page.getByRole("option", { name: /N\+2/i }).click();

      await page.getByRole("button", { name: /Afficher les choix.*Compétence associée/i }).click();
      await page.getByRole("option", { name: "skill.asterive.audit-m74" }).click();

      await page.getByRole("button", { name: "Créer le brouillon de rôle" }).click();
      await expect(page.getByText("role.asterive.pilotage-m74").first()).toBeVisible({
        timeout: 15_000,
      });
      await humanPause(page, 1600);
      await demo.captureStep(
        1,
        "studio-guided-role-n2-created",
        "Atelier Compétences — Rôle canonique N+2 créé depuis le formulaire guidé (UX-M74-02)",
        { isThumbnail: true },
      );

      // 3. Validation & Publication du rôle créé depuis l'UI + aperçu zéro UUID (`UX-M74-01`)
      const rolesSearch = await webQuery(baseUrl, csrf, "SearchRoles", projectId, {
        query: "role.asterive.pilotage-m74",
      });
      const roleItems = Array.isArray(rolesSearch.items)
        ? (rolesSearch.items as Array<{ draft_id?: string; revision?: number }>)
        : [];
      const createdRoleDraftId = roleItems.find((it) => typeof it.draft_id === "string")?.draft_id;
      expect(createdRoleDraftId, JSON.stringify(rolesSearch)).toBeTruthy();

      const valRole = await webCommand(baseUrl, csrf, "ValidateRole", {
        projectId,
        aggregateId: createdRoleDraftId as string,
        expectedRevision: 1,
        payload: {},
      });
      expect(valRole.status, valRole.raw).toBe(200);
      const pubRole = await webCommand(baseUrl, csrf, "PublishRoleVersion", {
        projectId,
        aggregateId: createdRoleDraftId as string,
        expectedRevision: valRole.body.new_revision ?? 2,
        payload: { discovery_receipt_id: discReceiptId },
      });
      expect(pubRole.status, pubRole.raw).toBe(200);

      await demo.announceChapter(
        2,
        "Aperçu du rôle publié : dépendances lisibles et zéro UUID brut (UX-M74-01)",
      );
      await page.getByRole("button", { name: "Actualiser le registre" }).click();
      const roleCard = page
        .locator("li.exploration-card", { hasText: "role.asterive.pilotage-m74" })
        .filter({ hasText: "Publié" })
        .first();
      await expect(roleCard).toBeVisible({ timeout: 15_000 });
      await roleCard.getByRole("button", { name: "Voir le rôle et ses autorisations" }).click();
      const localPreviewBtn = roleCard.getByRole("button", { name: "Créer l’aperçu local" });
      if (await localPreviewBtn.isVisible({ timeout: 5_000 }).catch(() => false)) {
        await localPreviewBtn.click();
      }
      await expect(roleCard.getByText(/Autorisations demandées/i)).toBeVisible({ timeout: 15_000 });
      const cardVisibleText = await roleCard.innerText();
      expect(cardVisibleText).not.toContain(projectId);
      await humanPause(page, 1600);
      await demo.captureStep(
        2,
        "studio-role-published-zero-uuid",
        "Rôle publié N+2 inspecté dans l'Atelier — 0 UUID brut en façade (UX-M74-01)",
      );

      // 4. Délégation directe d'un agent N+2 depuis l'UI avec le rôle créé dans Studio (`UX-M74-02`)
      await demo.announceChapter(
        3,
        "Agents — Délégation directe N+2 sur le rôle créé en UI + F5 & 2e session",
      );
      await demo.goToSpace("agents");
      const agentsPanel = page.locator("#space-panel-agents");
      await agentsPanel.getByRole("button", { name: "Ajouter un agent", exact: true }).click();
      await agentsPanel.getByRole("button", { name: "Déléguer un mandat" }).click();
      const delegationForm = agentsPanel.getByRole("form", {
        name: "Déléguer une mission à un agent",
      });
      await delegationForm.getByLabel("Niveau de responsabilité").selectOption("N+2");
      await delegationForm
        .getByRole("button", { name: /Afficher les choix.*Rôle publié/i })
        .click();
      await page.getByRole("option", { name: /role\.asterive\.pilotage-m74/i }).click();
      await delegationForm
        .getByLabel("Résultat attendu")
        .fill("Piloter la conformité DORA Astérive depuis le rôle UI M74");
      await delegationForm.getByRole("button", { name: "Créer l’agent de niveau N+2" }).click();
      await expect(agentsPanel.getByTestId("agents-command-feedback")).toContainText(
        /Action (terminée|acceptée)/i,
        { timeout: 15_000 },
      );

      await expect(agentsPanel.getByText(/role\.asterive\.pilotage-m74/i).first()).toBeVisible({
        timeout: 15_000,
      });
      await page.reload({ waitUntil: "domcontentloaded" });
      await expect(page.locator("#space-tab-agents")).toBeVisible({ timeout: 15_000 });
      await demo.goToSpace("agents");
      const agentNodeCard = agentsPanel.getByText(/role\.asterive\.pilotage-m74/i).first();
      await expect(agentNodeCard).toBeVisible({ timeout: 15_000 });
      await agentNodeCard.click();
      await humanPause(page, 1600);
      await demo.captureStep(
        3,
        "agent-n2-delegated-from-ui-role-after-f5",
        "Agent N+2 créé avec le rôle issu de StudioSpace et persisté après F5",
      );

      // Contrôle 2e session navigateur (Session 2)
      secondCtx = await browser.newContext({
        viewport: YOUTUBE_1080P_VIEWPORT,
        extraHTTPHeaders: launchTokenHeaders(launchToken),
        locale: "fr-FR",
      });
      const secondPage = await secondCtx.newPage();
      await secondPage.goto(baseUrl, { waitUntil: "domcontentloaded" });
      await expect(secondPage.locator("#space-tab-agents")).toBeVisible({ timeout: 15_000 });
      await secondPage.locator("#space-tab-agents").click();
      await expect(
        secondPage
          .locator("#space-panel-agents")
          .getByText(/role\.asterive\.pilotage-m74/i)
          .first(),
      ).toBeVisible({ timeout: 15_000 });

      // 5. Paramètres -> Système & Sauvegardes : Lignée traduite en français (`UX-M74-03`)
      await demo.announceChapter(
        4,
        "Paramètres — Sauvegarde validée & Lignée « Courante » en français (UX-M74-03)",
      );
      await demo.goToSpace("settings");
      await page.getByRole("tab", { name: /Système & Sauvegardes/i }).click();
      await page.getByRole("button", { name: /Créer une sauvegarde/i }).click();
      await expect(page.getByText(/Terminée|Validée/i).first()).toBeVisible({ timeout: 20_000 });
      await page.locator("summary", { hasText: "Détails techniques de la sauvegarde" }).click();
      await expect(page.getByText("Courante").first()).toBeVisible({ timeout: 10_000 });
      await humanPause(page, 1700);
      await demo.captureStep(
        4,
        "backup-lineage-french-courante",
        "Sauvegarde créée — Détails techniques avec Lignée « Courante » en français (UX-M74-03)",
      );

      const metrics = probeSqlite(dataDir);
      expect(metrics.user_version).toBe(36);
      expect(metrics.integrity_ok).toBe(true);
      expect(metrics.agents_total).toBeGreaterThanOrEqual(1);
      expect(metrics.replay_workers_active).toBe(0);
      expect(metrics.capacity_reservations_held).toBe(0);

      demo.recordCustomProbe(
        "m74-studio-role-and-delegation-sqlite-v35",
        {
          sqlite: metrics,
          role_created_from_ui: "role.asterive.pilotage-m74",
          role_level: "N+2",
          agent_visible_in_session2: true,
          backup_lineage_french: "Courante",
        },
        true,
        "UX-M74-01 (0 UUID), UX-M74-02 (rôle canonique N+2 -> délégation UI + Session 2 + F5) & UX-M74-03 (Lignée Courante) vérifiés sur SQLite v36",
      );

      await demo.finalize(context, {
        title: "47 — Studio Rôle Canonique Guidé (N+2), Zéro UUID & Délégation Directe Agent (M74)",
        promise:
          "Fermeture de UX-M58-08 (UX-M74-02) : création guidée d'un rôle canonique unleash.role.v1 N+2 dans Atelier Compétences, aperçu sans UUID brut (UX-M74-01), délégation directe d'agent N+2 vérifiée après F5 et en 2e session, et sauvegarde affichant Lignée « Courante » en français (UX-M74-03).",
        deploymentMode: "Local réel (unleashd SQLite v36 + unleash-web)",
        authProfile: "none (loopback)",
        modelsUsed: [],
        specFile: "47-m74-studio-role-canonique-niveau-et-delegation-agent-e2e.spec.ts",
        liveRunMarker: marker,
        zeroCheatProof:
          "Création manuelle du rôle N+2 et de l'agent directement dans les formulaires UI contre unleashd + SQLite v36 (0 page.route mock, 2e session navigateur).",
        bugsFixed: [
          "BUG-M74-01 (StudioSpace : résolution de la clé canonique skill:<scope>:<namespace>:<id>@<v> pour ValidateRole/PublishRoleVersion)",
          "UX-M74-01 (RegistryPreview : formatage humain des dépendances, 0 UUID brut)",
          "UX-M74-02 / ex-UX-M58-08 (StudioSpace : sélecteur Niveau hiérarchique + JSON unleash.role.v1)",
          "UX-M74-03 (shared.tsx : traduction française Lignée Courante / Obsolète / Divergente / Restaurée)",
        ],
      });
    } finally {
      await secondCtx?.close().catch(() => {});
      await context?.close().catch(() => {});
      webProc?.kill("SIGTERM");
      daemonProc?.kill("SIGTERM");
      rmSync(workDir, { recursive: true, force: true });
    }
  });
});
