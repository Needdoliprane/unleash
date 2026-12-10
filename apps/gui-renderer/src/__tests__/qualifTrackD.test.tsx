// SPDX-License-Identifier: Apache-2.0

import { act, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, describe, expect, it, vi } from "vitest";
import { App } from "../App";
import { TerminalPanel } from "../components/TerminalPanel";
import { M0_TERMINAL_INITIAL } from "../data/m0Fixtures";
import type {
  CommandReceipt,
  GuiCommandInput,
  NativeSecretImportOutcome,
  NativeSecretImportSpec,
  QueryResponse,
} from "../ipc/types";
import { readShortcutModePreference, readUiScalePreference } from "../ipc/uiPreferences";
import { AutomationsSpace } from "../spaces/AutomationsSpace";
import { OverviewSpace } from "../spaces/OverviewSpace";
import { SettingsSpace } from "../spaces/SettingsSpace";
import { TerminalsSpace } from "../spaces/TerminalsSpace";
import { WorkflowsSpace } from "../spaces/WorkflowsSpace";
import { FixtureTransport } from "../test/fixtureTransport";

const PROJECT_ID = "00000000-0000-4000-8000-000000000101";
const GOAL_ID = "00000000-0000-4000-8000-000000000102";
const DRAFT_ID = "00000000-0000-4000-8000-000000000201";
const WF_DRAFT_ID = "00000000-0000-4000-8000-000000000202";
const VAL_REPORT_ID = "00000000-0000-4000-8000-000000000203";
const SIM_ID = "00000000-0000-4000-8000-000000000204";
const RUN_ID = "00000000-0000-4000-8000-000000000205";
const BACKUP_ID = "00000000-0000-4000-8000-000000000301";
const RESTORE_ID = "00000000-0000-4000-8000-000000000302";
const ACTION_ID = "00000000-0000-4000-8000-000000000401";
const STREAM_ID = "00000000-0000-4000-8000-000000000001";
const AUTH_GEN = "00000000-0000-4000-8000-000000000901";
const DIGEST_A = `sha256:${"a".repeat(64)}`;
const DIGEST_B = `sha256:${"b".repeat(64)}`;

function okQuery(result: unknown): QueryResponse {
  return {
    request_id: "00000000-0000-4000-8000-000000000099",
    watermark: { stream_id: STREAM_ID, sequence: 10 },
    result,
  };
}

function okReceipt(
  commandId: string,
  aggregateId: string,
  revision = 1,
  state: CommandReceipt["state"] = "completed",
  resultRef: string | null = "ok:fixture",
): CommandReceipt {
  return {
    receipt_id: "00000000-0000-4000-8000-000000000701",
    command_id: commandId,
    accepted_at: "2026-12-03T12:00:00Z",
    aggregate_id: aggregateId,
    new_revision: revision,
    operation_id: null,
    state,
    event_cursor: { stream_id: STREAM_ID, sequence: 11 },
    result_ref: resultRef,
  };
}

describe("Qualification Piste D — GUI Renderer, Tauri Native & WCAG AA", () => {
  afterEach(() => {
    window.localStorage.clear();
    document.documentElement.removeAttribute("data-ui-scale");
  });

  it("GUI-001 / A04-016 : fusionne l'état concurrent après RevisionConflict sans écraser la description distante", async () => {
    const user = userEvent.setup();
    let remoteProject = {
      project_id: PROJECT_ID,
      name: "Atlas",
      description: "Description initiale",
      weight: 2,
      primary_root_path: "/repo/atlas",
      sources: [],
      repositories: [],
      revision: 1,
    };
    let attemptCount = 0;

    const transport = new FixtureTransport({
      queries: {
        GetDaemonStatus: () => Promise.resolve(okQuery({ mode: "ready" })),
        ListProjects: () => Promise.resolve(okQuery([remoteProject])),
        GetOverview: () =>
          Promise.resolve(
            okQuery({
              projects_count: 1,
              active_goals_count: 1,
              active_missions_count: 0,
              active_runs_count: 0,
              alerts: [],
            }),
          ),
        ListGoals: () =>
          Promise.resolve(
            okQuery([
              {
                goal_id: GOAL_ID,
                project_id: PROJECT_ID,
                title: "Goal initial",
                mandate: "Mandat initial",
                completion_policy: "human",
                revision: 1,
              },
            ]),
          ),
        ListMissions: () => Promise.resolve(okQuery([])),
        ListAlerts: () => Promise.resolve(okQuery([])),
        ListDecisions: () => Promise.resolve(okQuery([])),
        InspectRecovery: () => Promise.resolve(okQuery({ items: [], blocked_runs: [] })),
      },
      commands: {
        ReviseProject: (req: GuiCommandInput) => {
          attemptCount += 1;
          if (attemptCount === 1) {
            remoteProject = {
              ...remoteProject,
              description: "Description enregistrée par un autre client",
              revision: 2,
            };
            return Promise.reject(
              Object.assign(new Error("RevisionConflict"), { code: "RevisionConflict" }),
            );
          }
          return Promise.resolve(okReceipt(req.command_id, PROJECT_ID, 3));
        },
      },
    });

    render(<App transport={transport} agentCount={2} eventTotalCount={5} diffLineCount={5} />);

    // Aller sur OverviewSpace inline revise
    const modifyBtn = await screen.findByRole("button", { name: /Modifier le nom ou le mandat/i });
    await user.click(modifyBtn);

    const nameInput = screen.getByLabelText(/Nom mis à jour du projet/i);
    await user.clear(nameInput);
    await user.type(nameInput, "Atlas renommé localement");

    await user.click(screen.getByRole("button", { name: /^Enregistrer projet$/i }));

    // Rechargement automatique après conflit : la description concurrente est fusionnée, le nom local est préservé
    await waitFor(() => {
      expect(screen.getByLabelText(/Description du projet/i)).toHaveValue(
        "Description enregistrée par un autre client",
      );
    });
    expect(screen.getByLabelText(/Nom mis à jour du projet/i)).toHaveValue(
      "Atlas renommé localement",
    );

    await user.click(screen.getByRole("button", { name: /^Enregistrer projet$/i }));
    await waitFor(() => {
      expect(transport.commands("ReviseProject")).toHaveLength(2);
    });
    expect(transport.commands("ReviseProject")[1]?.request).toMatchObject({
      expected_revision: 2,
      payload: {
        name: "Atlas renommé localement",
        description: "Description enregistrée par un autre client",
      },
    });
  });

  it("GUI-002 : persiste explicitement l'effacement des champs optionnels du brouillon Q-20 et réhydrate les clés omises", async () => {
    const user = userEvent.setup();
    let clearedOnServer = false;
    const transport = new FixtureTransport({
      queries: {
        ListGuidedTemplates: okQuery([
          {
            id: "template.reconcile-csv",
            version: 1,
            label: "Rapprochement CSV",
            model_policy: "forbidden",
            required_connectors: [],
          },
        ]),
        SearchAutomations: okQuery([]),
        ListProviderProfiles: okQuery({
          profiles: [
            {
              profile_id: "00000000-0000-4000-8000-000000000209",
              profile_version_ref: "prof-ancien",
              provider_kind: "ollama",
              model: "Modèle du rapprochement",
              profile_version: 1,
              data_locality: "local_only",
              qualification: "qualified",
            },
          ],
          next_after_profile_id: null,
        }),
        GetGuidedSetupDraft: () =>
          Promise.resolve(
            okQuery(
              clearedOnServer
                ? {
                    draft_id: DRAFT_ID,
                    template_version_id: "template.reconcile-csv@1",
                    name: "Brouillon rempli",
                    goal: "Objectif",
                    completion_criteria: ["Critère 1", "Critère 2"],
                    sources: ["src/a.csv"],
                    parameters: {},
                    model_policy: "allowed_bounded",
                    policy_refs: [],
                    revision: 2,
                    state: "draft",
                    content_hash: DIGEST_B,
                  }
                : {
                    draft_id: DRAFT_ID,
                    template_version_id: "template.reconcile-csv@1",
                    name: "Brouillon rempli",
                    goal: "Objectif",
                    completion_criteria: ["Critère 1", "Critère 2"],
                    sources: ["src/a.csv"],
                    parameters: { env: "prod" },
                    model_policy: "allowed_bounded",
                    provider_profile_ref: "prof-ancien",
                    budget_micros: 500_000,
                    policy_refs: ["policy-1"],
                    revision: 1,
                    state: "draft",
                    content_hash: DIGEST_A,
                  },
            ),
          ),
        GetGuidedSetupValidation: okQuery({
          validation_id: VAL_REPORT_ID,
          status: "valid",
          diagnostics: [],
        }),
      },
      commands: {
        SaveGuidedSetupDraft: (req) => {
          clearedOnServer = true;
          return okReceipt(req.command_id, DRAFT_ID, 2);
        },
      },
    });

    const firstRender = render(
      <AutomationsSpace
        transport={transport}
        projectId={PROJECT_ID}
        resumeDraft={{ draftId: DRAFT_ID, name: "Brouillon rempli", revision: 1, nonce: 1 }}
      />,
    );

    await user.click(screen.getByText("Détails techniques", { exact: true }));
    const budgetInput = await screen.findByRole("textbox", { name: /Budget maximal/i });
    await waitFor(() => {
      expect(budgetInput).toHaveValue("500000");
    });

    await user.clear(budgetInput);
    const paramsInput = screen.getByLabelText(/Paramètres structurés/i);
    await user.clear(paramsInput);
    const policyRefsInput = screen.getByLabelText(/Références de politique/i);
    await user.clear(policyRefsInput);
    await user.click(screen.getByRole("button", { name: /Étape 2/i }));
    expect(await screen.findByLabelText(/Critères de fin/i)).toHaveValue("Critère 1\nCritère 2");
    await user.click(screen.getByRole("button", { name: /Étape 3/i }));
    const profileInput = await screen.findByRole("combobox", { name: "Profil fournisseur" });
    await waitFor(() => {
      expect(profileInput).toHaveValue("Modèle du rapprochement");
    });
    await user.click(screen.getByRole("button", { name: "Effacer Profil fournisseur" }));
    expect(profileInput).toHaveValue("");

    await user.click(screen.getByRole("button", { name: /^Sauvegarder le brouillon$/i }));
    await waitFor(() => {
      expect(transport.commands("SaveGuidedSetupDraft")).toHaveLength(1);
    });

    const sentCmd = transport.commands("SaveGuidedSetupDraft")[0]?.request;
    expect(sentCmd).toMatchObject({
      aggregate_id: DRAFT_ID,
      payload: {
        budget_micros: null,
        provider_profile_ref: null,
        parameters: {},
        policy_refs: [],
      },
    });
    firstRender.unmount();

    // Ré-hydratation après rechargement : GuidedSetupDraftProjection omet les Option::None
    // (provider_profile_ref / budget_micros absents du JSON) -> ne doit pas retomber sur cached !
    render(
      <AutomationsSpace
        transport={transport}
        projectId={PROJECT_ID}
        resumeDraft={{ draftId: DRAFT_ID, name: "Brouillon rempli", revision: 2, nonce: 2 }}
      />,
    );

    await user.click(screen.getByText("Détails techniques", { exact: true }));
    const reloadedBudget = await screen.findByRole("textbox", { name: /Budget maximal/i });
    await waitFor(() => {
      expect(screen.getByTestId("guided-draft-status-strip")).toHaveTextContent(/rev 2/i);
    });
    expect(reloadedBudget).toHaveValue("");
    expect(screen.getByLabelText(/Paramètres structurés/i)).toHaveValue("{}");
    expect(screen.getByLabelText(/Références de politique/i)).toHaveValue("");
    await user.click(screen.getByRole("button", { name: /Étape 3/i }));
    expect(await screen.findByRole("combobox", { name: "Profil fournisseur" })).toHaveValue("");
  });

  it("NATIVE-GUI-001 / A04-005 : refuse tout faux completed sans canal natif OS, lie le même identifiant et nettoie namespace/purpose", async () => {
    const user = userEvent.setup();
    let importResult: NativeSecretImportOutcome = {
      import_session_id: "00000000-0000-4000-8000-000000000801",
      secret_ref_id: "sec-test",
      state: "no_interactive_channel",
      byte_length_accepted: 0,
    };

    const transport = new FixtureTransport({
      queries: {
        ListProjects: okQuery([]),
        ListProviderProfiles: okQuery({ profiles: [], next_after_profile_id: null }),
        ReadSettings: okQuery({ scope_kind: "user", scope_id: "default", revision: 1 }),
        GetSecretReferenceStatus: okQuery({ items: [] }),
        ListConnectorAccounts: okQuery([]),
        ReadGuardHealth: okQuery({ status: "ok" }),
        ReadPolicySummary: okQuery({
          authority_generation: AUTH_GEN,
          guard_mode: "broker_only",
          transport: "none",
          revision: 1,
        }),
        InspectRecovery: okQuery({ items: [] }),
      },
      commands: {
        BeginSecretImport: (req) =>
          okReceipt(
            req.command_id,
            req.aggregate_id,
            1,
            "completed",
            `secret_import_session:${req.aggregate_id}`,
          ),
        SetSecretReference: (req) => okReceipt(req.command_id, req.aggregate_id, 1),
      },
    });
    const completeMock = vi.fn((spec: NativeSecretImportSpec) =>
      Promise.resolve({
        ...importResult,
        import_session_id: spec.import_session_id,
        secret_ref_id: spec.secret_ref_id,
      }),
    );
    const transportWithNative = Object.assign(transport, {
      completeNativeSecretImport: completeMock,
    });

    render(<SettingsSpace transport={transportWithNative} initialSubView="secrets" />);

    await user.click(screen.getByText("Paramètres avancés de l’import", { selector: "summary" }));
    const nsInput = screen.getByRole("textbox", { name: "Espace de noms" });
    const purposeInput = screen.getByRole("textbox", { name: "Usage" });
    await user.clear(nsInput);
    await user.type(nsInput, "  providers.openai  ");
    await user.clear(purposeInput);
    await user.type(purposeInput, "   ");

    const beginBtn = screen.getByRole("button", { name: "Importer un secret" });
    await user.click(beginBtn);

    const statusBox = await screen.findByTestId("native-secret-status");
    expect(statusBox).toHaveTextContent(/aucun canal interactif système disponible/i);
    expect(transport.commands("SetSecretReference")).toHaveLength(0);

    const firstBegin = transport.commands("BeginSecretImport")[0]?.request;
    const firstSpec = completeMock.mock.calls[0]?.[0];
    expect(firstBegin?.payload).toMatchObject({
      namespace: "providers.openai",
      purpose: "api_key",
      target_kind: "native_os_prompt",
    });
    expect(firstSpec?.import_session_id).toBe(firstBegin?.aggregate_id);
    expect(firstSpec?.secret_ref_id).toBe(firstBegin?.aggregate_id);
    expect(firstSpec?.purpose).toBe("api_key");

    // Avec capture OS réelle -> SetSecretReference reçoit uniquement la référence os-secret:
    importResult = {
      import_session_id: "00000000-0000-4000-8000-000000000802",
      secret_ref_id: "00000000-0000-4000-8000-000000000802",
      state: "completed",
      byte_length_accepted: 18,
    };
    await user.click(beginBtn);

    await waitFor(() => {
      expect(transport.commands("SetSecretReference")).toHaveLength(1);
    });
    const secondBegin = transport.commands("BeginSecretImport")[1]?.request;
    const secondSpec = completeMock.mock.calls[1]?.[0];
    expect(secondSpec?.secret_ref_id).toBe(secondBegin?.aggregate_id);
    expect(transport.commands("SetSecretReference")[0]?.request.payload).toMatchObject({
      secret_ref_id: secondBegin?.aggregate_id,
      opaque_secret_ref: expect.stringMatching(/^os-secret:/) as unknown,
      target_id: secondBegin?.aggregate_id,
    });
    expect(screen.getByTestId("native-secret-status")).toHaveTextContent(
      "Référence enregistrée dans le coffre.",
    );
  });

  it("NATIVE-GUI-002 / A04-001 : classe une coupure post-envoi en Issue inconnue avec réconciliation sans parler de refus", async () => {
    const user = userEvent.setup();
    const transport = new FixtureTransport({
      queries: {
        ListProjects: okQuery([]),
        GetOverview: okQuery({ projects_count: 0, alerts: [] }),
        ListGoals: okQuery([]),
        ListMissions: okQuery([]),
        ListAlerts: okQuery([]),
        ListDecisions: okQuery([]),
        InspectRecovery: okQuery({ items: [], blocked_runs: [] }),
        GetCommandReceipt: okQuery({ state: "accepted", found: true }),
      },
      commands: {
        CreateProject: (req) =>
          Promise.reject(
            Object.assign(
              new Error(
                `Issue inconnue pour la commande ${req.command_id} (Connexion interrompue)`,
              ),
              {
                code: "OutcomeUnknown",
                retry_class: "after_reconciliation",
              },
            ),
          ),
      },
    });

    render(<OverviewSpace transport={transport} onNavigateSpace={() => {}} />);

    await user.type(await screen.findByLabelText(/Nom du projet/i), "Projet Incertain");
    await user.click(screen.getByRole("button", { name: /^Créer le projet$/i }));

    const feedback = await screen.findByTestId("overview-command-feedback");
    expect(feedback).toHaveTextContent(/Issue inconnue — réconciliation requise/i);
    expect(feedback).not.toHaveTextContent(/Action refusée/i);

    await user.click(screen.getByRole("button", { name: /^Inspecter le reçu$/i }));
    await waitFor(() => {
      expect(transport.queries("GetCommandReceipt")).toHaveLength(1);
    });
  });

  it("NATIVE-GUI-003 / A04-002 : bascule immédiatement vers déconnecté sur coupure IPC et se reconnecte automatiquement", async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true });
    try {
      let daemonOnline = true;
      let triggerNextOverviewDrop = false;
      const transport = new FixtureTransport({
        queries: {
          GetDaemonStatus: () =>
            daemonOnline
              ? Promise.resolve(okQuery({ mode: "ready" }))
              : Promise.reject(
                  Object.assign(new Error("Connexion IPC interrompue pendant 'GetDaemonStatus'"), {
                    code: "InternalFailure",
                  }),
                ),
          ListProjects: () => Promise.resolve(okQuery([])),
          GetOverview: () =>
            triggerNextOverviewDrop
              ? Promise.reject(
                  Object.assign(new Error("Connexion IPC interrompue pendant 'GetOverview'"), {
                    code: "InternalFailure",
                  }),
                )
              : Promise.resolve(okQuery({ projects_count: 0, alerts: [] })),
          ListGoals: okQuery([]),
          ListMissions: okQuery([]),
          ListAgents: okQuery([]),
          ListReports: okQuery([]),
          ListProcesses: okQuery({ items: [], next_cursor: null }),
          GetActivitySnapshot: okQuery({
            watermark: { stream_id: STREAM_ID, sequence: 1 },
            active_runs: 0,
            active_terminals: 0,
            unknown_outcome_actions: 0,
            recent_events: [],
          }),
          SearchEvents: okQuery({ items: [], next_cursor: null }),
          ListAlerts: okQuery([]),
          ListDecisions: okQuery([]),
          InspectRecovery: okQuery({ items: [], blocked_runs: [] }),
        },
        stream: { cursor: { stream_id: STREAM_ID, sequence: 1 } },
      });

      render(<App transport={transport} agentCount={2} eventTotalCount={5} diffLineCount={5} />);

      const banner = within(screen.getByRole("banner"));
      expect(await banner.findByText(/Connexion locale · connecté/i)).toBeInTheDocument();

      // Coupure subite côté daemon lors du rafraîchissement d'accueil
      daemonOnline = false;
      triggerNextOverviewDrop = true;
      act(() => {
        screen.getByRole("button", { name: /Actualiser la vue/i }).click();
      });

      expect(await banner.findByText(/Connexion locale · déconnecté/i)).toBeInTheDocument();

      // Relance du daemon sans action manuelle : la temporisation rétablit la connexion
      daemonOnline = true;
      triggerNextOverviewDrop = false;
      await act(async () => {
        await vi.advanceTimersByTimeAsync(1650);
      });

      expect(await banner.findByText(/Connexion locale · connecté/i)).toBeInTheDocument();

      // Bascule sur Activité pour suivre subscribeEvents pendant les sondages de fond (> 3000 ms)
      fireEvent.click(screen.getByRole("tab", { name: /^Activité/u }));
      await screen.findByRole("heading", { name: "Terminaux" });
      await waitFor(() => {
        expect(transport.subscriptions().length).toBeGreaterThanOrEqual(1);
      });
      const subsBefore = transport.subscriptions().length;
      const probesBefore = transport.queries("GetDaemonStatus").length;
      transport.hold("GetDaemonStatus");
      await act(async () => {
        await vi.advanceTimersByTimeAsync(3500);
      });
      await waitFor(() => {
        expect(transport.queries("GetDaemonStatus").length).toBeGreaterThan(probesBefore);
      });
      // Pendant le sondage de fond en cours (state="loading" + previousData), aucune bascule vers connecting ni réouverture SSE
      expect(banner.getByText(/Connexion locale · connecté/i)).toBeInTheDocument();
      expect(banner.queryByText(/Connexion locale · connexion/i)).not.toBeInTheDocument();
      expect(transport.subscriptions()).toHaveLength(subsBefore);
      await act(async () => {
        await transport.release("GetDaemonStatus");
      });
      expect(banner.getByText(/Connexion locale · connecté/i)).toBeInTheDocument();
      expect(transport.subscriptions()).toHaveLength(subsBefore);
    } finally {
      vi.useRealTimers();
    }
  });

  it("GUI-003 / A04-009 / A04-111 : bloque la restauration d'une sauvegarde invalide, tolère InspectRecovery minimal et explique handed_over", async () => {
    const user = userEvent.setup();
    let useMinimalRecovery = true;
    const transport = new FixtureTransport({
      queries: {
        GetDaemonStatus: okQuery({ mode: "read_only_recovery" }),
        InspectRecovery: () =>
          Promise.resolve(
            okQuery(
              useMinimalRecovery
                ? {
                    daemon_mode: "read_only_recovery",
                    reason: "journal_corrompu_minimal",
                  }
                : {
                    daemon_mode: "read_only_recovery",
                    restore_requests: [
                      {
                        restore_id: RESTORE_ID,
                        command_receipt_id: "00000000-0000-4000-8000-000000000777",
                        backup_id: BACKUP_ID,
                        source_authority_generation: AUTH_GEN,
                        state: "handed_over",
                        blocked_reason: null,
                        revision: 2,
                      },
                    ],
                    restore_imports: [
                      {
                        restore_id: RESTORE_ID,
                        target_authority_generation: "00000000-0000-4000-8000-000000000902",
                        coverage: "complete",
                        state: "activated",
                        frozen_scopes: [],
                      },
                    ],
                    maintenance_manifest: {
                      command_id: "00000000-0000-4000-8000-000000000888",
                    },
                    frozen_scopes: [],
                    items: [],
                  },
            ),
          ),
        ListProjects: okQuery([]),
        ListProcesses: okQuery({ items: [], next_cursor: null }),
        GetBackupManifest: okQuery({ state: "unverified", lineage_status: "compatible" }),
      },
      commands: {
        ValidateBackup: () =>
          Promise.reject(
            Object.assign(new Error("Fichier manquant sous /Users/louis/private/secret.db"), {
              code: "ContractViolation",
            }),
          ),
      },
    });

    // Cas minimal sans restore_requests / restore_imports / frozen_scopes -> ne plante pas
    const minimalRender = render(
      <App transport={transport} agentCount={2} eventTotalCount={5} diffLineCount={5} />,
    );
    const minimalCard = await screen.findByTestId("read-only-recovery-card");
    expect(minimalCard).toBeVisible();
    await waitFor(() => {
      expect(minimalCard).toHaveTextContent(/mode=read_only_recovery/i);
      expect(minimalCard).toHaveTextContent(/reason=journal_corrompu_minimal/i);
    });
    minimalRender.unmount();

    useMinimalRecovery = false;
    const { unmount } = render(
      <App transport={transport} agentCount={2} eventTotalCount={5} diffLineCount={5} />,
    );
    const recoveryCard = await screen.findByTestId("read-only-recovery-card");
    await waitFor(() => {
      expect(recoveryCard).toHaveTextContent(/handed_over/i);
      expect(recoveryCard).toHaveTextContent(
        /data\/restored\/00000000-0000-4000-8000-000000000888\//i,
      );
      expect(recoveryCard).toHaveTextContent(/arrêtez ce daemon et redémarrez-le/i);
    });
    expect(recoveryCard).toBeVisible();
    await user.click(
      within(recoveryCard).getByRole("button", { name: "Ouvrir Activité et sauvegardes" }),
    );
    expect(screen.getByRole("tab", { name: /^Activité/u })).toHaveAttribute(
      "aria-selected",
      "true",
    );
    expect(recoveryCard).toBeVisible();
    expect(screen.queryByText(/dès le passage du daemon à l'état/i)).not.toBeInTheDocument();
    unmount();

    // Sauvegarde invalide : badge Invalide, bouton Restaurer désactivé, chemin interne masqué (`A04-111`)
    const onMutation = vi.fn();
    render(<TerminalsSpace transport={transport} onMutation={onMutation} />);
    await user.click(screen.getByText("Sauvegardes et restauration", { selector: "summary" }));
    await user.click(
      await screen.findByText("Choisir une sauvegarde par identifiant", { selector: "summary" }),
    );
    await user.type(screen.getByRole("textbox", { name: "Identifiant de sauvegarde" }), BACKUP_ID);
    await user.click(screen.getByRole("button", { name: "Valider la sauvegarde" }));

    const summary = await screen.findByTestId("selected-backup-summary");
    expect(await within(summary).findByText("Invalide")).toBeVisible();
    expect(within(summary).getByText(/\[chemin interne\]/u)).toBeVisible();
    expect(summary).not.toHaveTextContent(/\/Users\/louis\/private\/secret\.db/);
    expect(screen.getByRole("button", { name: "Restaurer la sauvegarde" })).toBeDisabled();
  });

  it("GUI-005 / A04-017 : tous les aria-controls des 10 onglets résolvent vers un tabpanel présent dans le DOM", () => {
    render(<App demoMode agentCount={4} eventTotalCount={10} diffLineCount={10} />);
    const tabs = screen.getAllByRole("tab");
    expect(tabs).toHaveLength(12);
    for (const tab of tabs) {
      const targetId = tab.getAttribute("aria-controls");
      expect(targetId).toBeTruthy();
      const target = targetId ? document.getElementById(targetId) : null;
      expect(target).not.toBeNull();
      expect(target).toHaveAttribute("role", "tabpanel");
    }
  });

  it("GUI-007 / A04-101 / A04-205 : TerminalPanel n'injecte aucune balise <style> inline bloquée par la CSP", () => {
    const stylesBefore = Array.from(document.head.querySelectorAll("style"));
    const { unmount } = render(
      <div data-theme="dark">
        <TerminalPanel terminal={M0_TERMINAL_INITIAL} transport={new FixtureTransport({})} />
      </div>,
    );
    expect(screen.getByTestId("xterm-container")).toBeInTheDocument();
    const stylesAfter = Array.from(document.head.querySelectorAll("style"));
    expect(stylesAfter).toHaveLength(stylesBefore.length);
    for (const styleEl of stylesAfter) {
      expect(styleEl.textContent).not.toContain(".xterm");
    }
    unmount();
  });

  it("GUI-008 / A04-003 / A04-004 / A04-103 : inspecte le rapport de validation workflow, invalide sur édition, bloque la publication invalide et classe OutcomeUnknown sur PauseRun", async () => {
    const user = userEvent.setup();
    let validationStatus: "invalid" | "valid" = "invalid";
    let createdDraftId = "";
    let reportDraftId: string | null = null;
    let reportRevision = 1;
    let pauseAttempt = 0;
    let triggerOutcomeUnknown = false;
    let currentRunRevision = 1;

    const transport = new FixtureTransport({
      queries: {
        ListProjects: okQuery([{ project_id: PROJECT_ID, name: "Atlas", revision: 1 }]),
        ListWorkflows: okQuery([]),
        ListRuns: okQuery({
          items: [
            {
              run_id: RUN_ID,
              workflow_id: "wf.sample",
              state: "running",
              revision: 1,
            },
          ],
          next_cursor: null,
        }),
        GetRun: () =>
          Promise.resolve(
            okQuery({
              run_id: RUN_ID,
              workflow_version_id: "wf.sample@1",
              state: "running",
              revision: currentRunRevision,
            }),
          ),
        GetWorkflowValidation: () =>
          Promise.resolve(
            okQuery(
              validationStatus === "invalid"
                ? {
                    validation_report_id: VAL_REPORT_ID,
                    project_id: PROJECT_ID,
                    draft_id: reportDraftId ?? createdDraftId,
                    draft_revision: reportRevision,
                    status: "invalid",
                    normalized_digest: DIGEST_A,
                    diagnostics: [
                      {
                        code: "WF_MISSING_STEP",
                        severity: "error",
                        pointer: "/body",
                        message: "Bloc racine invalide",
                        suggestion: "Corriger /body",
                      },
                    ],
                  }
                : {
                    validation_report_id: VAL_REPORT_ID,
                    project_id: PROJECT_ID,
                    draft_id: reportDraftId ?? createdDraftId,
                    draft_revision: reportRevision,
                    status: "valid",
                    normalized_digest: DIGEST_B,
                    diagnostics: [],
                  },
            ),
          ),
        GetWorkflowSimulation: okQuery({
          simulation_id: SIM_ID,
          result_status: "completed",
          explored_paths_count: 1,
          limitations: ["aucun effet externe simulé"],
        }),
        GetCommandReceipt: ({ payload }) =>
          Promise.resolve(okQuery({ found: true, command_id: payload.command_id })),
      },
      commands: {
        CreateWorkflowDraft: (req) => {
          createdDraftId = req.aggregate_id;
          return okReceipt(req.command_id, createdDraftId, 1);
        },
        SaveWorkflowDraft: (req) =>
          okReceipt(req.command_id, req.aggregate_id, req.expected_revision + 1),
        ValidateWorkflowDraft: (req) =>
          okReceipt(
            req.command_id,
            VAL_REPORT_ID,
            1,
            "completed",
            `workflow-validation:${VAL_REPORT_ID}`,
          ),
        SimulateWorkflow: (req) =>
          okReceipt(req.command_id, SIM_ID, 1, "completed", `workflow-simulation:${SIM_ID}`),
        PauseRun: (req) => {
          pauseAttempt += 1;
          if (triggerOutcomeUnknown) {
            return Promise.reject(
              Object.assign(
                new Error(`Issue inconnue pour la commande ${req.command_id} (timeout IPC)`),
                {
                  code: "OutcomeUnknown",
                  retry_class: "after_reconciliation",
                },
              ),
            );
          }
          if (pauseAttempt < 3) {
            currentRunRevision += 1;
            return Promise.reject(
              Object.assign(new Error("RevisionConflict"), { code: "RevisionConflict" }),
            );
          }
          return okReceipt(req.command_id, RUN_ID, currentRunRevision + 1);
        },
      },
    });

    render(<WorkflowsSpace transport={transport} />);
    await user.click(screen.getByRole("button", { name: /Brouillons & Validation/i }));

    await user.click(screen.getByText("Édition avancée et contrôle des exécutions"));
    // Créer puis valider un brouillon invalide : le diagnostic doit rester visible.
    await user.click(await screen.findByRole("button", { name: /Créer un brouillon workflow/i }));
    await waitFor(() => {
      expect(transport.commands("CreateWorkflowDraft")).toHaveLength(1);
    });
    await user.click(screen.getByRole("button", { name: /Valider brouillon/i }));

    const reportBox = await screen.findByTestId("workflow-validation-report");
    expect(reportBox).toHaveTextContent(/Invalide \(publication bloquée\)/i);
    expect(reportBox).toHaveTextContent(/WF_MISSING_STEP/);
    expect(screen.getByRole("button", { name: /^Publier version$/i })).toBeDisabled();

    // Un rapport valide sur un autre brouillon ne vaut pas validation ici.
    validationStatus = "valid";
    reportDraftId = WF_DRAFT_ID;
    await user.click(screen.getByRole("button", { name: /Valider brouillon/i }));
    expect(
      await screen.findByText(/Le rapport ne correspond pas à la révision du brouillon/i),
    ).toBeVisible();
    expect(screen.getByRole("button", { name: /^Publier version$/i })).toBeDisabled();
    expect(screen.getByRole("button", { name: /Simuler \(fixtures\)/i })).toBeDisabled();

    // Le rapport valide du brouillon affiché rend la simulation disponible.
    reportDraftId = null;
    await user.click(screen.getByRole("button", { name: /Valider brouillon/i }));
    await waitFor(() => {
      expect(screen.getByTestId("workflow-validation-report")).toHaveTextContent(/Valide/);
    });
    const publishBtn = screen.getByRole("button", { name: /^Publier version$/i });
    expect(publishBtn).toBeEnabled();
    expect(screen.getByLabelText(/Référence du rapport de validation/i)).toHaveValue(VAL_REPORT_ID);
    expect(screen.getByLabelText(/Empreinte de validation/i)).toHaveValue(DIGEST_B);

    await user.click(screen.getByRole("button", { name: /Simuler \(fixtures\)/i }));
    const simBox = await screen.findByTestId("workflow-simulation-summary");
    expect(simBox).toHaveTextContent(/Simulation déterministe/i);

    // Modifier le source réinitialise validationReportId + normalizedDigest et bloque Publier
    const sourceTextarea = screen.getByRole<HTMLTextAreaElement>("textbox", {
      name: /Définition du workflow/i,
    });
    const updatedSource = sourceTextarea.value.replace('"workflow sample"', '"workflow corrigé"');
    fireEvent.change(sourceTextarea, { target: { value: updatedSource } });
    expect(screen.getByLabelText(/Référence du rapport de validation/i)).toHaveValue("");
    expect(screen.getByLabelText(/Empreinte de validation/i)).toHaveValue("");
    expect(publishBtn).toBeDisabled();

    // L’édition non sauvegardée ne doit pas valider l’ancienne révision.
    const validateBtn = screen.getByRole("button", { name: /Valider brouillon/i });
    expect(validateBtn).toBeDisabled();
    await user.click(validateBtn);
    expect(transport.commands("ValidateWorkflowDraft")).toHaveLength(3);

    const saveBtn = screen.getByRole("button", { name: /Sauvegarder brouillon/i });
    await user.click(saveBtn);
    await waitFor(() => {
      expect(validateBtn).toBeEnabled();
    });
    expect(transport.commands("SaveWorkflowDraft")[0]?.request).toMatchObject({
      aggregate_id: createdDraftId,
      expected_revision: 1,
      payload: { text: updatedSource },
    });
    expect(publishBtn).toBeDisabled();

    reportRevision = 2;
    await user.click(validateBtn);
    await waitFor(() => {
      expect(publishBtn).toBeEnabled();
    });
    expect(transport.commands("ValidateWorkflowDraft").at(-1)?.request.payload).toMatchObject({
      draft_id: createdDraftId,
      draft_revision: 2,
    });

    // Une nouvelle sauvegarde invalide la preuve, même si le texte n’a pas changé.
    await user.click(saveBtn);
    await waitFor(() => {
      expect(transport.commands("SaveWorkflowDraft")[1]?.request.expected_revision).toBe(2);
      expect(screen.getByLabelText(/Référence du rapport de validation/i)).toHaveValue("");
      expect(screen.getByLabelText(/Empreinte de validation/i)).toHaveValue("");
      expect(publishBtn).toBeDisabled();
    });

    // PauseRun retente automatiquement après RevisionConflict
    await user.click(screen.getByRole("button", { name: "Mettre en pause" }));
    await waitFor(() => {
      expect(transport.commands("PauseRun")).toHaveLength(3);
    });
    const pauseFeedback = screen.getByTestId("run-control-feedback");
    expect(pauseFeedback).toHaveTextContent(
      "Demande de pause traitée. L’état effectif est affiché dans le détail de l’exécution.",
    );
    await user.click(within(pauseFeedback).getByText("Détails de la demande"));
    expect(pauseFeedback).toHaveTextContent(/PauseRun.*état du reçu=completed/u);

    // PauseRun sur OutcomeUnknown -> classifié Issue inconnue + réconciliation GetCommandReceipt
    triggerOutcomeUnknown = true;
    await user.click(screen.getByRole("button", { name: "Mettre en pause" }));
    const feedbackBox = await screen.findByTestId("run-control-feedback");
    await waitFor(() => {
      expect(feedbackBox).toHaveTextContent(/Issue inconnue — réconciliation requise/i);
    });
    const lastPauseCmdId = transport.commands("PauseRun")[3]?.request.command_id;
    expect(feedbackBox).toHaveTextContent(String(lastPauseCmdId));
    await user.click(within(feedbackBox).getByRole("button", { name: /Inspecter le reçu/i }));
    await waitFor(() => {
      expect(transport.queries("GetCommandReceipt")).toHaveLength(1);
    });
    expect(transport.queries("GetCommandReceipt")[0]?.request.payload.command_id).toBe(
      lastPauseCmdId,
    );
    expect(transport.commands("PauseRun")).toHaveLength(4);
  });

  it("UX-CSV-001 / A04-006 : éditeur CSV intégré valide colonnes obligatoires et max_rows >= 1, importe inline et distingue évaluation cible réelle", async () => {
    const user = userEvent.setup();
    let automationDraftId = "";
    const DATA_REV_ID = "00000000-0000-4000-8000-000000000501";
    const EVAL_ID = "00000000-0000-4000-8000-000000000502";
    let evalTargetCat: "fixture" | "live" = "fixture";

    const transport = new FixtureTransport({
      queries: {
        ListGuidedTemplates: okQuery([]),
        SearchAutomations: okQuery([]),
        ListProviderProfiles: okQuery({ profiles: [], next_after_profile_id: null }),
        GetAutomationDraft: ({ payload }) => {
          expect(payload).toEqual({ draft_id: automationDraftId });
          return okQuery({
            draft_id: automationDraftId,
            project_id: PROJECT_ID,
            entry_id: "auto.reparation",
            origin_kind: "manual",
            content_hash: DIGEST_A,
            supported_modes: ["replay"],
            state: "draft",
            revision: 1,
            created_by_principal_id: "fixture-user",
            created_at_ms: 0,
            updated_at_ms: 0,
          });
        },
        GetAutomationDataRevision: okQuery({
          data_revision_id: DATA_REV_ID,
          row_count: 2,
          source_binding_id: "src:csv-inline",
          correction_provenance_ref: "gui-inline-csv-editor",
        }),
        GetAutomationEvaluation: () =>
          Promise.resolve(
            okQuery({
              evaluation_id: EVAL_ID,
              state: "completed",
              target_category: evalTargetCat,
              model_dispatch_count: 0,
              model_denied_attempt_count: 0,
              data_revision_id: DATA_REV_ID,
              limitations: [],
            }),
          ),
      },
      commands: {
        ImportAutomationData: (req) =>
          okReceipt(req.command_id, DATA_REV_ID, 1, "completed", `automation-data:${DATA_REV_ID}`),
        CreateAutomationDraft: ({ command_id, aggregate_id }) => {
          automationDraftId = aggregate_id;
          return okReceipt(command_id, aggregate_id, 1);
        },
        EvaluateAutomationDraft: (req) =>
          okReceipt(req.command_id, EVAL_ID, 1, "completed", `automation-evaluation:${EVAL_ID}`),
      },
    });

    render(<AutomationsSpace transport={transport} projectId={PROJECT_ID} />);
    await user.click(screen.getByText("Préparer les données CSV et évaluer une automatisation"));

    // Colonne obligatoire absente du CSV (qty absent alors que required: true) -> bloqué
    const csvTextarea = await screen.findByLabelText(/Contenu CSV à éditer/i);
    fireEvent.change(csvTextarea, { target: { value: "id\nrow-1\n" } });
    const missingColAlert = await screen.findByTestId("csv-validation-issues");
    expect(missingColAlert).toHaveTextContent(/Colonne obligatoire « qty » absente/i);
    const importBtn = screen.getByRole("button", { name: /^Enregistrer révision CSV corrigée$/i });
    expect(importBtn).toBeDisabled();

    // Saisir un CSV contenant une quantité négative -> anomalie détectée, import bloqué
    fireEvent.change(csvTextarea, { target: { value: "id,qty\nrow-1,-5\nrow-2,3\n" } });
    const issueAlert = await screen.findByTestId("csv-validation-issues");
    expect(issueAlert).toHaveTextContent(/anomalie\(s\) CSV détectée\(s\)/i);
    expect(importBtn).toBeDisabled();

    // Correction directe dans la cellule du tableau intégré -> conforme, puis contrôle max_rows = 0
    const cellInput = screen.getByLabelText("Cellule L1 qty");
    fireEvent.change(cellInput, { target: { value: "5" } });
    expect(importBtn).toBeEnabled();

    const maxRowsInput = screen.getByLabelText(/Limite de lignes CSV \(max_rows\)/i);
    fireEvent.change(maxRowsInput, { target: { value: "0" } });
    expect(await screen.findByTestId("csv-validation-issues")).toHaveTextContent(
      /max_rows doit être un entier >= 1/i,
    );
    expect(importBtn).toBeDisabled();

    fireEvent.change(maxRowsInput, { target: { value: "2" } });
    expect(importBtn).toBeEnabled();

    await user.click(importBtn);
    await waitFor(() => {
      expect(transport.commands("ImportAutomationData")).toHaveLength(1);
    });
    expect(transport.commands("ImportAutomationData")[0]?.request.payload).toMatchObject({
      source: { kind: "client_upload_inline" },
      max_rows: 2,
    });
    expect(await screen.findByTestId("csv-revision-summary")).toHaveTextContent(DATA_REV_ID);

    // Le brouillon d’automatisation et la révision CSV sont relus avant l’évaluation.
    const dryRunBtn = screen.getByRole("button", { name: /Lancer l'évaluation dry-run/i });
    expect(dryRunBtn).toBeDisabled();
    await user.click(screen.getByText("Brouillon, publication et références avancées"));
    await user.type(
      screen.getByRole("combobox", { name: "Identifiant du brouillon" }),
      "auto.reparation",
    );
    await user.keyboard("{Escape}");
    await user.click(screen.getByRole("button", { name: /Créer brouillon d'automatisation/i }));
    await waitFor(() => {
      expect(dryRunBtn).toBeEnabled();
    });
    await user.click(dryRunBtn);
    expect(transport.commands("EvaluateAutomationDraft")[0]?.request).toMatchObject({
      project_id: PROJECT_ID,
      aggregate_id: automationDraftId,
      expected_revision: 1,
      payload: { data_revision_id: DATA_REV_ID, target: "fixture", dry_run: true },
    });
    const evalBox = await screen.findByTestId("automation-evaluation-summary");
    expect(evalBox).toHaveTextContent(/Évaluation à blanc/i);
    expect(evalBox).toHaveTextContent(EVAL_ID);
    expect(evalBox).toHaveTextContent(/appels modèle=0/i);

    // Cible réelle live -> jamais « Évaluation à blanc »
    evalTargetCat = "live";
    await user.selectOptions(screen.getByLabelText(/Cible d'évaluation/i), "live");
    await user.click(
      screen.getByRole("checkbox", { name: /Confirmer l'évaluation sur cible réelle/i }),
    );
    await user.click(screen.getByRole("button", { name: /Lancer l'évaluation sur cible réelle/i }));
    await waitFor(() => {
      expect(screen.getByTestId("automation-evaluation-summary")).toHaveTextContent(
        /Évaluation sur cible réelle/i,
      );
    });
    expect(screen.getByTestId("automation-evaluation-summary")).not.toHaveTextContent(
      /Évaluation à blanc/i,
    );
  });

  it("A04-108 / A04-011 / A04-110 : affiche la décision concurrente sur approbation et applique l'échelle 200% + mode raccourcis", async () => {
    const user = userEvent.setup();
    const transport = new FixtureTransport({
      queries: {
        ListProjects: okQuery([]),
        ListProviderProfiles: okQuery({ profiles: [], next_after_profile_id: null }),
        ReadSettings: okQuery({ scope_kind: "user", scope_id: "default", revision: 1 }),
        GetSecretReferenceStatus: okQuery({ items: [] }),
        ListConnectorAccounts: okQuery([]),
        ReadGuardHealth: okQuery({ status: "ok" }),
        ReadPolicySummary: okQuery({
          authority_generation: AUTH_GEN,
          guard_mode: "broker_only",
          transport: "none",
          revision: 1,
        }),
        InspectRecovery: okQuery({
          items: [
            {
              action_id: ACTION_ID,
              project_id: PROJECT_ID,
              scope_key: "connector:write",
              state: "approval_required",
              classification: "external_write",
              reconcile_strategy: "observe_then_decide",
              approval_scope: "slack:post",
              payload_hash: DIGEST_A,
              reason: "Message externe",
              revision: 1,
            },
          ],
        }),
      },
      commands: {
        ResolveActionApproval: () =>
          Promise.reject(
            Object.assign(new Error("RevisionConflict"), { code: "RevisionConflict" }),
          ),
      },
    });

    const { unmount } = render(
      <SettingsSpace transport={transport} initialSubView="guard_isolation" />,
    );
    await user.click(await screen.findByRole("button", { name: /Examiner/i }));
    await user.type(screen.getByLabelText(/Motif décision approbation/i), "Validation concurrente");
    await user.click(screen.getByRole("button", { name: /^Approuver$/i }));

    expect(await screen.findByTestId("approval-concurrent-notice")).toHaveTextContent(
      /déjà été tranchée par un autre opérateur/i,
    );
    unmount();

    // Sous-onglet Affichage & Raccourcis : échelle 200 % + désactivation raccourcis 1..0
    render(<App demoMode agentCount={2} eventTotalCount={5} diffLineCount={5} />);
    await user.click(screen.getByRole("tab", { name: /^Paramètres/u }));
    await user.click(await screen.findByRole("tab", { name: "Système & Sauvegardes" }));
    await user.click(screen.getByRole("button", { name: "Affichage & raccourcis" }));

    await user.selectOptions(screen.getByLabelText(/Taille du texte de l'interface/i), "200");
    expect(readUiScalePreference()).toBe(200);
    expect(document.documentElement).toHaveAttribute("data-ui-scale", "200");

    await user.selectOptions(screen.getByLabelText(/Raccourcis clavier des espaces/i), "disabled");
    expect(readShortcutModePreference()).toBe("disabled");

    fireEvent.keyDown(window, { key: "2" });
    expect(screen.getByRole("tabpanel", { name: "Paramètres" })).toBeVisible();
    await user.click(screen.getByRole("button", { name: "Menu de navigation" }));
    expect(screen.getByRole("tab", { name: /^Paramètres/u })).toHaveAttribute(
      "aria-selected",
      "true",
    );
  });
});
