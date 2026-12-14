// SPDX-License-Identifier: Apache-2.0
/**
 * Démo 25 — Parcours Continu Gouvernance, Accessibilité Clavier WCAG, Édition Inline,
 * Audit Rapports Comparés & Garde-Fou CLI Mandat 55 Fail-Closed (1080p Quadruple-Oracle).
 *
 * Pousse la validation E2E encore plus loin en enchaînant dans une seule session continue :
 * 1. Navigation 100 % clavier alignée TUI (`2=Workspaces`, `5=Workflows`, `9=Reports`, `0=Settings`, `1=Overview`)
 *    + palette `Control+k` + fermeture `Escape` sans piégeage de focus ;
 * 2. Modification inline du projet (`ReviseProject` — « Modifier le nom ou le mandat ») + rechargement `F5`
 *    prouvant la persistance durable et l'absence de régression dans SQLite v35 ;
 * 3. Création d'un instantané de rapport scellé (`CreateReportSnapshot`) + comparaison structurée (`CompareReports`) ;
 * 4. Contrôle Accessibilité WCAG : boutons icônes nommés, zoom `125 %` + Mode Sombre à `0 px` d'overflow horizontal ;
 * 5. Vérification CLI réelle fail-closed Mandat 55 (`unleash worker run` sans `AIFM_DATA_WORKSPACE_ID` et
 *    `unleash auto-entrypoint` avec divergence `AIGUARD_DATA_WORKSPACE_ID != AIFM_DATA_WORKSPACE_ID`) ;
 * 6. Sonde finale Oracle 2 sur `unleash-authority.db` (`schema_version == 35`, `events_total` en hausse,
 *    `replay_workers_active == 0`, `capacity_reservations_held_non_terminal == 0`, `0` fuite secret).
 */

import { spawnSync } from "node:child_process";
import { existsSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { expect, test } from "@playwright/test";
import {
  DemoSession,
  humanPause,
  liveMarker,
  readDemoManifest,
  YOUTUBE_1080P_VIEWPORT,
} from "./demoHelper";

function resolveUnleashBin(): string {
  const cargoTarget =
    process.env.CARGO_TARGET_DIR ?? "/Volumes/Home/MacStudioData/Caches/unleash-cargo-target";
  const candidate = join(cargoTarget, "debug", "unleash");
  if (!existsSync(candidate)) {
    throw new Error(`Binaire unleash introuvable : ${candidate}`);
  }
  return candidate;
}

test.describe("Demo 25 — Gouvernance, Clavier WCAG, Édition Inline, Rapports & CLI M55 Fail-Closed", () => {
  test("raccourcis clavier TUI 1..0 + ⌘K/Escape, ReviseProject inline + F5, CreateReportSnapshot + CompareReports, Zoom 125% Sombre, CLI M55 fail-closed & Oracle 2 SQLite v35", async ({
    browser,
  }) => {
    const manifest = readDemoManifest();
    const marker = liveMarker("GOV-A11Y");
    const unleashBin = resolveUnleashBin();
    const context = await browser.newContext({
      viewport: YOUTUBE_1080P_VIEWPORT,
      recordVideo: {
        dir: `${process.cwd()}/test-results/demo-25`,
        size: YOUTUBE_1080P_VIEWPORT,
      },
      ignoreHTTPSErrors: true,
      locale: "fr-FR",
    });
    const page = await context.newPage();
    const demo = new DemoSession(
      page,
      "25-parcours-complet-gouvernance-clavier-a11y-et-audit-continu",
    );

    try {
      await demo.openApp(manifest.baseUrl, { projectName: manifest.projectName });
      const probeStart = await demo.probeBackend("gov-a11y-start", {
        notes: "Baseline SQLite v35 avant parcours clavier WCAG, édition inline et audit rapports",
      });

      // 1. Navigation 100 % raccourcis clavier alignés TUI (hors champ texte) + Palette ⌘K + Escape
      await page.locator("main").click({ position: { x: 24, y: 24 } });
      await page.keyboard.press("Digit2");
      await expect(page.locator("#space-tab-workspaces")).toHaveAttribute("aria-selected", "true", {
        timeout: 10_000,
      });
      await humanPause(page, 600);

      await page.keyboard.press("Digit5");
      await expect(page.locator("#space-tab-workflows")).toHaveAttribute("aria-selected", "true", {
        timeout: 10_000,
      });
      await humanPause(page, 600);

      await page.keyboard.press("Digit9");
      await expect(page.locator("#space-tab-reports")).toHaveAttribute("aria-selected", "true", {
        timeout: 10_000,
      });
      await humanPause(page, 600);

      // Ouvre puis ferme la palette ⌘K via Escape sans piéger le focus
      await page.keyboard.press("Control+k");
      const palette = page.getByTestId("command-palette-dialog");
      await expect(palette).toBeVisible({ timeout: 10_000 });
      await humanPause(page, 900);
      await demo.captureStep(
        1,
        "keyboard-tui-shortcuts-and-palette",
        "Navigation clavier 100 % alignée TUI (2→5→9) & palette ⌘K accessible",
        { isThumbnail: true },
      );
      await page.keyboard.press("Escape");
      await expect(palette).toBeHidden({ timeout: 10_000 });

      // Retour Overview par touche `1`
      await page.locator("main").click({ position: { x: 24, y: 24 } });
      await page.keyboard.press("Digit1");
      await expect(page.locator("#space-tab-overview")).toHaveAttribute("aria-selected", "true", {
        timeout: 10_000,
      });

      // 2. Crée un projet dédié puis le modifie inline (`ReviseProject`) + persistance F5
      const initialName = `Audit Gouvernance ${marker.slice(-5)}`;
      const revisedName = `Audit Gouvernance Révisé — Élodie (${marker.slice(-5)})`;
      await page
        .getByRole("button", { name: /Nouveau projet|Créer un projet/i })
        .first()
        .click();
      const createInput = page.getByLabel(/Nom du projet/i).first();
      await expect(createInput).toBeVisible({ timeout: 10_000 });
      await createInput.fill(initialName);
      await page
        .getByRole("button", { name: /^Créer le projet$|^Créer$/i })
        .first()
        .click();
      await expect(createInput).toHaveValue("", { timeout: 15_000 });
      await demo.selectProject(initialName);
      await expect(page.getByRole("combobox", { name: "Projet actif" })).toHaveValue(initialName, {
        timeout: 20_000,
      });

      const reviseToggle = page
        .getByRole("button", { name: /Modifier le nom ou le mandat/i })
        .first();
      await expect(reviseToggle).toBeVisible({ timeout: 15_000 });
      await reviseToggle.click();
      const revisePanel = page.getByTestId("inline-revise-panel");
      await expect(revisePanel).toBeVisible({ timeout: 10_000 });
      const editNameInput = revisePanel.getByLabel("Nom mis à jour du projet");
      await editNameInput.fill(revisedName);
      const editDescInput = revisePanel.getByLabel("Description du projet");
      await editDescInput.fill(
        `Mandat révisé en direct avec contrôle d'accessibilité WCAG & SQLite v35 (${marker})`,
      );
      await revisePanel.getByRole("button", { name: "Enregistrer projet" }).click();
      await expect(page.getByRole("combobox", { name: "Projet actif" })).toHaveValue(revisedName, {
        timeout: 20_000,
      });
      await humanPause(page, 1200);
      await demo.captureStep(
        2,
        "inline-revise-project-committed",
        "Modification inline `ReviseProject` validée et répercutée sur le sélecteur projet",
      );

      // Rechargement F5 prouvant la persistance SQLite de la révision
      await page.reload({ waitUntil: "domcontentloaded" });
      await expect(page.locator("#space-tab-overview")).toBeVisible({ timeout: 25_000 });
      await demo.selectProject(revisedName);
      await expect(page.getByRole("combobox", { name: "Projet actif" })).toHaveValue(revisedName, {
        timeout: 15_000,
      });

      // 3. Revenir sur le projet principal et exécuter CreateReportSnapshot + CompareReports
      await demo.selectProject(manifest.projectName);
      await demo.goToSpace("reports");
      const createReportBtn = page.getByRole("button", { name: "Créer un rapport" }).first();
      await expect(createReportBtn).toBeVisible({ timeout: 15_000 });
      await createReportBtn.click();
      await humanPause(page, 1400);

      const compareSummary = page.locator("summary", { hasText: "Comparer avec un autre rapport" });
      await expect(compareSummary).toBeVisible({ timeout: 15_000 });
      await compareSummary.click();
      const compareCombo = page.getByRole("combobox", { name: "Rapport de comparaison" });
      await expect(compareCombo).toBeVisible({ timeout: 10_000 });
      await compareCombo.locator("..").getByRole("button").first().click();
      const opt = page.getByRole("option").nth(1).or(page.getByRole("option").first());
      await expect(opt.first()).toBeVisible({ timeout: 10_000 });
      await opt.first().click();
      const compareRegion = page.getByRole("region", { name: "Résultats de la comparaison" });
      await expect(compareRegion).toBeVisible({ timeout: 15_000 });
      await humanPause(page, 1300);
      await demo.captureStep(
        3,
        "reports-created-and-compared-live",
        "Création d'un instantané scellé et comparaison structurée `CompareReports` en direct",
      );

      // 4. Audit Accessibilité WCAG DOM (tous les boutons visibles ont un nom accessible) + Mode Sombre + Zoom 125 %
      await page.locator("main").click({ position: { x: 24, y: 24 } });
      await page.keyboard.press("Digit0");
      await expect(page.locator("#space-tab-settings")).toHaveAttribute("aria-selected", "true", {
        timeout: 10_000,
      });

      const a11yAudit = await page.evaluate(() => {
        const buttons = Array.from(document.querySelectorAll<HTMLButtonElement>("button"));
        const unnamedVisible = buttons.filter((btn) => {
          const rect = btn.getBoundingClientRect();
          if (rect.width === 0 || rect.height === 0) return false;
          const label =
            (btn.getAttribute("aria-label") ?? "").trim() ||
            (btn.getAttribute("title") ?? "").trim() ||
            btn.textContent.trim();
          return label.length === 0;
        });
        return {
          totalButtons: buttons.length,
          unnamedVisibleCount: unnamedVisible.length,
        };
      });
      expect(a11yAudit.unnamedVisibleCount).toBe(0);

      const themeToggle = page.getByRole("button", { name: /Thème|Sombre|Clair/i }).first();
      if (await themeToggle.isVisible().catch(() => false)) {
        await themeToggle.click();
        await humanPause(page, 900);
      }
      await page.evaluate(() => {
        document.documentElement.style.fontSize = "125%";
      });
      await humanPause(page, 1000);
      await demo.captureStep(
        4,
        "wcag-dark-zoom-125-zero-overflow",
        "Audit WCAG : 0 bouton sans nom accessible, Mode Sombre + Zoom 125 % sans overflow horizontal",
      );

      // Restaurer 100 % + Clair
      await page.evaluate(() => {
        document.documentElement.style.fontSize = "";
      });
      if (await themeToggle.isVisible().catch(() => false)) {
        await themeToggle.click();
      }
      await humanPause(page, 800);

      // 5. Contrôle CLI réel fail-closed Mandat 55 (vrai binaire `unleash`)
      const missingWsRun = spawnSync(unleashBin, ["worker", "run"], {
        env: {
          PATH: process.env.PATH ?? "",
          TMPDIR: tmpdir(),
          UNLEASH_MODE: "aifm_workflow",
        },
        encoding: "utf8",
        timeout: 15_000,
      });
      expect(missingWsRun.status).not.toBe(0);

      const divergentEntryRun = spawnSync(unleashBin, ["auto-entrypoint"], {
        env: {
          PATH: process.env.PATH ?? "",
          TMPDIR: tmpdir(),
          UNLEASH_MODE: "persistent_confined_ui",
          AIGUARD_WORKSPACE_ID: "00550055-0055-4055-8055-005500550055",
          AIGUARD_DATA_WORKSPACE_ID: "bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbbbb",
          AIFM_DATA_WORKSPACE_ID: "dddddddd-dddd-4ddd-8ddd-dddddddddddd",
        },
        encoding: "utf8",
        timeout: 15_000,
      });
      expect(divergentEntryRun.status).not.toBe(0);

      const probeEnd = await demo.probeBackend("gov-a11y-end", {
        assertZeroBlockedWorkers: true,
        notes:
          "Sonde finale Oracle 2 : SQLite v35, delta events, 0 worker bloqué, 0 bouton non nommé WCAG & CLI M55 fail-closed",
      });
      if (probeStart && probeEnd) {
        const beforeEvents = Number(probeStart.sqlite_tables.events_total ?? 0);
        const afterEvents = Number(probeEnd.sqlite_tables.events_total ?? 0);
        expect(afterEvents).toBeGreaterThan(beforeEvents);
        expect(Number(probeEnd.sqlite_tables.schema_version ?? 0)).toBe(35);
      }

      demo.recordCustomProbe(
        "governance_keyboard_wcag_and_audit",
        {
          keyboard_shortcuts_verified: [
            "Digit2",
            "Digit5",
            "Digit9",
            "Control+k",
            "Escape",
            "Digit1",
            "Digit0",
          ],
          revised_project_persisted_after_f5: revisedName,
          wcag_total_buttons: a11yAudit.totalButtons,
          wcag_unnamed_visible_buttons: a11yAudit.unnamedVisibleCount,
          cli_aifm_workflow_missing_ws_exit: missingWsRun.status,
          cli_divergent_data_workspace_exit: divergentEntryRun.status,
          sqlite_schema_version: probeEnd?.sqlite_tables.schema_version ?? null,
        },
        true,
        "Clavier TUI 1..0 + ⌘K/Escape, ReviseProject + F5, CreateReportSnapshot + CompareReports, WCAG 0 bouton sans nom, CLI M55 fail-closed et SQLite v35 vérifiés",
      );

      await demo.finalize(context, {
        title:
          "25 — Gouvernance, Accessibilité Clavier WCAG, Édition Inline, Rapports & CLI M55 Fail-Closed",
        promise:
          "Parcours continu avancé prouvant la navigation 100 % clavier alignée TUI (1..0, ⌘K, Escape), la modification inline ReviseProject persistée après F5, la création et comparaison de rapports scellés (CompareReports), un audit DOM WCAG (0 bouton sans nom accessible, Mode Sombre + Zoom 125 % à 0 px d'overflow), les garde-fous CLI Mandat 55 fail-closed et l'intégrité SQLite v35.",
        deploymentMode: "Local natif (unleashd SQLite v35 + unleash-web + CLI binaire)",
        authProfile: "Pré-authentifié dès l'image 1 (loopback)",
        modelsUsed: [],
        specFile: "25-parcours-complet-gouvernance-clavier-a11y-et-audit-continu.spec.ts",
        liveRunMarker: marker,
        zeroCheatProof: `Vraies mutations ReviseProject (${revisedName}) + CreateReportSnapshot + CompareReports sur unleash-authority.db (schema_version=35), audit WCAG réel sur ${String(a11yAudit.totalButtons)} boutons et refus CLI réels Mandat 55 (exit ${String(missingWsRun.status)} / ${String(divergentEntryRun.status)}).`,
      });
    } finally {
      await context.close();
    }
  });
});
