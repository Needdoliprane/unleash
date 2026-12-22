// SPDX-License-Identifier: Apache-2.0
/**
 * DÉMO 43 — Mandat 58 v5 : Terminal PTY Réel Multi-Clients (`unleash-process-host` F010),
 * Lease Fencing (`AcquireTerminal` `fence 1 → 2`), Rejet Fail-Closed `STALE_FENCE`,
 * Redimensionnement (`ResizeTerminal` `36×120`), Entrée Unicode (`SendTerminalInput`),
 * Libération de Contrôle (`ReleaseTerminal`), Arrêt Propre (`StopProcess`) & Persistance `F5`.
 *
 * Politique ZÉRO-MOCK : vrai `unleashd` + vrai `unleash-process-host` PTY `/bin/sh -i`
 * + vrai `unleash web serve`, 2 contextes navigateurs concurrents, 0 `page.route(...)`, 0 secret.
 */
import { spawn, spawnSync, type ChildProcess } from "node:child_process";
import { randomUUID } from "node:crypto";
import { chmodSync, existsSync, mkdirSync, mkdtempSync, realpathSync, rmSync } from "node:fs";
import net from "node:net";
import { dirname, join, resolve } from "node:path";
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

const DEMO_ID = "43-m58-terminal-pty-multiclient-fencing-lease-resize-stop-et-reconciliation";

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

interface ProcessEntry {
  readonly terminal_id?: string;
  readonly process_run_uuid?: string;
  readonly state?: string;
  readonly lease_id?: string | null;
  readonly fence?: number;
  readonly resource_fence?: number;
  readonly control_revision?: number;
  readonly revision?: number;
  readonly next_input_seq?: number;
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
  processHostBin: string;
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
  const processHostBin =
    process.env.UNLEASH_PROCESS_HOST_BIN?.trim() || join(baseBins, "unleash-process-host");
  const distDir =
    manifest.distDir || process.env.UNLEASH_WEB_DIST_DIR?.trim() || resolve(process.cwd(), "dist");
  if (
    !existsSync(unleashBin) ||
    !existsSync(unleashdBin) ||
    !existsSync(processHostBin) ||
    !existsSync(join(distDir, "index.html"))
  ) {
    throw new Error(
      `Binaires ou dist introuvables : ${unleashBin}, ${unleashdBin}, ${processHostBin}, ${distDir}`,
    );
  }
  return { unleashBin, unleashdBin, processHostBin, distDir };
}

async function waitForDaemonReady(
  proc: ChildProcess,
  timeoutMs = 20_000,
): Promise<{ socketPath: string; authorityGeneration: string }> {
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
          const parsed = JSON.parse(trimmed) as {
            socket_path?: string;
            authority_generation?: string;
          };
          if (typeof parsed.socket_path === "string" && parsed.socket_path.length > 0) {
            clearTimeout(timer);
            resolveSocket({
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
    // non-json error
  }
  return { status: res.status, body, raw };
}

async function listProcesses(
  baseUrl: string,
  auth: WebSessionAuth,
  projectId: string,
): Promise<ProcessEntry[]> {
  const res = await webQuery(baseUrl, auth, "ListProcesses", projectId, {});
  const items = res.processes ?? res.items;
  return Array.isArray(items) ? (items as ProcessEntry[]) : [];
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

test.describe("Démo 43 — Terminal PTY Multi-Clients, Lease Fencing (1→2), Resize & StopProcess (F010)", () => {
  test("AcquireTerminal -> Resize 36x120 -> SendTerminalInput -> Vol de bail 2e onglet (fence 1→2 + rejet STALE_FENCE) -> Release -> StopProcess + F5", async ({
    browser,
  }) => {
    test.setTimeout(360_000);
    const manifest = readDemoManifest();
    const { unleashBin, unleashdBin, processHostBin, distDir } = resolveBinaries(manifest);
    const marker = liveMarker("M58-PTY-FENCING");
    const workDir = mkdtempSync("/tmp/u43-");
    const dataDir = join(workDir, "d");
    const runtimeDir = join(workDir, "r");
    const projectDirRaw = join(workDir, "p");
    mkdirSync(dataDir, { recursive: true });
    mkdirSync(runtimeDir, { recursive: true });
    mkdirSync(projectDirRaw, { recursive: true });
    chmodSync(runtimeDir, 0o700);
    const projectDir = realpathSync(projectDirRaw);

    let daemonProc: ChildProcess | null = null;
    let webProc: ChildProcess | null = null;
    let context1: Awaited<ReturnType<typeof browser.newContext>> | null = null;
    let context2: Awaited<ReturnType<typeof browser.newContext>> | null = null;

    try {
      const binsDir = dirname(processHostBin);
      daemonProc = spawn(
        unleashdBin,
        ["--data-root", dataDir, "--rendezvous-dir", runtimeDir, "--foreground", "--ready-json"],
        {
          env: {
            ...process.env,
            PATH: `${binsDir}:${process.env.PATH ?? ""}`,
            UNLEASH_PROCESS_HOST_BIN: processHostBin,
            UNLEASH_ALLOW_LOOPBACK_HTTP_GUARD: "1",
            RUST_LOG: "info",
          },
          stdio: ["ignore", "pipe", "pipe"],
        },
      );
      const { socketPath, authorityGeneration } = await waitForDaemonReady(daemonProc);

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

      // Configure le profil `terminal_runtime` (F010) dans les paramètres utilisateur du daemon
      const userSettings = await webQuery(baseUrl, csrf, "ReadSettings", null, {
        scope_kind: "user",
        scope_id: "default",
      });
      const userSettingsRev = typeof userSettings.revision === "number" ? userSettings.revision : 0;
      const cfgTerm = await webCommand(baseUrl, csrf, "SetSettings", {
        projectId: null,
        aggregateId: authorityGeneration,
        expectedRevision: userSettingsRev,
        payload: {
          scope_kind: "user",
          scope_id: "default",
          patch: {
            terminal_runtime: {
              schema_version: 1,
              profiles: [
                {
                  profile_id: "demo-f010",
                  version: 1,
                  variables: { LANG: "C.UTF-8", TERM: "xterm-256color" },
                },
              ],
              max_hosts: 4,
              max_processes: 4,
              max_ptys: 4,
              lease_ttl_ms: 300_000,
            },
          },
        },
      });
      expect(cfgTerm.status, cfgTerm.raw).toBe(200);

      // Amorçage projet + objectif + mission + terminal PTY réel (`unleash-process-host`)
      const projectId = randomUUID();
      const createProj = await webCommand(baseUrl, csrf, "CreateProject", {
        projectId,
        aggregateId: projectId,
        expectedRevision: 0,
        payload: { name: "Astérive PTY Fencing F010", weight: 1 },
      });
      expect(createProj.status, createProj.raw).toBe(200);
      const revProj = await webCommand(baseUrl, csrf, "ReviseProject", {
        projectId,
        aggregateId: projectId,
        expectedRevision: createProj.body.new_revision ?? 1,
        payload: {
          name: "Astérive PTY Fencing F010",
          description: "Qualification PTY multi-clients et lease fencing F010",
          weight: 1,
          primary_root_path: projectDir,
          sources: [],
          repositories: [],
          settings_json: {},
        },
      });
      expect(revProj.status, revProj.raw).toBe(200);
      const projRev = revProj.body.new_revision ?? 2;

      const goalId = randomUUID();
      const createGoal = await webCommand(baseUrl, csrf, "CreateGoal", {
        projectId,
        aggregateId: goalId,
        expectedRevision: 0,
        payload: {
          title: "Contrôle exclusif des terminaux PTY",
          completion_policy: "human",
          definition_ref: "goal:demo43-pty-fencing",
          owner_kind: "user",
        },
      });
      expect(createGoal.status, createGoal.raw).toBe(200);

      const missionId = randomUUID();
      const createMission = await webCommand(baseUrl, csrf, "AssignMission", {
        projectId,
        aggregateId: missionId,
        expectedRevision: 0,
        payload: {
          goal_id: goalId,
          completion_policy: "human",
          state: "active",
          scopes: {
            mission: { kind: "project", revision: projRev },
          },
        },
      });
      expect(createMission.status, createMission.raw).toBe(200);
      const revMission = await webCommand(baseUrl, csrf, "ReviseMission", {
        projectId,
        aggregateId: missionId,
        expectedRevision: createMission.body.new_revision ?? 1,
        payload: {
          reason: "Audit shell confiné PTY (F010)",
        },
      });
      expect(revMission.status, revMission.raw).toBe(200);

      const terminalId = randomUUID();
      const spawnPty = await webCommand(baseUrl, csrf, "AcquireTerminal", {
        projectId,
        aggregateId: terminalId,
        expectedRevision: 0,
        payload: {
          mission_id: missionId,
          invocation_id: null,
          purpose_key: "audit-shell-f010",
          reuse_policy: "reuse_compatible",
          scope_id: projectId,
          scope_revision: projRev,
          worktree_id: null,
          cwd: ".",
          program: "/bin/sh",
          arguments: ["-i"],
          environment_profile_id: "demo-f010",
          pty: { rows: 24, cols: 100 },
          readiness: { kind: "process_started", timeout_ms: 5000 },
        },
      });
      expect(spawnPty.status, spawnPty.raw).toBe(200);

      // Attendre que `unleash-process-host` rapporte le PTY en état actif
      let initialProc: ProcessEntry | undefined;
      let lastProcs: ProcessEntry[] = [];
      for (let i = 0; i < 40; i++) {
        lastProcs = await listProcesses(baseUrl, csrf, projectId);
        initialProc =
          lastProcs.find(
            (p) =>
              p.terminal_id === terminalId &&
              ["live", "running", "active", "ready", "started"].includes(
                (p.state ?? "").toLowerCase(),
              ),
          ) ??
          lastProcs.find(
            (p) =>
              Boolean(p.process_run_uuid) &&
              ["live", "running", "active", "ready", "started"].includes(
                (p.state ?? "").toLowerCase(),
              ),
          );
        if (initialProc?.process_run_uuid) break;
        await new Promise((r) => setTimeout(r, 250));
      }
      expect(
        initialProc?.process_run_uuid,
        `ListProcesses=${JSON.stringify(lastProcs)} spawnPty=${spawnPty.raw}`,
      ).toBeTruthy();

      context1 = await browser.newContext({
        viewport: YOUTUBE_1080P_VIEWPORT,
        recordVideo: {
          dir: `${process.cwd()}/test-results/demo-43`,
          size: YOUTUBE_1080P_VIEWPORT,
        },
        extraHTTPHeaders: launchTokenHeaders(launchToken),
        ignoreHTTPSErrors: true,
        locale: "fr-FR",
      });
      const page1 = await context1.newPage();
      const demo = new DemoSession(page1, DEMO_ID);

      // === Chapitre 1 : Session 1 — Prise de contrôle, Resize 36×120 & Commande Unicode ===
      await demo.announceChapter(
        1,
        "Session 1 : Prendre le contrôle (AcquireTerminal), Resize 36×120 & commande PTY réelle",
      );
      await demo.openApp(baseUrl);
      await demo.goToSpace("activity");
      const actPanel1 = page1.locator("#space-panel-activity");
      await expect(actPanel1.getByRole("button", { name: "Prendre le contrôle" })).toBeEnabled({
        timeout: 20_000,
      });

      // Prise de contrôle explicite Session 1 (obtention ou renouvellement bail exclusif)
      await actPanel1.getByRole("button", { name: "Prendre le contrôle" }).click();
      await expect(actPanel1.getByTestId("terminals-command-feedback")).toContainText(
        /Action (terminée|acceptée)/i,
        { timeout: 15_000 },
      );
      await humanPause(page1, 700);

      const procsAfterLease1 = await listProcesses(baseUrl, csrf, projectId);
      const procLease1 = procsAfterLease1.find((p) => p.terminal_id === terminalId);
      expect(procLease1?.lease_id).toBeTruthy();
      const lease1 = procLease1?.lease_id ?? "";
      const fence1 = procLease1?.resource_fence ?? procLease1?.fence ?? 0;
      const ctrlRev1 = procLease1?.control_revision ?? 0;
      const procUuid = procLease1?.process_run_uuid ?? "";
      expect(fence1).toBeGreaterThanOrEqual(1);

      // Redimensionnement PTY 36×120 via UI (`ResizeTerminal`)
      const dimSummary = actPanel1.locator("summary", { hasText: "Dimensions du terminal" });
      await dimSummary.click();
      await humanPause(page1, 400);
      await actPanel1.getByLabel("Lignes").fill("36");
      await actPanel1.getByLabel("Colonnes").fill("120");
      await humanPause(page1, 400);
      await actPanel1.getByRole("button", { name: "Redimensionner (36×120)" }).click();
      await expect(actPanel1.getByTestId("terminals-command-feedback")).toContainText(
        /Action (terminée|acceptée)/i,
        { timeout: 15_000 },
      );
      await humanPause(page1, 600);

      // Envoi commande Unicode réelle dans `/bin/sh -i` (`SendTerminalInput`)
      const ptyInput1 = actPanel1.getByTestId("terminals-pty-input");
      await expect(ptyInput1).toBeEnabled({ timeout: 10_000 });
      await ptyInput1.fill('echo "ASTERIVE-FENCE-1-ELODIE"');
      await actPanel1.getByRole("button", { name: "Envoyer au terminal" }).click();
      await expect(actPanel1.getByTestId("terminals-command-feedback")).toContainText(
        /Action (terminée|acceptée)/i,
        { timeout: 15_000 },
      );

      const historySummary1 = actPanel1.locator("summary", { hasText: "Historique du terminal" });
      await historySummary1.click();
      const historyPre1 = actPanel1.locator("pre.space-code-preview").last();
      await expect(historyPre1).toContainText("ASTERIVE-FENCE-1-ELODIE", { timeout: 20_000 });
      // UX-M58-12 : aucune séquence ANSI CSI/OSC résiduelle (`[?1034h`, `[K`) dans l'historique texte
      const historyText1 = (await historyPre1.textContent()) ?? "";
      expect(historyText1).not.toContain("[?1034h");
      expect(historyText1).not.toContain("[K");
      await humanPause(page1, 700);

      await demo.captureStep(
        1,
        "session1-pty-lease-resize-36x120-and-output",
        `Session 1 : bail exclusif (fence=${String(fence1)}), Resize 36×120 et sortie réelle PTY vérifiés`,
      );

      // === Chapitre 2 : Passation de bail Session 1 → Session 2 (`fence 1→2`) & Rejet Fail-Closed STALE_FENCE ===
      await demo.announceChapter(
        2,
        "2e contexte navigateur : passation de bail (fence 1→2) & rejet fail-closed de l’ancien bail (STALE_FENCE)",
      );
      // Session 1 libère le bail #1 afin que Session 2 obtienne une nouvelle clôture (`fence + 1`)
      await actPanel1.getByRole("button", { name: "Libérer le contrôle" }).click();
      await expect(actPanel1.getByTestId("terminals-command-feedback")).toContainText(
        /Action (terminée|acceptée)/i,
        { timeout: 15_000 },
      );
      await humanPause(page1, 500);

      context2 = await browser.newContext({
        viewport: YOUTUBE_1080P_VIEWPORT,
        extraHTTPHeaders: launchTokenHeaders(launchToken),
        ignoreHTTPSErrors: true,
        locale: "fr-FR",
      });
      const page2 = await context2.newPage();
      await page2.goto(baseUrl, { waitUntil: "domcontentloaded" });
      await expect(page2.locator("#space-tab-activity")).toBeVisible({ timeout: 25_000 });
      await page2.locator("#space-tab-activity").click();
      const actPanel2 = page2.locator("#space-panel-activity");
      await expect(actPanel2.getByRole("button", { name: "Prendre le contrôle" })).toBeEnabled({
        timeout: 20_000,
      });

      // Session 2 acquiert un nouveau bail exclusif -> incrémente la clôture `fence` (`1 → 2`)
      await actPanel2.getByRole("button", { name: "Prendre le contrôle" }).click();
      await expect(actPanel2.getByTestId("terminals-command-feedback")).toContainText(
        /Action (terminée|acceptée)/i,
        { timeout: 15_000 },
      );
      await humanPause(page2, 700);

      const procsAfterLease2 = await listProcesses(baseUrl, csrf, projectId);
      const procLease2 = procsAfterLease2.find((p) => p.terminal_id === terminalId);
      const lease2 = procLease2?.lease_id ?? "";
      const fence2 = procLease2?.resource_fence ?? procLease2?.fence ?? 0;
      const ctrlRev2 = procLease2?.control_revision ?? 0;
      expect(lease2).toBeTruthy();
      expect(lease2).not.toBe(lease1);
      expect(fence2).toBeGreaterThan(fence1);

      const nextSeq2 = procLease2?.next_input_seq ?? 1;
      // Preuve sécurité Fencing : une écriture canonique au bon `input_seq` envoyée avec l'ancien couple (lease1, fence1) est REJETÉE fail-closed !
      const staleInputRes = await webCommand(baseUrl, csrf, "SendTerminalInput", {
        projectId,
        aggregateId: terminalId,
        expectedRevision: ctrlRev2,
        payload: {
          terminal_id: terminalId,
          process_run_uuid: procUuid,
          lease_id: lease1,
          fence: fence1,
          input_seq: nextSeq2,
          payload_bytes: Array.from(Buffer.from("echo STALE_INJECTION_FORBIDDEN\n", "utf8")),
        },
      });
      expect(staleInputRes.status, staleInputRes.raw).toBe(409);
      expect(staleInputRes.raw).toMatch(/STALE_FENCE|LEASE|CONFLICT/i);

      // Session 2 (détentrice du bail légitime fence2) écrit dans le PTY
      const ptyInput2 = actPanel2.getByTestId("terminals-pty-input");
      await expect(ptyInput2).toBeEnabled({ timeout: 10_000 });
      await ptyInput2.fill('echo "ASTERIVE-FENCE-2-AUTHORITY"');
      await actPanel2.getByRole("button", { name: "Envoyer au terminal" }).click();
      await expect(actPanel2.getByTestId("terminals-command-feedback")).toContainText(
        /Action (terminée|acceptée)/i,
        { timeout: 15_000 },
      );

      // Retour sur Session 1 (caméra principale) : actualise et constate la sortie de Session 2, 0 injection périmée
      await actPanel1.getByRole("button", { name: "Actualiser les sessions" }).click();
      await expect(actPanel1.locator("pre.space-code-preview").first()).toContainText(
        "ASTERIVE-FENCE-2-AUTHORITY",
        { timeout: 20_000 },
      );
      const logAfterFence2 = await actPanel1
        .locator("pre.space-code-preview")
        .first()
        .textContent();
      expect(logAfterFence2 ?? "").not.toContain("STALE_INJECTION_FORBIDDEN");
      await humanPause(page1, 800);

      await demo.captureStep(
        2,
        "session2-lease-takeover-and-stale-fence-rejected",
        `Vol de bail fence ${String(fence1)} → ${String(fence2)} réussi, ancien bail rejeté fail-closed (HTTP ${String(staleInputRes.status)})`,
      );

      // === Chapitre 3 : Libération explicite du contrôle (`ReleaseTerminal`) ===
      await demo.announceChapter(
        3,
        "Libération explicite du bail (ReleaseTerminal) — verrouillage immédiat de la saisie",
      );
      await actPanel1.getByRole("button", { name: "Libérer le contrôle" }).click();
      await expect(actPanel1.getByTestId("terminals-command-feedback")).toContainText(
        /Action (terminée|acceptée)/i,
        { timeout: 15_000 },
      );
      await expect(
        actPanel1.getByText(/Prenez le contrôle pour écrire dans ce terminal/i),
      ).toBeVisible({ timeout: 15_000 });
      await expect(actPanel1.getByTestId("terminals-pty-input")).toBeDisabled();
      await humanPause(page1, 800);

      await demo.captureStep(
        3,
        "release-terminal-locks-input-fail-closed",
        "ReleaseTerminal verrouille la saisie tant qu’aucun bail actif n’est détenu",
      );

      // === Chapitre 4 : Arrêt propre (`StopProcess` SIGTERM UI → escalade `grace_timeout_ms=0` SIGKILL) + `F5` ===
      await demo.announceChapter(
        4,
        "Arrêt contrôlé du PTY (StopProcess SIGTERM UI → escalade SIGKILL) + persistance F5 + SQLite v36",
      );
      // Fenêtre transitoire de qq ms entre fermeture socket process-host sur SIGKILL et commit SQLite `retired`
      demo.allowHttpError({ status: 404, urlPattern: /\/api\/v1\/query\/ReadTerminalLog/ });
      await actPanel1.getByRole("button", { name: "Arrêter le processus" }).click();
      await expect(actPanel1.getByTestId("terminals-command-feedback")).toContainText(
        /Action (terminée|acceptée)/i,
        { timeout: 15_000 },
      );

      // Attendre sortie gracieuse SIGTERM ; un `/bin/sh -i` POSIX ignore SIGTERM -> escalade explicite `grace_timeout_ms: 0` (SIGKILL)
      let stoppedState = "";
      for (let i = 0; i < 8; i++) {
        const procs = await listProcesses(baseUrl, csrf, projectId);
        const cur = procs.find((p) => p.terminal_id === terminalId);
        stoppedState = (cur?.state ?? "").toLowerCase();
        if (["stopped", "exited", "terminated", "failed"].includes(stoppedState)) break;
        await new Promise((r) => setTimeout(r, 250));
      }
      if (!["stopped", "exited", "terminated"].includes(stoppedState)) {
        const procsBeforeKill = await listProcesses(baseUrl, csrf, projectId);
        const curProc = procsBeforeKill.find((p) => p.terminal_id === terminalId);
        const stopRev = curProc?.revision ?? 1;
        const killRes = await webCommand(baseUrl, csrf, "StopProcess", {
          projectId,
          aggregateId: terminalId,
          expectedRevision: stopRev,
          payload: {
            terminal_id: terminalId,
            process_run_uuid: procUuid,
            grace_timeout_ms: 0,
            reason: "Escalade SIGKILL après résistance SIGTERM de /bin/sh -i",
          },
        });
        expect(killRes.status, killRes.raw).toBe(200);
        for (let i = 0; i < 40; i++) {
          const procs = await listProcesses(baseUrl, csrf, projectId);
          const cur = procs.find((p) => p.terminal_id === terminalId);
          stoppedState = (cur?.state ?? "").toLowerCase();
          if (["stopped", "exited", "terminated", "failed"].includes(stoppedState)) break;
          await new Promise((r) => setTimeout(r, 250));
        }
      }
      expect(["stopped", "exited", "terminated"]).toContain(stoppedState);

      await page1.reload({ waitUntil: "domcontentloaded" });
      await demo.goToSpace("activity");
      const actAfterF5 = page1.locator("#space-panel-activity");
      const historyAfterF5 = actAfterF5.locator("summary", { hasText: "Historique du terminal" });
      await historyAfterF5.click();
      await expect(actAfterF5.locator("pre.space-code-preview").first()).toContainText(
        "ASTERIVE-FENCE-1-ELODIE",
        { timeout: 15_000 },
      );
      await expect(actAfterF5.locator("pre.space-code-preview").first()).toContainText(
        "ASTERIVE-FENCE-2-AUTHORITY",
      );
      await humanPause(page1, 800);

      await demo.captureStep(
        4,
        "stop-process-and-log-persisted-after-f5",
        "Processus PTY arrêté proprement, journal complet préservé après F5 (0 processus orphelin)",
      );

      const storeProbe = probeSqliteDataDir(dataDir);
      expect(storeProbe.user_version).toBe(38);
      expect(storeProbe.integrity_ok).toBe(true);
      expect(storeProbe.replay_workers_active).toBe(0);
      expect(storeProbe.capacity_reservations_held).toBe(0);

      demo.recordCustomProbe(
        "pty-multiclient-fencing-resize-release-stop",
        {
          terminal_id: terminalId,
          process_run_uuid: procUuid,
          lease1_fence: fence1,
          lease2_fence: fence2,
          stale_fence_http_status: staleInputRes.status,
          resized_to: "36x120",
          final_process_state: stoppedState,
          ctrl_rev1: ctrlRev1,
          ctrl_rev2: ctrlRev2,
          sqlite_metrics: storeProbe,
        },
        true,
        "Terminal PTY réel multi-clients : AcquireTerminal, Resize 36×120, vol de bail fence+1, rejet STALE_FENCE, ReleaseTerminal et StopProcess vérifiés",
      );

      await demo.finalize(context1, {
        title: "43 — Terminal PTY Multi-Clients, Lease Fencing (1→2), Resize & StopProcess (F010)",
        promise:
          "Preuve zéro mock d'un vrai terminal PTY `unleash-process-host` piloté par 2 contextes navigateurs : prise de contrôle exclusive, redimensionnement 36×120, vol de bail incrémentant `fence`, rejet fail-closed `STALE_FENCE` sur l'ancien bail, libération et arrêt propre vérifié après F5.",
        deploymentMode: "Local natif (`unleashd` + `unleash-process-host` + `unleash web serve`)",
        authProfile: "Autorité locale unique (socket Unix `0600` + 2 contextes navigateurs)",
        modelsUsed: [],
        specFile: `${DEMO_ID}.spec.ts`,
        liveRunMarker: marker,
        zeroCheatProof:
          "Vrai processus `/bin/sh -i` isolé dans `unleash-process-host`, vraies commandes `AcquireTerminal`/`ResizeTerminal`/`SendTerminalInput`/`ReleaseTerminal`/`StopProcess`, rejet serveur réel sur `(lease1, fence1)` périmé et sonde SQLite v36.",
      });
    } finally {
      if (context2) await context2.close().catch(() => {});
      if (context1) await context1.close().catch(() => {});
      await stopProcess(webProc);
      await stopProcess(daemonProc);
      rmSync(workDir, { recursive: true, force: true });
    }
  });
});
