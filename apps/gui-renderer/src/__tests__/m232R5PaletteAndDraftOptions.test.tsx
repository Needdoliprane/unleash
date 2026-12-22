// SPDX-License-Identifier: Apache-2.0
import { fireEvent, render, screen, waitFor } from "@testing-library/react";
import { describe, expect, it, vi } from "vitest";
import { CommandPalette } from "../components/CommandPalette";
import { AutomationDataTools } from "../components/workflows/AutomationDataTools";
import { FixtureTransport } from "../test/fixtureTransport";

const PROJECT_ID = "00000000-0000-4000-8000-000000000501";
const REQUEST_ID = "00000000-0000-4000-8000-000000000502";

describe("M232 185-R5 — FIAB-1062 & FIAB-1159", () => {
  it("FIAB-1062 : dédoublonne les options d’identifiant du brouillon en O(n) sans findIndex quadratique", async () => {
    const items = [
      ...Array.from({ length: 50 }, (_, idx) => ({
        automation_id: `auto.lot.${String(idx).padStart(2, "0")}`,
        version: 1,
        automation_mode: "replay",
        status: "published",
      })),
      {
        automation_id: "auto.lot.05",
        version: 2,
        automation_mode: "replay",
        status: "published",
      },
    ];
    const transport = new FixtureTransport({
      queries: {
        SearchAutomations: { request_id: REQUEST_ID, result: { items } },
        GetProject: {
          request_id: REQUEST_ID,
          result: {
            project_id: PROJECT_ID,
            name: "Atlas",
            sources: [],
            repositories: [],
          },
        },
      },
    });

    const originalFindIndex = Array.prototype.findIndex;
    let draftOptionsFindIndexCalls = 0;
    const findIndexSpy = vi.spyOn(Array.prototype, "findIndex").mockImplementation(function (
      this: unknown[],
      predicate,
      thisArg,
    ) {
      if (
        this.length === 51 &&
        typeof this[0] === "object" &&
        this[0] !== null &&
        "value" in this[0] &&
        this[0].value === "auto.lot.00"
      ) {
        draftOptionsFindIndexCalls++;
      }
      return originalFindIndex.call(this, predicate, thisArg);
    });

    try {
      render(
        <AutomationDataTools
          transport={transport}
          projectId={PROJECT_ID}
          setAutomationId={() => {}}
          template="reconcile"
          goal="Contrôler les lots"
          parameters={{}}
          modelPolicy="forbidden"
        />,
      );
      await waitFor(() => {
        expect(transport.queries("SearchAutomations").length).toBeGreaterThanOrEqual(1);
      });
      fireEvent.click(
        screen.getByRole("button", { name: /Afficher les choix Identifiant du brouillon/i }),
      );
      const options = await screen.findAllByRole("option");
      expect(options).toHaveLength(50);
      expect(draftOptionsFindIndexCalls).toBe(0);
    } finally {
      findIndexSpy.mockRestore();
    }
  });

  it("FIAB-1159 : permet d’activer au clavier les commandes de catalogue et les actions rapides", () => {
    const selectSpace = vi.fn();
    const closePalette = vi.fn();
    const onCreate = vi.fn();
    const onSwitchModel = vi.fn();
    const onCreateWorkflow = vi.fn();

    const { unmount } = render(
      <CommandPalette
        theme="dark"
        selectSpace={selectSpace}
        closePalette={closePalette}
        onCreate={onCreate}
        onSwitchModel={onSwitchModel}
        onCreateWorkflow={onCreateWorkflow}
      />,
    );

    const search = screen.getByLabelText("Filtrer un espace ou une action");

    // 1. « créer projet » déclenche le groupe PAR-OVERVIEW-01 via Entrée
    fireEvent.change(search, { target: { value: "créer projet" } });
    expect(screen.queryByText("Aucune commande correspondante.")).not.toBeInTheDocument();
    fireEvent.keyDown(search, { key: "Enter" });
    expect(selectSpace).toHaveBeenCalledWith("overview");
    expect(onCreate).toHaveBeenCalledTimes(1);
    expect(closePalette).toHaveBeenCalledTimes(1);

    // 2. « Changer de modèle » ne montre pas le message vide et déclenche onSwitchModel via Entrée
    fireEvent.change(search, { target: { value: "Changer de modèle" } });
    expect(screen.queryByText("Aucune commande correspondante.")).not.toBeInTheDocument();
    const modelBtn = screen.getByTestId("command-palette-model-switch");
    expect(modelBtn.classList.contains("ui-palette-dest-active")).toBe(true);
    fireEvent.keyDown(search, { key: "Enter" });
    expect(onSwitchModel).toHaveBeenCalledTimes(1);

    // 3. « Nouveau workflow guidé » ne montre pas le message vide et déclenche onCreateWorkflow via Entrée
    fireEvent.change(search, { target: { value: "Nouveau workflow guidé" } });
    expect(screen.queryByText("Aucune commande correspondante.")).not.toBeInTheDocument();
    fireEvent.keyDown(search, { key: "Enter" });
    expect(onCreateWorkflow).toHaveBeenCalledTimes(1);

    // 4. Requête sans aucune correspondance affiche bien le message vide
    fireEvent.change(search, { target: { value: "zzzz-introuvable-999" } });
    expect(screen.getByText("Aucune commande correspondante.")).toBeInTheDocument();
    unmount();
  });
});
