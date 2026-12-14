// SPDX-License-Identifier: Apache-2.0
/**
 * Démo 30 (M58) — Torture Utilisateur Réelle : Validation Formulaire Vide,
 * Création Unicode Lourd (`Élodie 🚀 — « Audit Q4 »`), Parcours Rapide 10 Espaces & `F5`.
 */

import { expect, test } from "@playwright/test";
import { DemoSession, humanPause, liveMarker, readDemoManifest } from "./demoHelper";

test.describe("Démo 30 — Torture UX : Formulaire Invalide, Unicode Lourd & 10 Espaces", () => {
  test.use({ viewport: { width: 1920, height: 1080 } });

  test("30 — Validation formulaire vide + projet Unicode 🚀 + balayage 10 espaces & F5", async ({
    page,
    context,
  }) => {
    const manifest = readDemoManifest();
    const demo = new DemoSession(
      page,
      "30-torture-utilisateur-double-clic-unicode-et-historique-browser",
    );
    const marker = liveMarker("TORTURE-UX");
    const unicodeProject = `Élodie 🚀 — « Audit Q4 » ${marker.slice(-6)}`;

    await demo.openApp(manifest.baseUrl, { projectName: manifest.projectName });
    const probeBefore = await demo.probeBackend("before-torture-ux", {
      assertZeroBlockedWorkers: true,
    });
    const projectsBefore = Number(probeBefore?.sqlite_tables.projects ?? 0);

    // Chapitre 1 : Création d'un projet avec nom Unicode lourd + contrôle formulaire
    await demo.announceChapter(1, "Validation formulaire & création projet Unicode « Élodie 🚀 »");
    await demo.goToSpace("overview");
    const openCreateBtn = page
      .getByRole("button", { name: /Nouveau projet|Créer un projet/i })
      .first();
    await expect(openCreateBtn).toBeVisible({ timeout: 15_000 });
    await openCreateBtn.click();
    await humanPause(page, 600);

    // Soumission vide : le bouton doit rester désactivé ou afficher un contrôle sans créer de projet
    const submitBtn = page.getByRole("button", { name: /^Créer le projet$|^Créer$/i }).first();
    const emptyDisabled = await submitBtn.isDisabled().catch(() => false);
    if (!emptyDisabled) {
      await submitBtn.click();
      await humanPause(page, 500);
    }

    const nameInput = page.getByLabel(/Nom du projet/i).first();
    await nameInput.fill(unicodeProject);
    await expect(submitBtn).toBeEnabled({ timeout: 10_000 });
    await submitBtn.click();
    await expect(page.getByText(/Action terminée|Projet créé/i).first()).toBeVisible({
      timeout: 15_000,
    });
    await demo.selectProject(unicodeProject);
    await humanPause(page, 1000);
    await demo.captureStep(
      1,
      "unicode-project-created",
      "Projet Unicode « Élodie 🚀 — Audit Q4 » créé sans troncature ni erreur console",
      { isThumbnail: true },
    );

    // Chapitre 2 : Balayage rapide des 10 espaces sans crash React ni fuite d'état
    await demo.announceChapter(2, "Balayage rapide des 10 espaces UI (0 erreur JS, 0 5xx)");
    const spaces: Array<
      | "workflows"
      | "conversations"
      | "agents"
      | "knowledge"
      | "activity"
      | "reports"
      | "skills"
      | "connectors"
      | "workspaces"
      | "settings"
    > = [
      "workflows",
      "conversations",
      "agents",
      "knowledge",
      "activity",
      "reports",
      "skills",
      "connectors",
      "workspaces",
      "settings",
    ];
    for (const sp of spaces) {
      await demo.goToSpace(sp);
      await page.waitForTimeout(350);
    }
    await demo.captureStep(
      2,
      "all-10-spaces-swept-cleanly",
      "Balayage complet des 10 espaces terminé sans erreur JS ni débordement",
    );

    // Chapitre 3 : F5 complet & vérification Unicode dans SQLite
    await demo.announceChapter(3, "Rechargement F5 & vérification persistance Unicode dans SQLite");
    await page.reload({ waitUntil: "domcontentloaded" });
    await expect(page.locator("#space-tab-chat")).toBeVisible({ timeout: 20_000 });
    await demo.goToSpace("overview");
    await demo.selectProject(unicodeProject);
    await humanPause(page, 900);
    await demo.captureStep(
      3,
      "unicode-persisted-after-f5",
      "Persistance F5 confirmée — Projet Unicode « Élodie 🚀 » relu intact depuis SQLite",
    );

    const probeAfter = await demo.probeBackend("after-torture-ux", {
      assertZeroBlockedWorkers: true,
    });
    const projectsAfter = Number(probeAfter?.sqlite_tables.projects ?? 0);
    expect(projectsAfter).toBe(projectsBefore + 1);

    demo.recordCustomProbe(
      "clumsy-user-unicode-and-10-spaces",
      {
        unicode_project: unicodeProject,
        empty_submit_disabled: emptyDisabled,
        spaces_visited: spaces.length,
        projects_before: projectsBefore,
        projects_after: projectsAfter,
      },
      projectsAfter === projectsBefore + 1,
      "Formulaire vide géré, projet Unicode 🚀 persisté (exactement +1) et 10 espaces parcourus sans erreur",
    );

    await demo.finalize(context, {
      title: "30 — Torture UX : Validation Vide, Unicode Lourd 🚀 & Balayage 10 Espaces",
      promise:
        "Résilience face aux saisies vides, persistance exacte de noms Unicode/emojis lourds, balayage rapide des 10 espaces sans erreur console ni 5xx et vérification SQLite F5.",
      deploymentMode: "Local réel (unleashd + unleash-web + SQLite WAL)",
      authProfile: manifest.authMode,
      modelsUsed: [],
      specFile: "30-torture-utilisateur-double-clic-unicode-et-historique-browser.spec.ts",
      liveRunMarker: marker,
      zeroCheatProof:
        "Saisie manuelle formulaire + balayage réel des 10 espaces + sonde SQLite (+1 projet exact).",
    });
  });
});
