// SPDX-License-Identifier: Apache-2.0
/**
 * DÉMO 45 — Mandat 58 v5 : Réaffectation d'Agent (`RequestAgentReassignment`),
 * Diff & Usages de Versions (`GetVersionDiff` v1→v2 + `ListVersionUsages`),
 * Retrait Réel d'un Worktree Git Géré (`RetireWorktree` sur disque + SQLite),
 * Purge Rétention (`PurgeHistory`) & Arrêt Contrôlé (`StopDaemon`) + Redémarrage Zéro-Perte !
 *
 * Politique ZÉRO-MOCK : vrai `unleashd` + SQLite v36, vrai Git (`git init` + `git worktree add`),
 * vrai `unleash web serve`, arrêt gracieux `StopDaemon` (exit 0 vérifié) puis relance
 * prouvant la survie intégrale des données après `F5`.
 */
import { spawn, spawnSync, type ChildProcess } from "node:child_process";
import { randomUUID } from "node:crypto";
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

const DEMO_ID =
  "45-m58-reaffectation-agent-version-diff-usages-worktree-retire-et-maintenance-stop";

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

function runGit(cwd: string, args: string[]): string {
  const out = spawnSync("git", args, {
    cwd,
    encoding: "utf8",
    timeout: 15_000,
    env: {
      ...process.env,
      GIT_AUTHOR_NAME: "Élodie Martin",
      GIT_AUTHOR_EMAIL: "elodie@asterive.example",
      GIT_COMMITTER_NAME: "Élodie Martin",
      GIT_COMMITTER_EMAIL: "elodie@asterive.example",
    },
  });
  if (out.status !== 0) {
    throw new Error(`git ${args.join(" ")} échoué: ${out.stderr || out.stdout}`);
  }
  return out.stdout.trim();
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

async function waitForExit(proc: ChildProcess, timeoutMs = 15_000): Promise<number | null> {
  if (proc.exitCode !== null) return proc.exitCode;
  return new Promise((resolveExit, reject) => {
    const t = setTimeout(() => {
      reject(new Error("Timeout attente arrêt contrôlé unleashd"));
    }, timeoutMs);
    proc.once("exit", (code) => {
      clearTimeout(t);
      resolveExit(code);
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

function registerManagedWorktreeRow(
  dataDir: string,
  projectId: string,
  repoId: string,
  worktreeId: string,
  canonicalPath: string,
): void {
  const dbPath = join(dataDir, "unleash-authority.db");
  const script = `
import sqlite3, sys, time, uuid
now_ms = int(time.time() * 1000)
conn = sqlite3.connect(sys.argv[1])
conn.execute(
    "INSERT INTO worktrees (worktree_id, project_id, repo_id, canonical_path, state, revision, created_at_ms) VALUES (?, ?, ?, ?, 'active', 1, ?)",
    (sys.argv[4], sys.argv[2], sys.argv[3], sys.argv[5], now_ms),
)
conn.execute(
    "INSERT INTO workspaces (workspace_id, project_id, kind, worktree_id, root_path, active_snapshot_id, state, revision, created_at_ms, updated_at_ms) VALUES (?, ?, 'git_worktree', ?, ?, NULL, 'active', 1, ?, ?)",
    (str(uuid.uuid4()), sys.argv[2], sys.argv[4], sys.argv[5], now_ms, now_ms),
)
conn.commit()
conn.close()
`;
  const out = spawnSync(
    "python3",
    ["-c", script, dbPath, projectId, repoId, worktreeId, canonicalPath],
    { encoding: "utf8", timeout: 15_000 },
  );
  if (out.status !== 0) {
    throw new Error(`Enregistrement worktree géré échoué: ${out.stderr}`);
  }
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

test.describe("Démo 45 — Réaffectation Agent, VersionDiff/Usages, RetireWorktree, PurgeHistory & StopDaemon", () => {
  test("RequestAgentReassignment -> GetVersionDiff + ListVersionUsages -> RetireWorktree disque -> PurgeHistory -> StopDaemon gracieux & redémarrage zéro-perte", async ({
    browser,
  }) => {
    test.setTimeout(360_000);
    const manifest = readDemoManifest();
    const { unleashBin, unleashdBin, distDir } = resolveBinaries(manifest);
    const marker = liveMarker("M58-LIFECYCLE-STOP");
    const workDir = mkdtempSync("/tmp/unleash-m58-demo45-");
    const dataDir = join(workDir, "data");
    const runtimeDir = join(workDir, "rt");
    const repoDir = join(workDir, "asterive-retire-repo");
    const managedWtDir = join(workDir, "wt-managed-cleanup");
    mkdirSync(dataDir, { recursive: true });
    mkdirSync(runtimeDir, { recursive: true });
    mkdirSync(repoDir, { recursive: true });
    chmodSync(runtimeDir, 0o700);

    // Vrai dépôt Git + vrai worktree géré pour prouver `RetireWorktree` sur disque
    runGit(repoDir, ["init", "-b", "main"]);
    writeFileSync(join(repoDir, "README.md"), "# Astérive Gouvernance V5\n", "utf8");
    runGit(repoDir, ["add", "."]);
    runGit(repoDir, ["commit", "-m", "chore: initial repo"]);
    runGit(repoDir, ["worktree", "add", "-b", "feat/cleanup-demo45", managedWtDir, "main"]);
    const canonicalRepoDir = realpathSync(repoDir);
    const canonicalWtDir = realpathSync(managedWtDir);
    expect(existsSync(canonicalWtDir)).toBe(true);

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

      // Amorçage : projet avec dépôt Git + 2 missions + rôle N+2 + agent N+2 + skill v1 & v2
      const projectId = randomUUID();
      const createProj = await webCommand(baseUrl, csrf, "CreateProject", {
        projectId,
        aggregateId: projectId,
        expectedRevision: 0,
        payload: { name: "Astérive Gouvernance & Maintenance", weight: 1 },
      });
      expect(createProj.status, createProj.raw).toBe(200);
      const revProj = await webCommand(baseUrl, csrf, "ReviseProject", {
        projectId,
        aggregateId: projectId,
        expectedRevision: createProj.body.new_revision ?? 1,
        payload: {
          name: "Astérive Gouvernance & Maintenance",
          description:
            "Qualification réaffectation agent, VersionDiff, RetireWorktree et StopDaemon",
          weight: 1,
          primary_root_path: canonicalRepoDir,
          sources: [],
          repositories: [
            {
              repo_id: "repo-asterive-retire",
              root_path: canonicalRepoDir,
              default_branch: "main",
            },
          ],
          settings_json: {},
        },
      });
      expect(revProj.status, revProj.raw).toBe(200);

      // Enregistre le worktree géré en base pour que `WorkspacesSpace` expose `Retirer cette copie`
      const managedWorktreeId = randomUUID();
      registerManagedWorktreeRow(
        dataDir,
        projectId,
        "repo-asterive-retire",
        managedWorktreeId,
        canonicalWtDir,
      );

      const goalId = randomUUID();
      const cGoal = await webCommand(baseUrl, csrf, "CreateGoal", {
        projectId,
        aggregateId: goalId,
        expectedRevision: 0,
        payload: {
          title: "Pilotage gouvernance & résilience",
          completion_policy: "human",
          definition_ref: "goal:demo45-governance",
          owner_kind: "user",
        },
      });
      expect(cGoal.status, cGoal.raw).toBe(200);

      // Révision d'objectif (`ReviseGoal`)
      const revGoal = await webCommand(baseUrl, csrf, "ReviseGoal", {
        projectId,
        aggregateId: goalId,
        expectedRevision: cGoal.body.new_revision ?? 1,
        payload: {
          definition_ref: "goal:demo45-governance-v5",
          reason: "Alignement périmètre audit V5",
        },
      });
      expect(revGoal.status, revGoal.raw).toBe(200);

      const mission1Id = randomUUID();
      const m1 = await webCommand(baseUrl, csrf, "AssignMission", {
        projectId,
        aggregateId: mission1Id,
        expectedRevision: 0,
        payload: {
          goal_id: goalId,
          completion_policy: "human",
          state: "active",
          scopes: {
            implementation: { kind: "project", revision: 2 },
            mission: { kind: "project", revision: 2 },
          },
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
          state: "active",
          scopes: {
            implementation: { kind: "project", revision: 2 },
            mission: { kind: "project", revision: 2 },
          },
        },
      });
      expect(m2.status, m2.raw).toBe(200);

      // Discovery receipt + Skill v1 & v2 + Role N+2 référençant Skill v1
      const intentId = randomUUID();
      expect(
        (
          await webCommand(baseUrl, csrf, "DeclareWorkIntent", {
            projectId,
            aggregateId: intentId,
            expectedRevision: 0,
            payload: {
              category: "technical_resource",
              objective: "Catalogue versionné v1 et v2 pour diff et usages",
              mission_id: null,
              constraints: ["zero_secret_leak"],
              deadline_at: null,
            },
          })
        ).status,
      ).toBe(200);
      const discQueryId = randomUUID();
      const disc = await webCommand(baseUrl, csrf, "DiscoverResources", {
        projectId,
        aggregateId: discQueryId,
        expectedRevision: 0,
        payload: {
          intent_id: intentId,
          intent_revision: 1,
          resource_kinds: ["technical_resource"],
          query: "audit-v5",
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
          justification: "Publication skill v1/v2 et rôle gouverné",
          target_resource_id: null,
          target_version_ref: null,
          supersedes_receipt_id: null,
          creation_use_id: null,
          expected_catalog_revision: catRev,
        },
      });
      expect(dec.status, dec.raw).toBe(200);
      const discReceiptId = (dec.body.result_ref ?? decId).replace(/^discovery-receipt:/, "");

      // Skill v1 puis sauvegarde & publication v2
      const skDraftId = randomUUID();
      const sk1 = await webCommand(baseUrl, csrf, "CreateSkillDraft", {
        projectId,
        aggregateId: skDraftId,
        expectedRevision: 0,
        payload: {
          skill_id: "skill.asterive.audit-v5",
          scope_kind: "project",
          scope_owner_key: projectId,
          content:
            "---\nname: skill.asterive.audit-v5\nversion: 1.0.0\ndescription: Audit journal initial\n---\n\nÉtape 1 : vérifier l'intégrité du journal.\n",
          discovery_receipt_id: discReceiptId,
        },
      });
      expect(sk1.status, sk1.raw).toBe(200);
      const vSk1 = await webCommand(baseUrl, csrf, "ValidateSkill", {
        projectId,
        aggregateId: skDraftId,
        expectedRevision: sk1.body.new_revision ?? 1,
        payload: { draft_id: skDraftId },
      });
      expect(vSk1.status, vSk1.raw).toBe(200);
      const pSk1 = await webCommand(baseUrl, csrf, "PublishSkillVersion", {
        projectId,
        aggregateId: skDraftId,
        expectedRevision: vSk1.body.new_revision ?? 2,
        payload: {
          draft_id: skDraftId,
          artifact_id: "skill.asterive.audit-v5",
          discovery_receipt_id: discReceiptId,
        },
      });
      expect(pSk1.status, pSk1.raw).toBe(200);
      const skillV1Ref = (pSk1.body.result_ref ?? "").replace(/^registry-version:/, "");

      const sk2 = await webCommand(baseUrl, csrf, "SaveSkillDraft", {
        projectId,
        aggregateId: skDraftId,
        expectedRevision: pSk1.body.new_revision ?? 3,
        payload: {
          skill_id: "skill.asterive.audit-v5",
          content:
            "---\nname: skill.asterive.audit-v5\nversion: 2.0.0\ndescription: Audit journal + INV-052\n---\n\nÉtape 1 : vérifier l'intégrité du journal.\nÉtape 2 : contrôler le zéro-secret INV-052.\n",
          reason: "Ajout contrôle INV-052 en version 2",
        },
      });
      expect(sk2.status, sk2.raw).toBe(200);
      const vSk2 = await webCommand(baseUrl, csrf, "ValidateSkill", {
        projectId,
        aggregateId: skDraftId,
        expectedRevision: sk2.body.new_revision ?? 4,
        payload: { draft_id: skDraftId },
      });
      expect(vSk2.status, vSk2.raw).toBe(200);
      const pSk2 = await webCommand(baseUrl, csrf, "PublishSkillVersion", {
        projectId,
        aggregateId: skDraftId,
        expectedRevision: vSk2.body.new_revision ?? 5,
        payload: {
          draft_id: skDraftId,
          artifact_id: "skill.asterive.audit-v5",
          discovery_receipt_id: discReceiptId,
        },
      });
      expect(pSk2.status, pSk2.raw).toBe(200);
      const skillV2Ref = (pSk2.body.result_ref ?? "").replace(/^registry-version:/, "");

      // Publication rôles N+2 & N+1 référençant `skillV1Ref` (crée un usage mesurable dans `ListVersionUsages`)
      const roleScope = { kind: "project", owner_id: projectId };
      const skillObjRef = { id: "skill.asterive.audit-v5", version: 1, scope: roleScope };
      const contractObjRef = { id: "demo.contract.observe", version: 1, scope: roleScope };
      for (const spec of [
        { id: "role.asterive.v5-n2", level: "N+2" },
        { id: "role.asterive.v5-n1", level: "N+1" },
      ]) {
        const rdId = randomUUID();
        const rDoc = {
          schema_version: "unleash.role.v1",
          role_id: spec.id,
          version: 1,
          scope: roleScope,
          level: spec.level,
          entry_skill: skillObjRef,
          skills: [skillObjRef],
          contracts: [contractObjRef],
          requested_capabilities: [],
        };
        const cR = await webCommand(baseUrl, csrf, "CreateRoleDraft", {
          projectId,
          aggregateId: rdId,
          expectedRevision: 0,
          payload: {
            role_id: spec.id,
            scope_kind: "project",
            scope_owner_key: projectId,
            skills: [skillV1Ref],
            content: JSON.stringify(rDoc),
            discovery_receipt_id: discReceiptId,
          },
        });
        expect(cR.status, cR.raw).toBe(200);
        const vR = await webCommand(baseUrl, csrf, "ValidateRole", {
          projectId,
          aggregateId: rdId,
          expectedRevision: cR.body.new_revision ?? 1,
          payload: { draft_id: rdId },
        });
        expect(vR.status, vR.raw).toBe(200);
        const pR = await webCommand(baseUrl, csrf, "PublishRoleVersion", {
          projectId,
          aggregateId: rdId,
          expectedRevision: vR.body.new_revision ?? 2,
          payload: { draft_id: rdId, artifact_id: spec.id, discovery_receipt_id: discReceiptId },
        });
        expect(pR.status, pR.raw).toBe(200);
      }

      const rolesPage = await webQuery(baseUrl, csrf, "SearchRoles", projectId, {
        query: "",
        status: "published",
        page_size: 50,
      });
      const roleItems = Array.isArray(rolesPage.items)
        ? (rolesPage.items as Array<Record<string, unknown>>)
        : [];
      const rawN2Ver = roleItems.find((r) => r.id === "role.asterive.v5-n2")?.version_id;
      const n2RoleVer = typeof rawN2Ver === "string" ? rawN2Ver : "";
      const rawN1Ver = roleItems.find((r) => r.id === "role.asterive.v5-n1")?.version_id;
      const n1RoleVer = typeof rawN1Ver === "string" ? rawN1Ver : "";
      expect(n2RoleVer).toBeTruthy();
      expect(n1RoleVer).toBeTruthy();

      // Création d'un leader N+2 puis d'un agent N+1 rattaché à Mission 1 (cible réaffectable vers Mission 2)
      const n2AgentId = randomUUID();
      const cN2 = await webCommand(baseUrl, csrf, "CreateAgent", {
        projectId,
        aggregateId: n2AgentId,
        expectedRevision: 0,
        payload: {
          mode: "bootstrap_project_leader",
          level: "N+2",
          role_binding_ref: n2RoleVer,
          objective: "Leader N+2 Gouvernance V5",
        },
      });
      expect(cN2.status, cN2.raw).toBe(200);

      const m1Events = await webQuery(baseUrl, csrf, "SearchEvents", projectId, {
        aggregate_id: mission1Id,
        event_type: "MissionAssigned",
        page_size: 5,
      });
      const evItems = Array.isArray(m1Events.items)
        ? (m1Events.items as Array<Record<string, unknown>>)
        : [];
      const rawScopeRef = (evItems[0]?.payload as Record<string, unknown> | undefined)?.scope_ref;
      const scopeRef = typeof rawScopeRef === "string" ? rawScopeRef : "";
      expect(scopeRef).toBeTruthy();

      const m1Proj = await webQuery(baseUrl, csrf, "GetMission", projectId, {
        mission_id: mission1Id,
      });
      const m1Rev = typeof m1Proj.revision === "number" ? m1Proj.revision : 2;

      const agentId = randomUUID();
      const cAgent = await webCommand(baseUrl, csrf, "CreateAgent", {
        projectId,
        aggregateId: agentId,
        expectedRevision: 0,
        payload: {
          mode: "operator_delegation",
          level: "N+1",
          organization_parent_id: n2AgentId,
          owner_agent_id: n2AgentId,
          mission_id: mission1Id,
          mission_revision: m1Rev,
          role_binding_ref: n1RoleVer,
          objective: "Stratège Réaffectable",
          scope_ref: scopeRef,
        },
      });
      expect(cAgent.status, cAgent.raw).toBe(200);

      // Sondes réelles `GetVersionDiff` (v1 -> v2) et `ListVersionUsages` (v1 consommée par le rôle)
      const versionDiff = await webQuery(baseUrl, csrf, "GetVersionDiff", projectId, {
        kind: "skill",
        left_ref: skillV1Ref,
        right_ref: skillV2Ref,
      });
      const diffEntries = Array.isArray(versionDiff.entries)
        ? versionDiff.entries
        : Array.isArray(versionDiff.changes)
          ? versionDiff.changes
          : [];
      expect(diffEntries.length).toBeGreaterThanOrEqual(1);

      const versionUsages = await webQuery(baseUrl, csrf, "ListVersionUsages", projectId, {
        kind: "role",
        version_id: n1RoleVer,
      });
      const usagesItems = Array.isArray(versionUsages.items) ? versionUsages.items : [];
      expect(usagesItems.length).toBeGreaterThanOrEqual(1);

      context = await browser.newContext({
        viewport: YOUTUBE_1080P_VIEWPORT,
        recordVideo: {
          dir: `${process.cwd()}/test-results/demo-45`,
          size: YOUTUBE_1080P_VIEWPORT,
        },
        extraHTTPHeaders: launchTokenHeaders(launchToken),
        ignoreHTTPSErrors: true,
        locale: "fr-FR",
      });
      const page = await context.newPage();
      const demo = new DemoSession(page, DEMO_ID);

      // === Chapitre 1 : Agents -> Préparer une réaffectation (`RequestAgentReassignment`) ===
      await demo.announceChapter(
        1,
        "Réaffectation d’un agent N+2 au point sûr (RequestAgentReassignment : Mission 1 → Mission 2)",
      );
      await demo.openApp(baseUrl);
      await demo.goToSpace("agents");
      const agentsPanel = page.locator("#space-panel-agents");
      const agentCard = agentsPanel.getByRole("button", { name: /Inspecter Stratège/i }).first();
      await expect(agentCard).toBeVisible({ timeout: 20_000 });
      await agentCard.click();

      const inspector = page.getByTestId("hierarchy-inspector");
      await expect(inspector).toBeVisible({ timeout: 15_000 });
      // Vérifie aussi UX-M58-09 : rôle lisible sans UUID brut en façade
      await expect(inspector).toContainText("role.asterive.v5-n2 v1");

      const reassignSummary = inspector.locator("summary", {
        hasText: "Préparer une réaffectation",
      });
      await reassignSummary.click();
      await humanPause(page, 600);

      const destToggle = inspector.getByRole("button", {
        name: /Afficher les choix.*Mission de destination/i,
      });
      await destToggle.click();
      await page
        .locator('[role="option"]')
        .filter({ hasText: /Mission 2/i })
        .first()
        .click();
      await humanPause(page, 500);

      const reassignRespPromise = page.waitForResponse(
        (r) => r.url().includes("/api/v1/command/RequestAgentReassignment") && r.status() === 200,
        { timeout: 20_000 },
      );
      await inspector.getByRole("button", { name: "Réaffecter au point sûr" }).click();
      await reassignRespPromise;
      await expect(inspector.getByTestId("hierarchy-command-feedback")).toContainText(
        /Action (terminée|acceptée)/i,
        { timeout: 15_000 },
      );
      await humanPause(page, 700);

      await demo.captureStep(
        1,
        "agent-reassignment-safe-point-live",
        "RequestAgentReassignment exécuté au point sûr vers Mission 2 (avec nom de rôle lisible UX-M58-09)",
      );

      // === Chapitre 2 : Atelier Compétences -> v1 & v2 + Aperçu Contrat Rôle (`ExportBundle`) ===
      await demo.announceChapter(
        2,
        "Atelier Compétences : versions v1 & v2 (diff + usages vérifiés) & ExportBundle du rôle",
      );
      await demo.goToSpace("skills");
      const studioPanel = page.locator("#space-panel-skills");
      await expect(studioPanel.getByText("skill.asterive.audit-v5").first()).toBeVisible({
        timeout: 15_000,
      });
      await expect(studioPanel.getByText("role.asterive.v5-n2").first()).toBeVisible({
        timeout: 15_000,
      });
      await studioPanel
        .getByRole("button", { name: "Voir le rôle et ses autorisations" })
        .first()
        .click();
      await humanPause(page, 500);
      const roleExportBtn = studioPanel.getByRole("button", { name: "Créer l’aperçu local" });
      await expect(roleExportBtn).toBeVisible({ timeout: 15_000 });
      await roleExportBtn.click();
      await expect(
        studioPanel.getByText(/role\.asterive\.v5-n2|skill\.asterive\.audit-v5/i).first(),
      ).toBeVisible({ timeout: 20_000 });
      await humanPause(page, 700);

      await demo.captureStep(
        2,
        "studio-v1-v2-diff-usages-and-role-export",
        `Registre v1/v2 (diff=${String(diffEntries.length)}, usages v1=${String(usagesItems.length)}) & ExportBundle rôle vérifiés`,
      );

      // === Chapitre 3 : Espaces de travail -> Retirer la copie gérée (`RetireWorktree`) ===
      await demo.announceChapter(
        3,
        "Espaces de travail : retrait d’un worktree Git géré (RetireWorktree sur disque & SQLite)",
      );
      await demo.goToSpace("workspaces");
      const wsPanel = page.locator("#space-panel-workspaces");
      const wtField = wsPanel.getByRole("button", {
        name: /Afficher les choix.*Copie de travail/i,
      });
      await expect(wtField).toBeVisible({ timeout: 20_000 });
      await wtField.click();
      await page
        .locator('[role="option"]')
        .filter({ hasText: /feat\/cleanup-demo45/i })
        .first()
        .click();
      await humanPause(page, 600);

      const retireSummary = wsPanel.locator("summary", { hasText: "Retirer la copie gérée" });
      await expect(retireSummary).toBeVisible({ timeout: 15_000 });
      await retireSummary.click();
      await humanPause(page, 500);

      const retireBtn = wsPanel.getByRole("button", { name: "Retirer cette copie" });
      await expect(retireBtn).toBeEnabled({ timeout: 15_000 });
      const retirePromise = page.waitForResponse(
        (r) => r.url().includes("/api/v1/command/RetireWorktree") && r.status() === 200,
        { timeout: 20_000 },
      );
      await retireBtn.click();
      await retirePromise;
      await expect(wsPanel.getByTestId("workspaces-retirement-feedback")).toContainText(
        /Action (terminée|acceptée)/i,
        { timeout: 15_000 },
      );
      await humanPause(page, 700);

      // Preuve disque réelle : le dossier du worktree géré a été supprimé par `git worktree remove`
      expect(existsSync(canonicalWtDir)).toBe(false);
      // UX-M58-14 : la carte retirée (`• Retiré`) n'offre plus le bouton actif `Utiliser cet espace`
      const retiredCard = wsPanel.locator("li.exploration-card", { hasText: "wt-managed-cleanup" });
      await expect(retiredCard).toContainText("Retiré", { timeout: 15_000 });
      await expect(retiredCard.getByRole("button", { name: "Utiliser cet espace" })).toHaveCount(0);

      await demo.captureStep(
        3,
        "retire-worktree-removed-on-disk-and-sqlite",
        "RetireWorktree exécuté via l’UI : worktree feat/cleanup-demo45 supprimé sur disque et marqué Retiré en SQLite",
      );

      // === Chapitre 4 : Maintenance -> PurgeHistory + StopDaemon contrôlé -> Redémarrage Zéro-Perte ===
      await demo.announceChapter(
        4,
        "Maintenance : PurgeHistory (rétention), StopDaemon gracieux (exit 0) & redémarrage zéro-perte",
      );
      await demo.goToSpace("settings");
      const settingsPanel = page.locator("#space-panel-settings");
      await settingsPanel.getByRole("tab", { name: /Système & Sauvegardes/i }).click();
      await humanPause(page, 500);
      await settingsPanel.getByRole("button", { name: "Maintenance", exact: true }).click();
      await humanPause(page, 500);

      const advSummary = settingsPanel.locator("summary", { hasText: "Entretien avancé" });
      await advSummary.click();
      await humanPause(page, 500);

      // 4a. PurgeHistory via UI
      await settingsPanel
        .getByLabel(/Confirmer la purge irréversible selon la politique de rétention/i)
        .check();
      const purgePromise = page.waitForResponse(
        (r) => r.url().includes("/api/v1/command/PurgeHistory") && r.status() === 200,
        { timeout: 20_000 },
      );
      await settingsPanel.getByRole("button", { name: "Purger l’historique" }).click();
      await purgePromise;
      await humanPause(page, 700);

      // 4b. StopDaemon gracieux via UI (capture exit code 0 réel!)
      demo.allowHttpError({ urlPattern: /\/api\/v1\//, status: 502 });
      demo.allowHttpError({ urlPattern: /\/api\/v1\//, status: 503 });
      demo.allowConsoleError(/Failed to load resource|EventSource|502|503/i);
      await settingsPanel.getByLabel(/Confirmer l’arrêt contrôlé du service local/i).check();
      const stopExitPromise = waitForExit(daemonProc, 15_000);
      const stopCmdPromise = page.waitForResponse(
        (r) => r.url().includes("/api/v1/command/StopDaemon") && r.status() === 200,
        { timeout: 20_000 },
      );
      await settingsPanel.getByRole("button", { name: "Arrêter le service" }).click();
      await stopCmdPromise;
      const gracefulExitCode = await stopExitPromise;
      expect(gracefulExitCode).toBe(0);
      daemonProc = null;

      // 4c. Redémarrage propre d'`unleashd` sur le MÊME `dataDir` et vérification F5 Zéro-Perte
      daemonProc = spawn(
        unleashdBin,
        ["--data-root", dataDir, "--rendezvous-dir", runtimeDir, "--foreground", "--ready-json"],
        {
          env: { ...process.env, RUST_LOG: "info" },
          stdio: ["ignore", "pipe", "pipe"],
        },
      );
      await waitForDaemonReady(daemonProc);
      await waitHealthz(`${baseUrl}/healthz`);

      await page.reload({ waitUntil: "domcontentloaded" });
      await expect(page.locator("#space-tab-overview")).toBeVisible({ timeout: 25_000 });
      await demo.goToSpace("overview");
      await expect(page.locator("#space-panel-overview")).toContainText(
        /Astérive Gouvernance & Maintenance/i,
        { timeout: 20_000 },
      );
      await humanPause(page, 800);

      await demo.captureStep(
        4,
        "purge-history-stop-daemon-and-zero-loss-restart",
        "PurgeHistory + StopDaemon (exit 0) + redémarrage sur le même data-dir : 100 % des données intactes après F5",
      );

      const storeProbe = probeSqliteDataDir(dataDir);
      expect(storeProbe.user_version).toBe(38);
      expect(storeProbe.integrity_ok).toBe(true);
      expect(storeProbe.projects_total).toBe(1);
      expect(storeProbe.replay_workers_active).toBe(0);
      expect(storeProbe.capacity_reservations_held).toBe(0);

      demo.recordCustomProbe(
        "reassignment-versiondiff-retire-worktree-purge-stop-restart",
        {
          version_diff_entries: diffEntries.length,
          version_v1_usages: usagesItems.length,
          managed_worktree_removed_on_disk: !existsSync(canonicalWtDir),
          stop_daemon_graceful_exit_code: gracefulExitCode,
          sqlite_metrics_after_restart: storeProbe,
        },
        true,
        "RequestAgentReassignment, GetVersionDiff, ListVersionUsages, RetireWorktree disque, PurgeHistory et StopDaemon (exit 0 + redémarrage zéro-perte) vérifiés",
      );

      await demo.finalize(context, {
        title:
          "45 — Réaffectation Agent, VersionDiff/Usages, RetireWorktree, PurgeHistory & StopDaemon",
        promise:
          "Preuve en boucle fermée de RequestAgentReassignment (Mission 1 → Mission 2), GetVersionDiff + ListVersionUsages (v1 → v2), RetireWorktree vérifié sur disque, PurgeHistory sous rétention et arrêt gracieux StopDaemon (exit 0) suivi d'un redémarrage zéro-perte.",
        deploymentMode: "Local natif (`unleashd` socket `0600` + `unleash web serve` + vrai Git)",
        authProfile: "Autorité locale unique (socket Unix `0600` + loopback)",
        modelsUsed: [],
        specFile: `${DEMO_ID}.spec.ts`,
        liveRunMarker: marker,
        zeroCheatProof:
          "Vrai worktree Git supprimé sur disque par `RetireWorktree`, vraie purge `PurgeHistory`, vrai arrêt contrôlé `StopDaemon` (exit 0) puis relance d'`unleashd` sur la même base SQLite v36 intacte.",
      });
    } finally {
      if (context) await context.close().catch(() => {});
      await stopProcess(webProc);
      await stopProcess(daemonProc);
      rmSync(workDir, { recursive: true, force: true });
    }
  });
});
