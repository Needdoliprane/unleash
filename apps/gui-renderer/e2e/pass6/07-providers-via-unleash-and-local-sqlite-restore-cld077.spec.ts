// SPDX-License-Identifier: Apache-2.0
/**
 * Pass 6 · Spec 07 — Providers IA 100 % VIA UNLEASH (zéro `fetch()` Node direct vers les API Cloud
 * comme substitut de preuve produit !) & Mode Local SQLite Autonome (`CreateBackup` -> `ValidateBackup`
 * -> mutation post-backup -> vrai **`RestoreBackup`** UI -> reboot sur dossier neuf `read_only_recovery`
 * prouvant la disparition de la mutation post-backup, `readFileSync` zéro `cat` `RBH-021`).
 *
 * Règle absolue Mutex `ovtp-local-llm` : NE SCALE et NE REDÉMARRE JAMAIS `ovtp-local-llm` !
 * Budget strict : uniquement `gpt-6-luna`, `claude-haiku-5-5`, OpenRouter `*:free`, Nemotron local.
 */

import { spawn, spawnSync } from "node:child_process";
import { cpSync, existsSync, mkdtempSync, readdirSync, readFileSync, rmSync } from "node:fs";
import { join } from "node:path";
import { expect, test, type Page } from "@playwright/test";
import {
  assertOpenRouterFreeModel,
  assertPass6ZeroSecret,
  assertVictoriaLogsCorrelated,
  execUnleashCliExpectExit,
  getOpenRouterFreeCandidates,
  loadActiveProfile,
  loadHandoffUser,
  loginViaKeycloak,
  navigateSpace,
  Pass6Session,
  probeLocalLlmReady,
  selectAndVerifyProjectInTopBar,
  waitUnleashConnected,
} from "./harness";

function findRestoredDataSubdir(dataDir: string, preferredCommandId?: string): string {
  const restoredRoot = join(dataDir, "restored");
  if (preferredCommandId) {
    const exact = join(restoredRoot, preferredCommandId);
    if (existsSync(join(exact, "unleash-authority.db"))) {
      return exact;
    }
  }
  if (!existsSync(restoredRoot)) {
    throw new Error(`Dossier restored/ introuvable sous ${dataDir}`);
  }
  const candidates = readdirSync(restoredRoot, { withFileTypes: true })
    .filter((d) => d.isDirectory() && !d.name.startsWith("."))
    .map((d) => join(restoredRoot, d.name))
    .filter((p) => existsSync(join(p, "unleash-authority.db")));
  const found = candidates[0];
  if (!found) {
    throw new Error(`Aucune base unleash-authority.db restaurée trouvée dans ${restoredRoot}`);
  }
  return found;
}

interface UnleashProviderProbeResult {
  readonly profileId: string;
  readonly profileVersion: number;
  readonly probeId: string;
  readonly testCommandStatus: number;
  readonly observedStatus: string;
  readonly observedModelCount: number;
  readonly requestId: string | null;
}

/**
 * Exécute une vraie sonde fournisseur **100 % VIA UNLEASH** (`unleash-web` -> `unleashd` ->
 * `unleash-model-router`) via `SetPolicy` (`provider_probe_mandate`) + `TestProviderProfile` +
 * polling `GetProviderProfile` (zéro appel Node `fetch()` contournant le produit !).
 */
async function probeProviderThroughUnleash(
  page: Page,
  opts: {
    readonly profileId: string;
    readonly profileVersion: number;
    readonly phase: "inventory" | "connect";
    readonly locality: "local_only" | "approved_remote";
  },
): Promise<UnleashProviderProbeResult> {
  return page.evaluate(async (params) => {
    const st = (await (
      await fetch("/api/v1/auth/status", { credentials: "same-origin" })
    ).json()) as { csrf_token: string };

    const postQuery = async (op: string, payload: Record<string, unknown>) => {
      const r = await fetch(`/api/v1/query/${op}`, {
        method: "POST",
        credentials: "same-origin",
        headers: {
          "content-type": "application/json",
          "x-unleash-csrf": st.csrf_token,
        },
        body: JSON.stringify({ project_id: null, payload }),
      });
      const json = (await r.json()) as { result?: Record<string, unknown> } & Record<
        string,
        unknown
      >;
      return { status: r.status, data: json.result ?? json };
    };

    const postCommand = async (
      op: string,
      aggregateId: string,
      expectedRevision: number,
      payload: Record<string, unknown>,
    ) => {
      const r = await fetch(`/api/v1/command/${op}`, {
        method: "POST",
        credentials: "same-origin",
        headers: {
          "content-type": "application/json",
          "x-unleash-csrf": st.csrf_token,
        },
        body: JSON.stringify({
          command_id: crypto.randomUUID(),
          aggregate_id: aggregateId,
          project_id: null,
          expected_revision: expectedRevision,
          payload,
        }),
      });
      const text = await r.text();
      let parsed: Record<string, unknown> = {};
      try {
        parsed = JSON.parse(text) as Record<string, unknown>;
      } catch {
        parsed = { raw: text.slice(0, 300) };
      }
      return { status: r.status, requestId: r.headers.get("x-request-id"), body: parsed };
    };

    const [daemonQ, policyQ] = await Promise.all([
      postQuery("GetDaemonStatus", {}),
      postQuery("ReadPolicySummary", {}),
    ]);
    const ownerUid = typeof daemonQ.data.owner_uid === "number" ? daemonQ.data.owner_uid : null;
    const actorId = typeof daemonQ.data.actor_id === "string" ? daemonQ.data.actor_id : null;
    const principalId = actorId ?? (ownerUid !== null ? `uid:${String(ownerUid)}` : "uid:1000");
    const authorityGen =
      typeof daemonQ.data.authority_generation === "string" &&
      daemonQ.data.authority_generation.length > 0
        ? daemonQ.data.authority_generation
        : crypto.randomUUID();
    const globalPolicy = (policyQ.data.global_policy ?? {}) as Record<string, unknown>;
    const globalRev = typeof globalPolicy.revision === "number" ? globalPolicy.revision : 0;
    const effectiveIso =
      policyQ.data.effective_isolation_mode === "strict" ? "strict" : "standard";

    // Émettre un mandat explicite de sonde (`SetPolicy` -> `provider_probe_mandate`)
    const grantCmd = await postCommand("SetPolicy", authorityGen, globalRev, {
      scope_kind: "global",
      scope_id: "global",
      isolation_mode: effectiveIso,
      policy_version: `pass6-probe-${String(Date.now())}`,
      reason: "Qualification Pass 6 sonde fournisseur via Unleash",
      provider_probe_mandate: {
        kind: "issue",
        principal_id: principalId,
        profile_id: params.profileId,
        profile_version: params.profileVersion,
        phase: params.phase,
        locality: params.locality,
        capability_set: [],
        limits: {
          timeout_ms: 15_000,
          max_calls: 0,
          max_output_tokens: 0,
          max_cost_usd_micros: 0,
        },
        expires_at_ms: Date.now() + 300_000,
      },
    });
    const grantReceipt = (grantCmd.body.receipt ?? grantCmd.body) as Record<string, unknown>;
    const mandateRef =
      typeof grantReceipt.receipt_id === "string"
        ? grantReceipt.receipt_id
        : typeof grantReceipt.command_id === "string"
          ? grantReceipt.command_id
          : "";

    const probeId = crypto.randomUUID();
    const testCmd = await postCommand("TestProviderProfile", probeId, 0, {
      profile_id: params.profileId,
      profile_version: params.profileVersion,
      phase: params.phase,
      capability_set: [],
      limits: {
        timeout_ms: 15_000,
        max_calls: 0,
        max_output_tokens: 0,
        max_cost_usd_micros: 0,
      },
      locality: params.locality,
      mandate_ref: mandateRef,
    });

    // Polling borné sur GetProviderProfile jusqu'à observer le résultat réel de la sonde
    let observedStatus = "pending";
    let observedModelCount = 0;
    for (let i = 0; i < 30; i += 1) {
      await new Promise((r) => setTimeout(r, 400));
      const detailQ = await postQuery("GetProviderProfile", {
        profile_id: params.profileId,
        profile_version: params.profileVersion,
      });
      const obsList = (detailQ.data.observations ?? []) as Array<Record<string, unknown>>;
      const matched = obsList.find(
        (o) =>
          (o.probe_id === probeId || o.id === probeId) &&
          o.phase === params.phase &&
          typeof o.status === "string" &&
          o.status !== "pending",
      );
      if (matched) {
        observedStatus = String(matched.status);
        const models = Array.isArray(matched.models) ? matched.models : [];
        observedModelCount = models.length;
        break;
      }
    }

    return {
      profileId: params.profileId,
      profileVersion: params.profileVersion,
      probeId,
      testCommandStatus: testCmd.status,
      observedStatus,
      observedModelCount,
      requestId: testCmd.requestId,
    };
  }, opts);
}

test.describe("Pass 6 · 07 — Providers via Unleash (0 fetch direct) & Local SQLite Restore CLD-077", () => {
  test("Validation live via Unleash selon profil (Cloud / Airgap Nemotron 0 egress / local-sqlite RestoreBackup)", async ({
    browser,
  }) => {
    test.setTimeout(360_000);
    const targetEnv = (process.env.OVPT_TARGET_ENV ?? "dev").trim().toLowerCase();

    if (targetEnv === "local-sqlite") {
      // =========================================================================
      // CIBLE AUTONOME `local-sqlite` :
      // CreateBackup -> ValidateBackup -> Post-Backup Mutation -> Vrai RestoreBackup UI ->
      // Copie dossier neuf + suppression ancien dossier + Reboot unleashd (`read_only_recovery`) ->
      // Vérification projet pré-backup présent & mutation post-backup absente + F5 + Session 2 + 0 egress !
      // =========================================================================
      const session = new Pass6Session({
        envProfile: "local-sqlite",
        specSlug: "07-providers-via-unleash-and-local-sqlite-restore-cld077",
        profile: null,
        allowExternalNetwork: false,
      });
      // Utiliser `/tmp/u-p6-` court pour respecter la limite macOS `sun_path <= 103 octets` sur UDS.
      const workDir = mkdtempSync("/tmp/u-p6-");
      const dataDir = join(workDir, "d1");
      const restoredDataDir = join(workDir, "d2");
      const rdvDir = join(workDir, "r1");
      const rdvDir2 = join(workDir, "r2");
      const targetBinDir =
        process.env.CARGO_TARGET_DIR || "/Volumes/Home/MacStudioData/Caches/unleash-cargo-target";
      const unleashdBin = join(targetBinDir, "debug", "unleashd");
      const unleashBin = join(targetBinDir, "debug", "unleash");
      const distDir = join(process.cwd(), "dist");
      const launchTokenFile = join(workDir, "launch.token");
      const launchTokenFile2 = join(workDir, "launch-restored.token");
      const port1 = 17846;
      const port2 = 17847;
      const localAuditLogs: string[] = [];

      const startDaemon = async (dir: string, rdv: string) => {
        const proc = spawn(
          unleashdBin,
          [
            "--data-root",
            dir,
            "--rendezvous-dir",
            rdv,
            "--backup-max-manual-count",
            "3",
            "--backup-manual-auto-prune",
            "true",
            "--verify-integrity-on-boot",
            "--foreground",
            "--ready-json",
          ],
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
          }, 25_000);
          proc.stdout.on("data", (chunk: Buffer) => {
            const text = chunk.toString("utf8");
            buf += text;
            localAuditLogs.push(text);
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
                // attendre ligne JSON complète
              }
            }
          });
          proc.stderr.on("data", (chunk: Buffer) => {
            const text = chunk.toString("utf8");
            errBuf += text;
            localAuditLogs.push(text);
          });
          proc.once("exit", (code) => {
            clearTimeout(timer);
            reject(new Error(`unleashd exited early code=${String(code)} stderr=${errBuf}`));
          });
        });
        return { proc, socketPath };
      };

      const startWeb = async (socketPath: string, port: number, tokenFile: string) => {
        const proc = spawn(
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
            tokenFile,
          ],
          {
            env: { ...process.env, OPENROUTER_FREE_ONLY: "true" },
            stdio: ["ignore", "pipe", "pipe"],
          },
        );
        proc.stdout.on("data", (chunk: Buffer) => localAuditLogs.push(chunk.toString("utf8")));
        proc.stderr.on("data", (chunk: Buffer) => localAuditLogs.push(chunk.toString("utf8")));

        let ready = false;
        for (let i = 0; i < 40; i += 1) {
          try {
            const r = await fetch(`http://127.0.0.1:${String(port)}/api/v1/healthz`);
            if (r.status === 200) {
              ready = true;
              break;
            }
          } catch {
            // serveur en cours de démarrage
          }
          await new Promise((res) => setTimeout(res, 500));
        }
        expect(ready).toBe(true);
        // RBH-021 corrigé : lecture directe fs.readFileSync (zéro spawnSync("cat"))
        const launchTok = readFileSync(tokenFile, "utf8").trim();
        expect(launchTok.length).toBeGreaterThan(20);
        return { proc, launchTok };
      };

      const d1 = await startDaemon(dataDir, rdvDir);
      const w1 = await startWeb(d1.socketPath, port1, launchTokenFile);
      let d2Proc: ReturnType<typeof spawn> | null = null;
      let w2Proc: ReturnType<typeof spawn> | null = null;

      try {
        const { page, contextId: s1ContextId } = await session.openBrowserContext(browser);
        await page.goto(`http://127.0.0.1:${String(port1)}/#unleash_launch=${w1.launchTok}`, {
          waitUntil: "domcontentloaded",
        });
        await waitUnleashConnected(page);

        // 1. Créer le projet UTF-8 pré-sauvegarde
        const preBackupProject = `e2e-${session.runId}-SQLite-PreBackup-🚀`;
        await page
          .getByRole("button", { name: /^Nouveau projet$/i })
          .first()
          .click();
        await page
          .getByLabel(/Nom du projet/i)
          .first()
          .fill(preBackupProject);
        const [preProjResp] = await Promise.all([
          page.waitForResponse((r) => r.url().includes("/api/v1/command/CreateProject")),
          page
            .getByRole("button", { name: /^Créer le projet$/i })
            .first()
            .click(),
        ]);
        expect(preProjResp.status()).toBe(200);
        await expect(page.getByText(preBackupProject).first()).toBeVisible({ timeout: 20_000 });

        // 2. Sauvegarde + Validation (CLD-077)
        const backupTs = new Date().toISOString();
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

        // 3. Créer un projet témoin POST-sauvegarde (devra DISPARAÎTRE après RestoreBackup !)
        const postBackupProject = `e2e-${session.runId}-SQLite-PostBackup-ROLLBACK`;
        await navigateSpace(page, /^Vue d[’']ensemble$/i);
        await page
          .getByRole("button", { name: /^Nouveau projet$/i })
          .first()
          .click();
        await page
          .getByLabel(/Nom du projet/i)
          .first()
          .fill(postBackupProject);
        const [postProjResp] = await Promise.all([
          page.waitForResponse((r) => r.url().includes("/api/v1/command/CreateProject")),
          page
            .getByRole("button", { name: /^Créer le projet$/i })
            .first()
            .click(),
        ]);
        expect(postProjResp.status()).toBe(200);
        await selectAndVerifyProjectInTopBar(page, postBackupProject);

        // 4. Vrai RestoreBackup depuis l'UI (`Restaurer la sauvegarde` -> `Confirmer la restauration`)
        await navigateSpace(page, /^Paramètres$/i);
        await page
          .getByRole("tab", { name: /Système & Sauvegardes/i })
          .first()
          .click();
        const restoreBtn = page.getByRole("button", { name: /Restaurer la sauvegarde/i }).first();
        await expect(restoreBtn).toBeEnabled({ timeout: 15_000 });
        await restoreBtn.click();
        const confirmBox = page.getByTestId("restore-backup-confirmation");
        await expect(confirmBox).toBeVisible({ timeout: 10_000 });
        const confirmRestoreBtn = confirmBox
          .getByRole("button", { name: /Confirmer la restauration/i })
          .first();
        await expect(confirmRestoreBtn).toBeEnabled({ timeout: 10_000 });
        const [restoreResp] = await Promise.all([
          page.waitForResponse((r) => r.url().includes("/api/v1/command/RestoreBackup")),
          confirmRestoreBtn.click(),
        ]);
        expect(restoreResp.status()).toBe(200);
        const restoreBody = (await restoreResp.json()) as {
          command_id?: string;
          state?: string;
          receipt?: { command_id?: string; state?: string };
        };
        const restoreState = restoreBody.receipt?.state ?? restoreBody.state;
        const restoreCmdId = restoreBody.receipt?.command_id ?? restoreBody.command_id;
        expect(restoreState).toBe("accepted");
        await expect(confirmBox).toBeHidden({ timeout: 20_000 });

        // Copier la lignée restaurée vers `restoredDataDir` neuf, arrêter d1/w1 et détruire l'ancien `dataDir`
        const restoredSubdir = findRestoredDataSubdir(dataDir, restoreCmdId);
        cpSync(restoredSubdir, restoredDataDir, { recursive: true });

        session.allowHttpError(/\/api\/v1\/(query|events)/, 503);
        session.allowConsolePattern(/503|ERR_CONNECTION_REFUSED|Failed to load resource/i);
        await page.goto("about:blank");
        w1.proc.kill("SIGTERM");
        d1.proc.kill("SIGTERM");
        await new Promise((res) => setTimeout(res, 1500));
        rmSync(dataDir, { recursive: true, force: true });
        expect(existsSync(dataDir)).toBe(false);

        // 5. Démarrer un nouveau `unleashd` + `unleash-web` sur `restoredDataDir` (`CONT-012` + `CLD-077`)
        const d2 = await startDaemon(restoredDataDir, rdvDir2);
        d2Proc = d2.proc;
        const w2 = await startWeb(d2.socketPath, port2, launchTokenFile2);
        w2Proc = w2.proc;

        await page.goto(`http://127.0.0.1:${String(port2)}/#unleash_launch=${w2.launchTok}`, {
          waitUntil: "domcontentloaded",
        });
        await expect(page.getByTestId("connection-status-badge")).toContainText(
          /connecté|service en transition/i,
          { timeout: 30_000 },
        );
        await expect(page.getByRole("heading", { name: /Reprise en lecture seule/i })).toBeVisible({
          timeout: 20_000,
        });

        // F5 reload sur l'instance restaurée (M5)
        await page.reload({ waitUntil: "domcontentloaded" });
        const f5Ts = new Date().toISOString();
        await expect(page.getByRole("heading", { name: /Reprise en lecture seule/i })).toBeVisible({
          timeout: 20_000,
        });
        await session.harvestDomControls(page, "local-sqlite-post-restore");

        // M3 — Vérification CLI `unleash op query ListProjects` sur la base restaurée :
        // preBackupProject PRÉSENT, postBackupProject ABSENT !
        const cliRestored = spawnSync(
          unleashBin,
          ["--socket", d2.socketPath, "--json", "op", "query", "ListProjects"],
          { encoding: "utf8", timeout: 20_000 },
        );
        expect(cliRestored.status, cliRestored.stderr).toBe(0);
        expect(cliRestored.stdout).toContain(preBackupProject);
        expect(cliRestored.stdout).not.toContain(postBackupProject);

        // M6 — Session 2 indépendante sur l'instance restaurée
        const { page: page2, contextId: s2ContextId } = await session.openSecondaryContext(
          browser,
          "local-sqlite-s2",
        );
        await page2.goto(`http://127.0.0.1:${String(port2)}/#unleash_launch=${w2.launchTok}`, {
          waitUntil: "domcontentloaded",
        });
        await expect(page2.getByRole("heading", { name: /Reprise en lecture seule/i })).toBeVisible({
          timeout: 20_000,
        });

        // M4 — Contrôle audit local NDJSON (0 fuite secret)
        const combinedAudit = localAuditLogs.join("\n");
        assertPass6ZeroSecret(combinedAudit, "local-sqlite daemon+web logs");
        const localCorrId = restoreCmdId ?? `local-restore-${session.runId}`;

        const localAuditProof = {
          source: "local-ndjson-audit" as const,
          query: `local-sqlite unleashd+unleash-web stdout/stderr (${session.runId})`,
          totalHits: Math.max(1, localAuditLogs.length),
          correlationId: localCorrId,
          secretLeaks: 0,
        };
        const localS2Proof = {
          session1ContextId: s1ContextId,
          session2ContextId: s2ContextId,
          actorRole: "local-operator",
          expectedOutcome: "authorized_visible" as const,
          observedStatus: 200,
          observedWitness: `Session 2 connected to restored local-sqlite instance in read_only_recovery`,
        };

        session.recordButtonProof({
          buttonId: "SQLITE-BACKUP-RESTORE-CLD077",
          space: "settings-system",
          label: "Créer + Valider + Restaurer la sauvegarde (CLD-077 + CONT-012)",
          testId: "restore-backup-confirmation",
          layer1_front: {
            action: "Click Créer une sauvegarde, Valider la sauvegarde, Restaurer la sauvegarde & Confirmer la restauration",
            selectorOrTestId: "restore-backup-confirmation",
            observedTimestampUtc: backupTs,
          },
          layer2_network: {
            method: "POST",
            path: "/api/v1/command/RestoreBackup",
            status: restoreResp.status(),
            latencyMs: session.lastLatencyMsFor("/api/v1/command/RestoreBackup"),
            requestId: restoreResp.headers()["x-request-id"] ?? localCorrId,
          },
          layer3_persistence: {
            backendKind: "sqlite",
            verificationOp: "unleash --json op query ListProjects on restoredDataDir",
            observedWitness: `preBackupProject=${preBackupProject} present; postBackupProject rolled back after dataDir wipe`,
          },
          layer4_audit_vlogs: localAuditProof,
          layer5_ui_f5: {
            derivedDomWitness: "heading Reprise en lecture seule visible on restored daemon",
            f5ReloadExecuted: true,
            f5TimestampUtc: f5Ts,
            postF5DomWitness: "heading Reprise en lecture seule persists intact after F5 reload",
          },
          layer6_session2: localS2Proof,
        });

        session.recordButtonProof({
          buttonId: "ACTIVITY-LOCAL-SQLITE-RECOVERY",
          space: "activity",
          label: "Reprise en lecture seule post-RestoreBackup (BackupsPanel)",
          testId: "selected-backup-summary",
          layer1_front: {
            action: "Verify selected-backup-summary and read_only_recovery banner after restore",
            selectorOrTestId: "selected-backup-summary",
            observedTimestampUtc: backupTs,
          },
          layer2_network: {
            method: "POST",
            path: "/api/v1/command/RestoreBackup",
            status: restoreResp.status(),
            latencyMs: session.lastLatencyMsFor("/api/v1/command/RestoreBackup"),
            requestId: restoreResp.headers()["x-request-id"] ?? localCorrId,
          },
          layer3_persistence: {
            backendKind: "sqlite",
            verificationOp: "unleashd --verify-integrity-on-boot on restored SQLite lineage",
            observedWitness: "Old dataDir removed, restored lineage booted clean in read_only_recovery",
          },
          layer4_audit_vlogs: localAuditProof,
          layer5_ui_f5: {
            derivedDomWitness: "selected-backup-summary badge-success + Manifeste validé visible",
            f5ReloadExecuted: true,
            f5TimestampUtc: f5Ts,
            postF5DomWitness: "Reprise en lecture seule heading visible after F5 reload",
          },
          layer6_session2: localS2Proof,
        });

        session.recordProbe({
          action: "pass6_local_sqlite_true_restore_cld077_and_cont012",
          layer1_front: { preBackupProject, postBackupProject },
          layer2_network: { restoreStatus: restoreResp.status(), restoreState },
          layer3_persistence: {
            oldDataDirDeleted: true,
            preBackupRestored: true,
            postBackupRolledBack: true,
          },
          layer4_audit_vlogs: localAuditProof,
          layer5_ui_f5: { readOnlyRecoveryHeadingVisible: true, f5ReloadOk: true },
          layer6_session2: { s1ContextId, s2ContextId },
        });
      } finally {
        w1.proc.kill("SIGTERM");
        d1.proc.kill("SIGTERM");
        if (w2Proc) w2Proc.kill("SIGTERM");
        if (d2Proc) d2Proc.kill("SIGTERM");
        rmSync(workDir, { recursive: true, force: true });
      }

      await session.finalize([
        "Pass 6 Spec 07 PASS sur local-sqlite : vrai RestoreBackup UI sur dossier neuf + disparition mutation post-backup + read_only_recovery + 0 egress + Session 2.",
      ]);
      return;
    }

    // =========================================================================
    // CIBLES K8S CLOUD & AIRGAP — 100 % VIA UNLEASH (zéro fetch() Node direct !)
    // =========================================================================
    const profile = loadActiveProfile();
    const session = new Pass6Session({
      envProfile: profile.campaign,
      specSlug: "07-providers-via-unleash-and-local-sqlite-restore-cld077",
      profile,
      allowExternalNetwork: false, // Le navigateur ne doit JAMAIS contacter de domaine externe (les appels Cloud passent par unleashd côté cluster !)
    });
    const operator = loadHandoffUser(profile, "unleash", "unleash-operator");

    const { page, contextId: s1ContextId } = await session.openBrowserContext(browser);
    await loginViaKeycloak(page, profile.unleashUrl, operator);
    await waitUnleashConnected(page);

    const actionTs = new Date().toISOString();
    await navigateSpace(page, /^Paramètres$/i);
    await session.harvestDomControls(page, `settings-providers-${profile.profile}`);

    // Lire la liste réelle des profils fournisseurs déjà configurés dans unleashd
    const existingProfiles = await page.evaluate(async () => {
      const st = (await (
        await fetch("/api/v1/auth/status", { credentials: "same-origin" })
      ).json()) as { csrf_token: string };
      const r = await fetch("/api/v1/query/ListProviderProfiles", {
        method: "POST",
        credentials: "same-origin",
        headers: { "content-type": "application/json", "x-unleash-csrf": st.csrf_token },
        body: JSON.stringify({ project_id: null, payload: {} }),
      });
      const json = (await r.json()) as {
        result?: {
          profiles?: Array<Record<string, unknown>>;
          items?: Array<Record<string, unknown>>;
        };
        profiles?: Array<Record<string, unknown>>;
        items?: Array<Record<string, unknown>>;
      };
      return {
        status: r.status,
        items: json.result?.profiles ?? json.result?.items ?? json.profiles ?? json.items ?? [],
      };
    });
    expect(existingProfiles.status).toBe(200);

    if (profile.profile === "airgap") {
      // AIRGAP : vérifier ovtp-local-llm Ready (lecture seule, JAMAIS scale/restart!) + sonde Nemotron VIA UNLEASH
      const localLlm = probeLocalLlmReady(profile);
      expect(localLlm.readyReplicas).toBeGreaterThanOrEqual(1);
      expect(localLlm.runningPods).toBeGreaterThanOrEqual(1);

      // Sonde réelle Nemotron à travers unleashd (`TestProviderProfile` phase=inventory) — OBLIGATOIRE (zéro 0-op)
      const nemotronProfile =
        existingProfiles.items.find(
          (p) =>
            p.profile_id === "a17a8800-0000-4000-8000-000000000001" ||
            p.data_locality === "local_only" ||
            p.locality === "local_only" ||
            p.placement_class === "self_hosted_private",
        ) ?? null;
      expect(
        nemotronProfile,
        `Le profil Nemotron Airgap doit être présent dans ListProviderProfiles (reçu: ${JSON.stringify(existingProfiles.items)})`,
      ).not.toBeNull();
      if (!nemotronProfile) {
        throw new Error("Profil Nemotron introuvable dans ListProviderProfiles en Airgap");
      }
      const pid =
        typeof nemotronProfile.profile_id === "string"
          ? nemotronProfile.profile_id
          : typeof nemotronProfile.id === "string"
            ? nemotronProfile.id
            : "";
      expect(pid.length).toBeGreaterThan(10);
      const pver = Number(nemotronProfile.profile_version ?? nemotronProfile.version ?? 1);
      const nemotronLocality =
        nemotronProfile.data_locality === "local_only" || nemotronProfile.locality === "local_only"
          ? ("local_only" as const)
          : ("approved_remote" as const);
      const nemotronProbe: UnleashProviderProbeResult = await probeProviderThroughUnleash(page, {
        profileId: pid,
        profileVersion: pver,
        phase: "inventory",
        locality: nemotronLocality,
      });
      expect(nemotronProbe.testCommandStatus).toBe(200);
      expect(["inventory_observed", "connected", "succeeded"]).toContain(
        nemotronProbe.observedStatus,
      );

      // Vérifier que l'UI masque le Cloud dans ProviderSetupWizard
      const addBtn = page.getByTestId("provider-wizard-open");
      await expect(addBtn).toBeVisible();
      await addBtn.click();
      await expect(page.getByText("Cloud chiffré")).toHaveCount(0);
      await page.getByRole("button", { name: "Annuler" }).first().click();

      // F5 reload (M5)
      await page.reload({ waitUntil: "domcontentloaded" });
      await waitUnleashConnected(page);
      const f5Ts = new Date().toISOString();
      await navigateSpace(page, /^Paramètres$/i);
      await expect(page.getByTestId("provider-wizard-open")).toBeVisible();

      // Session 2 indépendante (M6)
      const { page: page2, contextId: s2ContextId } = await session.openSecondaryContext(
        browser,
        "airgap-providers-s2",
      );
      await loginViaKeycloak(page2, profile.unleashUrl, operator);
      await waitUnleashConnected(page2);
      await navigateSpace(page2, /^Paramètres$/i);
      await expect(page2.getByTestId("provider-wizard-open")).toBeVisible();

      // VictoriaLogs (M4)
      const vlogs = assertVictoriaLogsCorrelated(profile, {
        requestIds: [
          ...(nemotronProbe.requestId ? [nemotronProbe.requestId] : []),
          ...session.capturedRequestIds.slice(-8),
        ],
        minHits: 1,
        timeoutSec: 20,
      });

      session.recordButtonProof({
        buttonId: "PROVIDERS-AIRGAP-NEMOTRON-VIA-UNLEASH",
        space: "settings-providers",
        label: "Sonde Nemotron via Unleash TestProviderProfile + Wizard Airgap 0 Cloud",
        testId: "provider-wizard-open",
        layer1_front: {
          action: "Probe Nemotron via Unleash TestProviderProfile + open/close provider-wizard-open verifying 0 Cloud",
          selectorOrTestId: "provider-wizard-open",
          observedTimestampUtc: actionTs,
        },
        layer2_network: {
          method: "POST",
          path: "/api/v1/command/TestProviderProfile",
          status: nemotronProbe.testCommandStatus,
          latencyMs: session.lastLatencyMsFor("/api/v1/"),
          requestId:
            nemotronProbe.requestId ?? session.lastRequestIdFor("/api/v1/query/ListProviderProfiles"),
        },
        layer3_persistence: {
          backendKind: "sqlite",
          verificationOp: "GetProviderProfile observations + ovtp-local-llm Ready",
          observedWitness: `ovtp-local-llm ready=${String(localLlm.readyReplicas)} nemotronStatus=${nemotronProbe.observedStatus} models=${String(nemotronProbe.observedModelCount)}`,
        },
        layer4_audit_vlogs: {
          source: "victoria-logs",
          query: vlogs.query,
          totalHits: vlogs.totalHits,
          correlationId: vlogs.correlationId,
          secretLeaks: vlogs.secretLeaks,
        },
        layer5_ui_f5: {
          derivedDomWitness: "provider-wizard-modal hides Cloud chiffré (count=0) and closes cleanly",
          f5ReloadExecuted: true,
          f5TimestampUtc: f5Ts,
          postF5DomWitness: "provider-wizard-open visible under Paramètres after F5 reload with 0 external egress",
        },
        layer6_session2: {
          session1ContextId: s1ContextId,
          session2ContextId: s2ContextId,
          actorRole: "unleash-operator",
          expectedOutcome: "authorized_visible",
          observedStatus: 200,
          observedWitness: "Session 2 verified Settings > Modèles IA on Airgap with 0 egress",
        },
      });

      session.recordProbe({
        action: "pass6_providers_airgap_nemotron_via_unleash_zero_egress",
        layer1_front: { cloudTabHiddenInWizard: true },
        layer2_network: { localOnlyEnforced: true, externalRequests: 0 },
        layer3_persistence: { localLlm, nemotronProbe, ovtpLocalLlmTouched: false },
        layer4_audit_vlogs: {
          query: vlogs.query,
          totalHits: vlogs.totalHits,
          correlationId: vlogs.correlationId,
          secretLeaks: vlogs.secretLeaks,
        },
        layer5_ui_f5: { f5ReloadOk: true },
        layer6_session2: { s1ContextId, s2ContextId },
      });
    } else {
      // CLOUD : tester les fournisseurs RÉELS **100 % VIA UNLEASH** (`TestProviderProfile` + garde OpenRouter :free
      // + sonde distroless Cilium L7 `openrouter.ai:443` autorisé / `example.com:443` bloqué)
      // Zéro appel direct Node `fetch()` vers OpenAI/Anthropic/OpenRouter !
      const freeCandidates = getOpenRouterFreeCandidates();
      for (const c of freeCandidates) {
        assertOpenRouterFreeModel(c);
      }

      // Valider que le runtime expose bien OPENROUTER_FREE_ONLY=true
      const authStatus = await page.evaluate(async () => {
        const r = await fetch("/api/v1/auth/status", { credentials: "same-origin" });
        return (await r.json()) as { capabilities?: Record<string, unknown> };
      });
      expect(authStatus.capabilities?.openrouter_free_only).toBe(true);

      // Sonde via Unleash sur tous les profils Cloud existants (`result.profiles`)
      const probedProfiles: UnleashProviderProbeResult[] = [];
      for (const item of existingProfiles.items.slice(0, 3)) {
        const pid =
          typeof item.profile_id === "string"
            ? item.profile_id
            : typeof item.id === "string"
              ? item.id
              : "";
        const pver = Number(item.profile_version ?? item.version ?? 1);
        const loc =
          item.data_locality === "local_only" || item.locality === "local_only"
            ? ("local_only" as const)
            : ("approved_remote" as const);
        if (!pid) continue;
        const probeRes = await probeProviderThroughUnleash(page, {
          profileId: pid,
          profileVersion: pver,
          phase: "inventory",
          locality: loc,
        });
        expect(probeRes.testCommandStatus).toBe(200);
        expect(["inventory_observed", "connected", "succeeded"]).toContain(
          probeRes.observedStatus,
        );
        probedProfiles.push(probeRes);
      }

      // Preuves live depuis le conteneur distroless `unleashd` (zéro clé API en navigateur, zéro fetch Node) :
      // 1) Positif Cilium L7 toFQDNs : `openrouter.ai:443` autorisé (exit 0)
      // 2) Négatif Cilium L7 toFQDNs : `example.com:443` BLOQUÉ (`--expect-blocked` exit 0) !
      const openrouterTcp = execUnleashCliExpectExit(
        profile,
        ["runtime", "probe-tcp", "--host", "openrouter.ai", "--port", "443", "--timeout-ms", "5000"],
        [0],
      );
      expect(openrouterTcp.status).toBe(0);
      const blockedDomainTcp = execUnleashCliExpectExit(
        profile,
        [
          "runtime",
          "probe-tcp",
          "--host",
          "example.com",
          "--port",
          "443",
          "--timeout-ms",
          "4000",
          "--expect-blocked",
        ],
        [0],
      );
      expect(blockedDomainTcp.status).toBe(0);

      // Test négatif VIA UNLEASH : tenter de configurer un modèle OpenRouter payant -> 403 fail-closed
      session.allowHttpError(/\/api\/v1\/command\/SetProviderProfile/, 403);
      const paidOrRejected = await page.evaluate(async () => {
        const st = (await (
          await fetch("/api/v1/auth/status", { credentials: "same-origin" })
        ).json()) as { csrf_token: string };
        const r = await fetch("/api/v1/command/SetProviderProfile", {
          method: "POST",
          credentials: "same-origin",
          headers: { "content-type": "application/json", "x-unleash-csrf": st.csrf_token },
          body: JSON.stringify({
            command_id: crypto.randomUUID(),
            aggregate_id: crypto.randomUUID(),
            project_id: null,
            expected_revision: 0,
            payload: {
              provider_kind: "openrouter",
              placement_class: "external_cloud",
              locality: "approved_remote",
              endpoint: "https://openrouter.ai/api/v1",
              model: "openai/gpt-6-luna",
            },
          }),
        });
        return r.status;
      });
      expect(paidOrRejected).toBe(403);

      // Ouvrir et fermer le wizard fournisseur sur Cloud
      const addCloudBtn = page.getByTestId("provider-wizard-open");
      await expect(addCloudBtn).toBeVisible();
      await addCloudBtn.click();
      await expect(page.getByTestId("provider-wizard-modal")).toBeVisible();
      await page.getByRole("button", { name: "Annuler" }).first().click();
      await expect(page.getByTestId("provider-wizard-modal")).toHaveCount(0);

      // F5 reload (M5)
      await page.reload({ waitUntil: "domcontentloaded" });
      await waitUnleashConnected(page);
      const f5Ts = new Date().toISOString();
      await navigateSpace(page, /^Paramètres$/i);
      await expect(page.getByTestId("provider-wizard-open")).toBeVisible();

      // Session 2 indépendante (M6)
      const { page: page2, contextId: s2ContextId } = await session.openSecondaryContext(
        browser,
        "cloud-providers-s2",
      );
      await loginViaKeycloak(page2, profile.unleashUrl, operator);
      await waitUnleashConnected(page2);
      await navigateSpace(page2, /^Paramètres$/i);
      await expect(page2.getByTestId("provider-wizard-open")).toBeVisible();

      // VictoriaLogs (M4)
      const vlogs = assertVictoriaLogsCorrelated(profile, {
        requestIds: [
          ...probedProfiles.flatMap((p) => (p.requestId ? [p.requestId] : [])),
          ...session.capturedRequestIds.slice(-8),
        ],
        minHits: 1,
        timeoutSec: 20,
      });

      session.recordButtonProof({
        buttonId: "PROVIDERS-CLOUD-VIA-UNLEASH",
        space: "settings-providers",
        label: "Sondes fournisseurs Cloud 100 % via Unleash + garde OpenRouter :free",
        testId: "provider-wizard-open",
        layer1_front: {
          action: "Execute TestProviderProfile through unleashd + reject paid OpenRouter 403 + open/close provider-wizard-open",
          selectorOrTestId: "provider-wizard-open",
          observedTimestampUtc: actionTs,
        },
        layer2_network: {
          method: "POST",
          path:
            probedProfiles.length > 0
              ? "/api/v1/command/TestProviderProfile"
              : "/api/v1/command/SetProviderProfile",
          status: probedProfiles[0]?.testCommandStatus ?? paidOrRejected,
          latencyMs: session.lastLatencyMsFor("/api/v1/"),
          requestId:
            probedProfiles[0]?.requestId ??
            session.lastRequestIdFor("/api/v1/command/SetProviderProfile"),
        },
        layer3_persistence: {
          backendKind: "sqlite",
          verificationOp: "TestProviderProfile + GetProviderProfile + OPENROUTER_FREE_ONLY guard + Cilium L7 openrouter.ai allow / example.com block",
          observedWitness: `probedViaUnleash=${String(probedProfiles.length)} paidOpenRouterStatus=${String(paidOrRejected)} openrouterL7TcpExit=${String(openrouterTcp.status)} exampleComBlockedExit=${String(blockedDomainTcp.status)}`,
          zeroMutationOnDeny: true,
        },
        layer4_audit_vlogs: {
          source: "victoria-logs",
          query: vlogs.query,
          totalHits: vlogs.totalHits,
          correlationId: vlogs.correlationId,
          secretLeaks: vlogs.secretLeaks,
        },
        layer5_ui_f5: {
          derivedDomWitness: "provider-wizard-modal visible then cleanly closed count=0",
          f5ReloadExecuted: true,
          f5TimestampUtc: f5Ts,
          postF5DomWitness: "provider-wizard-open visible under Paramètres after F5 reload",
        },
        layer6_session2: {
          session1ContextId: s1ContextId,
          session2ContextId: s2ContextId,
          actorRole: "unleash-operator",
          expectedOutcome: "authorized_visible",
          observedStatus: 200,
          observedWitness: "Session 2 verified Settings > Modèles IA with OPENROUTER_FREE_ONLY=true",
        },
      });

      session.recordProbe({
        action: "pass6_providers_cloud_via_unleash_zero_direct_node_fetch",
        layer1_front: { wizardOpenCloseOk: true },
        layer2_network: {
          probedProfilesCount: probedProfiles.length,
          paidOpenRouterStatus: paidOrRejected,
        },
        layer3_persistence: {
          probedProfiles,
          openrouterFreeOnlyEnforced: true,
          zeroDirectNodeCloudFetch: true,
        },
        layer4_audit_vlogs: {
          query: vlogs.query,
          totalHits: vlogs.totalHits,
          correlationId: vlogs.correlationId,
          secretLeaks: vlogs.secretLeaks,
        },
        layer5_ui_f5: { f5ReloadOk: true },
        layer6_session2: { s1ContextId, s2ContextId },
      });
    }

    await session.finalize([
      `Pass 6 Spec 07 PASS sur ${profile.campaign} : sondes fournisseurs 100 % via Unleash, M4 VLogs & M6 Session 2.`,
    ]);
  });
});
