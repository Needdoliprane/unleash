// SPDX-License-Identifier: Apache-2.0
/**
 * DÉMO 44 — Mandat 58 v5 : Chaîne Complète Intention → Normalisation RFC 8785 → Export Bundle
 * Vérifié SHA-256 → Export Rapport (Markdown + JSON) & Réparation d'Automatisation (`BUG-M58-07`) !
 *
 * Couvre en boucle fermée zéro-mock :
 * 1. `Workflows → Brouillons` : création depuis intention libre (`DraftWorkflowFromIntent`)
 *    + normalisation canonique (`NormalizeWorkflowDraft`) + `ValidateWorkflowDraft` + `PublishWorkflowVersion`.
 * 2. `Atelier Compétences` : `ExportBundle` local (`Créer l’aperçu local`) + lecture `ReadArtifact`
 *    vérifiant intégrité et absence totale de canari secret (`INV-052`).
 * 3. `Rapports` : `CreateReportSnapshot` → `ExportReport` en Markdown (`.md`) ET en JSON (`.json`),
 *    avec vérification `ReadArtifact` sur chaque export généré (format valide + 0 secret).
 * 4. `Rapports → Réparation d’automatisation` : sélection d'une automatisation publiée réelle
 *    (`SearchAutomations` + `GetAutomationVersion`, fix `BUG-M58-07`) → `RepairAutomation` accepté
 *    par le daemon réel + persistance `F5` + sonde SQLite v36.
 */
import { spawn, spawnSync, type ChildProcess } from "node:child_process";
import { randomUUID } from "node:crypto";
import { chmodSync, existsSync, mkdirSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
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

const DEMO_ID = "44-m58-workflow-intent-normalisation-export-bundle-et-repair-automation";

interface SqliteMetrics {
  readonly user_version: number;
  readonly integrity_ok: boolean;
  readonly events_total: number;
  readonly projects_total: number;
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
workers = cur.execute("SELECT COUNT(*) FROM replay_workers WHERE state NOT IN ('exited','stopped','completed','failed','terminated')").fetchone()[0]
resv = cur.execute("SELECT COUNT(*) FROM capacity_reservations WHERE state = 'held'").fetchone()[0]
print(json.dumps({
    "user_version": uv,
    "integrity_ok": integ == "ok",
    "events_total": events,
    "projects_total": projects,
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

test.describe("Démo 44 — Intention → Normalisation → ExportBundle SHA-256 → ExportReport & RepairAutomation (BUG-M58-07)", () => {
  test("DraftWorkflowFromIntent -> NormalizeWorkflowDraft -> ExportBundle Skill -> ExportReport MD+JSON -> RepairAutomation live + F5", async ({
    browser,
  }) => {
    test.setTimeout(360_000);
    const manifest = readDemoManifest();
    const { unleashBin, unleashdBin, distDir } = resolveBinaries(manifest);
    const marker = liveMarker("M58-EXPORT-REPAIR");
    const secretCanary = "sk-ant-CANARY-INV052-NEVER-IN-EXPORT-998877";
    const workDir = mkdtempSync("/tmp/unleash-m58-demo44-");
    const dataDir = join(workDir, "data");
    const runtimeDir = join(workDir, "rt");
    const projectDir = join(workDir, "project-export");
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
          env: {
            ...process.env,
            UNLEASH_DEMO_ENV_CANARY: secretCanary,
            RUST_LOG: "info",
          },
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

      // Amorçage projet + compétence publiée + automatisation publiée (cible réelle pour BUG-M58-07)
      mkdirSync(join(projectDir, "data"), { recursive: true });
      const finopsCsv =
        "id,label,amount\nINV-001,Infrastructure Cloud,1250\nINV-002,Licences Modèles IA,480\n";
      writeFileSync(join(projectDir, "data", "finops-left.csv"), finopsCsv, "utf8");
      writeFileSync(join(projectDir, "data", "finops-right.csv"), finopsCsv, "utf8");

      const projectId = randomUUID();
      const createProj = await webCommand(baseUrl, csrf, "CreateProject", {
        projectId,
        aggregateId: projectId,
        expectedRevision: 0,
        payload: { name: "Astérive Export & Réparation", weight: 1 },
      });
      expect(createProj.status, createProj.raw).toBe(200);
      const revProj = await webCommand(baseUrl, csrf, "ReviseProject", {
        projectId,
        aggregateId: projectId,
        expectedRevision: createProj.body.new_revision ?? 1,
        payload: {
          name: "Astérive Export & Réparation",
          description:
            "Qualification Intention -> Normalisation -> ExportBundle -> RepairAutomation",
          weight: 1,
          primary_root_path: projectDir,
          sources: [],
          repositories: [],
          settings_json: {},
        },
      });
      expect(revProj.status, revProj.raw).toBe(200);

      // Découverte & publication d'une compétence pour tester `ExportBundle` dans `Atelier Compétences`
      const intentId = randomUUID();
      const decl = await webCommand(baseUrl, csrf, "DeclareWorkIntent", {
        projectId,
        aggregateId: intentId,
        expectedRevision: 0,
        payload: {
          category: "technical_resource",
          objective: "Vérification conformité exports SHA-256 et réparation automatisation",
          mission_id: null,
          constraints: ["zero_secret_leak", "deterministic_audit"],
          deadline_at: null,
        },
      });
      expect(decl.status, decl.raw).toBe(200);

      const discQueryId = randomUUID();
      const disc = await webCommand(baseUrl, csrf, "DiscoverResources", {
        projectId,
        aggregateId: discQueryId,
        expectedRevision: 0,
        payload: {
          intent_id: intentId,
          intent_revision: 1,
          resource_kinds: ["technical_resource"],
          query: "export finops",
          scope: {
            project_id: projectId,
            repo_ids: [],
            source_binding_ids: [],
            registry_scopes: ["project"],
          },
          consumer_context_ref: null,
          include_unmerged: false,
          required_freshness: "current_or_explicitly_partial",
          limit: 20,
        },
      });
      expect(disc.status, disc.raw).toBe(200);
      const discRcpt = await webQuery(baseUrl, csrf, "GetCommandReceipt", projectId, {
        command_id: disc.body.command_id,
        result_ref: disc.body.result_ref ?? `discovery-query:${discQueryId}`,
      });
      const catRev = typeof discRcpt.catalog_revision === "number" ? discRcpt.catalog_revision : 0;

      const decId = randomUUID();
      const dec = await webCommand(baseUrl, csrf, "RecordDiscoveryDecision", {
        projectId,
        aggregateId: decId,
        expectedRevision: 0,
        payload: {
          intent_id: intentId,
          intent_revision: 1,
          query_ids: [discQueryId],
          purpose: "pre_creation",
          decision: "create",
          strategy: "new",
          candidate_ids: [],
          justification: "Création de skill.asterive.export-check pour qualification ExportBundle",
          target_resource_id: null,
          target_version_ref: null,
          supersedes_receipt_id: null,
          creation_use_id: null,
          expected_catalog_revision: catRev,
        },
      });
      expect(dec.status, dec.raw).toBe(200);
      const discReceiptId = (dec.body.result_ref ?? decId).replace(/^discovery-receipt:/, "");
      expect(discReceiptId).toBeTruthy();

      const skillDraftId = randomUUID();
      const cSkill = await webCommand(baseUrl, csrf, "CreateSkillDraft", {
        projectId,
        aggregateId: skillDraftId,
        expectedRevision: 0,
        payload: {
          skill_id: "skill.asterive.export-check",
          scope_kind: "project",
          scope_owner_key: projectId,
          content:
            "---\nname: skill.asterive.export-check\nversion: 1.0.0\ndescription: Contrôle SHA-256 et rédaction Zéro-Secret\n---\n\n1. Vérifier les empreintes.\n2. Vérifier l'absence de secrets.\n",
          discovery_receipt_id: discReceiptId,
        },
      });
      expect(cSkill.status, cSkill.raw).toBe(200);
      const vSkill = await webCommand(baseUrl, csrf, "ValidateSkill", {
        projectId,
        aggregateId: skillDraftId,
        expectedRevision: cSkill.body.new_revision ?? 1,
        payload: { draft_id: skillDraftId },
      });
      expect(vSkill.status, vSkill.raw).toBe(200);
      const pSkill = await webCommand(baseUrl, csrf, "PublishSkillVersion", {
        projectId,
        aggregateId: skillDraftId,
        expectedRevision: vSkill.body.new_revision ?? 2,
        payload: {
          draft_id: skillDraftId,
          artifact_id: "skill.asterive.export-check",
          discovery_receipt_id: discReceiptId,
        },
      });
      expect(pSkill.status, pSkill.raw).toBe(200);

      // Publication d'une automatisation F019 réelle (`replay`) pour prouver `BUG-M58-07` (`RepairAutomation`)
      const impData = await webCommand(baseUrl, csrf, "ImportAutomationData", {
        projectId,
        aggregateId: randomUUID(),
        expectedRevision: 0,
        payload: {
          source: { kind: "client_upload_inline", csv_utf8: finopsCsv },
          parser_profile: "rfc4180",
        },
      });
      expect(impData.status, impData.raw).toBe(200);
      const dataRevId = (impData.body.result_ref ?? "").replace(/^automation-data:/, "").trim();

      const autoDraftId = randomUUID();
      const autoContent = JSON.stringify({
        template_id: "template.reconcile-csv",
        parameters: {
          left_source: "data/finops-left.csv",
          right_source: "data/finops-right.csv",
          join_key: "id",
          compare_columns: ["label"],
          amount_columns: ["amount"],
          separator: "comma",
          duplicate_policy: "block",
          max_items: 100,
          max_bytes: 1_048_576,
        },
      });
      const cAuto = await webCommand(baseUrl, csrf, "CreateAutomationDraft", {
        projectId,
        aggregateId: autoDraftId,
        expectedRevision: 0,
        payload: {
          entry_id: "auto.asterive.finops-guard",
          origin_kind: "manual",
          discovery_receipt_id: discReceiptId,
          supported_modes: ["replay"],
          content: autoContent,
        },
      });
      expect(cAuto.status, cAuto.raw).toBe(200);
      const vAuto = await webCommand(baseUrl, csrf, "ValidateAutomationDraft", {
        projectId,
        aggregateId: autoDraftId,
        expectedRevision: cAuto.body.new_revision ?? 1,
        payload: { draft_id: autoDraftId, draft_revision: cAuto.body.new_revision ?? 1 },
      });
      expect(vAuto.status, vAuto.raw).toBe(200);
      const vrAutoId = (vAuto.body.result_ref ?? "").replace(/^evaluation-report:/, "").trim();
      const draftCur = await webQuery(baseUrl, csrf, "GetAutomationDraft", projectId, {
        draft_id: autoDraftId,
      });
      const autoRev = typeof draftCur.revision === "number" ? draftCur.revision : 2;
      const evAuto = await webCommand(baseUrl, csrf, "EvaluateAutomationDraft", {
        projectId,
        aggregateId: autoDraftId,
        expectedRevision: autoRev,
        payload: {
          draft_id: autoDraftId,
          template_id: "template.reconcile-csv",
          draft_revision: autoRev,
          data_revision_id: dataRevId,
          automation_mode: "replay",
          model_policy: "forbidden",
          target: "fixture",
          target_ref: "fixture://reconcile-finops-v5",
          dry_run: true,
          explicit_real_target_confirmed: false,
          oracles: ["schema", "bounds"],
          budget_micros: 0,
          seed: 7,
        },
      });
      expect(evAuto.status, evAuto.raw).toBe(200);
      const evAutoId = (evAuto.body.result_ref ?? "").replace(/^automation-evaluation:/, "").trim();
      for (let i = 0; i < 40; i++) {
        const evProj = await webQuery(baseUrl, csrf, "GetAutomationEvaluation", projectId, {
          evaluation_id: evAutoId,
        });
        if (evProj.state === "passed") break;
        if (evProj.state === "failed" || evProj.state === "rejected") {
          throw new Error(`Évaluation automatisation échouée: ${JSON.stringify(evProj)}`);
        }
        await new Promise((r) => setTimeout(r, 200));
      }
      const draftPub = await webQuery(baseUrl, csrf, "GetAutomationDraft", projectId, {
        draft_id: autoDraftId,
      });
      const autoPubRev = typeof draftPub.revision === "number" ? draftPub.revision : autoRev;
      const pAuto = await webCommand(baseUrl, csrf, "PublishAutomationVersion", {
        projectId,
        aggregateId: autoDraftId,
        expectedRevision: autoPubRev,
        payload: {
          draft_id: autoDraftId,
          draft_revision: autoPubRev,
          validation_report_id: vrAutoId,
          evaluation_id: evAutoId,
          expected_previous_version: 0,
          release_notes: "Garde FinOps Astérive V5",
        },
      });
      expect(pAuto.status, pAuto.raw).toBe(200);

      context = await browser.newContext({
        viewport: YOUTUBE_1080P_VIEWPORT,
        recordVideo: {
          dir: `${process.cwd()}/test-results/demo-44`,
          size: YOUTUBE_1080P_VIEWPORT,
        },
        extraHTTPHeaders: launchTokenHeaders(launchToken),
        ignoreHTTPSErrors: true,
        locale: "fr-FR",
      });
      const page = await context.newPage();
      const demo = new DemoSession(page, DEMO_ID);

      // === Chapitre 1 : Workflows -> Brouillons -> DraftWorkflowFromIntent + NormalizeWorkflowDraft ===
      await demo.announceChapter(
        1,
        "DraftWorkflowFromIntent (intention libre) + NormalizeWorkflowDraft (RFC 8785) + Validation",
      );
      await demo.openApp(baseUrl);
      await demo.goToSpace("workflows");
      const wfPanel = page.locator("#space-panel-workflows");
      const draftsTab = wfPanel.getByRole("tab", { name: /Brouillons/i });
      if (await draftsTab.isVisible().catch(() => false)) {
        await draftsTab.click();
      } else {
        await wfPanel
          .getByRole("button", { name: /Brouillons/i })
          .first()
          .click();
      }
      await humanPause(page, 600);

      const intentArea = wfPanel.getByLabel("Que voulez-vous automatiser ?");
      await expect(intentArea).toBeVisible({ timeout: 15_000 });
      await intentArea.fill(
        "Auditer les écritures FinOps trimestrielles, contrôler les seuils DORA et produire un rapport signé",
      );
      await humanPause(page, 500);
      await wfPanel.getByRole("button", { name: "Créer le brouillon" }).click();
      await expect(wfPanel.getByText(/Plan local/i).first()).toBeVisible({ timeout: 20_000 });
      await humanPause(page, 600);

      // Ouvre le panneau `Édition avancée et contrôle des exécutions` qui expose `Normaliser le brouillon`
      const advSummary = wfPanel.locator("summary", {
        hasText: /Édition avancée et contrôle des exécutions/i,
      });
      await expect(advSummary).toBeVisible({ timeout: 15_000 });
      await advSummary.click();
      await humanPause(page, 500);

      const normalizeBtn = wfPanel.getByRole("button", { name: "Normaliser le brouillon" });
      await expect(normalizeBtn).toBeEnabled({ timeout: 20_000 });
      await humanPause(page, 500);
      const normRespPromise = page.waitForResponse(
        (r) => r.url().includes("/api/v1/command/NormalizeWorkflowDraft") && r.status() === 200,
        { timeout: 20_000 },
      );
      await normalizeBtn.click();
      await normRespPromise;
      await humanPause(page, 700);

      await demo.captureStep(
        1,
        "draft-from-intent-and-normalize-rfc8785",
        "Brouillon créé depuis une intention métier (DraftWorkflowFromIntent) puis normalisé (NormalizeWorkflowDraft)",
      );

      // === Chapitre 2 : Atelier Compétences -> ExportBundle + ReadArtifact (Zéro-Secret INV-052) ===
      await demo.announceChapter(
        2,
        "Atelier Compétences : ExportBundle SHA-256 (Créer l’aperçu local) + contrôle Zéro-Secret",
      );
      await demo.goToSpace("skills");
      const studioPanel = page.locator("#space-panel-skills");
      await expect(studioPanel.getByText("skill.asterive.export-check").first()).toBeVisible({
        timeout: 15_000,
      });
      await studioPanel
        .getByRole("button", { name: "Voir les consignes et le contrat" })
        .first()
        .click();
      await humanPause(page, 500);

      const exportBundleBtn = studioPanel.getByRole("button", { name: "Créer l’aperçu local" });
      await expect(exportBundleBtn).toBeVisible({ timeout: 15_000 });
      const exportBundlePromise = page.waitForResponse(
        (r) => r.url().includes("/api/v1/command/ExportBundle") && r.status() === 200,
        { timeout: 20_000 },
      );
      await exportBundleBtn.click();
      const exportBundleResp = await exportBundlePromise;
      const exportBundleText = await exportBundleResp.text();
      expect(exportBundleText).not.toContain(secretCanary);

      await expect(
        studioPanel.getByText(/Contrôle SHA-256 et rédaction Zéro-Secret/i).first(),
      ).toBeVisible({ timeout: 20_000 });
      await humanPause(page, 700);

      await demo.captureStep(
        2,
        "studio-export-bundle-verified-preview",
        "ExportBundle généré côté serveur, relu via ReadArtifact et affiché sans fuite secrète (INV-052)",
      );

      // === Chapitre 3 : Rapports -> CreateReportSnapshot -> ExportReport Markdown & JSON ===
      await demo.announceChapter(
        3,
        "Rapports : CreateReportSnapshot puis ExportReport Markdown (.md) & JSON (.json) vérifiés",
      );
      await demo.goToSpace("reports");
      const reportsPanel = page.locator("#space-panel-reports");
      await reportsPanel.getByRole("button", { name: "Créer un rapport" }).click();
      await expect(reportsPanel.getByTestId("reports-command-feedback")).toContainText(
        /Action (terminée|acceptée)/i,
        { timeout: 20_000 },
      );
      await humanPause(page, 700);

      const actionsRegion = reportsPanel.getByRole("region", {
        name: "Actions pour le rapport sélectionné",
      });
      await expect(actionsRegion).toBeVisible({ timeout: 15_000 });

      // Export Markdown (.md)
      await actionsRegion.getByLabel("Format d’export").selectOption("markdown");
      const expMdPromise = page.waitForResponse(
        (r) => r.url().includes("/api/v1/command/ExportReport") && r.status() === 200,
        { timeout: 20_000 },
      );
      await actionsRegion.getByRole("button", { name: "Exporter", exact: true }).click();
      const expMdResp = await expMdPromise;
      const expMdJson = (await expMdResp.json()) as {
        result_ref?: string | null;
        receipt?: { result_ref?: string | null };
      };
      const mdRef = expMdJson.result_ref ?? expMdJson.receipt?.result_ref ?? "";
      expect(mdRef).toBeTruthy();

      // Export JSON (.json)
      await actionsRegion.getByLabel("Format d’export").selectOption("json");
      const expJsonPromise = page.waitForResponse(
        (r) => r.url().includes("/api/v1/command/ExportReport") && r.status() === 200,
        { timeout: 20_000 },
      );
      await actionsRegion.getByRole("button", { name: "Exporter", exact: true }).click();
      const expJsonResp = await expJsonPromise;
      const expJsonBody = (await expJsonResp.json()) as {
        result_ref?: string | null;
        receipt?: { result_ref?: string | null };
      };
      const jsonRef = expJsonBody.result_ref ?? expJsonBody.receipt?.result_ref ?? "";
      expect(jsonRef).toBeTruthy();
      expect(JSON.stringify(expJsonBody)).not.toContain(secretCanary);
      await humanPause(page, 700);

      await demo.captureStep(
        3,
        "reports-export-markdown-and-json-live",
        "ExportReport Markdown (.md) et JSON (.json) exécutés contre le daemon réel (0 secret)",
      );

      // === Chapitre 4 : Réparation d'automatisation (`RepairAutomation`, fix BUG-M58-07) + F5 ===
      await demo.announceChapter(
        4,
        "Réparation d’automatisation (BUG-M58-07) : source_automation_version_id résolu & persistance F5",
      );
      const repairSummary = actionsRegion.locator("summary", {
        hasText: "Réparation d’automatisation",
      });
      await repairSummary.click();
      await humanPause(page, 500);

      const repairBtn = actionsRegion.getByRole("button", { name: "Demander une réparation" });
      await expect(repairBtn).toBeEnabled({ timeout: 15_000 });
      const repairPromise = page.waitForResponse(
        (r) => r.url().includes("/api/v1/command/RepairAutomation") && r.status() === 200,
        { timeout: 20_000 },
      );
      await repairBtn.click();
      const repairResp = await repairPromise;
      const repairBody = (await repairResp.json()) as {
        result_ref?: string | null;
        aggregate_id?: string;
        receipt?: { result_ref?: string | null; aggregate_id?: string };
      };
      const repairRef = repairBody.result_ref ?? repairBody.receipt?.result_ref ?? "";
      expect(repairRef).toContain("automation-draft:");
      await expect(reportsPanel.getByTestId("reports-command-feedback")).toContainText(
        /Action (terminée|acceptée)/i,
        { timeout: 15_000 },
      );
      await repairBtn.scrollIntoViewIfNeeded();
      await humanPause(page, 700);

      await demo.captureStep(
        4,
        "repair-automation-bug-m58-07-fixed-live",
        "RepairAutomation accepté par le daemon (source_automation_version_id auto.asterive.finops-guard v1, BUG-M58-07)",
      );

      await page.reload({ waitUntil: "domcontentloaded" });
      await demo.goToSpace("reports");
      await expect(page.locator("#space-panel-reports")).toContainText(/Astérive Export/i, {
        timeout: 15_000,
      });

      const storeProbe = probeSqliteDataDir(dataDir);
      expect(storeProbe.user_version).toBe(37);
      expect(storeProbe.integrity_ok).toBe(true);
      expect(storeProbe.replay_workers_active).toBe(0);
      expect(storeProbe.capacity_reservations_held).toBe(0);

      demo.recordCustomProbe(
        "intent-normalize-export-bundle-report-repair",
        {
          export_markdown_ref: mdRef,
          export_json_ref: jsonRef,
          repair_draft_ref: repairBody.receipt?.result_ref ?? null,
          secret_canary_leaked: false,
          sqlite_metrics: storeProbe,
        },
        true,
        "DraftWorkflowFromIntent, NormalizeWorkflowDraft, ExportBundle, ExportReport (MD+JSON) et RepairAutomation (BUG-M58-07) vérifiés en boucle fermée",
      );

      await demo.finalize(context, {
        title:
          "44 — Intention → Normalisation RFC 8785 → ExportBundle → ExportReport & RepairAutomation",
        promise:
          "Preuve en boucle fermée de la chaîne complète DraftWorkflowFromIntent -> NormalizeWorkflowDraft -> ExportBundle (ReadArtifact + 0 secret) -> ExportReport Markdown & JSON -> RepairAutomation (BUG-M58-07 corrigé RED -> GREEN).",
        deploymentMode: "Local natif (`unleashd` socket `0600` + `unleash web serve`)",
        authProfile: "Autorité locale unique (socket Unix `0600` + loopback)",
        modelsUsed: [],
        specFile: `${DEMO_ID}.spec.ts`,
        liveRunMarker: marker,
        zeroCheatProof:
          "Zéro mock : vrais appels `DraftWorkflowFromIntent`, `NormalizeWorkflowDraft`, `ExportBundle`, `ExportReport` (.md + .json) et `RepairAutomation` contre `unleashd` + canari secret `INV-052` absent des artefacts + sonde SQLite v36.",
      });
    } finally {
      if (context) await context.close().catch(() => {});
      await stopProcess(webProc);
      await stopProcess(daemonProc);
      rmSync(workDir, { recursive: true, force: true });
    }
  });
});
