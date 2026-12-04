// SPDX-License-Identifier: Apache-2.0

import { act, render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { describe, expect, it, vi } from "vitest";
import { AutomationsSpace } from "../spaces/AutomationsSpace";
import { OverviewSpace } from "../spaces/OverviewSpace";
import type { CommandReceipt, EventCursor, QueryResponse } from "../ipc/types";
import { FixtureTransport } from "../test/fixtureTransport";

const PROJECT_ID = "00000000-0000-4000-8000-000000000101";
const STREAM_ID = "00000000-0000-4000-8000-000000000202";
const VALIDATION_ID_V1 = "00000000-0000-4000-8000-000000000301";
const VALIDATION_ID_V2 = "00000000-0000-4000-8000-000000000302";
const DIGEST_V1 = `sha256:${"11".repeat(32)}`;
const DIGEST_V2 = `sha256:${"22".repeat(32)}`;
const CONTENT_HASH_V1 = `sha256:${"aa".repeat(32)}`;
const CONTENT_HASH_V2 = `sha256:${"bb".repeat(32)}`;
const WATERMARK: EventCursor = { stream_id: STREAM_ID, sequence: 10 };

function okQuery(result: unknown): QueryResponse {
  return {
    request_id: "00000000-0000-4000-8000-000000000001",
    watermark: WATERMARK,
    result,
  };
}

function okReceipt(
  command_id: string,
  aggregate_id: string,
  new_revision: number,
  result_ref: string | null = null,
): CommandReceipt {
  return {
    receipt_id: "00000000-0000-4000-8000-000000000999",
    command_id,
    aggregate_id,
    accepted_at: "2026-12-01T12:00:00Z",
    new_revision,
    operation_id: null,
    state: "completed",
    event_cursor: WATERMARK,
    result_ref,
  };
}

const TEMPLATES = [
  { template_id: "template.reconcile-csv", version: 1, mode: "forbidden", status: "ready" },
  { template_id: "template.replay-rows", version: 1, mode: "forbidden", status: "ready" },
];

describe("FUN-002 — Cycle complet du démarrage guidé Q-20 (ApplyGuidedSetup)", () => {
  it("exécute Create -> Save -> Validate -> Preview -> Apply avec payload complet et recharge la projection", async () => {
    const user = userEvent.setup();
    let draftRevision = 0;
    let draftId = "";
    let applied = false;

    const transport = new FixtureTransport({
      queries: {
        ListGuidedTemplates: () => Promise.resolve(okQuery(TEMPLATES)),
        SearchAutomations: okQuery({ items: [] }),
        GetGuidedSetupDraft: () =>
          Promise.resolve(
            okQuery({
              draft_id: draftId,
              revision: draftRevision,
              state: applied ? "applied" : "draft",
              content_hash: draftRevision >= 2 ? CONTENT_HASH_V2 : CONTENT_HASH_V1,
            }),
          ),
        GetGuidedSetupValidation: () =>
          Promise.resolve(
            okQuery({
              validation_id: draftRevision >= 2 ? VALIDATION_ID_V2 : VALIDATION_ID_V1,
              draft_id: draftId,
              draft_revision: draftRevision,
              content_hash: draftRevision >= 2 ? CONTENT_HASH_V2 : CONTENT_HASH_V1,
              preview_digest: draftRevision >= 2 ? DIGEST_V2 : DIGEST_V1,
              status: "valid",
              diagnostics: [],
              missing_prerequisites: [],
            }),
          ),
        GetSetupPreview: () =>
          Promise.resolve(
            okQuery({
              draft_id: draftId,
              template_id: "template.reconcile-csv",
              draft_revision: draftRevision,
              preview_digest: draftRevision >= 2 ? DIGEST_V2 : DIGEST_V1,
              planned_effects: ["Création mission mécanique sans StartRun"],
            }),
          ),
      },
      commands: {
        CreateGuidedSetupDraft: ({ command_id, aggregate_id }) => {
          draftId = aggregate_id;
          draftRevision = 1;
          return okReceipt(command_id, aggregate_id, 1, `guided-draft:${aggregate_id}`);
        },
        SaveGuidedSetupDraft: ({ command_id, aggregate_id }) => {
          draftRevision = 2;
          return okReceipt(command_id, aggregate_id, 2, `guided-draft:${aggregate_id}`);
        },
        ValidateGuidedSetup: ({ command_id, aggregate_id }) =>
          okReceipt(
            command_id,
            aggregate_id,
            draftRevision,
            `guided-validation:${draftRevision >= 2 ? VALIDATION_ID_V2 : VALIDATION_ID_V1}`,
          ),
        ApplyGuidedSetup: ({ command_id, aggregate_id }) => {
          applied = true;
          draftRevision += 1;
          return okReceipt(
            command_id,
            aggregate_id,
            draftRevision,
            "guided-application:00000000-0000-4000-8000-000000000777",
          );
        },
      },
    });

    const initial = render(<AutomationsSpace transport={transport} projectId={PROJECT_ID} />);
    expect(await screen.findByText(/^Rapprocher deux fichiers CSV$/)).toBeInTheDocument();

    // Lancer affiche l’aperçu sans action d’application avant la validation.
    await user.click(screen.getByRole("button", { name: /Étape 4 · Lancer/i }));
    expect(
      screen.queryByRole("button", { name: /Appliquer la préparation/i }),
    ).not.toBeInTheDocument();
    expect(transport.commands("ApplyGuidedSetup")).toHaveLength(0);
    await user.click(screen.getByRole("button", { name: /Étape 3/i }));
    expect(screen.getByRole("button", { name: /^Valider$/i })).toBeDisabled();

    // 1. Étape 1 -> CreateGuidedSetupDraft
    await user.click(screen.getByRole("button", { name: /Étape 1/i }));
    await user.click(screen.getByRole("button", { name: /Enregistrer et continuer/i }));
    await waitFor(() => {
      expect(transport.commands("CreateGuidedSetupDraft")).toHaveLength(1);
    });

    // 2. Étape 1 edit goal + Étape 2 save -> SaveGuidedSetupDraft (rev 2, sans template_id)
    await user.click(screen.getByRole("button", { name: /Étape 1/i }));
    const goalInput = screen.getByLabelText(/Objectif du setup guidé/i);
    await user.clear(goalInput);
    await user.type(goalInput, "Rapprocher exports Q4");
    await user.click(screen.getByRole("button", { name: /Enregistrer et continuer/i }));
    await waitFor(() => {
      expect(transport.commands("SaveGuidedSetupDraft")).toHaveLength(1);
    });
    const saveCmd = transport.commands("SaveGuidedSetupDraft")[0];
    expect(saveCmd?.request.aggregate_id).toBe(draftId);
    expect(saveCmd?.request.expected_revision).toBe(1);
    expect(saveCmd?.request.payload).toMatchObject({ goal: "Rapprocher exports Q4" });
    expect(saveCmd?.request.payload).not.toHaveProperty("template_id");

    // 3. Étape 3 -> ValidateGuidedSetup (Apply toujours bloqué tant que Preview absent)
    await user.click(screen.getByRole("button", { name: /Étape 3/i }));
    await user.click(screen.getByRole("button", { name: /^Valider$/i }));
    await waitFor(() => {
      expect(screen.getByTestId("guided-draft-status-strip")).toHaveTextContent(VALIDATION_ID_V2);
    });
    expect(
      await screen.findByRole("heading", { name: "Aperçu avant application" }),
    ).toBeInTheDocument();

    // 4. L’aperçu relit le brouillon validé et permet ensuite son application.
    expect(
      screen.queryByRole("button", { name: /Appliquer la préparation/i }),
    ).not.toBeInTheDocument();
    await user.click(screen.getByRole("button", { name: /^Prévisualiser$/i }));
    await waitFor(() => {
      expect(screen.getByTestId("guided-draft-status-strip")).toHaveTextContent(DIGEST_V2);
    });
    expect(
      await screen.findByRole("heading", { name: "Appliquer la préparation" }),
    ).toBeInTheDocument();
    expect(transport.queries("GetSetupPreview").at(-1)?.request).toMatchObject({
      project_id: PROJECT_ID,
      payload: { draft_id: draftId, draft_revision: 2, template_id: "template.reconcile-csv" },
    });
    expect(screen.getByText(/Le run restera à démarrer/i)).toBeInTheDocument();
    const applyBtn = screen.getByRole("button", { name: /Appliquer la préparation/i });
    expect(applyBtn).toBeEnabled();

    // 5. ApplyGuidedSetup envoie draft_id, expected_revision, template_id, validation_id, preview_digest
    await user.click(applyBtn);
    await waitFor(() => {
      expect(transport.commands("ApplyGuidedSetup")).toHaveLength(1);
    });
    const applyCmd = transport.commands("ApplyGuidedSetup")[0];
    expect(applyCmd?.request).toMatchObject({
      project_id: PROJECT_ID,
      aggregate_id: draftId,
      expected_revision: 2,
      payload: {
        draft_id: draftId,
        template_id: "template.reconcile-csv",
        draft_revision: 2,
        validation_id: VALIDATION_ID_V2,
        preview_digest: DIGEST_V2,
      },
    });
    expect(transport.commands("StartRun")).toHaveLength(0);

    // Le reçu atteste la préparation. La réouverture relit ce même brouillon appliqué.
    const appliedBanner = screen.getByTestId("guided-applied-banner");
    expect(appliedBanner).toHaveTextContent(/Préparation appliquée · le run restera à démarrer/i);
    await user.click(within(appliedBanner).getByText("Reçu d’application"));
    expect(appliedBanner).toHaveTextContent(
      "guided-application:00000000-0000-4000-8000-000000000777",
    );

    initial.unmount();
    render(
      <AutomationsSpace
        transport={transport}
        projectId={PROJECT_ID}
        resumeDraft={{ draftId, name: "Rapprocher exports Q4", revision: 3, nonce: 1 }}
      />,
    );
    await waitFor(() => {
      expect(screen.getByTestId("guided-draft-status-strip")).toHaveTextContent(
        /rev 3 \(applied\)/i,
      );
    });
    expect(transport.queries("GetGuidedSetupDraft").at(-1)?.request).toMatchObject({
      project_id: PROJECT_ID,
      payload: { draft_id: draftId },
    });
    expect(transport.commands("StartRun")).toHaveLength(0);
  });

  it("invalide validation_id et preview_digest dès la moindre édition après aperçu et bloque Apply", async () => {
    const user = userEvent.setup();
    let draftRevision = 0;
    let draftId = "";

    const transport = new FixtureTransport({
      queries: {
        ListGuidedTemplates: () => Promise.resolve(okQuery(TEMPLATES)),
        SearchAutomations: () => Promise.resolve(okQuery([])),
        GetGuidedSetupDraft: () =>
          Promise.resolve(
            okQuery({
              draft_id: draftId,
              revision: draftRevision,
              state: "draft",
              content_hash: CONTENT_HASH_V1,
            }),
          ),
        GetGuidedSetupValidation: () =>
          Promise.resolve(
            okQuery({
              validation_id: VALIDATION_ID_V1,
              draft_id: draftId,
              draft_revision: draftRevision,
              content_hash: CONTENT_HASH_V1,
              preview_digest: DIGEST_V1,
              status: "valid",
              diagnostics: [],
              missing_prerequisites: [],
            }),
          ),
        GetSetupPreview: () =>
          Promise.resolve(
            okQuery({
              draft_id: draftId,
              template_id: "template.reconcile-csv",
              draft_revision: draftRevision,
              preview_digest: DIGEST_V1,
            }),
          ),
      },
      commands: {
        CreateGuidedSetupDraft: ({ command_id, aggregate_id }) => {
          draftId = aggregate_id;
          draftRevision = 1;
          return okReceipt(command_id, aggregate_id, 1);
        },
        SaveGuidedSetupDraft: ({ command_id, aggregate_id }) => {
          draftRevision = 2;
          return okReceipt(command_id, aggregate_id, 2);
        },
        ValidateGuidedSetup: ({ command_id, aggregate_id }) =>
          okReceipt(
            command_id,
            aggregate_id,
            draftRevision,
            `guided-validation:${VALIDATION_ID_V1}`,
          ),
      },
    });

    render(<AutomationsSpace transport={transport} projectId={PROJECT_ID} />);
    await screen.findByText(/^Rapprocher deux fichiers CSV$/);

    await user.click(screen.getByRole("button", { name: /Enregistrer et continuer/i }));
    await user.click(screen.getByRole("button", { name: /Étape 3/i }));
    await user.click(screen.getByRole("button", { name: /^Valider$/i }));
    await screen.findByRole("heading", { name: "Aperçu avant application" });
    await user.click(screen.getByRole("button", { name: /^Prévisualiser$/i }));

    const applyBtn = await screen.findByRole("button", { name: /Appliquer la préparation/i });
    const statusStrip = screen.getByTestId("guided-draft-status-strip");
    await waitFor(() => {
      expect(applyBtn).toBeEnabled();
    });
    expect(statusStrip).toHaveTextContent(VALIDATION_ID_V1);
    expect(statusStrip).toHaveTextContent(DIGEST_V1);

    // Édition d'une référence de politique (dans Détails techniques) après aperçu => invalidation immédiate
    await user.click(
      within(screen.getByTestId("guided-technical-details")).getByText(/Détails techniques/i),
    );
    await user.type(screen.getByLabelText(/Références de politique/i), "policy.audit");
    expect(applyBtn).toBeDisabled();
    expect(statusStrip).not.toHaveTextContent(VALIDATION_ID_V1);
    expect(statusStrip).not.toHaveTextContent(DIGEST_V1);
    expect(statusStrip).toHaveTextContent(/Validation requise/i);
    expect(statusStrip).toHaveTextContent(/Aperçu requis/i);
    expect(statusStrip).toHaveTextContent(/Modifications non enregistrées/i);
    expect(transport.commands("ApplyGuidedSetup")).toHaveLength(0);

    // Tant que non sauvegardé, même Valider reste bloqué
    await user.click(screen.getByRole("button", { name: /Étape 3/i }));
    expect(screen.getByRole("button", { name: /^Valider$/i })).toBeDisabled();

    // Changer de template à l'Étape 1 réinitialise validation/preview et brouillon
    await user.selectOptions(screen.getByLabelText(/Mode \/ Politique modèle/i), "supervised");
    await user.click(screen.getByRole("button", { name: /Étape 1/i }));
    await user.click(screen.getByText(/Autres gabarits disponibles/i));
    const rowsBtn = screen.getByRole("button", {
      name: /Sélectionner \(Rejouer une procédure publiée/i,
    });
    await user.click(rowsBtn);
    expect(statusStrip).toHaveTextContent(/rev 0 \(uncreated\)/i);
  });

  it("écarte l’aperçu arrivé après une modification locale de l’objectif", async () => {
    const user = userEvent.setup();
    let draftId = "";
    const oldEffect = "Effet prévu pour l’ancien objectif";
    const transport = new FixtureTransport({
      queries: {
        ListGuidedTemplates: okQuery(TEMPLATES),
        GetSetupPreview: () =>
          okQuery({
            draft_id: draftId,
            template_id: "template.reconcile-csv",
            draft_revision: 1,
            preview_digest: DIGEST_V1,
            planned_effects: [oldEffect],
          }),
      },
      commands: {
        CreateGuidedSetupDraft: ({ command_id, aggregate_id }) => {
          draftId = aggregate_id;
          return okReceipt(command_id, aggregate_id, 1, "guided-draft:" + aggregate_id);
        },
      },
    });

    render(<AutomationsSpace transport={transport} projectId={PROJECT_ID} />);
    await screen.findByText("Rapprocher deux fichiers CSV");
    await user.click(screen.getByRole("button", { name: /Enregistrer et continuer/i }));
    transport.hold("GetSetupPreview");
    await user.click(screen.getByRole("button", { name: "Étape 4 · Lancer" }));
    await user.click(screen.getByRole("button", { name: "Prévisualiser" }));
    expect(transport.queries("GetSetupPreview")[0]?.request).toMatchObject({
      project_id: PROJECT_ID,
      payload: { draft_id: draftId, draft_revision: 1, template_id: "template.reconcile-csv" },
    });

    await user.click(screen.getByRole("button", { name: "Étape 1 · Objectif et données" }));
    const goal = screen.getByRole("textbox", { name: /Objectif/i });
    await user.clear(goal);
    await user.type(goal, "Un nouvel objectif");
    await act(async () => {
      await transport.release("GetSetupPreview");
    });

    expect(goal).toHaveValue("Un nouvel objectif");
    expect(screen.queryByText(oldEffect)).not.toBeInTheDocument();
    expect(screen.getByTestId("guided-draft-status-strip")).toHaveTextContent("Aperçu requis");
    expect(transport.commands("ApplyGuidedSetup")).toHaveLength(0);
  });

  it("gère un refus preview obsolète / ValidationMissing via l'action unique « Revalider et prévisualiser »", async () => {
    const user = userEvent.setup();
    let daemonRev = 0;
    let draftId = "";
    let failFirstApply = true;

    const transport = new FixtureTransport({
      queries: {
        GetDaemonStatus: () =>
          Promise.resolve(
            okQuery({ mode: "ready", active_slots: 0, configured_limit: 5, hard_max_limit: 50 }),
          ),
        ListProjects: () =>
          Promise.resolve(okQuery([{ project_id: PROJECT_ID, name: "Atlas", revision: 1 }])),
        ListGoals: () => Promise.resolve(okQuery([])),
        GetOverview: () =>
          Promise.resolve(
            okQuery({
              mode: "ready",
              effective_isolation_mode: "strict",
              projects_count: 1,
              active_goals_count: 0,
              active_missions_count: 0,
              active_runs_count: 0,
              active_slots: 0,
              configured_limit: 5,
              hard_max_limit: 50,
              tasks: [],
              alerts: [],
              guided_setup_drafts: [],
            }),
          ),
        ListAlerts: () => Promise.resolve(okQuery([])),
        ListGuidedTemplates: () => Promise.resolve(okQuery(TEMPLATES)),
        SearchAutomations: () => Promise.resolve(okQuery([])),
        GetGuidedSetupDraft: () =>
          Promise.resolve(
            okQuery({
              draft_id: draftId,
              revision: daemonRev,
              state: "draft",
              content_hash: daemonRev >= 2 ? CONTENT_HASH_V2 : CONTENT_HASH_V1,
            }),
          ),
        GetGuidedSetupValidation: () =>
          Promise.resolve(
            okQuery({
              validation_id: daemonRev >= 2 ? VALIDATION_ID_V2 : VALIDATION_ID_V1,
              draft_id: draftId,
              draft_revision: daemonRev,
              content_hash: daemonRev >= 2 ? CONTENT_HASH_V2 : CONTENT_HASH_V1,
              preview_digest: daemonRev >= 2 ? DIGEST_V2 : DIGEST_V1,
              status: "valid",
              diagnostics: [],
              missing_prerequisites: [],
            }),
          ),
        GetSetupPreview: () =>
          Promise.resolve(
            okQuery({
              draft_id: draftId,
              template_id: "template.reconcile-csv",
              draft_revision: daemonRev,
              preview_digest: daemonRev >= 2 ? DIGEST_V2 : DIGEST_V1,
            }),
          ),
      },
      commands: {
        CreateGuidedSetupDraft: ({ command_id, aggregate_id }) => {
          draftId = aggregate_id;
          daemonRev = 1;
          return okReceipt(command_id, aggregate_id, 1);
        },
        ValidateGuidedSetup: ({ command_id, aggregate_id }) =>
          okReceipt(
            command_id,
            aggregate_id,
            daemonRev,
            `guided-validation:${daemonRev >= 2 ? VALIDATION_ID_V2 : VALIDATION_ID_V1}`,
          ),
        ApplyGuidedSetup: ({ command_id, aggregate_id }) => {
          if (failFirstApply) {
            failFirstApply = false;
            daemonRev = 2;
            return Promise.reject(
              Object.assign(new Error("preview_digest ne correspond plus à la révision 2"), {
                code: "ContractViolation",
                reason_code: "APPLIED_DRAFT_CONFLICT",
              }),
            );
          }
          return okReceipt(
            command_id,
            aggregate_id,
            daemonRev,
            "guided-application:00000000-0000-4000-8000-000000000888",
          );
        },
      },
    });

    render(<OverviewSpace transport={transport} onNavigateSpace={() => {}} />);
    await user.click(screen.getByRole("button", { name: /Préparer une automatisation/i }));
    await screen.findByText(/^Rapprocher deux fichiers CSV$/);

    await user.click(screen.getByRole("button", { name: /Enregistrer et continuer/i }));
    await user.click(screen.getByRole("button", { name: /Étape 3/i }));
    await user.click(screen.getByRole("button", { name: /^Valider$/i }));
    await screen.findByRole("heading", { name: "Aperçu avant application" });
    await user.click(screen.getByRole("button", { name: /^Prévisualiser$/i }));

    const applyBtn = await screen.findByRole("button", { name: /Appliquer la préparation/i });
    await waitFor(() => {
      expect(applyBtn).toBeEnabled();
    });

    // 1er Apply échoue sur aperçu obsolète
    await user.click(applyBtn);
    const recoveryAlert = await screen.findByTestId("guided-setup-recovery-alert");
    expect(recoveryAlert).toHaveTextContent(/APPLIED_DRAFT_CONFLICT/i);
    expect(applyBtn).toBeDisabled();

    // Récupération en un clic : sync rev 2 + revalidation V2 + aperçu DIGEST_V2
    await user.click(
      within(recoveryAlert).getByRole("button", { name: /Revalider et prévisualiser/i }),
    );
    await waitFor(() => {
      expect(screen.getByTestId("guided-draft-status-strip")).toHaveTextContent(DIGEST_V2);
    });
    expect(screen.queryByTestId("guided-setup-recovery-alert")).not.toBeInTheDocument();
    expect(applyBtn).toBeEnabled();

    // 2e Apply réussit avec la nouvelle validation et le nouvel aperçu
    await user.click(applyBtn);
    await waitFor(() => {
      expect(transport.commands("ApplyGuidedSetup")).toHaveLength(2);
    });
    expect(transport.commands("ApplyGuidedSetup")[1]?.request).toMatchObject({
      aggregate_id: draftId,
      expected_revision: 2,
      payload: {
        draft_id: draftId,
        draft_revision: 2,
        validation_id: VALIDATION_ID_V2,
        preview_digest: DIGEST_V2,
      },
    });
  });

  it("ne transitionne pas vers applied et n'appelle pas onApplied si ApplyGuidedSetup retourne blocked ou rejected", async () => {
    const user = userEvent.setup();
    let nextReceiptState: CommandReceipt["state"] = "blocked";
    let draftId = "";
    const onApplied = vi.fn();

    const transport = new FixtureTransport({
      queries: {
        ListGuidedTemplates: () => Promise.resolve(okQuery(TEMPLATES)),
        SearchAutomations: () => Promise.resolve(okQuery([])),
        GetGuidedSetupDraft: () =>
          Promise.resolve(
            okQuery({
              draft_id: draftId,
              revision: 1,
              state: "draft",
              content_hash: CONTENT_HASH_V1,
            }),
          ),
        GetGuidedSetupValidation: () =>
          Promise.resolve(
            okQuery({
              validation_id: VALIDATION_ID_V1,
              draft_id: draftId,
              draft_revision: 1,
              content_hash: CONTENT_HASH_V1,
              preview_digest: DIGEST_V1,
              status: "valid",
              diagnostics: [],
              missing_prerequisites: [],
            }),
          ),
        GetSetupPreview: () =>
          Promise.resolve(
            okQuery({
              draft_id: draftId,
              template_id: "template.reconcile-csv",
              draft_revision: 1,
              preview_digest: DIGEST_V1,
            }),
          ),
      },
      commands: {
        CreateGuidedSetupDraft: ({ command_id, aggregate_id }) => {
          draftId = aggregate_id;
          return okReceipt(command_id, aggregate_id, 1);
        },
        ValidateGuidedSetup: ({ command_id, aggregate_id }) =>
          okReceipt(command_id, aggregate_id, 1, `guided-validation:${VALIDATION_ID_V1}`),
        ApplyGuidedSetup: ({ command_id, aggregate_id }) => ({
          ...okReceipt(command_id, aggregate_id, 1, null),
          state: nextReceiptState,
        }),
      },
    });

    render(<AutomationsSpace transport={transport} projectId={PROJECT_ID} onApplied={onApplied} />);
    await screen.findByText(/^Rapprocher deux fichiers CSV$/);

    await user.click(screen.getByRole("button", { name: /Enregistrer et continuer/i }));
    await user.click(screen.getByRole("button", { name: /Étape 3/i }));
    await user.click(screen.getByRole("button", { name: /^Valider$/i }));
    await screen.findByRole("heading", { name: "Aperçu avant application" });
    await user.click(screen.getByRole("button", { name: /^Prévisualiser$/i }));

    const applyBtn = await screen.findByRole("button", { name: /Appliquer la préparation/i });
    await waitFor(() => {
      expect(applyBtn).toBeEnabled();
    });

    // Reçu "blocked"
    await user.click(applyBtn);
    const blockedAlert = await screen.findByTestId("guided-receipt-rejected-alert");
    expect(blockedAlert).toHaveTextContent(/blocked/i);
    expect(screen.queryByTestId("guided-applied-banner")).not.toBeInTheDocument();
    expect(screen.getByTestId("guided-draft-status-strip")).toHaveTextContent(/rev 1 \(draft\)/i);
    expect(onApplied).not.toHaveBeenCalled();

    // Reçu "rejected"
    nextReceiptState = "rejected";
    await user.click(applyBtn);
    await waitFor(() => {
      expect(screen.getByTestId("guided-receipt-rejected-alert")).toHaveTextContent(/rejected/i);
    });
    expect(screen.queryByTestId("guided-applied-banner")).not.toBeInTheDocument();
    expect(screen.getByTestId("guided-draft-status-strip")).toHaveTextContent(/rev 1 \(draft\)/i);
    expect(onApplied).not.toHaveBeenCalled();
  });

  it("échoue fermé sur GetGuidedSetupValidation (invalid, needs_prerequisites, statut inconnu, erreur IPC) et n'invalide pas sur OutcomeUnknown", async () => {
    const user = userEvent.setup();
    let draftId = "";
    let validationBehavior: { kind: "ok"; status: string; missing?: string[] } | { kind: "error" } =
      {
        kind: "ok",
        status: "needs_prerequisites",
        missing: ["provider_profile"],
      };

    const transport = new FixtureTransport({
      queries: {
        ListGuidedTemplates: () => Promise.resolve(okQuery(TEMPLATES)),
        SearchAutomations: () => Promise.resolve(okQuery([])),
        GetGuidedSetupDraft: () =>
          Promise.resolve(
            okQuery({
              draft_id: draftId,
              revision: 1,
              state: "draft",
              content_hash: CONTENT_HASH_V1,
            }),
          ),
        GetGuidedSetupValidation: () => {
          if (validationBehavior.kind === "error") {
            return Promise.reject(new Error("GetGuidedSetupValidation indisponible"));
          }
          return Promise.resolve(
            okQuery({
              validation_id: VALIDATION_ID_V1,
              draft_id: draftId,
              draft_revision: 1,
              content_hash: CONTENT_HASH_V1,
              preview_digest: DIGEST_V1,
              status: validationBehavior.status,
              diagnostics: [],
              missing_prerequisites: validationBehavior.missing ?? [],
            }),
          );
        },
        GetSetupPreview: () =>
          Promise.resolve(
            okQuery({
              draft_id: draftId,
              template_id: "template.reconcile-csv",
              draft_revision: 1,
              preview_digest: DIGEST_V1,
            }),
          ),
      },
      commands: {
        CreateGuidedSetupDraft: ({ command_id, aggregate_id }) => {
          draftId = aggregate_id;
          return okReceipt(command_id, aggregate_id, 1);
        },
        ValidateGuidedSetup: ({ command_id, aggregate_id }) =>
          okReceipt(command_id, aggregate_id, 1, `guided-validation:${VALIDATION_ID_V1}`),
        ApplyGuidedSetup: () =>
          Promise.reject(
            Object.assign(new Error("Timeout réseau pendant ApplyGuidedSetup"), {
              code: "OutcomeUnknown",
              retry_class: "after_reconciliation",
            }),
          ),
      },
    });

    render(<AutomationsSpace transport={transport} projectId={PROJECT_ID} />);
    await screen.findByText(/^Rapprocher deux fichiers CSV$/);

    await user.click(screen.getByRole("button", { name: /Enregistrer et continuer/i }));
    await user.click(screen.getByRole("button", { name: /Étape 4/i }));
    await user.click(screen.getByRole("button", { name: /^Prévisualiser$/i }));
    await user.click(screen.getByRole("button", { name: /Étape 3/i }));

    const validateBtn = screen.getByRole("button", { name: /^Valider$/i });

    // 1. status = "needs_prerequisites" -> Apply bloqué
    await user.click(validateBtn);
    const diagBox = await screen.findByTestId("guided-validation-diagnostics");
    expect(diagBox).toHaveTextContent(/needs_prerequisites/i);
    expect(diagBox).toHaveTextContent(/provider_profile/);

    // 2. status inconnu -> fail-closed (VALIDATION_STATUS_UNKNOWN), Apply bloqué
    validationBehavior = { kind: "ok", status: "unexpected_status" };
    await user.click(validateBtn);
    await waitFor(() => {
      expect(screen.getByTestId("guided-validation-diagnostics")).toHaveTextContent(
        /VALIDATION_STATUS_UNKNOWN/,
      );
    });

    // 3. GetGuidedSetupValidation en erreur IPC -> erreur role="alert", Apply bloqué
    validationBehavior = { kind: "error" };
    await user.click(validateBtn);
    const valError = await screen.findByTestId("guided-validation-error");
    expect(valError).toHaveTextContent(/GetGuidedSetupValidation indisponible/i);
    expect(screen.getByTestId("guided-draft-status-strip")).toHaveTextContent(
      /Validation en échec/i,
    );

    // 4. Validation valide puis Apply échoue en OutcomeUnknown -> pas d'alerte staleRecoveryError
    validationBehavior = { kind: "ok", status: "valid" };
    await user.click(validateBtn);
    await screen.findByRole("heading", { name: "Aperçu avant application" });
    await user.click(screen.getByRole("button", { name: /^Prévisualiser$/i }));
    const applyBtn = await screen.findByRole("button", { name: /Appliquer la préparation/i });
    await waitFor(() => {
      expect(applyBtn).toBeEnabled();
    });
    await user.click(applyBtn);
    await waitFor(() => {
      expect(screen.getByTestId("automations-command-feedback")).toHaveTextContent(
        /OutcomeUnknown/i,
      );
    });
    expect(screen.queryByTestId("guided-setup-recovery-alert")).not.toBeInTheDocument();
    expect(screen.getByTestId("guided-draft-status-strip")).toHaveTextContent(VALIDATION_ID_V1);
    expect(screen.getByTestId("guided-draft-status-strip")).toHaveTextContent(DIGEST_V1);
  });
});
