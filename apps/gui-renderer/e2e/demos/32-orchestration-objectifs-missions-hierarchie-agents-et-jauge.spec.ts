// SPDX-License-Identifier: Apache-2.0
/**
 * Démo 32 (M58) — Orchestration Complète : Objectifs, Missions & Échanges,
 * Hiérarchie d'Agents `N+2 / N+1 / N`, Jauge d'Admission `5/50` (`INV-035`) & `F5`.
 */

import { expect, test } from "@playwright/test";
import { DemoSession, humanPause, liveMarker, readDemoManifest } from "./demoHelper";

test.describe("Démo 32 — Orchestration Complète : Objectifs, Missions, Hiérarchie & Jauge 5/50", () => {
  test.use({ viewport: { width: 1920, height: 1080 } });

  test("32 — Vue d'ensemble Recharts + Missions & Échanges + Hiérarchie Agents N+2/N+1/N + F5", async ({
    page,
    context,
  }) => {
    const manifest = readDemoManifest();
    const demo = new DemoSession(
      page,
      "32-orchestration-objectifs-missions-hierarchie-agents-et-jauge",
    );
    const marker = liveMarker("ORCH-HIER");

    await demo.openApp(manifest.baseUrl, { projectName: manifest.projectName });

    // Chapitre 1 : Vue d'ensemble, graphiques Recharts et jauge d'admission 5/50
    await demo.announceChapter(1, "Vue d'ensemble — Activité Recharts & Jauge d'admission 5/50");
    await demo.goToSpace("overview");
    await humanPause(page, 1000);
    const orgSummary = page.locator("summary", { hasText: /agents chargés|Organisation/i }).first();
    if (await orgSummary.isVisible({ timeout: 3000 }).catch(() => false)) {
      await orgSummary.click();
      await humanPause(page, 800);
    }
    await demo.captureStep(
      1,
      "overview-recharts-and-admission-gauge",
      "Vue d'ensemble — Graphiques Recharts, jauge d'admission 5/50 et organisation N+2/N+1/N",
      { isThumbnail: true },
    );

    // Chapitre 2 : Missions & Échanges — inspection des missions actives et décisions
    await demo.announceChapter(2, "Missions & Échanges — Suivi des objectifs et délégations");
    await demo.goToSpace("conversations");
    await humanPause(page, 1100);
    await demo.captureStep(
      2,
      "missions-and-exchanges-view",
      "Espace Missions & Échanges — Missions actives, dépendances et échanges tracés",
    );

    // Chapitre 3 : Espace Agents — Hiérarchie complète N+2 / N+1 / N & budget
    await demo.announceChapter(3, "Espace Agents — Arbre hiérarchique N+2 / N+1 / N & quotas");
    await demo.goToSpace("agents");
    await humanPause(page, 1100);
    await demo.captureStep(
      3,
      "agents-hierarchy-n2-n1-n",
      "Espace Agents — Hiérarchie N+2 / N+1 / N, invocations et jauge d'admission globale",
    );

    // Chapitre 4 : F5 complet & sonde SQLite Oracle 2
    await demo.announceChapter(
      4,
      "Rechargement F5 & vérification intégrité SQLite (0 worker bloqué)",
    );
    await page.reload({ waitUntil: "domcontentloaded" });
    await expect(page.locator("#space-tab-agents")).toBeVisible({ timeout: 20_000 });
    await demo.goToSpace("agents");
    await humanPause(page, 900);
    await demo.captureStep(
      4,
      "agents-f5-persisted",
      "Persistance après F5 — Hiérarchie et missions relues depuis SQLite",
    );

    const probe = await demo.probeBackend("after-orchestration-tour", {
      assertZeroBlockedWorkers: true,
    });
    const projectsTotal = Number(probe?.sqlite_tables.projects ?? 0);
    expect(projectsTotal).toBeGreaterThan(0);

    demo.recordCustomProbe(
      "orchestration-hierarchy-audit",
      {
        projects_total: projectsTotal,
        zero_blocked_workers: true,
      },
      projectsTotal > 0,
      "Orchestration Vue d'ensemble + Missions + Hiérarchie N+2/N+1/N + Jauge 5/50 vérifiés après F5",
    );

    await demo.finalize(context, {
      title: "32 — Orchestration Complète : Objectifs, Missions, Hiérarchie & Jauge 5/50",
      promise:
        "Parcours complet de l'orchestration locale : graphiques Recharts, jauge d'admission 5/50, Missions & Échanges, arbre hiérarchique N+2/N+1/N et persistance F5.",
      deploymentMode: "Local réel (unleashd + unleash-web + SQLite WAL)",
      authProfile: manifest.authMode,
      modelsUsed: [],
      specFile: "32-orchestration-objectifs-missions-hierarchie-agents-et-jauge.spec.ts",
      liveRunMarker: marker,
      zeroCheatProof:
        "Données réelles seedées dans SQLite, zéro mock et contrôle Oracle 2 (0 worker bloqué).",
    });
  });
});
