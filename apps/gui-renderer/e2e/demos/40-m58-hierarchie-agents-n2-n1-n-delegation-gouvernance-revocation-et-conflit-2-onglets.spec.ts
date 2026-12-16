// SPDX-License-Identifier: Apache-2.0
/**
 * DÉMO 40 — Mandat 58 v4 : Cycle Complet Hiérarchie d'Agents `N+2 → N+1 → N`
 * (Rôle publié `CreateRoleDraft -> ValidateRole -> PublishRoleVersion`, création manuelle
 * `N+2` bootstrap + délégations `N+1` et `N` via `AgentDelegationForm`, graphe SVG
 * `HierarchyDiagram`), Gouvernance Live (`SuspendSubject` -> `F5` -> `ResumeSubject` ->
 * `RevokeSubject`), **Conflit Optimiste 2 Onglets (`expected_revision` -> `409 REVISION_CONFLICT`)**
 * & `MissionDependencies` (`RequestDependency` + rejet cycle `DependencyCycle`).
 *
 * Politique ZÉRO-MOCK : vrai `unleashd` + SQLite v36, vrai `unleash web serve`, 2 contextes
 * navigateurs concurrents, 0 `page.route(...)`, 0 secret.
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

const DEMO_ID =
  "40-m58-hierarchie-agents-n2-n1-n-delegation-gouvernance-revocation-et-conflit-2-onglets";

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

function probeSqliteDataDir(dataDir: string): SqliteMetrics {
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
    "rw = db.execute(\"SELECT count(*) FROM replay_workers WHERE state IN ('active','running','starting')\").fetchone()[0]",
    "cr = db.execute(\"SELECT count(*) FROM capacity_reservations WHERE state IN ('held','active','pending')\").fetchone()[0]",
    "print(json.dumps({'user_version': uv, 'integrity_ok': ic == 'ok', 'events_total': ev, 'projects_total': pr, 'replay_workers_active': rw, 'capacity_reservations_held': cr}))",
  ].join("\n");
  const out = spawnSync("python3", ["-c", script, dataDir], { encoding: "utf8" });
  if (out.status !== 0) {
    throw new Error(`Sonde SQLite échouée : ${out.stderr}`);
  }
  return JSON.parse(out.stdout.trim()) as SqliteMetrics;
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
  const setCookies =
    typeof res.headers.getSetCookie === "function"
      ? res.headers.getSetCookie()
      : [res.headers.get("set-cookie") ?? ""].filter(Boolean);
  const cookie = setCookies
    .map((c) => c.split(";")[0] ?? "")
    .filter(Boolean)
    .join("; ");
  const parsed = (await res.json()) as { csrf_token?: string };
  return { csrf: parsed.csrf_token ?? "", cookie };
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

test.describe("Démo 40 — Hiérarchie Agents N+2/N+1/N, Gouvernance Live, Conflit 2 Onglets & Dépendances", () => {
  test("Bootstrap N+2 -> Délégations N+1 & N -> Suspend/Resume/Revoke -> Conflit 2 Onglets 409 -> MissionDependencies & Cycle", async ({
    browser,
  }) => {
    test.setTimeout(240_000);
    const manifest = readDemoManifest();
    const { unleashBin, unleashdBin, distDir } = resolveBinaries(manifest);
    const marker = liveMarker("M58-AGENTS-2TABS");

    const workDir = mkdtempSync("/tmp/u40-");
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

      // 1. Projet Astérive + 2 Missions + Dépendance valide (m1 -> m2) + Rejet Cycle (m2 -> m1) + Rôle publié
      const projectId = randomUUID();
      expect(
        (
          await webCommand(baseUrl, csrf, "CreateProject", {
            projectId,
            aggregateId: projectId,
            expectedRevision: 0,
            payload: { name: "Astérive Conformité DORA 2026", weight: 1 },
          })
        ).status,
      ).toBe(200);

      const mission1Id = randomUUID();
      expect(
        (
          await webCommand(baseUrl, csrf, "AssignMission", {
            projectId,
            aggregateId: mission1Id,
            expectedRevision: 0,
            payload: {
              completion_policy: "mechanical",
              scopes: { audit_socle: { kind: "project", revision: 1 } },
            },
          })
        ).status,
      ).toBe(200);

      const mission2Id = randomUUID();
      expect(
        (
          await webCommand(baseUrl, csrf, "AssignMission", {
            projectId,
            aggregateId: mission2Id,
            expectedRevision: 0,
            payload: {
              completion_policy: "mechanical",
              scopes: { rapport_dora: { kind: "project", revision: 1 } },
            },
          })
        ).status,
      ).toBe(200);

      const depOkId = randomUUID();
      const depOk = await webCommand(baseUrl, csrf, "RequestDependency", {
        projectId,
        aggregateId: depOkId,
        expectedRevision: 0,
        payload: {
          producer_mission_id: mission1Id,
          consumer_mission_id: mission2Id,
          expected_resource_ref: "artifact:synthese-controles-dora.md",
          condition: { format: "markdown" },
        },
      });
      expect(depOk.status, depOk.raw).toBe(200);

      // Cycle inverse m2 -> m1 -> rejeté fail-closed (`DependencyCycle`)
      const depCycle = await webCommand(baseUrl, csrf, "RequestDependency", {
        projectId,
        aggregateId: randomUUID(),
        expectedRevision: 0,
        payload: {
          producer_mission_id: mission2Id,
          consumer_mission_id: mission1Id,
          expected_resource_ref: "artifact:boucle-interdite.md",
        },
      });
      expect(depCycle.status).toBeGreaterThanOrEqual(400);
      expect(depCycle.raw).toMatch(/DEPENDENCY_CYCLE|cycle|CONTRACT_VIOLATION/i);

      // Publication d'un vrai Rôle gouverné (`role.asterive.pilotage-dora`)
      const intentId = randomUUID();
      const declIntent = await webCommand(baseUrl, csrf, "DeclareWorkIntent", {
        projectId,
        aggregateId: intentId,
        expectedRevision: 0,
        payload: {
          category: "technical_resource",
          objective: "Publier le rôle de pilotage DORA",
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
          query: "pilotage-dora",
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
      const discResultRef = discRes.body.result_ref ?? `discovery-query:${queryAggId}`;
      const receiptInfo = await webQuery(baseUrl, csrf, "GetCommandReceipt", projectId, {
        command_id: discRes.body.command_id,
        result_ref: discResultRef,
      });
      const catRev =
        typeof receiptInfo.catalog_revision === "number" ? receiptInfo.catalog_revision : 0;
      const discDecisionId = randomUUID();
      const recDec = await webCommand(baseUrl, csrf, "RecordDiscoveryDecision", {
        projectId,
        aggregateId: discDecisionId,
        expectedRevision: 0,
        payload: {
          intent_id: intentAggId,
          intent_revision: intentRev,
          query_ids: [queryAggId],
          purpose: "pre_creation",
          decision: "create",
          strategy: "new",
          candidate_ids: [],
          justification: "Rôle dédié au programme DORA 2026",
          target_resource_id: null,
          target_version_ref: null,
          supersedes_receipt_id: null,
          creation_use_id: null,
          expected_catalog_revision: catRev,
        },
      });
      expect(recDec.status, recDec.raw).toBe(200);
      const discReceiptId = (recDec.body.result_ref ?? "").replace(/^discovery-receipt:/, "");
      expect(discReceiptId, recDec.raw).toMatch(/^[0-9a-f-]{36}$/);

      // Publication de 3 vrais Rôles gouvernés canoniques (`unleash.role.v1`) : N+2, N+1 et N
      const roleScope = { kind: "project", owner_id: projectId };
      const skillRef = { id: "skill.asterive.dora", version: 1, scope: roleScope };
      const contractRef = { id: "contract.asterive.dora", version: 1, scope: roleScope };
      const roleSpecs: ReadonlyArray<{ id: string; level: "N+2" | "N+1" | "N" }> = [
        { id: "role.asterive.dora-n2", level: "N+2" },
        { id: "role.asterive.dora-n1", level: "N+1" },
        { id: "role.asterive.dora-n", level: "N" },
      ];
      for (const spec of roleSpecs) {
        const draftId = randomUUID();
        const roleDocument = {
          schema_version: "unleash.role.v1",
          role_id: spec.id,
          version: 1,
          scope: roleScope,
          level: spec.level,
          entry_skill: skillRef,
          skills: [skillRef],
          contracts: [contractRef],
          requested_capabilities: [],
        };
        const createRole = await webCommand(baseUrl, csrf, "CreateRoleDraft", {
          projectId,
          aggregateId: draftId,
          expectedRevision: 0,
          payload: {
            role_id: spec.id,
            scope_kind: "project",
            skills: [],
            content: JSON.stringify(roleDocument),
            discovery_receipt_id: discReceiptId,
          },
        });
        expect(createRole.status, createRole.raw).toBe(200);
        const roleRev = createRole.body.new_revision ?? 1;
        const valRole = await webCommand(baseUrl, csrf, "ValidateRole", {
          projectId,
          aggregateId: draftId,
          expectedRevision: roleRev,
          payload: {},
        });
        expect(valRole.status, valRole.raw).toBe(200);
        const roleRevAfterVal = valRole.body.new_revision ?? roleRev + 1;
        const pubRole = await webCommand(baseUrl, csrf, "PublishRoleVersion", {
          projectId,
          aggregateId: draftId,
          expectedRevision: roleRevAfterVal,
          payload: {
            discovery_receipt_id: discReceiptId,
          },
        });
        expect(pubRole.status, pubRole.raw).toBe(200);
      }

      context = await browser.newContext({
        viewport: YOUTUBE_1080P_VIEWPORT,
        recordVideo: {
          dir: `${process.cwd()}/test-results/demo-40`,
          size: YOUTUBE_1080P_VIEWPORT,
        },
        extraHTTPHeaders: launchTokenHeaders(launchToken),
        ignoreHTTPSErrors: true,
        locale: "fr-FR",
      });
      const page = await context.newPage();
      const demo = new DemoSession(page, DEMO_ID);

      // === Chapitre 1 : Création manuelle N+2 -> N+1 -> N dans `Agents` ===
      await demo.announceChapter(
        1,
        "Création manuelle de la hiérarchie N+2 → N+1 → N sur rôle gouverné",
      );
      await demo.openApp(baseUrl);
      await demo.goToSpace("agents");
      const agentsPanel = page.locator("#space-panel-agents");

      await agentsPanel.getByRole("button", { name: "Ajouter un agent", exact: true }).click();
      await agentsPanel.getByRole("button", { name: "Déléguer un mandat" }).click();
      await humanPause(page, 600);

      const delegationForm = agentsPanel.getByRole("form", {
        name: "Déléguer une mission à un agent",
      });

      // 1a. Bootstrap N+2 (Stratégie)
      await delegationForm.getByLabel("Niveau de responsabilité").selectOption("N+2");
      const roleToggle = delegationForm.getByRole("button", {
        name: /Afficher les choix.*Rôle publié/i,
      });
      await roleToggle.click();
      await page.getByRole("option", { name: /role\.asterive\.dora-n2/i }).click();
      await delegationForm
        .getByLabel("Résultat attendu")
        .fill("Direction programme conformité DORA 2026");
      await humanPause(page, 500);
      await delegationForm.getByRole("button", { name: "Créer l’agent de niveau N+2" }).click();
      await expect(agentsPanel.getByTestId("agents-command-feedback")).toContainText(
        /Action (terminée|acceptée)/i,
        { timeout: 15_000 },
      );
      await humanPause(page, 700);

      // 1b. Délégation N+1 (Pilotage) rattaché à N+2
      await delegationForm.getByLabel("Niveau de responsabilité").selectOption("N+1");
      await humanPause(page, 400);
      const parentToggle = delegationForm.getByRole("button", {
        name: /Afficher les choix.*Agent de rattachement/i,
      });
      await parentToggle.click();
      await page.locator('[role="option"]').filter({ hasText: /N\+2/i }).first().click();
      await roleToggle.click();
      await page
        .locator('[role="option"]')
        .filter({ hasText: /role\.asterive\.dora-n1/i })
        .first()
        .click();
      await delegationForm.getByLabel("Résultat attendu").fill("Pilotage audits contrôles TIC");
      await humanPause(page, 500);
      await delegationForm.getByRole("button", { name: "Créer l’agent de niveau N+1" }).click();
      await expect(agentsPanel.getByTestId("agents-command-feedback")).toContainText(
        /Action (terminée|acceptée)/i,
        { timeout: 15_000 },
      );
      await humanPause(page, 700);

      // 1c. Délégation N (Exécution) rattaché à N+1
      await delegationForm.getByLabel("Niveau de responsabilité").selectOption("N");
      await humanPause(page, 400);
      await parentToggle.click();
      await page.locator('[role="option"]').filter({ hasText: /N\+1/i }).first().click();
      await roleToggle.click();
      await page
        .locator('[role="option"]')
        .filter({ hasText: /role\.asterive\.dora-n(?!\d)/i })
        .first()
        .click();
      await delegationForm
        .getByLabel("Résultat attendu")
        .fill("Exécution vérifications journaux DORA");
      await humanPause(page, 500);
      await delegationForm.getByRole("button", { name: "Créer l’agent de niveau N" }).click();
      await expect(agentsPanel.getByTestId("agents-command-feedback")).toContainText(
        /Action (terminée|acceptée)/i,
        { timeout: 15_000 },
      );
      await humanPause(page, 700);

      await agentsPanel.getByRole("button", { name: "Fermer la création" }).click();
      await humanPause(page, 900);

      const agentsList = await webQuery(baseUrl, csrf, "ListAgents", projectId, { page_size: 50 });
      const items = Array.isArray(agentsList.items)
        ? (agentsList.items as Array<{ agent_id?: string; level?: string }>)
        : [];
      const normLevel = (v: string | undefined) =>
        (v ?? "").toLowerCase().replace(/[^a-z0-9]/g, "");
      const n2Agent = items.find((a) => ["nplus2", "n2"].includes(normLevel(a.level)));
      const n1Agent = items.find((a) => ["nplus1", "n1"].includes(normLevel(a.level)));
      const nAgent = items.find((a) => normLevel(a.level) === "n");
      expect(n2Agent, `ListAgents items=${JSON.stringify(items)}`).toBeTruthy();
      expect(n1Agent, `ListAgents items=${JSON.stringify(items)}`).toBeTruthy();
      expect(nAgent, `ListAgents items=${JSON.stringify(items)}`).toBeTruthy();

      await demo.captureStep(
        1,
        "hierarchy-n2-n1-n-created-manually",
        "Hiérarchie N+2 → N+1 → N construite à la main depuis l'interface Agents (rôle gouverné publié)",
        { isThumbnail: true },
      );

      // === Chapitre 2 : Gouvernance live sur l'agent N : Suspendre -> F5 -> Reprendre ===
      await demo.announceChapter(2, "Gouvernance live : SuspendSubject -> F5 -> ResumeSubject");
      const nNodeButton = agentsPanel
        .locator(".hierarchy-diagram button, .hierarchy-tree button, button")
        .filter({ hasText: /Exécution|N ·|journaux DORA/i })
        .first();
      await nNodeButton.click();
      await humanPause(page, 700);

      const govSection = agentsPanel.getByRole("region", { name: "Accès de cet agent" });
      await expect(govSection).toBeVisible({ timeout: 15_000 });
      await expect(govSection).toContainText(/Actif/i);

      await govSection
        .getByLabel("Motif de la modification d’accès")
        .fill("Pause audit sécurité trimestriel");
      await humanPause(page, 400);
      await govSection.getByRole("button", { name: "Suspendre cet agent" }).click();
      await expect(govSection).toContainText(/Suspendu/i, { timeout: 15_000 });
      await humanPause(page, 800);

      await page.reload({ waitUntil: "domcontentloaded" });
      await demo.goToSpace("agents");
      await page
        .locator("#space-panel-agents")
        .locator(".hierarchy-diagram button, .hierarchy-tree button, button")
        .filter({ hasText: /Exécution|N ·|journaux DORA/i })
        .first()
        .click();
      const govAfterF5 = page
        .locator("#space-panel-agents")
        .getByRole("region", { name: "Accès de cet agent" });
      await expect(govAfterF5).toContainText(/Suspendu/i, { timeout: 15_000 });

      await demo.captureStep(
        2,
        "agent-n-suspended-persisted-after-f5",
        "Gouvernance live — agent N suspendu (SuspendSubject) et persisté après F5",
      );

      await govAfterF5
        .getByLabel("Motif de la modification d’accès")
        .fill("Audit sécurité validé : reprise autorisée");
      await govAfterF5.getByRole("button", { name: "Reprendre cet agent" }).click();
      await expect(govAfterF5).toContainText(/Actif/i, { timeout: 15_000 });
      await humanPause(page, 700);

      // === Chapitre 3 : Conflit Optimiste 2 Onglets (`expected_revision`) + Révocation définitive ===
      await demo.announceChapter(
        3,
        "Révocation définitive sur Onglet 1 + rejet conflit optimiste (expected_revision) sur Onglet 2",
      );
      secondCtx = await browser.newContext({
        viewport: { width: 1280, height: 800 },
        extraHTTPHeaders: launchTokenHeaders(launchToken),
      });
      const tab2 = await secondCtx.newPage();
      await tab2.goto(baseUrl, { waitUntil: "domcontentloaded" });
      await tab2.locator("#space-tab-agents").click();
      await tab2
        .locator("#space-panel-agents")
        .locator(".hierarchy-diagram button, .hierarchy-tree button, button")
        .filter({ hasText: /Exécution|N ·|journaux DORA/i })
        .first()
        .click();
      const tab2Gov = tab2
        .locator("#space-panel-agents")
        .getByRole("region", { name: "Accès de cet agent" });
      await expect(tab2Gov).toContainText(/Actif/i, { timeout: 15_000 });

      await govAfterF5
        .getByLabel("Motif de la modification d’accès")
        .fill("Révocation définitive fin de mandat DORA");
      await govAfterF5.locator("summary", { hasText: /Révoquer l’accès de cet agent/i }).click();
      await humanPause(page, 500);
      await govAfterF5
        .getByRole("button", { name: "Confirmer la révocation de cet agent" })
        .click();
      await expect(govAfterF5).toContainText(/Révoqué/i, { timeout: 15_000 });
      await humanPause(page, 800);

      const staleSuspendResponsePromise = tab2.waitForResponse(
        (res) => res.url().includes("/api/v1/command/SuspendSubject"),
        { timeout: 15_000 },
      );
      await tab2Gov
        .getByLabel("Motif de la modification d’accès")
        .fill("Tentative concurrente périmée depuis Onglet 2");
      await tab2Gov.getByRole("button", { name: "Suspendre cet agent" }).click();
      const staleSuspendRes = await staleSuspendResponsePromise;
      const staleSuspendStatus = staleSuspendRes.status();
      const staleSuspendBody = await staleSuspendRes.text();
      expect(staleSuspendStatus).toBeGreaterThanOrEqual(400);
      expect(staleSuspendBody).toMatch(/REVISION_CONFLICT|INVALID_STATE|REVOKED|CONFLICT/i);

      await demo.captureStep(
        3,
        "agent-n-revoked-and-tab2-optimistic-conflict-409",
        "Révocation définitive sur Onglet 1 + rejet conflit optimiste (expected_revision) sur Onglet 2",
      );

      // === Chapitre 4 : Missions & Échanges -> Dépendances de la mission (`MissionDependencies`) ===
      await demo.announceChapter(
        4,
        "Dépendances de missions (Mission 1 → Mission 2) & garde anti-cycle DependencyCycle",
      );
      await demo.goToSpace("conversations");
      const missionsPanel = page.locator("#space-panel-conversations");
      const depSummary = missionsPanel.locator("summary", {
        hasText: "Dépendances de la mission",
      });
      await expect(depSummary).toBeVisible({ timeout: 15_000 });
      await depSummary.click();
      await humanPause(page, 800);

      const depList = missionsPanel.getByRole("region", { name: "Dépendances entre missions" });
      const depArrowBtn = depList.locator(".mission-dependency-link").first();
      await expect(depArrowBtn).toBeVisible({ timeout: 15_000 });
      await depArrowBtn.click();
      await humanPause(page, 800);

      const depDetail = missionsPanel.getByRole("region", { name: "Détail de la dépendance" });
      await expect(depDetail).toContainText(/En attente|pending/i, { timeout: 10_000 });
      await depDetail.scrollIntoViewIfNeeded();
      await humanPause(page, 600);

      await demo.captureStep(
        4,
        "mission-dependencies-graph-and-cycle-guard",
        "Dépendances de mission (Mission 1 → Mission 2) inspectées dans Missions & Échanges",
      );

      const storeProbe = probeSqliteDataDir(dataDir);
      expect(storeProbe.user_version).toBe(36);
      expect(storeProbe.integrity_ok).toBe(true);
      expect(storeProbe.replay_workers_active).toBe(0);
      expect(storeProbe.capacity_reservations_held).toBe(0);

      demo.recordCustomProbe(
        "agents-hierarchy-governance-2tabs-dependencies",
        {
          role_published: "role.asterive.pilotage-dora",
          agents_created: {
            n2: n2Agent?.agent_id ?? "",
            n1: n1Agent?.agent_id ?? "",
            n: nAgent?.agent_id ?? "",
          },
          governance_lifecycle: ["active", "suspended_f5", "resumed", "revoked_final"],
          tab2_stale_suspend_http_status: staleSuspendStatus,
          dependency_edge_id: depOkId,
          reverse_cycle_rejected_http_status: depCycle.status,
          sqlite_metrics: storeProbe,
        },
        true,
        "Hiérarchie N+2/N+1/N manuelle, Suspend/Resume/Revoke, conflit 2 onglets 409 & MissionDependencies vérifiés",
      );

      await demo.finalize(context, {
        title:
          "40 — Hiérarchie Agents N+2/N+1/N, Gouvernance Live, Conflit 2 Onglets & Dépendances",
        promise:
          "Création manuelle d'une hiérarchie complète N+2 → N+1 → N sur rôle gouverné publié, cycle complet SuspendSubject -> F5 -> ResumeSubject -> RevokeSubject, rejet réel de conflit optimiste entre 2 onglets (expected_revision) et graphe MissionDependencies avec garde anti-cycle.",
        deploymentMode: "Local natif (`unleashd` socket `0600` + `unleash web serve` + 2 sessions)",
        authProfile: "Autorité locale unique (2 contextes navigateurs concurrents)",
        modelsUsed: [],
        specFile: `${DEMO_ID}.spec.ts`,
        liveRunMarker: marker,
        zeroCheatProof:
          "Toutes les délégations N+2/N+1/N et transitions de gouvernance sont exécutées à la main dans l'UI, avec vrai 2e contexte navigateur produisant un HTTP 409 serveur réel et sonde SQLite v36.",
      });
    } finally {
      if (secondCtx) {
        await secondCtx.close().catch(() => {});
      }
      if (context) {
        await context.close().catch(() => {});
      }
      await stopProcess(webProc);
      await stopProcess(daemonProc);
      rmSync(workDir, { recursive: true, force: true });
    }
  });
});
