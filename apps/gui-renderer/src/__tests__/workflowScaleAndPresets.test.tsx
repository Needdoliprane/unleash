// SPDX-License-Identifier: Apache-2.0

import { fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { describe, expect, it, vi } from "vitest";
import { WorkflowCreationWizard } from "../components/wizards/WorkflowCreationWizard";
import {
  WORKFLOW_TIER_PRESETS,
  buildWorkflowTierDocument,
  flattenWorkflowSteps,
  summarizeWorkflowScale,
} from "../components/workflows/workflowTierPresets";
import type { CommandReceipt, GuiCommandInput, QueryResponse } from "../ipc/types";
import { ConnectorsSpace } from "../spaces/ConnectorsSpace";
import { KnowledgeSpace } from "../spaces/KnowledgeSpace";
import { OverviewSpace } from "../spaces/OverviewSpace";
import { SettingsSpace } from "../spaces/SettingsSpace";
import { WorkflowDraftsSection } from "../spaces/WorkflowDraftsSection";
import { FixtureTransport } from "../test/fixtureTransport";

const PROJECT_ID = "00000000-0000-4000-8000-000000000101";
const REPORT_ID = "00000000-0000-4000-8000-000000000202";
const APPROVAL_ID = "00000000-0000-4000-8000-000000000303";
const SCOPE_UUID = "00c4b78b-51c2-486d-9d57-81b47831145f";
const PROFILE_A = "00000000-0000-4000-8000-000000000401";
const PROFILE_B = "00000000-0000-4000-8000-000000000402";
const DIGEST = `sha256:${"ab".repeat(32)}`;

function okQuery(result: unknown): QueryResponse {
  return {
    request_id: "00000000-0000-4000-8000-000000000001",
    watermark: null,
    result,
  };
}

function okReceipt(command: GuiCommandInput, revision = 1, resultRef?: string): CommandReceipt {
  return {
    receipt_id: "00000000-0000-4000-8000-000000000999",
    command_id: command.command_id,
    aggregate_id: command.aggregate_id,
    accepted_at: "2026-12-11T09:00:00Z",
    new_revision: revision,
    operation_id: null,
    state: "completed",
    event_cursor: { stream_id: PROJECT_ID, sequence: revision },
    ...(resultRef ? { result_ref: resultRef } : {}),
  };
}

describe("Mission C — Galerie 4 paliers, outils grande échelle (26 étapes) & Dry-Run", () => {
  it("construit les 4 paliers valides jusqu'à la Config de l'Enfer à 26 actions", () => {
    expect(WORKFLOW_TIER_PRESETS).toHaveLength(4);
    const tier4Preset = WORKFLOW_TIER_PRESETS[3];
    expect(tier4Preset).toBeDefined();
    if (!tier4Preset) return;
    const tier1 = buildWorkflowTierDocument(WORKFLOW_TIER_PRESETS[0]);
    const tier4 = buildWorkflowTierDocument(tier4Preset);
    expect(summarizeWorkflowScale(tier1).actionSteps).toBe(2);
    const summary4 = summarizeWorkflowScale(tier4);
    expect(summary4.actionSteps).toBe(26);
    expect(summary4.parallelBranches).toBe(4);
    expect(summary4.choiceCount).toBe(1);
    expect(summary4.loopCount).toBe(1);
    expect(flattenWorkflowSteps(tier4).length).toBeGreaterThanOrEqual(29);
  });

  it("charge le palier 4 (26 étapes) en 1 clic, filtre, plie/déplie, duplique, réordonne, clone, exporte/importe JSON et simule en Dry-Run", async () => {
    const user = userEvent.setup();
    let lastDraftId = "";
    let lastRevision = 0;

    const transport = new FixtureTransport({
      queries: {
        ListWorkflows: okQuery({ items: [] }),
        ListRuns: okQuery({ items: [] }),
        SearchRoles: okQuery({ items: [] }),
        GetWorkflowValidation: () =>
          okQuery({
            project_id: PROJECT_ID,
            draft_id: lastDraftId,
            draft_revision: lastRevision,
            validation_report_id: REPORT_ID,
            status: "valid",
            normalized_digest: DIGEST,
            diagnostics: [],
          }),
      },
      commands: {
        CreateWorkflowDraft: (input) => {
          lastDraftId = input.aggregate_id;
          lastRevision = 1;
          return okReceipt(input, 1, `workflow-draft:${lastDraftId}`);
        },
        SaveWorkflowDraft: (input) => {
          lastRevision += 1;
          return okReceipt(input, lastRevision, `workflow-draft:${input.aggregate_id}`);
        },
        ValidateWorkflowDraft: (input) =>
          okReceipt(input, lastRevision, `workflow-validation:${REPORT_ID}`),
      },
    });

    render(
      <WorkflowDraftsSection
        transport={transport}
        projectId={PROJECT_ID}
        onNavigateRuns={vi.fn()}
      />,
    );

    const gallery = screen.getByTestId("workflow-tier-gallery");
    expect(gallery).toBeVisible();

    await user.click(screen.getByTestId("tier-preset-load-tier-4-enfer-26"));

    const summary = await screen.findByTestId("workflow-scale-summary");
    expect(summary).toHaveTextContent("26 actions");
    expect(summary).toHaveTextContent("4 (1 bloc)");

    // Tout déplier / Tout replier (vérifie aussi la visibilité DOM effective du corps de chaque étape)
    await user.click(screen.getByTestId("workflow-expand-all"));
    const firstRow = screen.getByTestId("workbench-step-row-step_01_init_contexte_v2");
    expect(within(firstRow).getByTestId("step-toggle-step_01_init_contexte_v2")).toHaveAttribute(
      "aria-expanded",
      "true",
    );
    expect(within(firstRow).getByText("Emplacement")).toBeVisible();
    await user.click(screen.getByTestId("workflow-collapse-all"));
    expect(within(firstRow).getByTestId("step-toggle-step_01_init_contexte_v2")).toHaveAttribute(
      "aria-expanded",
      "false",
    );
    expect(within(firstRow).getByText("Emplacement")).not.toBeVisible();

    // Recherche & filtre par type
    await user.click(screen.getByTestId("workflow-filter-loop"));
    expect(screen.getByTestId("workbench-step-row-boucle_lots_conformite")).toBeVisible();
    expect(screen.queryByTestId("workbench-step-row-step_01_init_contexte_v2")).toBeNull();
    await user.click(screen.getByTestId("workflow-filter-all"));

    await user.type(screen.getByTestId("workflow-step-search"), "DORA");
    expect(screen.getByTestId("workbench-step-row-step_02_chargement_referentiel")).toBeVisible();
    expect(screen.queryByTestId("workbench-step-row-step_01_init_contexte_v2")).toBeNull();
    await user.clear(screen.getByTestId("workflow-step-search"));

    // Duplication d'étape en 1 clic (conserve operation.id et contract_profile.id sans suffixe `_copie`)
    await user.click(screen.getByTestId("step-duplicate-step_01_init_contexte_v2"));
    expect(screen.getByTestId("workflow-scale-summary")).toHaveTextContent("27 actions");
    const clonedRow = screen.getByTestId("workbench-step-row-step_01_init_contexte_v2_copie");
    expect(clonedRow).toHaveTextContent("Opération demo.data.observe");
    expect(clonedRow).not.toHaveTextContent("demo.data.observe_copie");

    // Réordonnancement Monter / Descendre
    await user.click(screen.getByTestId("step-move-down-step_01_init_contexte_v2"));
    const rowsAfterMove = within(screen.getByTestId("workflow-step-list")).getAllByRole("listitem");
    expect(rowsAfterMove[0]?.getAttribute("data-testid")).toBe(
      "workbench-step-row-step_01_init_contexte_v2_copie",
    );

    // Vérifier le fichier du brouillon modifié, y compris un premier essai en erreur.
    const files: Blob[] = [];
    const downloads: string[] = [];
    const click = vi.spyOn(HTMLAnchorElement.prototype, "click").mockImplementation(function (
      this: HTMLAnchorElement,
    ) {
      downloads.push(this.download);
    });
    let unavailable = true;
    const revoke = vi.fn();
    vi.stubGlobal(
      "URL",
      class extends URL {
        static override createObjectURL(blob: Blob | MediaSource) {
          if (unavailable || !(blob instanceof Blob))
            throw new Error("Téléchargement indisponible");
          files.push(blob);
          return "blob:workflow";
        }
        static override revokeObjectURL = revoke;
      },
    );
    vi.useFakeTimers();
    try {
      const button = screen.getByTestId("workflow-export-json");
      fireEvent.click(button);
      expect(downloads).toHaveLength(0);
      expect(screen.getByTestId("workflow-workbench-notice")).not.toHaveTextContent(/Export JSON/i);
      expect(screen.getByText(/Impossible de télécharger le fichier JSON/)).toBeVisible();

      unavailable = false;
      fireEvent.click(button);
      expect(screen.getByText(/Export JSON déclenché/)).toBeVisible();
      expect(downloads).toEqual([expect.stringMatching(/^unleash-workflow-.+\.json$/)]);
      expect(files).toHaveLength(1);
      vi.advanceTimersByTime(1100);
      expect(revoke).toHaveBeenCalledWith("blob:workflow");
    } finally {
      vi.useRealTimers();
      vi.unstubAllGlobals();
      click.mockRestore();
    }
    const file = files[0];
    if (!file) throw new Error("Fichier JSON manquant");
    const exported = await new Promise<string>((resolve, reject) => {
      const reader = new FileReader();
      reader.onload = () => {
        if (typeof reader.result === "string") resolve(reader.result);
        else reject(new Error("Le workflow téléchargé doit être du texte"));
      };
      reader.onerror = () => {
        reject(new Error("Lecture du JSON impossible"));
      };
      reader.readAsText(file);
    });
    const parsed = JSON.parse(exported) as Record<string, unknown>;
    const sourceField = screen.getByLabelText(/^Définition du workflow/u);
    if (!(sourceField instanceof HTMLTextAreaElement)) throw new Error("Source éditée absente");
    const draft = JSON.parse(sourceField.value) as Record<string, unknown>;
    expect(draft.budget).toHaveProperty("max_step_activations");
    expect(parsed.budget, "FIAB-1485 (T8-11): budget du fichier après modification").toEqual(
      draft.budget,
    );
    expect(parsed).toEqual(draft);
    expect(summarizeWorkflowScale(parsed)).toMatchObject({ actionSteps: 27, parallelBranches: 4 });
    expect(flattenWorkflowSteps(parsed)[0]?.id).toBe("step_01_init_contexte_v2_copie");

    // Simulation Dry-Run pré-exécution (auto-sauvegarde + ValidateWorkflowDraft sans StartWorkflowRun)
    await user.click(screen.getByTestId("workflow-dry-run-button"));
    const dryRunCard = await screen.findByTestId("workflow-dry-run-card");
    expect(dryRunCard).toHaveTextContent("Prêt pour exécution (aucun run réel consommé)");
    expect(dryRunCard).toHaveTextContent("27 actions");
    expect(transport.commands("ValidateWorkflowDraft").length).toBeGreaterThanOrEqual(1);
    const validation = transport.commands("ValidateWorkflowDraft").at(-1)?.request.payload;
    expect(lastRevision).toBeGreaterThan(1);
    expect(
      validation?.draft_revision,
      "FIAB-1412 (T7-19): révision reçue au dernier enregistrement",
    ).toBe(lastRevision);
    expect(validation?.draft_id).toBe(lastDraftId);
    expect(transport.commands("StartRun")).toHaveLength(0);
    expect(transport.commands("CreateRun")).toHaveLength(0);

    // Clonage de workflow en 1 clic
    const createCountBeforeClone = transport.commands("CreateWorkflowDraft").length;
    await user.click(screen.getByTestId("workflow-clone-button"));
    await waitFor(() => {
      expect(transport.commands("CreateWorkflowDraft").length).toBe(createCountBeforeClone + 1);
    });

    // Import JSON (rejet syntaxe invalide, puis import valide déclenchant validation)
    await user.click(screen.getByTestId("workflow-import-json-toggle"));
    await user.type(screen.getByTestId("workflow-import-textarea"), "pas du json");
    await user.click(screen.getByTestId("workflow-import-submit"));
    expect(screen.getByTestId("workflow-import-error")).toHaveTextContent("JSON invalide");

    const validations = transport.commands("ValidateWorkflowDraft").length;
    const tier1Json = JSON.stringify(buildWorkflowTierDocument(WORKFLOW_TIER_PRESETS[0]));
    const textarea = screen.getByTestId("workflow-import-textarea");
    await user.clear(textarea);
    await user.click(textarea);
    await user.paste(tier1Json);
    await user.click(screen.getByTestId("workflow-import-submit"));
    await waitFor(() => {
      expect(screen.getByTestId("workflow-scale-summary")).toHaveTextContent("2 actions");
    });
    await waitFor(() => {
      expect(
        transport.commands("ValidateWorkflowDraft").length,
        "FIAB-1410 (T7-17): validation de la copie importée",
      ).toBe(validations + 1);
    });
    const target = transport.commands("CreateWorkflowDraft").at(-1)?.request.aggregate_id;
    expect(target).toBeTruthy();
    expect(transport.commands("ValidateWorkflowDraft").at(-1)?.request.payload.draft_id).toBe(
      target,
    );
  });

  it("expose les 4 paliers dans WorkflowCreationWizard tout en préservant security-audit", async () => {
    const user = userEvent.setup();
    const transport = new FixtureTransport({
      queries: { ListProjects: okQuery([{ project_id: PROJECT_ID, name: "Atlas", revision: 1 }]) },
      commands: {
        CreateWorkflowDraft: (input) => okReceipt(input, 1, `workflow-draft:${input.aggregate_id}`),
        ValidateWorkflowDraft: (input) => okReceipt(input, 1, `workflow-validation:${REPORT_ID}`),
      },
    });
    const onCreated = vi.fn();
    render(
      <WorkflowCreationWizard
        isOpen
        onClose={vi.fn()}
        transport={transport}
        initialProjectId={PROJECT_ID}
        onCreated={onCreated}
      />,
    );

    await user.click(screen.getByTestId("workflow-template-tier-1-debutant"));
    await user.click(screen.getByTestId("workflow-wizard-next"));
    await user.click(screen.getByTestId("workflow-wizard-save"));
    await waitFor(() => {
      expect(onCreated).toHaveBeenCalledOnce();
    });
    const payload = transport.commands("CreateWorkflowDraft")[0]?.request.payload.source as {
      text: string;
    };
    const doc = JSON.parse(payload.text) as Record<string, unknown>;
    expect(summarizeWorkflowScale(doc).actionSteps).toBe(2);
  });

  it("réinitialise WorkflowCreationWizard à l’étape 1 lors d’une réouverture après fermeture (BUG-M139-WIZARD-REOPEN-STEP)", async () => {
    const user = userEvent.setup();
    const transport = new FixtureTransport({
      queries: { ListProjects: okQuery([{ project_id: PROJECT_ID, name: "Atlas", revision: 1 }]) },
      commands: {
        CreateWorkflowDraft: (input) => okReceipt(input, 1, `workflow-draft:${input.aggregate_id}`),
        ValidateWorkflowDraft: (input) => okReceipt(input, 1, `workflow-validation:${REPORT_ID}`),
      },
    });
    const onClose = vi.fn();
    const onCreated = vi.fn();
    const { rerender } = render(
      <WorkflowCreationWizard
        isOpen
        onClose={onClose}
        transport={transport}
        initialProjectId={PROJECT_ID}
        onCreated={onCreated}
      />,
    );

    await user.click(screen.getByTestId("workflow-template-recurring-automation"));
    await user.click(screen.getByTestId("workflow-wizard-next"));
    const nameInput = screen.getByLabelText("Nom du workflow");
    await user.clear(nameInput);
    await user.type(nameInput, "e2e-p2-unleash-wf5-demo");

    // Ferme puis rouvre le modal : doit revenir proprement sur l'étape 1 (choix du modèle)
    rerender(
      <WorkflowCreationWizard
        isOpen={false}
        onClose={onClose}
        transport={transport}
        initialProjectId={PROJECT_ID}
        onCreated={onCreated}
      />,
    );
    rerender(
      <WorkflowCreationWizard
        isOpen
        onClose={onClose}
        transport={transport}
        initialProjectId={PROJECT_ID}
        onCreated={onCreated}
      />,
    );

    expect(screen.getByTestId("workflow-template-recurring-automation")).toBeVisible();
    expect(screen.queryByLabelText("Nom du workflow")).not.toBeInTheDocument();
    await user.click(screen.getByTestId("workflow-wizard-next"));
    const fresh = screen.getByLabelText<HTMLInputElement>("Nom du workflow");
    expect(fresh.value, "FIAB-1409 (T7-16): nom du modèle proposé après réouverture").toBe(
      "Revue de code",
    );
  });

  it.each([1, 7])(
    "aligne automatiquement la version JSON sur la version publiée %i du modèle",
    async (previous) => {
      const user = userEvent.setup();
      let lastDraftId = "";
      let publishedQueryServed = false;

      const transport = new FixtureTransport({
        queries: {
          ListWorkflows: ({ payload }) => {
            const req = payload as { visibility?: string };
            if (req.visibility === "draft") {
              return okQuery({ items: [] });
            }
            publishedQueryServed = true;
            return okQuery({
              items: [
                {
                  workflow_id: "wf.palier1.debutant",
                  workflow_version_id: `wf.palier1.debutant@${String(previous)}`,
                  version: previous,
                  status: "published",
                },
              ],
            });
          },
          ListRuns: okQuery({ items: [] }),
          SearchRoles: okQuery({ items: [] }),
          GetWorkflowValidation: () =>
            okQuery({
              project_id: PROJECT_ID,
              draft_id: lastDraftId,
              draft_revision: 1,
              validation_report_id: REPORT_ID,
              status: "valid",
              normalized_digest: DIGEST,
              diagnostics: [],
            }),
        },
        commands: {
          CreateWorkflowDraft: (input) => {
            lastDraftId = input.aggregate_id;
            return okReceipt(input, 1, `workflow-draft:${lastDraftId}`);
          },
          ValidateWorkflowDraft: (input) => okReceipt(input, 1, `workflow-validation:${REPORT_ID}`),
          PublishWorkflowVersion: (input) =>
            okReceipt(
              input,
              previous + 1,
              `workflow-version:wf.palier1.debutant@${String(previous + 1)}`,
            ),
        },
      });

      render(
        <WorkflowDraftsSection
          transport={transport}
          projectId={PROJECT_ID}
          onNavigateRuns={vi.fn()}
        />,
      );

      // Attend que ListWorkflows ait chargé la version publiée avant de charger le preset.
      await waitFor(() => {
        expect(publishedQueryServed).toBe(true);
      });

      await user.click(screen.getByTestId("tier-preset-load-tier-1-debutant"));

      await waitFor(() => {
        expect(transport.commands("CreateWorkflowDraft")).toHaveLength(1);
      });
      const source = transport.commands("CreateWorkflowDraft")[0]?.request.payload.source as {
        text: string;
      };
      const parsed = JSON.parse(source.text) as { workflow_id?: string; version?: number };
      expect(parsed.workflow_id).toBe("wf.palier1.debutant");
      expect(parsed.version, "FIAB-1411 (T7-18): numéro après la publication courante").toBe(
        previous + 1,
      );

      await user.click(screen.getByRole("button", { name: "Continuer vers la vérification" }));
      await user.click(screen.getByRole("button", { name: "Valider brouillon" }));
      await waitFor(() => {
        expect(screen.getByTestId("workflow-validation-report")).toHaveTextContent(/Valide/i);
      });
      await user.click(screen.getByRole("button", { name: "Continuer vers la publication" }));
      await user.click(screen.getByRole("button", { name: "Publier version" }));
      await waitFor(() => {
        expect(transport.commands("PublishWorkflowVersion")).toHaveLength(1);
      });
      expect(transport.commands("PublishWorkflowVersion")[0]?.request.payload).toMatchObject({
        workflow_id: "wf.palier1.debutant",
        expected_previous_version: previous,
      });
    },
  );
});

describe("Mission B — Non-régression GuardSettings (zéro UUID façade) & OverviewSpace qualification", () => {
  it("remplace state:approval_required, not dispatched et UUID périmètre par des libellés humains dans GuardSettings", async () => {
    const user = userEvent.setup();
    const transport = new FixtureTransport({
      queries: {
        GetDaemonStatus: okQuery({ authority_generation: PROJECT_ID }),
        ListProjects: okQuery([{ project_id: PROJECT_ID, name: "OVPT FinOps Atlas", revision: 1 }]),
        ReadGuardHealth: okQuery({
          guard_mode: "guard_required",
          health_status: "healthy",
          guard_mapping_profile: "unleash.guard_mapping.approval_v1",
          capabilities: [],
        }),
        InspectRecovery: okQuery({
          items: [
            {
              action_id: APPROVAL_ID,
              project_id: null,
              scope_key: "not dispatched",
              state: "approval_required",
              classification: "not_dispatched",
              reconcile_strategy: "observe_then_decide",
              approval_scope: SCOPE_UUID,
              payload_hash: DIGEST,
              reason: "state:approval_required",
              revision: 1,
            },
          ],
        }),
      },
      commands: {
        ResolveActionApproval: (input) => okReceipt(input, 2),
      },
    });

    render(<SettingsSpace transport={transport} />);
    await user.click(screen.getByRole("tab", { name: "Sécurité & Garde" }));

    const approvalRegion = screen.getByRole("region", { name: /File d'approbations/i });
    expect(await within(approvalRegion).findByText("Validation humaine requise")).toBeVisible();
    expect(approvalRegion).toHaveTextContent("Portée globale · En attente d'envoi");
    expect(approvalRegion).not.toHaveTextContent("state:approval_required");
    expect(approvalRegion).not.toHaveTextContent("not dispatched");
    await user.click(within(approvalRegion).getByRole("button", { name: "Examiner" }));
    const examinePanel = screen.getByTestId("approval-examine-panel");
    expect(within(examinePanel).getByText("Opération protégée (périmètre vérifié)")).toBeVisible();
    expect(screen.getByText("Opérationnel")).toBeVisible();
    // M58 UX fix: zero stacked duplicate "Détails techniques" accordions while examining, and clear Masquer toggle
    expect(
      within(approvalRegion).getAllByText("Détails techniques", { selector: "summary" }),
    ).toHaveLength(1);
    const hideBtn = within(approvalRegion).getByRole("button", { name: "Masquer" });
    expect(hideBtn).toHaveAttribute("aria-expanded", "true");
    await user.click(hideBtn);
    expect(screen.queryByTestId("approval-examine-panel")).not.toBeInTheDocument();
  });

  it("synchronise 1/2 modèles prêts dans OverviewSpace via GetProviderProfile et replie Démarrer en 3 étapes", async () => {
    const rowA = {
      profile_id: PROFILE_A,
      profile_version: 1,
      profile_version_ref: `provider-profile:${PROFILE_A}:1`,
      provider_kind: "openai",
      model: "gpt-4o-mini",
      data_locality: "approved_remote",
      placement_class: "external_cloud",
      qualification: "required",
    };
    const rowB = {
      profile_id: PROFILE_B,
      profile_version: 1,
      profile_version_ref: `provider-profile:${PROFILE_B}:1`,
      provider_kind: "ollama",
      model: "smollm2:135m",
      data_locality: "local_only",
      placement_class: "local_loopback",
      qualification: "required",
    };

    const transport = new FixtureTransport({
      queries: {
        GetDaemonStatus: okQuery({ mode: "ready", configured_limit: 5, hard_max_limit: 50 }),
        ListProjects: okQuery([{ project_id: PROJECT_ID, name: "OVPT FinOps Atlas", revision: 1 }]),
        GetOverview: okQuery({
          projects_count: 1,
          active_goals_count: 1,
          active_missions_count: 1,
          active_runs_count: 0,
        }),
        ListProviderProfiles: ({ project_id }) =>
          okQuery({
            profiles: project_id === null ? [rowA, rowB] : [],
            next_after_profile_id: null,
          }),
        GetProviderProfile: ({ payload }) => {
          const req = payload as { profile_id?: string };
          if (req.profile_id === PROFILE_A) {
            return okQuery({
              ...rowA,
              configuration_digest: DIGEST,
              configuration_receipt_id: PROFILE_A,
              observations: [
                {
                  probe_id: PROFILE_A,
                  phase: "generation_probe",
                  status: "generation_observed",
                  result_ref: `provider-probe:${PROFILE_A}`,
                  observed_at_ms: 1795348800000,
                },
              ],
              latest_probe_outcome: {
                probe_id: PROFILE_A,
                phase: "generation_probe",
                state: "ended",
                outcome: "succeeded",
                observed_at_ms: 1795348800000,
              },
            });
          }
          return okQuery({
            ...rowB,
            configuration_digest: `sha256:${"cd".repeat(32)}`,
            configuration_receipt_id: PROFILE_B,
            observations: [],
            latest_probe_outcome: null,
          });
        },
        ListAlerts: okQuery([]),
        InspectRecovery: okQuery({ items: [] }),
        ListAgents: okQuery({ items: [] }),
        ListGoals: okQuery([]),
        ListMissions: okQuery({ items: [] }),
        ListRuns: okQuery({ items: [] }),
        GetActivitySnapshot: okQuery({ recent_events: [] }),
      },
    });

    render(<OverviewSpace transport={transport} onNavigateSpace={vi.fn()} />);

    expect(await screen.findByText("1/2 modèles prêts")).toBeVisible();
    await waitFor(() => {
      expect(
        screen.queryByRole("region", { name: "Démarrer en 3 étapes" }),
      ).not.toBeInTheDocument();
    });
  });

  it("remplace mcp/create/chemins bruts par des libellés humains et agrège les politiques projet dans BudgetSettings", async () => {
    const connTransport = new FixtureTransport({
      queries: {
        ListConnectorAccounts: () =>
          okQuery([
            {
              account_id: PROFILE_A,
              provider: "mcp",
              status: "connected",
              consented_scopes: ["read:metadata"],
              client_profile: "ovpt_official",
              profile_ref: "mcp-local",
              secret_ref_id: PROFILE_B,
            },
          ]),
        GetSecretReferenceStatus: () => okQuery([]),
        ListAssignments: () => okQuery([]),
      },
    });
    const { unmount } = render(
      <ConnectorsSpace
        transport={connTransport}
        projectId={PROJECT_ID}
        projectName="OVPT FinOps Atlas"
      />,
    );
    const mcpMatches = await screen.findAllByText("Serveur MCP");
    expect(mcpMatches.length).toBeGreaterThanOrEqual(2);
    expect(screen.getByText(/OVPT FinOps Atlas/)).toBeVisible();
    expect(screen.queryByText(/^mcp$/)).not.toBeInTheDocument();
    unmount();

    const knowTransport = new FixtureTransport({
      queries: {
        ListProjects: () => okQuery([{ project_id: PROJECT_ID, name: "OVPT FinOps Atlas" }]),
        SearchKnowledge: () =>
          okQuery({
            entries: [
              {
                entry_id: APPROVAL_ID,
                title: "create",
                kind: "decision",
                freshness: "fresh",
                provenance: { source_kind: "discovery_receipt", source_ref: "dec:1" },
              },
              {
                entry_id: REPORT_ID,
                title: "/private/tmp/unleash-demos-xyz/repos/finops-atlas",
                kind: "artifact",
                freshness: "fresh",
                provenance: { source_kind: "artifact", source_ref: "git:HEAD" },
              },
            ],
            freshness_status: "fresh",
            coverage_status: "complete",
          }),
        ListWorktrees: () => okQuery([]),
      },
    });
    const knowRender = render(<KnowledgeSpace transport={knowTransport} />);
    expect(await screen.findByText("Décision de création consignée")).toBeVisible();
    expect(screen.getByText("Dépôt local · finops-atlas")).toBeVisible();
    expect(screen.queryByText(/^create$/)).not.toBeInTheDocument();
    knowRender.unmount();

    const settingsTransport = new FixtureTransport({
      queries: {
        GetDaemonStatus: () =>
          okQuery({ authority_generation: PROFILE_A, revision: 1, mode: "normal" }),
        ReadSettings: ({ payload }) =>
          okQuery({
            revision: 2,
            execution_pool: {
              max_active_executions: 5,
              control_reserve_mode: "soft",
              control_reserved_units: 1,
              control_burst_limit: 2,
              checkpoint_escalation_s: 30,
              project_weight: 1,
            },
            retention_policy: { policy_version: "unleash.retention.default.v1" },
            model_policy_versions:
              payload.scope_kind === "project" ? [{ policy_id: "policy.finops.atlas" }] : [],
          }),
        ListProviderProfiles: () => okQuery({ profiles: [] }),
      },
    });
    render(
      <SettingsSpace
        transport={settingsTransport}
        activeProject={PROJECT_ID}
        initialSubView="budgets"
      />,
    );
    expect(await screen.findByText("1 politique active")).toBeVisible();
  });

  it("tous les presets 1-clic sont autonomes (aucun demo.data.reconcile sans CSV ni champ safe_to_continue absent)", () => {
    for (const preset of WORKFLOW_TIER_PRESETS) {
      const doc = buildWorkflowTierDocument(preset);
      const raw = JSON.stringify(doc);
      expect(raw).not.toContain("demo.data.reconcile");
      expect(raw).not.toContain("safe_to_continue");
    }
  });
});
