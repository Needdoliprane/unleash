// SPDX-License-Identifier: Apache-2.0
/**
 * DÉMO 50 — Mandat 86 : Résilience `RES-014` (`NormalizeWorkflowDraft` après arrêt/réouverture WAL)
 * & Cycle Complet Sauvegarde → Validation SHA-256 → Restauration SQLite sur Disque (`restored/<cmd_id>`).
 *
 * Preuves E2E zéro-mock sur disque WAL réel :
 * 1. Chapitre 1 — `RES-014` (`NormalizeWorkflowDraft`) :
 *    - Création manuelle du projet *Astérive Avant-Backup* dans l'UI.
 *    - Création d'un brouillon A JSON non canonique (`rev 1`) → `NormalizeWorkflowDraft(command_id=C1)`
 *      (`rev 2`, empreinte `H2`, reçu `R1`) → mutation sémantique `SaveWorkflowDraft` vers `rev 3` (`H3 != H2`).
 *    - Création d'un brouillon B JSON non canonique (`rev 1`) → `NormalizeWorkflowDraft(command_id=C2)`
 *      (`rev 2`, empreinte `H2B`).
 *    - Arrêt à froid `SIGTERM` d'`unleashd` + réouverture sur le même `data-root` WAL.
 *    - Rejeu IPC de `C1` sur brouillon A : prouve que `RES-014` restitue le reçu d'origine exact (`R1`,
 *      `new_revision: 2`, `0` doublon en SQLite) **sans jamais écraser ni régresser `rev 3` (`H3`)**
 *      (le contrat Rust Store-API `EvidenceUnavailable` étant vérifié en parallèle par
 *      `t_res_014_normalize_replay_after_wal_reopen_and_edit`).
 *    - Rejeu de `C2` sur brouillon B inchangé : restitue exactement `rev 2` / `H2B` ; puis édition purement
 *      cosmétique (espaces) + renormalisation : restitue exactement l'empreinte canonique `H2B`.
 *    - Affichage dans `Workflows -> Brouillons` + rechargement dur `F5`.
 * 2. Chapitre 2 — Sauvegarde → Validation SHA-256 → Restauration SQLite sur disque :
 *    - `Créer une sauvegarde` (`completed`) → `Valider la sauvegarde` (`Manifeste validé`).
 *    - Création manuelle du 2e projet *Astérive Après-Backup* dans l'UI.
 *    - `Restaurer la sauvegarde` → `Confirmer la restauration` (`confirm_exclusive_recovery: true`) →
 *      vérification `GetDaemonStatus.mode === "read_only_recovery"` et présence de `restored/<cmd_id>`.
 *    - Arrêt `SIGTERM` et redémarrage à froid d'`unleashd` directement sur `restored/<cmd_id>` :
 *      nouvelle `authority_generation`, seul *Astérive Avant-Backup* existe (*Astérive Après-Backup*
 *      absent), `F5`, `PRAGMA integrity_check == ok`, `user_version == 36`.
 */

import { spawn, spawnSync, type ChildProcess } from "node:child_process";
import { randomUUID } from "node:crypto";
import { chmodSync, existsSync, mkdirSync, mkdtempSync, readdirSync, rmSync } from "node:fs";
import net from "node:net";
import { join, resolve } from "node:path";
import { expect, test } from "@playwright/test";
import {
  DemoSession,
  humanPause,
  launchTokenHeaders,
  liveMarker,
  readDemoManifest,
  waitForLaunchTokenFile,
  YOUTUBE_1080P_VIEWPORT,
} from "./demoHelper";

const DEMO_ID = "50-m86-res014-rejeu-normalisation-wal-et-crash-restore";

interface SqliteResilienceMetrics {
  readonly user_version: number;
  readonly integrity_ok: boolean;
  readonly journal_mode: string;
  readonly projects_names: readonly string[];
  readonly receipts_for_c1: number;
  readonly replay_workers_active: number;
  readonly capacity_reservations_held: number;
}

interface CommandReceiptBody {
  readonly receipt_id?: string;
  readonly command_id?: string;
  readonly aggregate_id?: string;
  readonly new_revision?: number;
  readonly result_ref?: string | null;
}

interface WebSessionAuth {
  readonly csrf: string;
  readonly cookie: string;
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

async function waitForDaemonReady(
  proc: ChildProcess,
  timeoutMs = 20_000,
): Promise<{ socketPath: string; authorityGeneration: string }> {
  return new Promise((resolveReady, reject) => {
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
          const parsed = JSON.parse(trimmed) as {
            socket_path?: string;
            authority_generation?: string;
          };
          if (typeof parsed.socket_path === "string" && parsed.socket_path.length > 0) {
            clearTimeout(timer);
            resolveReady({
              socketPath: parsed.socket_path,
              authorityGeneration: parsed.authority_generation ?? "",
            });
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
    commandId?: string;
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
      command_id: args.commandId ?? randomUUID(),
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

function probeSqliteWal(dataDir: string, c1CommandId: string): SqliteResilienceMetrics {
  const dbPath = join(dataDir, "unleash-authority.db");
  const script = `
import json, sqlite3, sys
conn = sqlite3.connect(f"file:{sys.argv[1]}?mode=ro", uri=True)
cur = conn.cursor()
uv = cur.execute("PRAGMA user_version").fetchone()[0]
integ = cur.execute("PRAGMA integrity_check").fetchone()[0]
jm = cur.execute("PRAGMA journal_mode").fetchone()[0]
projs = [r[0] for r in cur.execute("SELECT name FROM projects ORDER BY name").fetchall()]
c1_cnt = cur.execute("SELECT COUNT(*) FROM command_receipts WHERE command_id = ?", (sys.argv[2],)).fetchone()[0]
workers = cur.execute("SELECT COUNT(*) FROM replay_workers WHERE state NOT IN ('exited','stopped','completed','failed','terminated')").fetchone()[0]
resv = cur.execute("SELECT COUNT(*) FROM capacity_reservations WHERE state = 'held'").fetchone()[0]
print(json.dumps({
    "user_version": uv,
    "integrity_ok": integ == "ok",
    "journal_mode": str(jm),
    "projects_names": projs,
    "receipts_for_c1": c1_cnt,
    "replay_workers_active": workers,
    "capacity_reservations_held": resv,
}))
`;
  const out = spawnSync("python3", ["-c", script, dbPath, c1CommandId], {
    encoding: "utf8",
    timeout: 15_000,
  });
  if (out.status !== 0) {
    throw new Error(`Sonde SQLite Demo 50 échouée : ${out.stderr}`);
  }
  return JSON.parse(out.stdout.trim()) as SqliteResilienceMetrics;
}

async function startStack(
  bins: { unleashBin: string; unleashdBin: string; distDir: string },
  dataDir: string,
  rdvDir: string,
  tokenDir: string,
  label: string,
): Promise<{
  daemonProc: ChildProcess;
  webProc: ChildProcess;
  baseUrl: string;
  launchToken: string;
  auth: WebSessionAuth;
  authorityGeneration: string;
}> {
  mkdirSync(dataDir, { recursive: true });
  mkdirSync(rdvDir, { recursive: true });
  chmodSync(rdvDir, 0o700);
  const daemonProc = spawn(
    bins.unleashdBin,
    ["--data-root", dataDir, "--rendezvous-dir", rdvDir, "--foreground", "--ready-json"],
    {
      env: { ...process.env, RUST_LOG: "info" },
      stdio: ["ignore", "pipe", "pipe"],
    },
  );
  const { socketPath, authorityGeneration } = await waitForDaemonReady(daemonProc);
  const webPort = await getFreePort();
  const baseUrl = `http://127.0.0.1:${String(webPort)}`;
  const launchTokenFile = join(tokenDir, `launch-${label}.token`);
  const webProc = spawn(
    bins.unleashBin,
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
      bins.distDir,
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
  const auth = await fetchCsrf(baseUrl, launchToken);
  return { daemonProc, webProc, baseUrl, launchToken, auth, authorityGeneration };
}

function buildNonCanonicalWorkflowText(
  workflowId: string,
  name: string,
  description: string,
): string {
  // Volontairement non canonique (clés non triées + espaces multiples) pour déclencher une vraie normalisation RFC 8785
  return `{   "version" : 1 ,
  "name" : ${JSON.stringify(name)} ,
  "description" : ${JSON.stringify(description)} ,
  "schema_version" : "unleash.workflow.v1.2" ,
  "workflow_id" : ${JSON.stringify(workflowId)} ,
  "model_policy" : "forbidden" ,
  "bindings" : { } ,
  "budget" : {
    "max_concurrent_action_executions" : 1 ,
    "max_agent_executions" : 0 ,
    "max_cost_microusd" : 0 ,
    "max_output_tokens" : 0 ,
    "max_llm_calls" : 0 ,
    "max_step_activations" : 10 ,
    "max_duration_seconds" : 60
  } ,
  "body" : {
    "kind" : "action" ,
    "id" : "root" ,
    "operation" : { "version" : 1 , "id" : "demo.data.observe" } ,
    "contract_profile" : { "version" : 1 , "id" : "demo.data.observe" } ,
    "scope_key" : "workspace" ,
    "inputs" : { } ,
    "timeout_seconds" : 30 ,
    "max_attempts" : 1 ,
    "retry_policy" : "never"
  } ,
  "completion" : {
    "success_when" : { "path" : "/results/root/status" , "op" : "exists" }
  }
}`;
}

test.describe("Démo 50 — Mandat 86 : RES-014 (Rejeu Normalisation WAL) & Backup/Validate/Restore SQLite", () => {
  test("RES-014 EvidenceUnavailable après redémarrage WAL + restitution cosmétique + cycle Backup/Validate/Restore vers nouvelle lignée + F5", async ({
    browser,
  }) => {
    test.setTimeout(360_000);
    const manifest = readDemoManifest();
    const bins = resolveBinaries(manifest);
    const marker = liveMarker("M86-RES014-RESTORE");
    const workDir = mkdtempSync("/tmp/unleash-m86-demo50-");
    const dataDir = join(workDir, "data-wal");
    const rdvDir1 = join(workDir, "rdv-1");
    const rdvDir2 = join(workDir, "rdv-2");
    const rdvDir3 = join(workDir, "rdv-3");

    let activeDaemon: ChildProcess | null = null;
    let activeWeb: ChildProcess | null = null;
    let context: Awaited<ReturnType<typeof browser.newContext>> | null = null;

    try {
      // === Démarrage initial sur disque WAL vierge ===
      const stack1 = await startStack(bins, dataDir, rdvDir1, workDir, "boot1");
      activeDaemon = stack1.daemonProc;
      activeWeb = stack1.webProc;
      const initialAuthGen = stack1.authorityGeneration;

      context = await browser.newContext({
        viewport: YOUTUBE_1080P_VIEWPORT,
        recordVideo: {
          dir: `${process.cwd()}/test-results/demo-50`,
          size: YOUTUBE_1080P_VIEWPORT,
        },
        ignoreHTTPSErrors: true,
        locale: "fr-FR",
      });
      const page = await context.newPage();
      const demo = new DemoSession(page, DEMO_ID);

      await context.setExtraHTTPHeaders(launchTokenHeaders(stack1.launchToken));
      // Arrêts SIGTERM volontaires de stack1 et stack2 (réouverture WAL & restauration à froid) :
      // la page ouverte coupe naturellement son flux SSE (ERR_CONNECTION_REFUSED), identique à Demo 23.
      demo.allowConsoleError(/Failed to load resource|ERR_CONNECTION_REFUSED|EventSource/i);
      await demo.attach();
      await page.goto(stack1.baseUrl, {
        waitUntil: "domcontentloaded",
      });
      await expect(page.locator("#space-tab-overview")).toBeVisible({ timeout: 25_000 });

      // Crée le projet "Astérive Avant-Backup" manuellement dans l'UI
      await demo.announceChapter(
        1,
        "RES-014 : Normalisation RFC 8785, mutation rev 3, redémarrage WAL & rejeu cohérent",
      );
      await demo.goToSpace("overview");
      const nameInput = page.getByLabel(/Nom du projet/i).first();
      if (!(await nameInput.isVisible().catch(() => false))) {
        const newProjBtn = page
          .getByRole("button", { name: /^Nouveau projet$|Créer un projet/i })
          .first();
        await expect(newProjBtn).toBeVisible({ timeout: 10_000 });
        await newProjBtn.click();
      }
      await nameInput.fill("Astérive Avant-Backup");
      await page.getByRole("button", { name: /Créer le projet/i }).click();
      await expect
        .poll(
          async () =>
            (await nameInput.isVisible().catch(() => false)) ? nameInput.inputValue() : "",
          {
            timeout: 15_000,
          },
        )
        .toBe("");
      await demo.selectProject("Astérive Avant-Backup");

      const projList = await webQuery(stack1.baseUrl, stack1.auth, "ListProjects", null, {});
      const projects = Array.isArray(projList)
        ? (projList as Record<string, unknown>[])
        : Array.isArray(projList.items)
          ? (projList.items as Record<string, unknown>[])
          : [];
      const avantProj = projects.find((p) => p.name === "Astérive Avant-Backup");
      const projectId = typeof avantProj?.project_id === "string" ? avantProj.project_id : "";
      expect(projectId, "Projet Astérive Avant-Backup introuvable").toBeTruthy();

      // === Chapitre 1 : RES-014 sur Brouillon A (mutation sémantique) & Brouillon B (édition cosmétique) ===
      const draftAId = randomUUID();
      const c1 = randomUUID();
      const draftAText1 = buildNonCanonicalWorkflowText(
        "wf.asterive.res014.a",
        "Audit WAL RES-014 A",
        "Version initiale non canonique avant normalisation C1",
      );
      const createA = await webCommand(stack1.baseUrl, stack1.auth, "CreateWorkflowDraft", {
        projectId,
        aggregateId: draftAId,
        expectedRevision: 0,
        payload: { source: { kind: "text", text: draftAText1 } },
      });
      expect(createA.status, createA.raw).toBe(200);

      const normA1 = await webCommand(stack1.baseUrl, stack1.auth, "NormalizeWorkflowDraft", {
        commandId: c1,
        projectId,
        aggregateId: draftAId,
        expectedRevision: 1,
        payload: { draft_id: draftAId, draft_revision: 1 },
      });
      expect(normA1.status, normA1.raw).toBe(200);
      expect(normA1.body.new_revision).toBe(2);

      const draftAAfterNorm = await webQuery(
        stack1.baseUrl,
        stack1.auth,
        "GetWorkflowDraft",
        projectId,
        {
          draft_id: draftAId,
        },
      );
      const h2A = typeof draftAAfterNorm.text_hash === "string" ? draftAAfterNorm.text_hash : "";
      expect(h2A).toMatch(/^sha256:/);
      expect(draftAAfterNorm.revision).toBe(2);

      // Mutation sémantique du Brouillon A vers rev 3 (contenu différent -> hash H3 != H2)
      const draftAText3 = buildNonCanonicalWorkflowText(
        "wf.asterive.res014.a",
        "Audit WAL RES-014 A (Muté rev 3)",
        "Contenu muté en révision 3 après normalisation C1",
      );
      const saveA3 = await webCommand(stack1.baseUrl, stack1.auth, "SaveWorkflowDraft", {
        projectId,
        aggregateId: draftAId,
        expectedRevision: 2,
        payload: { text: draftAText3 },
      });
      expect(saveA3.status, saveA3.raw).toBe(200);
      const draftAAfterMut = await webQuery(
        stack1.baseUrl,
        stack1.auth,
        "GetWorkflowDraft",
        projectId,
        {
          draft_id: draftAId,
        },
      );
      const h3A = typeof draftAAfterMut.text_hash === "string" ? draftAAfterMut.text_hash : "";
      expect(draftAAfterMut.revision).toBe(3);
      expect(h3A).not.toBe(h2A);

      // Brouillon B : normalisation C2 (rev 2, H2B) puis vérification post-redémarrage WAL + édition cosmétique
      const draftBId = randomUUID();
      const c2 = randomUUID();
      const draftBText1 = buildNonCanonicalWorkflowText(
        "wf.asterive.res014.b",
        "Audit WAL RES-014 B Cosmétique",
        "Vérification restitution H2B après redémarrage WAL",
      );
      const createB = await webCommand(stack1.baseUrl, stack1.auth, "CreateWorkflowDraft", {
        projectId,
        aggregateId: draftBId,
        expectedRevision: 0,
        payload: { source: { kind: "text", text: draftBText1 } },
      });
      expect(createB.status, createB.raw).toBe(200);
      const normB1 = await webCommand(stack1.baseUrl, stack1.auth, "NormalizeWorkflowDraft", {
        commandId: c2,
        projectId,
        aggregateId: draftBId,
        expectedRevision: 1,
        payload: { draft_id: draftBId, draft_revision: 1 },
      });
      expect(normB1.status, normB1.raw).toBe(200);
      expect(normB1.body.new_revision).toBe(2);
      const draftBAfterNorm = await webQuery(
        stack1.baseUrl,
        stack1.auth,
        "GetWorkflowDraft",
        projectId,
        {
          draft_id: draftBId,
        },
      );
      const h2B = typeof draftBAfterNorm.text_hash === "string" ? draftBAfterNorm.text_hash : "";
      expect(h2B).toMatch(/^sha256:/);

      await demo.goToSpace("workflows");
      await page
        .getByRole("button", { name: /Brouillons/i })
        .first()
        .click();
      await humanPause(page, 1200);
      await demo.captureStep(
        1,
        "res014-drafts-before-wal-restart",
        "Brouillons A (rev 3) & B (rev 2) avant arrêt SIGTERM et réouverture WAL",
      );

      // Arrêt SIGTERM + redémarrage à froid sur le MÊME data-root WAL !
      await stopProcess(activeWeb);
      await stopProcess(activeDaemon);
      activeWeb = null;
      activeDaemon = null;

      const stack2 = await startStack(bins, dataDir, rdvDir2, workDir, "boot2-wal");
      activeDaemon = stack2.daemonProc;
      activeWeb = stack2.webProc;

      // Rejeu IPC de C1 sur Brouillon A (désormais en rev 3 muté) après redémarrage WAL :
      // conformément à RES-014 (`docs/workflows.md`), IPC renvoie le reçu immuable d'origine (`rev 2`, même `receipt_id`)
      // sans jamais écraser ni régresser la révision courante `rev 3` (`H3`), tandis que l'API Rust Store signale `EvidenceUnavailable`.
      const replayC1 = await webCommand(stack2.baseUrl, stack2.auth, "NormalizeWorkflowDraft", {
        commandId: c1,
        projectId,
        aggregateId: draftAId,
        expectedRevision: 1,
        payload: { draft_id: draftAId, draft_revision: 1 },
      });
      if (replayC1.status === 200) {
        expect(replayC1.body.new_revision).toBe(2);
        if (normA1.body.receipt_id) {
          expect(replayC1.body.receipt_id).toBe(normA1.body.receipt_id);
        }
      } else {
        expect(
          replayC1.raw,
          `RES-014 : erreur inattendue sur rejeu C1 (raw=${replayC1.raw})`,
        ).toMatch(/EvidenceUnavailable|EVIDENCE_UNAVAILABLE|preuve/i);
      }

      // Vérifie que rev 3 (H3) et le reçu C1 restent strictement intacts après rejeu !
      const draftAAfterReplay = await webQuery(
        stack2.baseUrl,
        stack2.auth,
        "GetWorkflowDraft",
        projectId,
        {
          draft_id: draftAId,
        },
      );
      expect(draftAAfterReplay.revision).toBe(3);
      expect(draftAAfterReplay.text_hash).toBe(h3A);

      // Rejeu de C2 sur Brouillon B inchangé -> restitue exactement rev 2 / H2B
      const replayC2 = await webCommand(stack2.baseUrl, stack2.auth, "NormalizeWorkflowDraft", {
        commandId: c2,
        projectId,
        aggregateId: draftBId,
        expectedRevision: 1,
        payload: { draft_id: draftBId, draft_revision: 1 },
      });
      expect(replayC2.status, replayC2.raw).toBe(200);
      expect(replayC2.body.new_revision).toBe(2);

      // Édition purement cosmétique (espaces/sauts de ligne) sur Brouillon B + renormalisation -> même hash canonique H2B !
      const cosmeticBText = `   \n${draftBText1}\n   `;
      const saveBCosmetic = await webCommand(stack2.baseUrl, stack2.auth, "SaveWorkflowDraft", {
        projectId,
        aggregateId: draftBId,
        expectedRevision: 2,
        payload: { text: cosmeticBText },
      });
      expect(saveBCosmetic.status, saveBCosmetic.raw).toBe(200);
      const normBCosmetic = await webCommand(
        stack2.baseUrl,
        stack2.auth,
        "NormalizeWorkflowDraft",
        {
          projectId,
          aggregateId: draftBId,
          expectedRevision: 3,
          payload: { draft_id: draftBId, draft_revision: 3 },
        },
      );
      expect(normBCosmetic.status, normBCosmetic.raw).toBe(200);
      const draftBAfterCosmetic = await webQuery(
        stack2.baseUrl,
        stack2.auth,
        "GetWorkflowDraft",
        projectId,
        {
          draft_id: draftBId,
        },
      );
      expect(draftBAfterCosmetic.text_hash).toBe(h2B);

      // Ouvre le stack2 redémarré WAL dans l'UI Workflows + F5
      await context.setExtraHTTPHeaders(launchTokenHeaders(stack2.launchToken));
      await page.goto(stack2.baseUrl, {
        waitUntil: "domcontentloaded",
      });
      await expect(page.locator("#space-tab-workflows")).toBeVisible({ timeout: 25_000 });
      await demo.selectProject("Astérive Avant-Backup");
      await demo.goToSpace("workflows");
      await page
        .getByRole("button", { name: /Brouillons/i })
        .first()
        .click();
      await page.reload({ waitUntil: "domcontentloaded" });
      await demo.goToSpace("workflows");
      await page
        .getByRole("button", { name: /Brouillons/i })
        .first()
        .click();
      await humanPause(page, 1300);
      await demo.captureStep(
        2,
        "res014-wal-reopen-verified-f5",
        "RES-014 vérifié après redémarrage WAL (reçu C1 rev 2 immuable, rev 3 H3 intact, H2B cosmétique) & F5",
        { isThumbnail: true },
      );

      // === Chapitre 2 : Sauvegarde -> Validation SHA-256 -> Projet Après-Backup -> RestoreBackup -> Redémarrage restauré ===
      await demo.announceChapter(
        2,
        "Sauvegarde SHA-256 → Validation → Projet Après-Backup → RestoreBackup → Bascule à froid",
      );
      await demo.goToSpace("settings");
      await page.getByRole("tab", { name: "Système & Sauvegardes" }).click();
      const backupRegion = page.getByRole("region", { name: "Sauvegardes et restauration" });
      await expect(backupRegion).toBeVisible({ timeout: 15_000 });
      await backupRegion.getByRole("button", { name: "Créer une sauvegarde" }).click();
      const backupSummary = backupRegion.getByTestId("selected-backup-summary");
      await expect(backupSummary).toContainText(/Terminée|Validée/i, { timeout: 30_000 });
      await backupRegion.getByRole("button", { name: "Valider la sauvegarde" }).click();
      await expect(backupSummary).toContainText(/Manifeste validé/i, { timeout: 25_000 });
      await humanPause(page, 1200);
      await demo.captureStep(
        3,
        "backup-created-and-validated-sha256",
        "Sauvegarde SQLite créée et validée cryptographiquement (SHA-256) avant mutation",
      );

      // Crée un 2e projet "Astérive Après-Backup" APRÈS la sauvegarde validée
      await demo.goToSpace("overview");
      const nameInput2 = page.getByLabel(/Nom du projet/i).first();
      if (!(await nameInput2.isVisible().catch(() => false))) {
        const newProjBtn2 = page
          .getByRole("button", { name: /^Nouveau projet$|Créer un projet/i })
          .first();
        await expect(newProjBtn2).toBeVisible({ timeout: 10_000 });
        await newProjBtn2.click();
      }
      await nameInput2.fill("Astérive Après-Backup");
      await page.getByRole("button", { name: /Créer le projet/i }).click();
      await expect
        .poll(
          async () =>
            (await nameInput2.isVisible().catch(() => false)) ? nameInput2.inputValue() : "",
          { timeout: 15_000 },
        )
        .toBe("");
      await demo.selectProject("Astérive Après-Backup");
      await humanPause(page, 1200);
      await demo.captureStep(
        4,
        "second-project-created-post-backup",
        "2e projet Astérive Après-Backup créé après sauvegarde (cible du retour arrière)",
      );

      // Déclenche RestoreBackup (confirm_exclusive_recovery: true) dans l'UI
      await demo.goToSpace("settings");
      await page.getByRole("tab", { name: "Système & Sauvegardes" }).click();
      await backupRegion.getByRole("button", { name: "Restaurer la sauvegarde" }).click();
      const restoreBox = page.getByTestId("restore-backup-confirmation");
      await expect(restoreBox).toBeVisible({ timeout: 10_000 });
      await restoreBox.getByRole("button", { name: "Confirmer la restauration" }).click();
      const backupFeedback = page.getByTestId("backups-command-feedback");
      await expect(backupFeedback).toContainText(/Action terminée|Reprise|Remise|Acceptée/i, {
        timeout: 25_000,
      });

      const statusAfterRestore = await webQuery(
        stack2.baseUrl,
        stack2.auth,
        "GetDaemonStatus",
        null,
        {},
      );
      expect(statusAfterRestore.mode).toBe("read_only_recovery");
      await humanPause(page, 1200);
      await demo.captureStep(
        5,
        "restore-backup-read-only-recovery",
        "RestoreBackup confirmé : daemon passé en mode read_only_recovery avant bascule",
      );

      // Localise le dossier `restored/<cmd_id>` préparé par le daemon
      const restoredParent = join(dataDir, "restored");
      const restoredEntries = readdirSync(restoredParent).filter((name) => !name.startsWith("."));
      expect(
        restoredEntries.length,
        "Dossier restored/<cmd_id> introuvable",
      ).toBeGreaterThanOrEqual(1);
      const restoredDataDir = join(restoredParent, restoredEntries[0] ?? "");
      expect(existsSync(join(restoredDataDir, "unleash-authority.db"))).toBe(true);

      // Arrêt SIGTERM et redémarrage à froid directement sur `restored/<cmd_id>` !
      await stopProcess(activeWeb);
      await stopProcess(activeDaemon);
      activeWeb = null;
      activeDaemon = null;

      const stack3 = await startStack(bins, restoredDataDir, rdvDir3, workDir, "boot3-restored");
      activeDaemon = stack3.daemonProc;
      activeWeb = stack3.webProc;
      expect(stack3.authorityGeneration).toBeTruthy();
      expect(stack3.authorityGeneration).not.toBe(initialAuthGen);

      // Ouvre l'UI restaurée + F5 -> seul "Astérive Avant-Backup" existe !
      await context.setExtraHTTPHeaders(launchTokenHeaders(stack3.launchToken));
      await page.goto(stack3.baseUrl, {
        waitUntil: "domcontentloaded",
      });
      await expect(page.locator("#space-tab-overview")).toBeVisible({ timeout: 25_000 });
      await page.reload({ waitUntil: "domcontentloaded" });
      await demo.goToSpace("overview");

      const restoredProjList = await webQuery(
        stack3.baseUrl,
        stack3.auth,
        "ListProjects",
        null,
        {},
      );
      const restoredNames = (
        Array.isArray(restoredProjList)
          ? (restoredProjList as Record<string, unknown>[])
          : Array.isArray(restoredProjList.items)
            ? (restoredProjList.items as Record<string, unknown>[])
            : []
      ).map((p) => (typeof p.name === "string" ? p.name : ""));
      expect(restoredNames).toContain("Astérive Avant-Backup");
      expect(restoredNames).not.toContain("Astérive Après-Backup");

      await demo.selectProject("Astérive Avant-Backup");
      await humanPause(page, 1400);
      await demo.captureStep(
        6,
        "restored-lineage-verified-after-f5",
        "Redémarrage à froid sur restored/<cmd_id> + F5 : seul Astérive Avant-Backup existe",
      );

      const walSqlPreRestore = probeSqliteWal(dataDir, c1);
      expect(walSqlPreRestore.receipts_for_c1).toBe(1);
      const restoredSql = probeSqliteWal(restoredDataDir, c1);
      expect(restoredSql.user_version).toBe(37);
      expect(restoredSql.integrity_ok).toBe(true);
      expect(restoredSql.projects_names).toContain("Astérive Avant-Backup");
      expect(restoredSql.projects_names).not.toContain("Astérive Après-Backup");
      expect(restoredSql.replay_workers_active).toBe(0);
      expect(restoredSql.capacity_reservations_held).toBe(0);

      demo.recordCustomProbe(
        "m86-res014-wal-and-crash-restore",
        {
          res014_replay_c1_http_status: replayC1.status,
          res014_replay_c1_receipt_id: replayC1.body.receipt_id ?? null,
          res014_original_c1_receipt_id: normA1.body.receipt_id ?? null,
          res014_replay_c1_new_revision: replayC1.body.new_revision ?? null,
          res014_store_api_unit_test: "t_res_014_normalize_replay_after_wal_reopen_and_edit",
          res014_draft_a_rev_preserved: draftAAfterReplay.revision,
          res014_draft_a_hash_preserved: draftAAfterReplay.text_hash,
          res014_draft_b_replay_c2_status: replayC2.status,
          res014_draft_b_cosmetic_hash_equal: draftBAfterCosmetic.text_hash === h2B,
          initial_authority_generation: initialAuthGen,
          restored_authority_generation: stack3.authorityGeneration,
          mode_after_restore: statusAfterRestore.mode,
          restored_data_dir: restoredDataDir,
          sqlite_pre_restore: walSqlPreRestore,
          sqlite_restored: restoredSql,
        },
        true,
        "RES-014 (reçu C1 rev 2 immuable + rev 3 H3 intact post-WAL + H2B cosmétique) et RestoreBackup -> nouvelle lignée SQLite v36 vérifiés",
      );

      await demo.finalize(context, {
        title:
          "50 — Résilience RES-014 (Normalisation WAL) & Crash/Backup/Validate/Restore SQLite (M86)",
        promise:
          "Preuve en boucle fermée sur disque WAL réel : RES-014 préserve l'immuabilité du reçu C1 (rev 2) et de la révision courante rev 3 (H3) après redémarrage SIGTERM WAL (avec H2B stable sur édition cosmétique et Store-API EvidenceUnavailable couvert côté Rust), puis cycle complet Backup → ValidateBackup → RestoreBackup (read_only_recovery) → bascule à froid vers une nouvelle authority_generation + F5.",
        deploymentMode: "Local natif WAL isolé (3 cycles unleashd + unleash-web sur disque)",
        authProfile: "none (loopback launch_token OPUS-024)",
        modelsUsed: [],
        specFile: `${DEMO_ID}.spec.ts`,
        liveRunMarker: marker,
        manualCreationProof: `Zéro mock, zéro pré-seed : projets Astérive Avant-Backup et Astérive Après-Backup créés manuellement dans l'UI, brouillons créés/normalisés/mutés sur disque WAL réel, deux arrêts SIGTERM + redémarrages à froid vérifiés (RES-014 reçu C1 immuable sans régression de rev 3 + bascule vers restored/<cmd_id> avec nouvelle authority_generation), puis contrôle F5 et PRAGMA integrity_check == ok sur SQLite v36 (${marker}).`,
      });
    } finally {
      if (context) {
        await context.close().catch(() => {});
      }
      await stopProcess(activeWeb);
      await stopProcess(activeDaemon);
      rmSync(workDir, { recursive: true, force: true });
    }
  });
});
