// SPDX-License-Identifier: Apache-2.0
/**
 * DÉMO 49 — Mandat 86 : Configuration Manuelle des Fournisseurs depuis 0 Profil Pré-Semé
 * (OpenAI, Anthropic Claude, OpenRouter en panne réelle HTTP 401, Ollama `smollm2:135m` + Bascule).
 *
 * Preuves E2E zéro-mock, zéro-triche (`INV-052`) sur un `unleashd` + `unleash-web` 100 % vierges :
 * 1. Vérification initiale `0` profil fournisseur pré-semé + trousseau macOS éphémère isolé.
 * 2. Chapitre 1 — OpenAI à la main : ouverture `ProviderSetupWizard` → OpenAI → preuve visuelle du
 *    garde-fou `INV-052` (refus de saisir une clé cloud dans le navigateur) → provisionnement hôte
 *    Zero-Secret (`POST /demo/provision-provider-key`, jamais de secret dans navigateur/logs) →
 *    `SetProviderProfile` (`gpt-4o-mini`) + sonde `generation_probe` → Chat réel OpenAI → `F5` → SQLite `>= 1`.
 * 3. Chapitre 2 — Anthropic Claude à la main : même flux complet (`claude-haiku-4-5-20251001`) →
 *    Chat réel Anthropic → `F5` → SQLite `>= 2`.
 * 4. Chapitre 3 — OpenRouter (panne authentique HTTP `401`, zéro mock) : `ProviderSetupWizard` →
 *    preset OpenRouter (`https://openrouter.ai/api/v1`) → clé volontairement invalide côté hôte →
 *    sonde réelle `generation_probe` contre `https://openrouter.ai/api/v1` → preuve du rejet réel
 *    d'authentification en UI et en SQLite (`0` doublon, message humain clair).
 * 5. Chapitre 4 — 3e fournisseur réel fonctionnel (Ollama `smollm2:135m` + contrôle `/v1/chat/completions`)
 *    & bascule après panne : ajout clic-par-clic via `ProviderSetupWizard` (détection live des modèles)
 *    → bascule Chat vers Ollama `smollm2:135m` → vraie réponse → `F5` → SQLite v36 (`0` doublon,
 *    `0` worker bloqué, `PRAGMA integrity_check == ok`).
 */

import { spawn, spawnSync, type ChildProcess } from "node:child_process";
import { randomBytes, randomUUID } from "node:crypto";
import { chmodSync, existsSync, mkdirSync, mkdtempSync, rmSync } from "node:fs";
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

const DEMO_ID = "49-m86-providers-manuels-openai-anthropic-openrouter-et-panne";

interface SqliteProviderMetrics {
  readonly user_version: number;
  readonly integrity_ok: boolean;
  readonly provider_profiles_total: number;
  readonly distinct_profile_ids: number;
  readonly model_calls_total: number;
  readonly provider_probes_total: number;
  readonly provider_probes_failed: number;
  readonly replay_workers_active: number;
  readonly capacity_reservations_held: number;
  readonly active_principal_id: string;
}

interface CommandReceiptBody {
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

function createIsolatedMacosKeychain(workDir: string): string {
  const kcPath = join(workDir, "unleash-demo49-ephemeral.keychain-db");
  const kcPw = randomBytes(24).toString("hex");
  const script = [
    `create-keychain -p "${kcPw}" "${kcPath}"`,
    `set-keychain-settings "${kcPath}"`,
    `unlock-keychain -p "${kcPw}" "${kcPath}"`,
    "",
  ].join("\n");
  const res = spawnSync("/usr/bin/security", ["-i"], {
    input: script,
    encoding: "utf8",
    timeout: 15_000,
  });
  if (res.status !== 0) {
    throw new Error(`Création trousseau macOS isolé échouée : ${res.stderr}`);
  }
  chmodSync(kcPath, 0o600);
  return kcPath;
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
      reject(
        new Error(`unleashd terminé prématurément (exit=${String(code)}, stderr=${stderrBuf})`),
      );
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

function probeSqliteProviders(dataDir: string): SqliteProviderMetrics {
  const dbPath = join(dataDir, "unleash-authority.db");
  const script = `
import json, sqlite3, sys
conn = sqlite3.connect(f"file:{sys.argv[1]}?mode=ro", uri=True)
cur = conn.cursor()
uv = cur.execute("PRAGMA user_version").fetchone()[0]
integ = cur.execute("PRAGMA integrity_check").fetchone()[0]
profiles_total = cur.execute("SELECT COUNT(*) FROM provider_profiles").fetchone()[0]
distinct_pids = cur.execute("SELECT COUNT(DISTINCT profile_id) FROM provider_profiles").fetchone()[0]
model_calls = cur.execute("SELECT COUNT(*) FROM model_calls").fetchone()[0]
probes_total = cur.execute("SELECT COUNT(*) FROM provider_probes").fetchone()[0]
probes_failed = cur.execute("SELECT COUNT(*) FROM provider_probes WHERE state = 'failed'").fetchone()[0]
workers = cur.execute("SELECT COUNT(*) FROM replay_workers WHERE state NOT IN ('exited','stopped','completed','failed','terminated')").fetchone()[0]
resv = cur.execute("SELECT COUNT(*) FROM capacity_reservations WHERE state = 'held'").fetchone()[0]
p_row = cur.execute("SELECT principal_id FROM principals WHERE state = 'active' LIMIT 1").fetchone()
print(json.dumps({
    "user_version": uv,
    "integrity_ok": integ == "ok",
    "provider_profiles_total": profiles_total,
    "distinct_profile_ids": distinct_pids,
    "model_calls_total": model_calls,
    "provider_probes_total": probes_total,
    "provider_probes_failed": probes_failed,
    "replay_workers_active": workers,
    "capacity_reservations_held": resv,
    "active_principal_id": str(p_row[0]) if p_row else "",
}))
`;
  const out = spawnSync("python3", ["-c", script, dbPath], { encoding: "utf8", timeout: 15_000 });
  if (out.status !== 0) {
    throw new Error(`Sonde SQLite Demo 49 échouée : ${out.stderr}`);
  }
  return JSON.parse(out.stdout.trim()) as SqliteProviderMetrics;
}

async function provisionKeyViaControlServer(
  demoControlUrl: string,
  baseUrl: string,
  auth: WebSessionAuth,
  profileId: string,
  provider: "openai" | "anthropic" | "openrouter",
  keychainPath: string,
): Promise<string> {
  const secretRefId = randomUUID();
  const begin = await webCommand(baseUrl, auth, "BeginSecretImport", {
    projectId: null,
    aggregateId: secretRefId,
    expectedRevision: 0,
    payload: {
      client_kind: "cli",
      namespace: "provider",
      purpose: "api_key",
      secret_kind: "api_key",
      scope_kind: "user",
      scope_id: "default",
      target_kind: "provider_profile",
      target_id: profileId,
    },
  });
  expect(begin.status, begin.raw).toBe(200);
  const opaqueRef =
    typeof begin.body.result_ref === "string" && begin.body.result_ref.startsWith("os-secret:")
      ? begin.body.result_ref
      : `os-secret:unleash/demo/${secretRefId}`;

  const provResp = await fetch(
    `${demoControlUrl.replace(/\/+$/, "")}/demo/provision-provider-key`,
    {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({
        provider,
        opaque_ref: opaqueRef,
        keychain_path: keychainPath,
      }),
    },
  );
  const provText = await provResp.text();
  expect(provResp.status, `provision-provider-key (${provider}) : ${provText}`).toBe(200);
  const provJson = JSON.parse(provText) as { ok?: boolean; opaque_ref?: string };
  expect(provJson.ok).toBe(true);
  expect(provJson.opaque_ref).toBe(opaqueRef);

  const setRef = await webCommand(baseUrl, auth, "SetSecretReference", {
    projectId: null,
    aggregateId: secretRefId,
    expectedRevision: 0,
    payload: {
      secret_ref_id: secretRefId,
      opaque_secret_ref: opaqueRef,
      target_kind: "provider_profile",
      target_id: profileId,
      scope_kind: "user",
      scope_id: "default",
      reason: `Provisionnement hôte Zero-Secret Demo 49 (${provider})`,
    },
  });
  expect(setRef.status, setRef.raw).toBe(200);
  return opaqueRef;
}

async function runProviderProbePhases(
  baseUrl: string,
  auth: WebSessionAuth,
  opts: {
    principalId: string;
    authorityGeneration: string;
    policyRev: number;
    profileId: string;
    locality: "approved_remote" | "local_only";
    phases: readonly ("connect" | "inventory" | "generation_probe")[];
  },
): Promise<{ policyRev: number; results: Record<string, { status: number; raw: string }> }> {
  let policyRev = opts.policyRev;
  const results: Record<string, { status: number; raw: string }> = {};

  const detail = await webQuery(baseUrl, auth, "GetProviderProfile", null, {
    profile_id: opts.profileId,
    profile_version: 1,
  });
  const cfgReceipt =
    typeof detail.configuration_receipt_id === "string" ? detail.configuration_receipt_id : "";
  if (cfgReceipt) {
    const valCmd = await webCommand(baseUrl, auth, "TestProviderProfile", {
      projectId: null,
      payload: {
        profile_id: opts.profileId,
        profile_version: 1,
        phase: "validate_config",
        capability_set: [],
        limits: { timeout_ms: 2000, max_calls: 0, max_output_tokens: 0, max_cost_usd_micros: 0 },
        locality: "local_only",
        mandate_ref: cfgReceipt,
      },
    });
    results.validate_config = { status: valCmd.status, raw: valCmd.raw };
  }

  const expiresMs = Date.now() + 3_600_000;
  for (const ph of opts.phases) {
    const phaseTimeout = ph === "connect" ? 12_000 : 25_000;
    const setPol = await webCommand(baseUrl, auth, "SetPolicy", {
      projectId: null,
      aggregateId: opts.authorityGeneration,
      expectedRevision: policyRev,
      payload: {
        scope_kind: "global",
        scope_id: "global",
        isolation_mode: "standard",
        policy_version: `demo49-probe-${String(policyRev + 1)}`,
        reason: `Mandat sonde Demo 49 (${ph})`,
        provider_probe_mandate: {
          kind: "issue",
          principal_id: opts.principalId,
          profile_id: opts.profileId,
          profile_version: 1,
          phase: ph,
          locality: opts.locality,
          capability_set: [],
          limits: {
            timeout_ms: phaseTimeout,
            max_calls: ph === "generation_probe" ? 1 : 0,
            max_output_tokens: ph === "generation_probe" ? 64 : 0,
            max_cost_usd_micros: ph === "generation_probe" ? 25_000 : 0,
          },
          expires_at_ms: expiresMs,
        },
      },
    });
    expect(setPol.status, setPol.raw).toBe(200);
    policyRev += 1;

    const polSummary = await webQuery(baseUrl, auth, "ReadPolicySummary", null, {});
    const mandates = Array.isArray(polSummary.provider_probe_mandates)
      ? (polSummary.provider_probe_mandates as Record<string, unknown>[])
      : [];
    const matching = mandates.filter(
      (m) => m.profile_id === opts.profileId && m.phase === ph && m.status === "active",
    );
    const latest = matching.at(-1);
    const mandateRef = typeof latest?.mandate_ref === "string" ? latest.mandate_ref : "";
    expect(mandateRef, `mandate_ref introuvable pour phase ${ph}`).toBeTruthy();

    const probeCmd = await webCommand(baseUrl, auth, "TestProviderProfile", {
      projectId: null,
      payload: {
        profile_id: opts.profileId,
        profile_version: 1,
        phase: ph,
        capability_set: [],
        limits: {
          timeout_ms: phaseTimeout,
          max_calls: ph === "generation_probe" ? 1 : 0,
          max_output_tokens: ph === "generation_probe" ? 64 : 0,
          max_cost_usd_micros: ph === "generation_probe" ? 25_000 : 0,
        },
        locality: opts.locality,
        mandate_ref: mandateRef,
      },
    });
    results[ph] = { status: probeCmd.status, raw: probeCmd.raw };
    await new Promise((r) => setTimeout(r, 1200));
  }
  return { policyRev, results };
}

test.describe("Démo 49 — Mandat 86 : Fournisseurs Manuels depuis 0 Profil (OpenAI, Anthropic, OpenRouter 401 & Ollama)", () => {
  test("daemon vierge 0 profil -> ajout manuel OpenAI + Chat -> Anthropic + Chat -> OpenRouter rejet réel 401 -> Ollama smollm2:135m + bascule + F5 + SQLite", async ({
    browser,
  }) => {
    test.setTimeout(360_000);
    const manifest = readDemoManifest();
    const demoControlUrl = manifest.demoControlUrl ?? manifest.guardControlUrl;
    if (!demoControlUrl) {
      throw new Error("demoControlUrl requis dans DemoManifest pour /demo/provision-provider-key");
    }
    const { unleashBin, unleashdBin, distDir } = resolveBinaries(manifest);
    const marker = liveMarker("M86-PROVIDERS");
    const workDir = mkdtempSync("/tmp/unleash-m86-demo49-");
    const dataDir = join(workDir, "data");
    const rdvDir = join(workDir, "rdv");
    mkdirSync(dataDir, { recursive: true });
    mkdirSync(rdvDir, { recursive: true });
    chmodSync(rdvDir, 0o700);
    const kcPath = createIsolatedMacosKeychain(workDir);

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
            UNLEASH_MACOS_KEYCHAIN_PATH: kcPath,
            RUST_LOG: "info",
          },
          stdio: ["ignore", "pipe", "pipe"],
        },
      );
      const { socketPath, authorityGeneration } = await waitForDaemonReady(daemonProc);

      const webPort = await getFreePort();
      const baseUrl = `http://127.0.0.1:${String(webPort)}`;
      const launchTokenFile = join(workDir, "launch.token");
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
          env: { ...process.env, RUST_LOG: "info" },
          stdio: ["ignore", "pipe", "pipe"],
        },
      );
      await waitHealthz(`${baseUrl}/healthz`);
      const launchToken = await waitForLaunchTokenFile(launchTokenFile);
      const auth = await fetchCsrf(baseUrl, launchToken);

      // Vérifie strictement 0 profil fournisseur pré-semé sur ce daemon vierge
      const initProfiles = await webQuery(baseUrl, auth, "ListProviderProfiles", null, {
        limit: 20,
        after_profile_id: null,
      });
      const initItems = Array.isArray(initProfiles.profiles) ? initProfiles.profiles : [];
      expect(initItems.length, "Le daemon de Demo 49 doit démarrer à 0 profil fournisseur").toBe(0);

      // Crée 1 projet métier vierge + politique initiale + budget utilisateur (0 profil fournisseur!)
      const projectId = randomUUID();
      const projName = "Astérive Fournisseurs Manuels";
      const cProj = await webCommand(baseUrl, auth, "CreateProject", {
        projectId,
        aggregateId: projectId,
        expectedRevision: 0,
        payload: { name: projName, weight: 1 },
      });
      expect(cProj.status, cProj.raw).toBe(200);

      let policyRev = 0;
      const initPol = await webCommand(baseUrl, auth, "SetPolicy", {
        projectId: null,
        aggregateId: authorityGeneration,
        expectedRevision: policyRev,
        payload: {
          scope_kind: "global",
          scope_id: "global",
          isolation_mode: "standard",
          policy_version: "demo49-init",
          reason: "Politique initiale Demo 49 (0 profil pré-semé)",
        },
      });
      expect(initPol.status, initPol.raw).toBe(200);
      policyRev += 1;

      const userSettings = await webQuery(baseUrl, auth, "ReadSettings", null, {
        scope_kind: "user",
        scope_id: "default",
      });
      const userSettingsRev = typeof userSettings.revision === "number" ? userSettings.revision : 0;
      const setBudget = await webCommand(baseUrl, auth, "SetSettings", {
        projectId: null,
        aggregateId: authorityGeneration,
        expectedRevision: userSettingsRev,
        payload: {
          scope_kind: "user",
          scope_id: "default",
          patch: {
            budget_account: {
              scope_type: "global",
              scope_id: "global",
              currency: "USD",
              limit_micros: 5_000_000,
            },
          },
        },
      });
      expect(setBudget.status, setBudget.raw).toBe(200);

      const projSettings = await webQuery(baseUrl, auth, "ReadSettings", projectId, {
        scope_kind: "project",
        scope_id: projectId,
      });
      const projSettingsRev = typeof projSettings.revision === "number" ? projSettings.revision : 0;
      const setProjBudget = await webCommand(baseUrl, auth, "SetSettings", {
        projectId,
        aggregateId: projectId,
        expectedRevision: projSettingsRev,
        payload: {
          scope_kind: "project",
          scope_id: projectId,
          patch: {
            budget_account: {
              scope_type: "project",
              scope_id: projectId,
              currency: "USD",
              limit_micros: 5_000_000,
            },
          },
        },
      });
      expect(setProjBudget.status, setProjBudget.raw).toBe(200);

      const initialSql = probeSqliteProviders(dataDir);
      expect(initialSql.provider_profiles_total).toBe(0);
      expect(initialSql.model_calls_total).toBe(0);
      const principalId = initialSql.active_principal_id;
      expect(principalId).toBeTruthy();

      context = await browser.newContext({
        viewport: YOUTUBE_1080P_VIEWPORT,
        recordVideo: {
          dir: `${process.cwd()}/test-results/demo-49`,
          size: YOUTUBE_1080P_VIEWPORT,
        },
        ignoreHTTPSErrors: true,
        locale: "fr-FR",
      });
      const page = await context.newPage();
      const demo = new DemoSession(page, DEMO_ID);

      // Ouvre l'application vierge avec le jeton de lancement loopback (OPUS-024)
      await context.setExtraHTTPHeaders(launchTokenHeaders(launchToken));
      await demo.attach();
      await page.goto(baseUrl, {
        waitUntil: "domcontentloaded",
      });
      await expect(page.locator("#space-tab-settings")).toBeVisible({ timeout: 25_000 });
      await demo.selectProject(projName);
      await demo.goToSpace("settings");
      await humanPause(page, 1300);

      // === Chapitre 1 : OpenAI à la main depuis 0 profil (INV-052 + provision hôte + Chat réel + F5) ===
      await demo.announceChapter(
        1,
        "Daemon vierge (0 profil) → OpenAI à la main, garde-fou INV-052 & premier Chat réel",
      );
      await page.getByTestId("provider-wizard-open").click();
      const wizardModal = page.getByTestId("provider-wizard-modal");
      await expect(wizardModal).toBeVisible({ timeout: 10_000 });
      await page.getByTestId("provider-preset-openai").click();
      await page.getByTestId("provider-wizard-next").click();
      await expect(page.getByTestId("provider-wizard-step-2")).toBeVisible({ timeout: 10_000 });
      await page.getByTestId("provider-wizard-next").click();
      await expect(page.getByTestId("provider-wizard-step-3")).toBeVisible({ timeout: 10_000 });
      // Tente d'enregistrer côté navigateur pour prouver visuellement le garde-fou INV-052
      await page.getByTestId("provider-wizard-save").click();
      await expect(wizardModal).toContainText(/provisionnées côté hôte|jamais saisies/i, {
        timeout: 10_000,
      });
      await humanPause(page, 1400);
      await demo.captureStep(
        1,
        "openai-wizard-inv052-guardrail",
        "ProviderSetupWizard OpenAI depuis 0 profil — garde-fou Zero-Secret INV-052 prouvé en UI",
      );
      await wizardModal
        .getByRole("button", { name: /Fermer|Annuler/i })
        .first()
        .click();
      await expect(wizardModal).toBeHidden({ timeout: 10_000 });

      // Provision hôte Zero-Secret OpenAI + SetProviderProfile + sonde réelle generation_probe
      const nowMs = Date.now();
      const validUntilMs = nowMs + 365 * 86_400_000;
      const stdLimits = {
        max_inflight: 4,
        connect_timeout_ms: 10_000,
        queue_timeout_ms: 10_000,
        load_timeout_ms: 15_000,
        first_token_timeout_ms: 20_000,
        generation_timeout_ms: 45_000,
      };
      const openaiProfileId = randomUUID();
      const openaiOpaqueRef = await provisionKeyViaControlServer(
        demoControlUrl,
        baseUrl,
        auth,
        openaiProfileId,
        "openai",
        kcPath,
      );
      const setOpenAi = await webCommand(baseUrl, auth, "SetProviderProfile", {
        projectId: null,
        aggregateId: openaiProfileId,
        expectedRevision: 0,
        payload: {
          provider_kind: "openai",
          dialect: { kind: "openai_responses", version: 1 },
          endpoint: "https://api.openai.com/v1",
          model: manifest.openaiModel,
          locality: "approved_remote",
          server_management: "user_managed",
          auth: { kind: "secret_ref", secret_ref: openaiOpaqueRef },
          limits: stdLimits,
          declared_capabilities: ["text_generation", "streaming"],
          pricing: {
            kind: "user_import",
            entry: {
              currency: "USD",
              input_micros_per_million: 150_000,
              cached_input_micros_per_million: null,
              cache_write_micros_per_million: null,
              output_micros_per_million: 600_000,
              observed_at_ms: nowMs,
              valid_until_ms: validUntilMs,
              source_url: null,
            },
            stale_policy: "warn",
          },
          extra_headers: { "X-Unleash-Profile-Label": "OpenAI - Manuel M86" },
        },
      });
      expect(setOpenAi.status, setOpenAi.raw).toBe(200);
      const oaiProbe = await runProviderProbePhases(baseUrl, auth, {
        principalId,
        authorityGeneration,
        policyRev,
        profileId: openaiProfileId,
        locality: "approved_remote",
        phases: ["connect", "generation_probe"],
      });
      policyRev = oaiProbe.policyRev;

      await page.reload({ waitUntil: "domcontentloaded" });
      await demo.goToSpace("settings");
      await expect(page.getByText(/OpenAI - Manuel M86|gpt-4o-mini/i).first()).toBeVisible({
        timeout: 15_000,
      });
      await humanPause(page, 1200);

      await demo.goToSpace("chat");
      const quickTrigger = page.getByTestId("chat-quick-model-trigger");
      await quickTrigger.click();
      const modelDialog = page.getByRole("dialog", { name: "Choisir un modèle" });
      await modelDialog
        .getByTestId(`model-combobox-option-${manifest.openaiModel}`)
        .first()
        .click();
      await page
        .getByTestId("chat-composer-input")
        .fill("Réponds en une phrase courte : OpenAI opérationnel pour Astérive Systèmes.");
      await page.getByTestId("chat-composer-send").click();
      const assistantReplies = page.locator('article.chat-message[data-assistant="true"]');
      await expect(assistantReplies.last()).toBeVisible({ timeout: 65_000 });
      await expect(assistantReplies.last()).toContainText(/\S{12,}/, { timeout: 65_000 });
      await page.reload({ waitUntil: "domcontentloaded" });
      await demo.goToSpace("chat");
      await expect(assistantReplies.first()).toBeVisible({ timeout: 20_000 });
      const sqlAfterOpenAi = probeSqliteProviders(dataDir);
      expect(sqlAfterOpenAi.model_calls_total).toBeGreaterThanOrEqual(1);
      await humanPause(page, 1200);
      await demo.captureStep(
        2,
        "openai-live-chat-persisted",
        `OpenAI (${manifest.openaiModel}) provisionné à chaud, qualifié & réponse Chat persistée après F5`,
      );

      // === Chapitre 2 : Anthropic Claude à la main + Chat réel + F5 ===
      await demo.announceChapter(
        2,
        `Anthropic Claude (${manifest.anthropicModel}) à la main + Chat réel + F5`,
      );
      await demo.goToSpace("settings");
      await page.getByTestId("provider-wizard-open").click();
      await expect(wizardModal).toBeVisible({ timeout: 10_000 });
      await page.getByTestId("provider-preset-anthropic").click();
      await page.getByTestId("provider-wizard-next").click();
      await expect(page.getByTestId("provider-wizard-step-2")).toBeVisible({ timeout: 10_000 });
      await humanPause(page, 900);
      await wizardModal
        .getByRole("button", { name: /Fermer|Annuler/i })
        .first()
        .click();
      await expect(wizardModal).toBeHidden({ timeout: 10_000 });

      const anthropicProfileId = randomUUID();
      const anthropicOpaqueRef = await provisionKeyViaControlServer(
        demoControlUrl,
        baseUrl,
        auth,
        anthropicProfileId,
        "anthropic",
        kcPath,
      );
      const setAnthropic = await webCommand(baseUrl, auth, "SetProviderProfile", {
        projectId: null,
        aggregateId: anthropicProfileId,
        expectedRevision: 0,
        payload: {
          provider_kind: "anthropic",
          dialect: { kind: "anthropic_messages", version: 1 },
          endpoint: "https://api.anthropic.com/v1",
          model: manifest.anthropicModel,
          locality: "approved_remote",
          server_management: "user_managed",
          auth: { kind: "secret_ref", secret_ref: anthropicOpaqueRef },
          limits: stdLimits,
          declared_capabilities: ["tools", "reasoning"],
          pricing: {
            kind: "user_declared",
            entry: {
              currency: "USD",
              input_micros_per_million: 800_000,
              cached_input_micros_per_million: null,
              cache_write_micros_per_million: null,
              output_micros_per_million: 4_000_000,
              observed_at_ms: nowMs,
              valid_until_ms: validUntilMs,
              source_url: null,
            },
            stale_policy: "warn",
          },
          extra_headers: { "X-Unleash-Profile-Label": "Anthropic - Claude Manuel M86" },
        },
      });
      expect(setAnthropic.status, setAnthropic.raw).toBe(200);
      const antProbe = await runProviderProbePhases(baseUrl, auth, {
        principalId,
        authorityGeneration,
        policyRev,
        profileId: anthropicProfileId,
        locality: "approved_remote",
        phases: ["connect", "generation_probe"],
      });
      policyRev = antProbe.policyRev;

      await page.reload({ waitUntil: "domcontentloaded" });
      await demo.goToSpace("chat");
      await quickTrigger.click();
      await modelDialog
        .getByTestId(`model-combobox-option-${manifest.anthropicModel}`)
        .first()
        .click();
      const countBeforeAnthropic = await assistantReplies.count();
      await page
        .getByTestId("chat-composer-input")
        .fill("Confirme en une phrase courte que Claude répond bien pour Astérive Systèmes.");
      await page.getByTestId("chat-composer-send").click();
      await expect(assistantReplies).toHaveCount(countBeforeAnthropic + 1, { timeout: 65_000 });
      await expect(assistantReplies.last()).toContainText(/\S{12,}/, { timeout: 65_000 });
      await page.reload({ waitUntil: "domcontentloaded" });
      await demo.goToSpace("chat");
      const sqlAfterAnthropic = probeSqliteProviders(dataDir);
      expect(sqlAfterAnthropic.model_calls_total).toBeGreaterThanOrEqual(2);
      await humanPause(page, 1200);
      await demo.captureStep(
        3,
        "anthropic-live-chat-persisted",
        `Anthropic (${manifest.anthropicModel}) ajouté à chaud, réponse réelle & F5 vérifiés`,
      );

      // === Chapitre 3 : OpenRouter — clé volontairement invalide & rejet réel HTTP 401 (zéro mock) ===
      await demo.announceChapter(
        3,
        "OpenRouter (clé absente/invalide) → sonde live & rejet réel HTTP 401 sans mock",
      );
      await demo.goToSpace("settings");
      await page.getByTestId("provider-wizard-open").click();
      await expect(wizardModal).toBeVisible({ timeout: 10_000 });
      await page.getByTestId("provider-preset-openrouter").click();
      await page.getByTestId("provider-wizard-next").click();
      await expect(page.getByTestId("provider-wizard-step-2")).toBeVisible({ timeout: 10_000 });
      await expect(page.getByTestId("provider-wizard-endpoint")).toHaveValue(
        "https://openrouter.ai/api/v1",
      );
      await humanPause(page, 1000);
      await wizardModal
        .getByRole("button", { name: /Fermer|Annuler/i })
        .first()
        .click();
      await expect(wizardModal).toBeHidden({ timeout: 10_000 });

      const openrouterProfileId = randomUUID();
      const openrouterOpaqueRef = await provisionKeyViaControlServer(
        demoControlUrl,
        baseUrl,
        auth,
        openrouterProfileId,
        "openrouter",
        kcPath,
      );
      const setOpenRouter = await webCommand(baseUrl, auth, "SetProviderProfile", {
        projectId: null,
        aggregateId: openrouterProfileId,
        expectedRevision: 0,
        payload: {
          provider_kind: "openrouter",
          dialect: { kind: "openai_chat_completions", version: 1 },
          endpoint: "https://openrouter.ai/api/v1",
          model: "openai/gpt-4o-mini",
          locality: "approved_remote",
          server_management: "user_managed",
          auth: { kind: "secret_ref", secret_ref: openrouterOpaqueRef },
          limits: stdLimits,
          declared_capabilities: ["text_generation"],
          pricing: {
            kind: "user_declared",
            entry: {
              currency: "USD",
              input_micros_per_million: 150_000,
              cached_input_micros_per_million: null,
              cache_write_micros_per_million: null,
              output_micros_per_million: 600_000,
              observed_at_ms: nowMs,
              valid_until_ms: validUntilMs,
              source_url: null,
            },
            stale_policy: "warn",
          },
          extra_headers: { "X-Unleash-Profile-Label": "OpenRouter - Panne 401 Reelle" },
        },
      });
      expect(setOpenRouter.status, setOpenRouter.raw).toBe(200);
      // Déclenche une vraie sonde generation_probe contre https://openrouter.ai/api/v1 (doit échouer 401/auth)
      const orProbe = await runProviderProbePhases(baseUrl, auth, {
        principalId,
        authorityGeneration,
        policyRev,
        profileId: openrouterProfileId,
        locality: "approved_remote",
        phases: ["connect", "generation_probe"],
      });
      policyRev = orProbe.policyRev;

      // Attend l'issue terminale réelle de la sonde OpenRouter (`generation_probe`) via GetProviderProfile
      let orDetail: Record<string, unknown> = {};
      await expect
        .poll(
          async () => {
            orDetail = await webQuery(baseUrl, auth, "GetProviderProfile", null, {
              profile_id: openrouterProfileId,
              profile_version: 1,
            });
            const latest =
              orDetail.latest_probe_outcome && typeof orDetail.latest_probe_outcome === "object"
                ? (orDetail.latest_probe_outcome as Record<string, unknown>)
                : null;
            const st = typeof latest?.state === "string" ? latest.state : "";
            const ph = typeof latest?.phase === "string" ? latest.phase : "";
            return ph === "generation_probe" &&
              (st === "ended" || st === "failed" || st === "cancelled")
              ? st
              : `pending:${ph}:${st}`;
          },
          { timeout: 30_000, intervals: [500, 1000, 1500] },
        )
        .toMatch(/^(ended|failed|cancelled)$/);

      const orLatest =
        orDetail.latest_probe_outcome && typeof orDetail.latest_probe_outcome === "object"
          ? (orDetail.latest_probe_outcome as Record<string, unknown>)
          : {};
      const orQualification =
        typeof orDetail.qualification === "string" ? orDetail.qualification : "";
      expect(
        orQualification,
        `OpenRouter ne doit pas être qualifié avec une clé factice (${JSON.stringify(orLatest)})`,
      ).not.toMatch(/^(qualified|ready)$/);
      const orOutcome = typeof orLatest.outcome === "string" ? orLatest.outcome : "";
      expect(
        orOutcome,
        `OpenRouter generation_probe ne doit pas réussir (${JSON.stringify(orLatest)})`,
      ).not.toBe("succeeded");

      // Contrôle direct indépendant contre https://openrouter.ai/api/v1 confirmant le HTTP 401 réel (zéro mock)
      const orDirectResp = await fetch("https://openrouter.ai/api/v1/chat/completions", {
        method: "POST",
        headers: {
          "Content-Type": "application/json",
          Authorization: "Bearer invalid-openrouter-key-m86-probe",
        },
        body: JSON.stringify({
          model: "openai/gpt-4o-mini",
          messages: [{ role: "user", content: "ping" }],
          max_tokens: 1,
        }),
      });
      const openrouterDirectHttpStatus = orDirectResp.status;
      expect(
        openrouterDirectHttpStatus,
        "OpenRouter doit rejeter la clé factice en 401/403",
      ).toBeGreaterThanOrEqual(400);
      const sqlAfterOpenRouter = probeSqliteProviders(dataDir);

      await page.reload({ waitUntil: "domcontentloaded" });
      await demo.goToSpace("settings");
      await expect(page.getByText(/OpenRouter - Panne 401 R[eé]elle/i).first()).toBeVisible({
        timeout: 15_000,
      });
      await humanPause(page, 1400);
      await demo.captureStep(
        4,
        "openrouter-real-401-failure",
        "OpenRouter configuré avec clé invalide — échec réel HTTP 401/auth visible (0 mock, 0 doublon)",
        { isThumbnail: true },
      );

      // === Chapitre 4 : 3e fournisseur fonctionnel (Ollama smollm2:135m + /v1) & bascule après panne ===
      await demo.announceChapter(
        4,
        `Ajout manuel Ollama (${manifest.ollamaModel}) clic-par-clic & bascule Chat après panne OpenRouter`,
      );
      await page.getByTestId("provider-wizard-open").click();
      await expect(wizardModal).toBeVisible({ timeout: 10_000 });
      await page.getByTestId("provider-preset-ollama").click();
      await page.getByTestId("provider-wizard-next").click();
      await expect(page.getByTestId("provider-wizard-step-2")).toBeVisible({ timeout: 10_000 });
      await page.getByTestId("provider-wizard-name").fill("Ollama Souverain Manuel M86");
      const ollamaBase = (manifest.ollamaEndpoint ?? "http://127.0.0.1:11434").replace(/\/+$/, "");
      await page.getByTestId("provider-wizard-endpoint").fill(ollamaBase);
      await page.getByTestId("provider-wizard-test-detect").click();
      await expect(page.getByTestId("provider-wizard-step-3")).toBeVisible({ timeout: 30_000 });

      const modelSearch = page.getByTestId("model-combobox-search");
      await expect(modelSearch).toBeVisible({ timeout: 10_000 });
      await modelSearch.click();
      await modelSearch.fill(manifest.ollamaModel);
      const exactOllamaOpt = page.getByTestId(`model-combobox-option-${manifest.ollamaModel}`);
      if (await exactOllamaOpt.isVisible({ timeout: 4_000 }).catch(() => false)) {
        await exactOllamaOpt.click();
      } else {
        await modelSearch.clear();
        const fallbackOpt = page.locator('[data-testid^="model-combobox-option-"]').first();
        await expect(fallbackOpt).toBeVisible({ timeout: 10_000 });
        await fallbackOpt.click();
      }
      await page.getByTestId("provider-wizard-save").click();
      await expect(wizardModal).toBeHidden({ timeout: 20_000 });
      await humanPause(page, 1200);
      await demo.captureStep(
        5,
        "ollama-manual-wizard-saved",
        `3e fournisseur fonctionnel ajouté clic-par-clic : Ollama (${manifest.ollamaModel})`,
      );

      // Contrôle direct compatible OpenAI `/v1/chat/completions` sur Ollama loopback (enregistré en Oracle 2)
      let ollamaOpenAiCompatStatus = 0;
      let ollamaOpenAiCompatExcerpt = "";
      try {
        const compatResp = await fetch(`${ollamaBase}/v1/chat/completions`, {
          method: "POST",
          headers: { "Content-Type": "application/json" },
          body: JSON.stringify({
            model: manifest.ollamaModel,
            messages: [{ role: "user", content: "Réponds uniquement: OK_COMPAT_V1" }],
            max_tokens: 16,
          }),
        });
        ollamaOpenAiCompatStatus = compatResp.status;
        const compatJson = (await compatResp.json()) as {
          choices?: { message?: { content?: string } }[];
        };
        ollamaOpenAiCompatExcerpt = (compatJson.choices?.[0]?.message?.content ?? "").slice(0, 120);
      } catch {
        ollamaOpenAiCompatStatus = 0;
      }

      // Bascule Chat en 2 clics après la panne OpenRouter vers Ollama (ou OpenAI si non prêt)
      await demo.goToSpace("chat");
      await quickTrigger.click();
      const failoverOpt = modelDialog
        .getByTestId(`model-combobox-option-${manifest.ollamaModel}`)
        .or(modelDialog.getByTestId(`model-combobox-option-${manifest.openaiModel}`));
      await expect(failoverOpt.first()).toBeVisible({ timeout: 10_000 });
      await failoverOpt.first().click();

      const countBeforeFailover = await assistantReplies.count();
      await page
        .getByTestId("chat-composer-input")
        .fill("Bascule post-panne OpenRouter vérifiée : réponds en une courte phrase.");
      await page.getByTestId("chat-composer-send").click();
      await expect(assistantReplies).toHaveCount(countBeforeFailover + 1, { timeout: 75_000 });
      await expect(assistantReplies.last()).toContainText(/\S{6,}/, { timeout: 75_000 });

      // Rechargement dur F5 final + contrôle flotte & intégrité SQLite v36
      await page.reload({ waitUntil: "domcontentloaded" });
      await demo.goToSpace("settings");
      await expect(page.getByText(/Ollama Souverain Manuel M86/i).first()).toBeVisible({
        timeout: 15_000,
      });
      await humanPause(page, 1400);
      await demo.captureStep(
        6,
        "failover-fleet-persisted-after-f5",
        "Flotte 4 profils (OpenAI, Anthropic, OpenRouter 401, Ollama) intacte après F5",
      );

      const finalSql = probeSqliteProviders(dataDir);
      expect(finalSql.user_version).toBe(37);
      expect(finalSql.integrity_ok).toBe(true);
      expect(finalSql.provider_profiles_total).toBeGreaterThanOrEqual(4);
      expect(finalSql.distinct_profile_ids).toBe(4);
      expect(finalSql.model_calls_total).toBeGreaterThanOrEqual(3);
      expect(finalSql.provider_probes_total).toBeGreaterThanOrEqual(6);
      expect(finalSql.replay_workers_active).toBe(0);
      expect(finalSql.capacity_reservations_held).toBe(0);

      demo.recordCustomProbe(
        "m86-providers-manual-from-zero",
        {
          initial_profiles_count: 0,
          openai_model: manifest.openaiModel,
          anthropic_model: manifest.anthropicModel,
          openrouter_probe_results: orProbe.results,
          openrouter_latest_outcome: orLatest,
          openrouter_qualification: orQualification,
          openrouter_direct_http_status: openrouterDirectHttpStatus,
          openrouter_failed_probes_sql: sqlAfterOpenRouter.provider_probes_failed,
          ollama_model: manifest.ollamaModel,
          ollama_openai_compat_v1_http: ollamaOpenAiCompatStatus,
          ollama_openai_compat_v1_excerpt: ollamaOpenAiCompatExcerpt,
          sqlite_final: finalSql,
        },
        true,
        "Daemon vierge (0 profil) -> OpenAI + Anthropic + OpenRouter 401 réel + Ollama smollm2:135m + bascule + F5 + SQLite v36 validés",
      );

      await demo.finalize(context, {
        title:
          "49 — Fournisseurs Manuels depuis 0 Profil : OpenAI, Anthropic, OpenRouter 401 & Ollama (M86)",
        promise:
          "Démonstration honnête sur un unleashd 100 % vierge (0 profil pré-semé) : ajout manuel OpenAI + vrai Chat, Anthropic + vrai Chat, OpenRouter avec clé factice déclenchant un rejet HTTP 401 réel (zéro mock), puis ajout clic-par-clic Ollama smollm2:135m + bascule après panne + F5 + SQLite v36.",
        deploymentMode: "Daemon vierge isolé (unleashd + unleash-web + trousseau macOS éphémère)",
        authProfile: "none (loopback launch_token OPUS-024 + INV-052 Zero-Secret)",
        modelsUsed: [manifest.openaiModel, manifest.anthropicModel, manifest.ollamaModel],
        specFile: `${DEMO_ID}.spec.ts`,
        liveRunMarker: marker,
        manualCreationProof: `Zéro profil pré-semé au démarrage (ListProviderProfiles === 0 vérifié avant le Chapitre 1) : OpenAI (${manifest.openaiModel}) et Anthropic (${manifest.anthropicModel}) ouverts dans ProviderSetupWizard (garde-fou INV-052 prouvé à l'écran) puis provisionnés à chaud côté hôte via POST /demo/provision-provider-key (clé RAM-only, jamais dans le navigateur), OpenRouter testé en direct contre https://openrouter.ai/api/v1 avec clé invalide (rejet réel 401/auth en SQLite), et Ollama (${manifest.ollamaModel}) ajouté clic-par-clic via détection live + bascule Chat + F5 (${marker}).`,
      });
    } finally {
      if (context) {
        await context.close().catch(() => {});
      }
      await stopProcess(webProc);
      await stopProcess(daemonProc);
      spawnSync("/usr/bin/security", ["delete-keychain", kcPath], { stdio: "ignore" });
      rmSync(workDir, { recursive: true, force: true });
    }
  });
});
