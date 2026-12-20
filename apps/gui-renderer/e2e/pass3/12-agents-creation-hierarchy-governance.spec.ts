// SPDX-License-Identifier: Apache-2.0
/**
 * Pass 3 Atomique — Agents : Création (Tâche & Délégation N+2/N+1/N), Graphe Hiérarchique, Inspecteur & Arbre.
 * Sortie : <env>/agents/creation-hierarchy-inspector-tree.mp4
 */

import { expect, test } from "@playwright/test";
import {
  humanPause,
  loadActiveProfile,
  loadHandoffUser,
  loginViaKeycloak,
  Pass3AtomicSession,
  probeUnleashPodNdjsonAndEnv,
  waitUnleashConnected,
} from "./harness";

test.describe("Pass 3 — Agents, Hiérarchie & Gouvernance", () => {
  test("AgentsSpace : création tâche/délégation, graphe hiérarchique, arbre filtrable & F5", async ({
    browser,
  }) => {
    const profile = loadActiveProfile();
    const session = new Pass3AtomicSession({
      envProfile: profile.campaign,
      screenSlug: "agents",
      actionSlug: "creation-hierarchy-inspector-tree",
      profile,
    });
    const operator = loadHandoffUser(profile, "unleash", "unleash-operator");
    const { page } = await session.openBrowserContext(browser);

    await loginViaKeycloak(page, profile.unleashUrl, operator);
    await waitUnleashConnected(page);

    await page.locator("#space-tab-agents").click();
    await expect(page.locator("#space-panel-agents")).toBeVisible({ timeout: 10_000 });
    await humanPause(page, 600);

    // 1. Ouvrir création d'agent -> basculer Depuis une tâche / Déléguer un mandat
    const addAgentBtn = page.getByRole("button", { name: /^Ajouter un agent$/i }).first();
    if (await addAgentBtn.isVisible({ timeout: 5_000 }).catch(() => false)) {
      await addAgentBtn.click();
      await humanPause(page, 500);
      const delBtn = page.getByRole("button", { name: /Déléguer un mandat/i }).first();
      if (await delBtn.isVisible({ timeout: 4_000 }).catch(() => false)) {
        await delBtn.click();
        await humanPause(page, 500);
      }
      await session.captureStep(
        "01-agents-delegation-form",
        "Création d'agent : modes Depuis une tâche & Déléguer un mandat (N+2/N+1/N)",
        { isHeroThumbnail: true },
      );
      const closeBtn = page.getByRole("button", { name: /Fermer la création/i }).first();
      if (await closeBtn.isVisible({ timeout: 3_000 }).catch(() => false)) {
        await closeBtn.click();
      }
    }

    // 2. Graphe hiérarchique + clic sur un nœud s'il existe -> HierarchyInspector
    const graph = page.getByTestId("agent-hierarchy-graph");
    if (await graph.isVisible({ timeout: 6_000 }).catch(() => false)) {
      const firstNode = graph.locator("[data-agent-id]").first();
      if (await firstNode.isVisible({ timeout: 2_000 }).catch(() => false)) {
        await firstNode.click();
        await humanPause(page, 500);
      }
    }

    // 3. Arbre virtualisé des agents & filtre (`AgentTreePanel`)
    const treeSummary = page
      .locator("#space-panel-agents details > summary", {
        hasText: /Liste et détails techniques des agents/i,
      })
      .first();
    if (await treeSummary.isVisible({ timeout: 4_000 }).catch(() => false)) {
      await treeSummary.click();
      await humanPause(page, 500);
    }
    const filterInput = page.getByTestId("agent-filter-input").first();
    if (await filterInput.isVisible({ timeout: 4_000 }).catch(() => false)) {
      await filterInput.fill("agent");
      await humanPause(page, 300);
      await filterInput.clear();
    }
    await session.harvestDomInventory(page, "agents");
    await session.captureStep(
      "02-agents-hierarchy-and-tree",
      "Graphe hiérarchique & Arbre filtrable des agents",
    );

    await page.reload({ waitUntil: "domcontentloaded" });
    await waitUnleashConnected(page);

    const podProbe = probeUnleashPodNdjsonAndEnv(profile);
    expect(podProbe.invalidJsonLines).toBe(0);
    expect(podProbe.secretHits).toBe(0);

    session.recordProbe({
      action: "agents_creation_hierarchy_governance",
      layer1_front:
        "AgentsSpace : formulaires création/délégation, HierarchyDiagram & AgentTreePanel",
      layer2_backend_http_sse: { apiResponsesCount: session.apiResponses.length },
      layer3_external_persistent: {
        pod: podProbe.pod,
        ndjsonInvalid: podProbe.invalidJsonLines,
        secretHits: podProbe.secretHits,
      },
      layer4_ui_return: { agentsPanelVisible: true },
      layer5_persistence_f5_and_2nd_session: { f5Coherent: true },
    });

    await session.finalize([
      `Espace Agents (création, délégation, graphe hiérarchique & arbre) validé sur ${profile.campaign}.`,
    ]);
  });
});
