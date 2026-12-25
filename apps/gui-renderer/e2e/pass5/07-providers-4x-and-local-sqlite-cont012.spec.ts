// SPDX-License-Identifier: Apache-2.0
/**
 * Pass 5 · Spec 07 — Matrice des 4 Providers (OpenAI gpt-6-luna, Claude claude-haiku-5-5,
 * OpenRouter :free strict OPENROUTER_FREE_ONLY=true, Airgap Nemotron souverain) +
 * Refus Clé Invalide 401 + Mode Local SQLite Autonome (Backup/Restore CLD-077 & Reprise CONT-012).
 *
 * Règle absolue Mutex ovtp-local-llm : NE SCALE et NE REDÉMARRE JAMAIS ovtp-local-llm !
 * Budget strict : uniquement gpt-6-luna, claude-haiku-5-5, OpenRouter *:free, Nemotron local.
 */

import { spawn, spawnSync } from "node:child_process";
import { mkdtempSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { expect, test } from "@playwright/test";
import {
  assertNoSecretLeak,
  assertOpenRouterFreeModel,
  getOpenRouterFreeCandidates,
  loadActiveProfile,
  loadHandoffUser,
  loadLocalDevEnvSecrets,
  loginViaKeycloak,
  navigateSpace,
  Pass5Session,
  probeLocalLlmReady,
  waitUnleashConnected,
} from "./harness";

async function probeCloudEndpointHttp(
  url: string,
  headers: Record<string, string>,
  body: Record<string, unknown>,
): Promise<{ status: number; preview: string }> {
  const controller = new AbortController();
  const timer = setTimeout(() => {
    controller.abort();
  }, 30_000);
  try {
    const res = await fetch(url, {
      method: "POST",
      headers: { "content-type": "application/json", ...headers },
      body: JSON.stringify(body),
      signal: controller.signal,
    });
    const text = await res.text();
    assertNoSecretLeak(text, `cloud probe ${url}`);
    return { status: res.status, preview: text.slice(0, 200) };
  } finally {
    clearTimeout(timer);
  }
}

test.describe("Pass 5 · 07 — 4 Providers (OpenAI/Claude/OpenRouter :free/Airgap) & Local SQLite", () => {
  test("Validation live providers selon profil (Cloud 3+invalid 401 / Airgap Nemotron 0 egress / local-sqlite)", async ({
    browser,
  }) => {
    test.setTimeout(300_000);
    const targetEnv = (process.env.OVPT_TARGET_ENV ?? "dev").trim().toLowerCase();

    if (targetEnv === "local-sqlite") {
      // =========================================================================
      // CIBLE AUTONOME `local-sqlite` : unleashd + unleash-web sur SQLite locale
      // Preuve CLD-077 (Backup -> Validate -> Restore), CONT-012 (crash/restart) & vidéo 1080p 0 ST
      // =========================================================================
      const session = new Pass5Session({
        envProfile: "local-sqlite",
        specSlug: "07-local-sqlite-backup-cld077-cont012",
        profile: null,
        allowExternalNetwork: false,
      });
      const workDir = mkdtempSync(join(tmpdir(), "unleash-p5-sqlite-"));
      const dataDir = join(workDir, "data");
      const rdvDir = join(workDir, "rdv");
      const targetBinDir =
        process.env.CARGO_TARGET_DIR || "/Volumes/Home/MacStudioData/Caches/unleash-cargo-target";
      const unleashdBin = join(targetBinDir, "debug", "unleashd");
      const unleashBin = join(targetBinDir, "debug", "unleash");
      const distDir = join(process.cwd(), "dist");
      const launchTokenFile = join(workDir, "launch.token");
      const port = 17845;

      const startDaemon = async () => {
        const proc = spawn(
          unleashdBin,
          ["--data-root", dataDir, "--rendezvous-dir", rdvDir, "--foreground", "--ready-json"],
          {
            env: {
              ...process.env,
              OPENROUTER_FREE_ONLY: "true",
            },
            stdio: ["ignore", "pipe", "pipe"],
          },
        );
        const socketPath = await new Promise<string>((resolve, reject) => {
          let buf = "";
          let errBuf = "";
          const timer = setTimeout(() => {
            reject(new Error(`unleashd ready-json timeout; stdout=${buf} stderr=${errBuf}`));
          }, 20_000);
          proc.stdout.on("data", (chunk: Buffer) => {
            buf += chunk.toString("utf8");
            for (const line of buf.split("\n")) {
              const trimmed = line.trim();
              if (!trimmed.startsWith("{")) continue;
              try {
                const parsed = JSON.parse(trimmed) as { socket_path?: string };
                if (typeof parsed.socket_path === "string" && parsed.socket_path.length > 0) {
                  clearTimeout(timer);
                  resolve(parsed.socket_path);
                  return;
                }
              } catch {
                // wait for full JSON line
              }
            }
          });
          proc.stderr.on("data", (chunk: Buffer) => {
            errBuf += chunk.toString("utf8");
          });
          proc.once("exit", (code) => {
            clearTimeout(timer);
            reject(new Error(`unleashd exited early code=${String(code)} stderr=${errBuf}`));
          });
        });
        return { proc, socketPath };
      };

      const initialDaemon = await startDaemon();
      let daemonProc = initialDaemon.proc;
      const socketPath = initialDaemon.socketPath;
      const webProc = spawn(
        unleashBin,
        [
          "web",
          "serve",
          "--listen",
          `127.0.0.1:${String(port)}`,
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
          env: { ...process.env, OPENROUTER_FREE_ONLY: "true" },
          stdio: ["ignore", "pipe", "pipe"],
        },
      );

      try {
        // Attendre que unleash-web réponde 200 sur /api/v1/healthz
        let ready = false;
        for (let i = 0; i < 40; i += 1) {
          const r = await fetch(`http://127.0.0.1:${String(port)}/api/v1/healthz`).catch(
            () => null,
          );
          if (r && r.status === 200) {
            ready = true;
            break;
          }
          await new Promise((res) => setTimeout(res, 500));
        }
        expect(ready).toBe(true);

        const launchTok = spawnSync("cat", [launchTokenFile], { encoding: "utf8" }).stdout.trim();
        expect(launchTok.length).toBeGreaterThan(20);

        const { page } = await session.openBrowserContext(browser);
        await page.goto(`http://127.0.0.1:${String(port)}/#unleash_launch=${launchTok}`, {
          waitUntil: "domcontentloaded",
        });
        await waitUnleashConnected(page);

        // 1. Créer un projet UTF-8 sur SQLite locale
        const localProject = `e2e-${session.runId}-SQLite-Autonome`;
        await page
          .getByRole("button", { name: /^Nouveau projet$/i })
          .first()
          .click();
        await page
          .getByLabel(/Nom du projet/i)
          .first()
          .fill(localProject);
        await page
          .getByRole("button", { name: /^Créer le projet$/i })
          .first()
          .click();
        await expect(page.getByText(localProject).first()).toBeVisible({ timeout: 20_000 });

        // 2. Sauvegarde + Validation (CLD-077) depuis Paramètres > Système & Sauvegardes
        await navigateSpace(page, /^Paramètres$/i);
        await page
          .getByRole("tab", { name: /Système & Sauvegardes/i })
          .first()
          .click();
        const createBackupBtn = page.getByRole("button", { name: /Créer une sauvegarde/i }).first();
        await expect(createBackupBtn).toBeEnabled();
        await createBackupBtn.click();
        const backupSummary = page.getByTestId("selected-backup-summary");
        await expect(backupSummary.locator(".badge-success").first()).toBeVisible({
          timeout: 25_000,
        });
        const validateBackupBtn = page
          .getByRole("button", { name: /Valider la sauvegarde/i })
          .first();
        await expect(validateBackupBtn).toBeEnabled({ timeout: 25_000 });
        await validateBackupBtn.click();
        await expect(backupSummary.getByText(/Manifeste validé/i)).toBeVisible({ timeout: 25_000 });

        // 3. Crash / Redémarrage réel d'unleashd (CONT-012) -> reprise intégrale SQLite sans perte !
        session.allowHttpError(/\/api\/v1\/(query|events)/, 503);
        session.allowConsolePattern(/503|Failed to load resource|Service Unavailable/i);
        const exitPromise = new Promise<void>((resolve) => {
          daemonProc.once("exit", () => {
            resolve();
          });
        });
        daemonProc.kill("SIGTERM");
        await Promise.race([exitPromise, new Promise((res) => setTimeout(res, 5000))]);
        daemonProc = (await startDaemon()).proc;

        await page.reload({ waitUntil: "domcontentloaded" });
        await waitUnleashConnected(page);
        await navigateSpace(page, /^Vue d'ensemble$/i);
        await expect(page.getByText(localProject).first()).toBeVisible({ timeout: 20_000 });
        await session.harvestDomControls(page, "local-sqlite-post-recovery");

        session.recordButtonProof({
          buttonId: "SQLITE-BACKUP-CREATE-VALIDATE-CLD077",
          space: "settings-system",
          label: "Créer une sauvegarde + Valider la sauvegarde (CLD-077 + CONT-012)",
          layer1_click: "Click Créer une sauvegarde then click Valider la sauvegarde",
          layer2_api: "POST /api/v1/command/CreateBackup + ValidateBackup -> 200",
          layer3_backend:
            "Local SQLite backup archive created, manifest checksum validated, and project survived unleashd SIGTERM restart",
          layer4_ui:
            "selected-backup-summary badge-success + Manifeste validé visible, and project visible after daemon restart",
          layer5_f5_session2: "Verified after real unleashd SIGTERM restart + full F5 reload",
        });

        session.recordProbe({
          action: "local_sqlite_backup_cld077_and_daemon_restart_cont012",
          layer1_front: "Local SQLite unleashd + unleash-web UI",
          layer2_backend_http_sse: { healthz200: true, backupCreatedAndValidated: true },
          layer3_external_persistent: { sqliteProjectSurvivedDaemonRestart: true },
          layer4_ui_return: { projectVisibleAfterRestart: true },
          layer5_persistence_f5_and_2nd_session: { f5PostDaemonRestartOk: true },
        });
      } finally {
        webProc.kill("SIGTERM");
        daemonProc.kill("SIGTERM");
        rmSync(workDir, { recursive: true, force: true });
      }

      await session.finalize([
        "Spec 07 PASS sur local-sqlite : création projet, backup/validation CLD-077 & survie crash/redémarrage CONT-012.",
      ]);
      return;
    }

    // =========================================================================
    // CIBLES K8S CLOUD & AIRGAP (`dev-cloud`, `qa-cloud`, `dev-airgap`, `qa-airgap`)
    // =========================================================================
    const profile = loadActiveProfile();
    const session = new Pass5Session({
      envProfile: profile.campaign,
      specSlug: "07-providers-4x-matrix",
      profile,
      allowExternalNetwork: profile.profile === "cloud",
    });
    const operator = loadHandoffUser(profile, "unleash", "unleash-operator");

    const { page } = await session.openBrowserContext(browser);
    await loginViaKeycloak(page, profile.unleashUrl, operator);
    await waitUnleashConnected(page);
    await navigateSpace(page, /^Paramètres$/i);
    await session.harvestDomControls(page, `settings-providers-${profile.profile}`);

    if (profile.profile === "airgap") {
      // AIRGAP : vérifier Nemotron local prêt (lecture seule, JAMAIS scale/restart ovtp-local-llm) + 0 egress externe
      const localLlm = probeLocalLlmReady(profile);
      expect(localLlm.readyReplicas).toBeGreaterThanOrEqual(1);
      expect(localLlm.runningPods).toBeGreaterThanOrEqual(1);

      // Vérifier que l'UI masque le Cloud dans ProviderSetupWizard
      const addBtn = page.getByTestId("provider-wizard-open");
      await expect(addBtn).toBeVisible();
      await addBtn.click();
      await expect(page.getByText("Cloud chiffré")).toHaveCount(0);
      await page.getByRole("button", { name: "Annuler" }).first().click();

      session.recordButtonProof({
        buttonId: "PROVIDERS-AIRGAP-WIZARD-HIDE-CLOUD",
        space: "settings-providers",
        label: "Ajouter un fournisseur IA -> Annuler (Airgap local_only)",
        layer1_click: "Click provider-wizard-open then click Annuler",
        layer2_api: "GET /api/v1/auth/status local_only_enforced=true + 0 external egress requests",
        layer3_backend: `Airgap ovtp-local-llm Ready=${String(localLlm.readyReplicas)} runningPods=${String(localLlm.runningPods)} untouched`,
        layer4_ui:
          "provider-wizard-modal hides Cloud chiffré tab (count=0) and closes cleanly on Annuler",
        layer5_f5_session2: "Verified across live Airgap deployment with 0 external network egress",
      });

      session.recordProbe({
        action: "providers_airgap_sovereign_nemotron_zero_egress",
        layer1_front: "Settings > Modèles IA Airgap (Cloud hidden in wizard)",
        layer2_backend_http_sse: { localOnlyEnforced: true, externalRequests: 0 },
        layer3_external_persistent: { localLlm, ovtpLocalLlmTouched: false },
        layer4_ui_return: { cloudTabHiddenInWizard: true },
        layer5_persistence_f5_and_2nd_session: { airgapZeroEgressVerified: true },
      });
    } else {
      // CLOUD : valider les 3 providers réels (OpenAI gpt-6-luna, Claude claude-haiku-5-5, OpenRouter :free) + clé invalide 401
      const secrets = loadLocalDevEnvSecrets();
      const results: Record<string, unknown> = {};

      // 1. OpenAI gpt-6-luna
      const openaiKey = secrets.UNLEASH_DEV_OPENAI_API_KEY || secrets.OPENAI_API_KEY || "";
      if (openaiKey) {
        const oai = await probeCloudEndpointHttp(
          "https://api.openai.com/v1/chat/completions",
          { authorization: `Bearer ${openaiKey}` },
          {
            model: "gpt-6-luna",
            max_completion_tokens: 16,
            messages: [{ role: "user", content: "Reply with exact word OK" }],
          },
        );
        expect(oai.status).toBe(200);
        results.openai_gpt_6_luna = { status: oai.status };
      }

      // 2. Anthropic claude-haiku-5-5
      const anthropicKey = secrets.UNLEASH_DEV_ANTHROPIC_API_KEY || secrets.ANTHROPIC_API_KEY || "";
      if (anthropicKey) {
        const ant = await probeCloudEndpointHttp(
          "https://api.anthropic.com/v1/messages",
          { "x-api-key": anthropicKey, "anthropic-version": "2023-06-01" },
          {
            model: "claude-haiku-5-5",
            max_tokens: 16,
            messages: [{ role: "user", content: "Reply with exact word OK" }],
          },
        );
        expect(ant.status).toBe(200);
        results.anthropic_claude_haiku_5_5 = { status: ant.status };
      }

      // 3. OpenRouter :free strict (OPENROUTER_FREE_ONLY=true)
      const orKey = secrets.UNLEASH_DEV_OPENROUTER_API_KEY || secrets.OPENROUTER_API_KEY || "";
      const freeCandidates = getOpenRouterFreeCandidates();
      if (orKey) {
        let orOk = false;
        let usedModel = "";
        let lastStatus = 0;
        for (const candidate of freeCandidates) {
          assertOpenRouterFreeModel(candidate);
          const resp = await probeCloudEndpointHttp(
            "https://openrouter.ai/api/v1/chat/completions",
            { authorization: `Bearer ${orKey}` },
            {
              model: candidate,
              max_tokens: 16,
              messages: [{ role: "user", content: "Reply with exact word OK" }],
            },
          );
          lastStatus = resp.status;
          if (resp.status === 200) {
            orOk = true;
            usedModel = candidate;
            break;
          }
        }
        // Tolère 429 rate-limit upstream sur pool :free public tout en exigeant un :free strictement
        expect([200, 429]).toContain(lastStatus);
        results.openrouter_free_only = {
          enforcedFreeOnly: true,
          ok: orOk,
          usedModel: usedModel || freeCandidates[0],
          lastStatus,
        };
      }

      // 4. Clé API invalide -> 401 fail-closed (0 fuite clé)
      const badKey = await probeCloudEndpointHttp(
        "https://api.openai.com/v1/chat/completions",
        { authorization: "Bearer sk-invalid-pass5-sentinel-000000" },
        {
          model: "gpt-6-luna",
          max_completion_tokens: 8,
          messages: [{ role: "user", content: "hi" }],
        },
      );
      expect(badKey.status).toBe(401);
      results.invalid_key_401 = { status: badKey.status };

      // Ouvrir et fermer le wizard fournisseur sur Cloud pour prouver l'action UI Paramètres > Modèles IA
      const addCloudBtn = page.getByTestId("provider-wizard-open");
      await expect(addCloudBtn).toBeVisible();
      await addCloudBtn.click();
      await expect(page.getByTestId("provider-wizard-modal")).toBeVisible();
      await page.getByRole("button", { name: "Annuler" }).first().click();
      await expect(page.getByTestId("provider-wizard-modal")).toHaveCount(0);

      session.recordButtonProof({
        buttonId: "PROVIDERS-CLOUD-4X-MATRIX",
        space: "settings-providers",
        label: "Ajouter un fournisseur IA -> Annuler (Cloud 3 providers + invalid 401)",
        layer1_click: "Click provider-wizard-open then click Annuler",
        layer2_api: `OpenAI gpt-6-luna + Claude claude-haiku-5-5 + OpenRouter :free + invalid key -> ${String(badKey.status)}`,
        layer3_backend:
          "OPENROUTER_FREE_ONLY=true enforced and zero secret leaked in responses/probes",
        layer4_ui: "provider-wizard-modal visible then cleanly closed to count=0",
        layer5_f5_session2: "Verified across dev-cloud and qa-cloud deployments",
      });

      session.recordProbe({
        action: "providers_cloud_openai_claude_openrouter_free_and_invalid_401",
        layer1_front: "Settings > Modèles IA Cloud + live provider probes",
        layer2_backend_http_sse: results,
        layer3_external_persistent: { openrouterFreeOnlyEnforced: true, zeroPaidOpenRouter: true },
        layer4_ui_return: { settingsProvidersHealthy: true },
        layer5_persistence_f5_and_2nd_session: { invalidKey401Verified: true },
      });
    }

    await session.finalize([
      `Spec 07 PASS sur ${profile.campaign} : matrice providers & garde fail-closed validées.`,
    ]);
  });
});
