// SPDX-License-Identifier: Apache-2.0

import { render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { describe, expect, it } from "vitest";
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

describe("Qualification concurrence Q20", () => {
  it("qualification concurrent Q20: la révision relue doit correspondre aux champs affichés", async () => {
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
              goal: daemonRev >= 2 ? "Objectif modifié par un autre client" : "Objectif initial",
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

    await user.click(screen.getByRole("button", { name: /Étape 1/i }));
    expect(screen.getByLabelText(/Objectif du setup guidé/i)).toHaveValue(
      "Objectif modifié par un autre client",
    );
  });
  it("qualification concurrent Q20: bloquer la saisie pendant la relecture différée", async () => {
    const user = userEvent.setup();
    let daemonRev = 0;
    let draftId = "";
    let failFirstApply = true;
    let releaseDraft: (() => void) | undefined;
    let delayNextRead = false;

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
        GetGuidedSetupDraft: () => {
          const result = okQuery({
            draft_id: draftId,
            revision: daemonRev,
            state: "draft",
            goal: daemonRev >= 2 ? "Objectif distant" : "Objectif initial",
            content_hash: daemonRev >= 2 ? CONTENT_HASH_V2 : CONTENT_HASH_V1,
          });
          if (delayNextRead) {
            delayNextRead = false;
            return new Promise<QueryResponse>((resolve) => {
              releaseDraft = () => {
                resolve(result);
              };
            });
          }
          return Promise.resolve(result);
        },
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

    await user.click(screen.getByRole("button", { name: /Étape 1/i }));
    const goal = screen.getByLabelText(/Objectif du setup guidé/i);
    const original = (goal as HTMLInputElement).value;
    delayNextRead = true;
    await user.click(
      within(recoveryAlert).getByRole("button", { name: /Revalider et prévisualiser/i }),
    );
    await waitFor(() => {
      expect(releaseDraft).toBeDefined();
    });
    expect(goal).toBeDisabled();
    await user.type(goal, "Saisie pendant la relecture");
    expect(goal).toHaveValue(original);
    releaseDraft?.();
    await waitFor(() => {
      expect(goal).toHaveValue("Objectif distant");
    });
  });

  it("qualification concurrent Q20: ne pas écraser une édition locale après conflit", async () => {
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
              goal: daemonRev >= 2 ? "Objectif modifié par un autre client" : "Objectif initial",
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
        SaveGuidedSetupDraft: () => {
          daemonRev = 2;
          return Promise.reject(
            Object.assign(new Error("conflit de révision"), { code: "RevisionConflict" }),
          );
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
    await user.click(screen.getByRole("button", { name: /Étape 1/i }));
    const goal = screen.getByLabelText(/Objectif du setup guidé/i);
    await user.clear(goal);
    await user.type(goal, "Modification locale à conserver");
    await user.click(screen.getByRole("button", { name: /Enregistrer et continuer/i }));
    const alert = await screen.findByTestId("guided-setup-recovery-alert");
    expect(transport.commands("SaveGuidedSetupDraft")).toHaveLength(1);
    await user.click(within(alert).getByRole("button", { name: /Revalider et prévisualiser/i }));
    expect(
      await screen.findByText(/Vos modifications locales sont conservées/i),
    ).toBeInTheDocument();
    expect(goal).toHaveValue("Modification locale à conserver");
    await user.click(within(alert).getByRole("button", { name: /Revalider et prévisualiser/i }));
    expect(transport.commands("SaveGuidedSetupDraft")).toHaveLength(1);
    expect(transport.commands("ValidateGuidedSetup")).toHaveLength(0);
    expect(goal).toHaveValue("Modification locale à conserver");
  });

  it("qualification concurrent Q20: SaveGuidedSetupDraft OK puis échec de runValidateStep ne crée aucun faux conflit au clic suivant", async () => {
    const user = userEvent.setup();
    let daemonRev = 0;
    let draftId = "";
    let failFirstSave = true;
    let failFirstValidate = true;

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
              goal: daemonRev >= 2 ? "Objectif sauvé au recovery" : "Objectif initial",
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
        SaveGuidedSetupDraft: ({ command_id, aggregate_id }) => {
          if (failFirstSave) {
            failFirstSave = false;
            return Promise.reject(
              Object.assign(new Error("Validation requise avant sauvegarde concurrente"), {
                code: "ContractViolation",
                reason_code: "VALIDATION_MISSING",
              }),
            );
          }
          daemonRev = 2;
          return okReceipt(command_id, aggregate_id, 2);
        },
        ValidateGuidedSetup: ({ command_id, aggregate_id }) => {
          if (failFirstValidate) {
            failFirstValidate = false;
            return Promise.reject(
              Object.assign(new Error("Validation transitoirement indisponible"), {
                code: "ContractViolation",
                reason_code: "VALIDATION_MISSING",
              }),
            );
          }
          return okReceipt(
            command_id,
            aggregate_id,
            daemonRev,
            `guided-validation:${daemonRev >= 2 ? VALIDATION_ID_V2 : VALIDATION_ID_V1}`,
          );
        },
      },
    });

    render(<OverviewSpace transport={transport} onNavigateSpace={() => {}} />);
    await user.click(screen.getByRole("button", { name: /Préparer une automatisation/i }));
    await screen.findByText(/^Rapprocher deux fichiers CSV$/);
    await user.click(screen.getByRole("button", { name: /Enregistrer et continuer/i }));
    await user.click(screen.getByRole("button", { name: /Étape 1/i }));
    const goal = screen.getByLabelText(/Objectif du setup guidé/i);
    await user.clear(goal);
    await user.type(goal, "Objectif sauvé au recovery");
    await user.click(screen.getByRole("button", { name: /Enregistrer et continuer/i }));

    // 1er SaveGuidedSetupDraft rejette en gardant daemonRev = 1 -> alerte de reprise
    const alert = await screen.findByTestId("guided-setup-recovery-alert");
    expect(transport.commands("SaveGuidedSetupDraft")).toHaveLength(1);

    // 1er clic sur Revalider et prévisualiser : SaveGuidedSetupDraft réussit (rev 2), puis ValidateGuidedSetup échoue
    await user.click(within(alert).getByRole("button", { name: /Revalider et prévisualiser/i }));
    await waitFor(() => {
      expect(transport.commands("SaveGuidedSetupDraft")).toHaveLength(2);
      expect(transport.commands("ValidateGuidedSetup")).toHaveLength(1);
    });
    expect(transport.commands("ValidateGuidedSetup")[0]?.request.expected_revision).toBe(2);
    const secondAlert = await screen.findByTestId("guided-setup-recovery-alert");
    expect(secondAlert).toHaveTextContent(/Validation transitoirement indisponible/i);
    expect(screen.getByTestId("guided-draft-status-strip")).toHaveTextContent(/rev 2 \(draft\)/i);
    expect(screen.getByTestId("guided-draft-status-strip")).not.toHaveTextContent(
      /Modifications non enregistrées/i,
    );

    // 2e clic sur Revalider et prévisualiser : PAS de faux RevisionConflict, PAS de second Save, Validate réussit sur rev 2
    await user.click(
      within(secondAlert).getByRole("button", { name: /Revalider et prévisualiser/i }),
    );
    await waitFor(() => {
      expect(screen.getByTestId("guided-draft-status-strip")).toHaveTextContent(DIGEST_V2);
    });
    expect(transport.commands("SaveGuidedSetupDraft")).toHaveLength(2);
    expect(transport.commands("ValidateGuidedSetup")).toHaveLength(2);
    expect(transport.commands("ValidateGuidedSetup")[1]?.request.expected_revision).toBe(2);
    expect(screen.queryByTestId("guided-setup-recovery-alert")).not.toBeInTheDocument();
  });

  it("qualification concurrent Q20: bloque l’édition pendant la sauvegarde et la validation après refus lorsque le JSON est invalide", async () => {
    const user = userEvent.setup();
    let daemonRev = 0;
    let draftId = "";
    let rejectSlowSave: ((err: Error) => void) | undefined;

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
              content_hash: CONTENT_HASH_V1,
            }),
          ),
      },
      commands: {
        CreateGuidedSetupDraft: ({ command_id, aggregate_id }) => {
          draftId = aggregate_id;
          daemonRev = 1;
          return okReceipt(command_id, aggregate_id, 1);
        },
        SaveGuidedSetupDraft: () =>
          new Promise<CommandReceipt>((_, reject) => {
            rejectSlowSave = reject;
          }),
      },
    });

    render(<OverviewSpace transport={transport} onNavigateSpace={() => {}} />);
    await user.click(screen.getByRole("button", { name: /Préparer une automatisation/i }));
    await screen.findByText(/^Rapprocher deux fichiers CSV$/);
    await user.click(screen.getByRole("button", { name: /Enregistrer et continuer/i }));
    await user.click(screen.getByRole("button", { name: /Étape 1/i }));
    const goal = screen.getByLabelText(/Objectif du setup guidé/i);
    await user.clear(goal);
    await user.type(goal, "Édition à sauvegarder");
    await user.click(screen.getByRole("button", { name: /Enregistrer et continuer/i }));

    await waitFor(() => {
      expect(rejectSlowSave).toBeDefined();
    });
    // L’édition avancée est verrouillée pendant la sauvegarde.
    await user.click(
      within(screen.getByTestId("guided-technical-details")).getByText(/Détails techniques/i),
    );
    const paramsField = screen.getByLabelText(/Paramètres structurés/i);
    expect(paramsField).toBeDisabled();

    // La sauvegarde échoue, puis l’utilisateur corrige le formulaire avant de reprendre.
    rejectSlowSave?.(
      Object.assign(new Error("Validation manquante"), {
        code: "ContractViolation",
        reason_code: "VALIDATION_MISSING",
      }),
    );
    const alert = await screen.findByTestId("guided-setup-recovery-alert");
    expect(
      within(alert).getByRole("button", { name: /Revalider et prévisualiser/i }),
    ).toBeEnabled();
    expect(paramsField).toBeEnabled();
    await user.clear(paramsField);
    await user.type(paramsField, "invalid-json");
    expect(screen.getByText(/JSON des paramètres invalide/i)).toBeVisible();
    expect(screen.queryByTestId("guided-setup-recovery-alert")).not.toBeInTheDocument();
    await user.click(screen.getByRole("button", { name: /Étape 3/i }));
    const validate = screen.getByRole("button", { name: "Valider" });
    expect(validate).toBeDisabled();
    await user.click(validate);
    expect(transport.commands("SaveGuidedSetupDraft")).toHaveLength(1);
    expect(transport.commands("ValidateGuidedSetup")).toHaveLength(0);
  });
});
