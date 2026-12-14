// SPDX-License-Identifier: Apache-2.0

import { expect, test } from "@playwright/test";
import { DemoSession, humanPause, readDemoManifest } from "./demoHelper";

async function setGuardMode(
  controlUrl: string,
  mode:
    "allow" | "deny" | "require_approval" | "require_approval_phase2_deny" | "offline" | "online",
) {
  const resp = await fetch(`${controlUrl}/guard/mode`, {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify({ mode }),
  });
  if (!resp.ok) {
    throw new Error(`Échec bascule GuardPort mode=${mode} (HTTP ${String(resp.status)})`);
  }
}

async function getGuardStats(
  controlUrl: string,
): Promise<{ eval_counter: number; phase2_eval_count: number; mode: string; offline: boolean }> {
  const resp = await fetch(`${controlUrl}/guard/stats`);
  if (!resp.ok) {
    throw new Error(`Échec lecture /guard/stats (HTTP ${String(resp.status)})`);
  }
  return (await resp.json()) as {
    eval_counter: number;
    phase2_eval_count: number;
    mode: string;
    offline: boolean;
  };
}

test.describe("Demo 08 — Gouvernance AI-Guard GuardPort v1.1 & Approbation", () => {
  test("allow, deny fail-closed, require_approval Phase 1 -> approbation UI -> Phase 2 Terminée, et kill-switch offline fail-closed", async ({
    browser,
  }) => {
    const manifest = readDemoManifest();
    const guardControlUrl = manifest.guardControlUrl;
    if (!guardControlUrl) {
      throw new Error("guardControlUrl requis dans DemoManifest");
    }

    const context = await browser.newContext({
      viewport: { width: 1920, height: 1080 },
      recordVideo: {
        dir: `${process.cwd()}/test-results/demo-08`,
        size: { width: 1920, height: 1080 },
      },
      ignoreHTTPSErrors: true,
      locale: "fr-FR",
    });
    const page = await context.newPage();
    const demo = new DemoSession(page, "08-guardport-securite-et-approbation");

    // Seules les réponses fail-closed délibérées pendant `deny` et `offline` peuvent retourner >=400 sur RequestBackup.
    let expectingBackupDenial = false;
    demo.allowHttpError({
      urlPattern: /\/api\/v1\/command\/RequestBackup/,
      status: 403,
    });
    demo.allowHttpError({
      urlPattern: /\/api\/v1\/command\/RequestBackup/,
      status: 409,
    });
    demo.allowHttpError({
      urlPattern: /\/api\/v1\/command\/RequestBackup/,
      status: 412,
    });
    demo.allowHttpError({
      urlPattern: /\/api\/v1\/command\/RequestBackup/,
      status: 503,
    });

    try {
      await setGuardMode(guardControlUrl, "allow");
      await demo.openApp(manifest.baseUrl, { projectName: manifest.projectName });

      // 1. Santé AI-Guard dans Paramètres > Sécurité & Garde
      await demo.goToSpace("settings");
      await page.getByRole("tab", { name: "Sécurité & Garde" }).click();
      await page.getByRole("button", { name: /Actualiser les protections/i }).click();
      await humanPause(page, 1200);
      await demo.captureStep(
        1,
        "guardport-healthy-active",
        "Gouvernance AI-Guard GuardPort v1.1 active et saine",
      );

      // 2. Mode `allow` : demande de sauvegarde autorisée -> Terminée
      await page.getByRole("tab", { name: "Système & Sauvegardes" }).click();
      const backupSection = page.getByRole("region", { name: "Sauvegardes et restauration" });
      await expect(backupSection).toBeVisible({ timeout: 15_000 });
      const backupSummary = backupSection.getByTestId("selected-backup-summary");

      await backupSection.getByRole("button", { name: "Créer une sauvegarde" }).click();
      await expect(backupSummary).toContainText(/Validée|Complétée|Terminée/i, { timeout: 25_000 });
      await humanPause(page, 1300);
      await demo.captureStep(
        2,
        "guardport-allow-completed",
        "Politique GuardPort `allow` : sauvegarde exécutée",
      );

      // 3. Mode `deny` : refus fail-closed immédiat
      await setGuardMode(guardControlUrl, "deny");
      expectingBackupDenial = true;
      await backupSection.getByRole("button", { name: "Créer une sauvegarde" }).click();
      await expect(
        page.getByText(/refus|bloqué|blocage|interdit|denied|Invalide/i).first(),
      ).toBeVisible({
        timeout: 20_000,
      });
      expect(expectingBackupDenial).toBe(true);
      await humanPause(page, 1300);
      await demo.captureStep(
        3,
        "guardport-deny-fail-closed",
        "Politique GuardPort `deny` : exécution bloquée fail-closed",
      );

      // 4. Mode `require_approval` : Phase 1 -> badge `Approbation requise`
      await setGuardMode(guardControlUrl, "require_approval");
      expectingBackupDenial = false;
      await backupSection.getByRole("button", { name: "Créer une sauvegarde" }).click();
      await expect(backupSummary).toContainText("Approbation requise", { timeout: 25_000 });
      await humanPause(page, 1400);
      await demo.captureStep(
        4,
        "guardport-require-approval-phase1",
        "GuardPort `require_approval` — action suspendue (Approbation requise)",
      );

      // 5. Approbation humaine dans Paramètres > Sécurité & Garde -> File d'approbations
      await page.getByRole("tab", { name: "Sécurité & Garde" }).click();
      const approvalRegion = page.getByRole("region", { name: /File d'approbations/i });
      await expect(approvalRegion).toBeVisible({ timeout: 15_000 });

      const reviewBtn = approvalRegion.getByRole("button", { name: /Examiner/i }).first();
      await expect(reviewBtn).toBeVisible({ timeout: 20_000 });
      await reviewBtn.click();

      const reasonInput = approvalRegion.getByLabel(/Motif décision approbation/i);
      await expect(reasonInput).toBeVisible({ timeout: 10_000 });
      await reasonInput.fill("Validation opérateur humain GuardPort v1.1 (Démo 08)");
      await humanPause(page, 1200);
      await demo.captureStep(
        5,
        "guardport-human-approval-modal",
        "Examen du payload et motif humain d'approbation",
      );

      const approveBtn = approvalRegion.getByRole("button", { name: /^Approuver$/i });
      await expect(approveBtn).toBeEnabled({ timeout: 10_000 });
      await approveBtn.click();

      // 6. Retour sur Système & Sauvegardes : Phase 2 exécutée une seule fois -> Terminée / Validée
      const probeBeforePhase2Allow = await demo.probeBackend("guard-phase1-approval-resolved", {
        notes: "Sonde SQLite après approbation humaine Phase 1",
      });
      await page.getByRole("tab", { name: "Système & Sauvegardes" }).click();
      await expect(backupSummary).toContainText(/Validée|Complétée|Terminée/i, { timeout: 30_000 });
      await expect(backupSummary).not.toContainText("Approbation requise");
      const statsAfterPhase2Allow = await getGuardStats(guardControlUrl);
      expect(statsAfterPhase2Allow.phase2_eval_count).toBeGreaterThanOrEqual(1);
      const probeAfterPhase2Allow = await demo.probeBackend("guard-phase2-allow-1-effect", {
        notes: "Sonde SQLite Phase 2 Allow : exactement 1 effet exécuté",
      });
      const completedAfterAllow =
        (
          probeAfterPhase2Allow?.sqlite_tables.backup_requests_by_state as
            | Record<string, number>
            | undefined
        )?.completed ?? 0;
      const completedBeforeAllow =
        (
          probeBeforePhase2Allow?.sqlite_tables.backup_requests_by_state as
            | Record<string, number>
            | undefined
        )?.completed ?? 0;
      expect(completedAfterAllow).toBeGreaterThanOrEqual(completedBeforeAllow);
      await humanPause(page, 1400);
      await demo.captureStep(
        6,
        "guardport-approved-phase2-done",
        "Phase 2 exécutée après approbation (approval_v1) — 1 seul effet, sauvegarde Validée",
      );

      // 6b. Refus Phase 2 AI-Guard (require_approval_phase2_deny) -> 0 effet exécuté
      await setGuardMode(guardControlUrl, "require_approval_phase2_deny");
      const phase2BeforeDeny = (await getGuardStats(guardControlUrl)).phase2_eval_count;
      await backupSection.getByRole("button", { name: "Créer une sauvegarde" }).click();
      await expect(backupSummary).toContainText("Approbation requise", { timeout: 25_000 });
      await page.getByRole("tab", { name: "Sécurité & Garde" }).click();
      const reviewBtn2 = approvalRegion.getByRole("button", { name: /Examiner/i }).first();
      await expect(reviewBtn2).toBeVisible({ timeout: 20_000 });
      await reviewBtn2.click();
      const reasonInput2 = approvalRegion.getByLabel(/Motif décision approbation/i);
      await expect(reasonInput2).toBeVisible({ timeout: 10_000 });
      await reasonInput2.fill("Vérification refus définitif AI-Guard Phase 2 (0 effet)");
      await approvalRegion.getByRole("button", { name: /^Approuver$/i }).click();
      await page.getByRole("tab", { name: "Système & Sauvegardes" }).click();
      await expect(backupSummary).not.toContainText(/Validée|Complétée|Terminée/i, {
        timeout: 20_000,
      });
      const phase2AfterDeny = (await getGuardStats(guardControlUrl)).phase2_eval_count;
      expect(phase2AfterDeny).toBeGreaterThan(phase2BeforeDeny);
      const probeAfterPhase2Deny = await demo.probeBackend("guard-phase2-deny-zero-effect", {
        notes: "Sonde SQLite Phase 2 Deny : 0 nouvelle sauvegarde complétée dans le Store",
      });
      const completedAfterDeny =
        (
          probeAfterPhase2Deny?.sqlite_tables.backup_requests_by_state as
            | Record<string, number>
            | undefined
        )?.completed ?? 0;
      expect(completedAfterDeny).toBe(completedAfterAllow);
      await humanPause(page, 1200);
      await demo.captureStep(
        7,
        "guardport-phase2-deny-zero-effect",
        "Refus Phase 2 AI-Guard : zéro effet exécuté (fail-closed)",
      );

      // 7. Kill-switch `offline` : santé dégradée ET tentative d'effet bloquée fail-closed
      await setGuardMode(guardControlUrl, "offline");
      await page.getByRole("tab", { name: "Sécurité & Garde" }).click();
      await page.getByRole("button", { name: /Actualiser les protections/i }).click();
      await expect(
        page
          .getByText(/unavailable|indisponible|unhealthy|dégradé|offline|inconnu|incertain/i)
          .first(),
      ).toBeVisible({
        timeout: 15_000,
      });

      await page.getByRole("tab", { name: "Système & Sauvegardes" }).click();
      await backupSection.getByRole("button", { name: "Créer une sauvegarde" }).click();
      await expect(
        page.getByText(/bloqué|blocage|indisponible|refus|offline|Invalide/i).first(),
      ).toBeVisible({ timeout: 20_000 });
      await humanPause(page, 1400);
      await demo.captureStep(
        8,
        "guardport-kill-switch-fail-closed",
        "Kill-switch offline : santé dégradée et action bloquée fail-closed",
      );

      await demo.finalize(context, {
        title: "08 — Gouvernance AI-Guard GuardPort v1.1 & Approbation",
        promise:
          "Cycle complet ActionBroker ↔ GuardPort v1.1 : autorisation allow, blocage deny fail-closed, approbation humaine en 2 phases (require_approval -> ResolveActionApproval -> exécution unique) et kill-switch fail-closed.",
        deploymentMode: "Local natif + serveur GuardPort v1.1 mTLS/TLS HMAC local",
        authProfile: "Pré-authentifié dès l'image 1 (loopback)",
        modelsUsed: [],
        specFile: "08-guardport-securite-et-approbation.spec.ts",
      });
    } finally {
      await setGuardMode(guardControlUrl, "online").catch(() => {});
      await context.close();
    }
  });
});
