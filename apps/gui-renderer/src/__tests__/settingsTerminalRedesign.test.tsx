// SPDX-License-Identifier: Apache-2.0

import { act, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { describe, expect, it, vi } from "vitest";
import { ProjectContext } from "../ipc/projectContext";
import type { GuiCommandInput, NativeSecretImportSpec, QueryResponse } from "../ipc/types";
import { SettingsSpace } from "../spaces/SettingsSpace";
import { TerminalsSpace } from "../spaces/TerminalsSpace";
import { FixtureTransport } from "../test/fixtureTransport";

const GENERATION = "00000000-0000-4000-8000-000000000221";

function query(result: unknown): QueryResponse {
  return {
    result,
    request_id: GENERATION,
    watermark: null,
  };
}

function completed(input: GuiCommandInput) {
  return {
    command_id: input.command_id,
    receipt_id: GENERATION,
    aggregate_id: input.aggregate_id,
    new_revision: input.expected_revision + 1,
    state: "completed" as const,
    event_cursor: { stream_id: GENERATION, sequence: 1 },
    result_ref: null,
    operation_id: null,
    accepted_at: "2026-01-01T00:00:00Z",
  };
}

it("guide vers le contrôle explicite du PTY après l’échéance observée", async () => {
  const user = userEvent.setup();
  const terminal = "00000000-0000-4000-8000-000000000230";
  const run = "00000000-0000-4000-8000-000000000231";
  const initialLease = "00000000-0000-4000-8000-000000000232";
  const nextLease = "00000000-0000-4000-8000-000000000233";
  let lease: string | null = initialLease;
  const transport = new FixtureTransport({
    queries: {
      ListProjects: query([{ project_id: GENERATION, name: "Atlas", revision: 4 }]),
      ListProcesses: () =>
        query({
          items: [
            {
              terminal_id: terminal,
              process_run_uuid: run,
              cwd_canonical: "/projets/atlas",
              state: "live",
              revision: 4,
              control_revision: lease === nextLease ? 1 : 0,
              resource_fence: lease === nextLease ? 2 : 1,
              ...(lease ? { lease_id: lease } : {}),
            },
          ],
        }),
      InspectRecovery: query({ items: [] }),
      ReadTerminalLog: query({ text: "journal conservé" }),
    },
    commands: { AcquireTerminal: completed },
  });
  render(<TerminalsSpace transport={transport} selectedTerminalId={terminal} />);
  const input = await screen.findByRole("textbox", { name: "Commande" });
  await user.type(input, "saisie conservée");
  lease = null;
  const refresh = screen.getByRole("button", { name: "Actualiser les sessions" });
  await user.click(refresh);
  expect(await screen.findByText("Prenez le contrôle pour écrire dans ce terminal.")).toBeVisible();
  expect(input).toBeDisabled();
  expect(input).toHaveValue("saisie conservée");
  expect(screen.getByRole("button", { name: "Arrêter le processus" })).toBeEnabled();
  expect(transport.commands("SendTerminalInput")).toHaveLength(0);
  expect(transport.commands("AcquireTerminal")).toHaveLength(0);

  await user.click(screen.getByRole("button", { name: "Prendre le contrôle" }));
  expect(transport.commands("AcquireTerminal")).toHaveLength(1);
  expect(transport.commands("AcquireTerminal")[0]?.request).toMatchObject({
    project_id: GENERATION,
    aggregate_id: terminal,
    expected_revision: 0,
    payload: { terminal_id: terminal, process_run_uuid: run, scope_revision: 4 },
  });
  expect(input).toBeDisabled();
  expect(transport.commands("SendTerminalInput")).toHaveLength(0);

  lease = nextLease;
  await user.click(refresh);
  await waitFor(() => {
    expect(input).toBeEnabled();
    expect(screen.queryByText("Prenez le contrôle pour écrire dans ce terminal.")).toBeNull();
  });
  expect(transport.commands("SendTerminalInput")).toHaveLength(0);
  expect(transport.queries("ReadTerminalLog").at(-1)?.request.payload).toMatchObject({
    terminal_id: terminal,
  });
});

describe("Paramètres et terminaux — T-F014-009, T-F014-010, T-F014-012", () => {
  it("permet de rejoindre le réglage de budget au clavier et soumet le montant exact", async () => {
    const user = userEvent.setup();
    const transport = new FixtureTransport({
      queries: {
        ListProjects: query([]),
        ListProviderProfiles: query({ profiles: [], next_after_profile_id: null }),
        GetDaemonStatus: query({ authority_generation: GENERATION, revision: 1, mode: "ready" }),
        ReadSettings: query({
          revision: 4,
          execution_pool: {
            max_active_executions: 7,
            control_reserve_mode: "soft",
            control_reserved_units: 1,
            control_burst_limit: 2,
            checkpoint_escalation_s: 60,
            project_weight: 1,
          },
        }),
      },
      commands: { SetSettings: completed },
    });

    render(<SettingsSpace transport={transport} />);
    const tabs = within(screen.getByRole("tablist", { name: "Paramètres" }));
    const models = tabs.getByRole("tab", { name: "Modèles IA" });
    expect(tabs.getAllByRole("tab")).toHaveLength(4);
    models.focus();
    await user.keyboard("{ArrowRight}{ArrowRight}{Enter}");
    expect(tabs.getByRole("tab", { name: "Budgets & Capacité" })).toHaveAttribute(
      "aria-selected",
      "true",
    );

    const button = screen.getByRole("button", { name: "Enregistrer le budget" });
    expect(button).toBeDisabled();
    await user.type(screen.getByRole("textbox", { name: "Nouveau plafond en USD" }), "12,345678");
    await user.click(button);

    expect(transport.commands("SetSettings")).toHaveLength(1);
    expect(transport.commands("SetSettings")[0]?.request).toMatchObject({
      project_id: null,
      aggregate_id: GENERATION,
      expected_revision: 4,
      payload: {
        scope_kind: "user",
        scope_id: "default",
        patch: {
          budget_account: {
            scope_type: "global",
            scope_id: "global",
            currency: "USD",
            limit_micros: 12345678,
          },
        },
      },
    });
  });

  it("conserve les autres paramètres observés lors d’un changement de capacité et refuse une projection incomplète", async () => {
    const user = userEvent.setup();
    let complete = true;
    const fixture = new FixtureTransport({
      queries: {
        ListProjects: query([]),
        GetDaemonStatus: query({ authority_generation: GENERATION, revision: 1 }),
        ReadSettings: () =>
          query({
            revision: 17,
            execution_pool: complete
              ? {
                  max_active_executions: 9,
                  control_reserve_mode: "hard",
                  control_reserved_units: 3,
                  control_burst_limit: 4,
                  checkpoint_escalation_s: 12,
                  project_weight: 6,
                }
              : { max_active_executions: 9 },
          }),
      },
      commands: {
        SetSettings: (input) => {
          complete = false;
          return completed(input);
        },
      },
    });
    render(<SettingsSpace transport={fixture} initialSubView="budgets" />);
    const maximum = await screen.findByRole("spinbutton", { name: "Nouveau maximum (1 à 50)" });
    await user.clear(maximum);
    await user.type(maximum, "10");
    await user.click(screen.getByRole("button", { name: "Enregistrer la capacité" }));
    expect(fixture.commands("SetSettings")[0]?.request).toMatchObject({
      aggregate_id: GENERATION,
      expected_revision: 17,
      payload: {
        scope_kind: "user",
        scope_id: "default",
        patch: {
          confirm_retention_shortening: false,
          execution_pool: {
            max_active_executions: 10,
            control_reserve_mode: "hard",
            control_reserved_units: 3,
            control_burst_limit: 4,
            checkpoint_escalation_s: 12,
            project_weight: 6,
          },
        },
      },
    });
    expect(await screen.findByText("Impossible de lire la capacité.")).toBeVisible();
    expect(
      screen.queryByRole("button", { name: "Enregistrer la capacité" }),
    ).not.toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Enregistrer le budget" })).toBeDisabled();
  });

  it("relit la politique du projet visible et écarte le brouillon de l’autre projet", async () => {
    const user = userEvent.setup();
    const projectA = "00000000-0000-4000-8000-000000000240";
    const projectB = "00000000-0000-4000-8000-000000000241";
    const transport = new FixtureTransport({
      queries: {
        ListProjects: query([
          { project_id: projectA, name: "Projet A" },
          { project_id: projectB, name: "Projet B" },
        ]),
        GetDaemonStatus: query({ authority_generation: GENERATION, revision: 1 }),
        ReadGuardHealth: query(null),
        ReadPolicySummary: ({ project_id }) =>
          query({
            effective_isolation_mode: "standard",
            project_policy: { revision: project_id === projectB ? 12 : 4 },
          }),
        InspectRecovery: query({ items: [] }),
        GetSecretReferenceStatus: query({ items: [] }),
      },
      commands: { SetPolicy: completed },
    });
    function settings(projectId: string) {
      return (
        <ProjectContext.Provider value={{ projectId, setProjectId: vi.fn(), workspace: null }}>
          <SettingsSpace transport={transport} initialSubView="guard_isolation" />
        </ProjectContext.Provider>
      );
    }
    const { rerender } = render(settings(projectA));
    await user.selectOptions(
      screen.getByRole("combobox", { name: "Mode d'isolation cible" }),
      "strict",
    );
    expect(screen.getByRole("button", { name: "Appliquer le mode strict" })).toBeVisible();
    transport.hold("ReadPolicySummary");
    rerender(settings(projectB));

    const save = await screen.findByRole("button", { name: "Appliquer le mode standard" });
    expect(save).toBeDisabled();
    await user.click(save);
    expect(transport.commands("SetPolicy")).toHaveLength(0);

    await act(() => transport.release("ReadPolicySummary"));
    expect(save).toBeEnabled();
    await user.click(save);
    expect(transport.commands("SetPolicy")).toHaveLength(1);
    expect(transport.commands("SetPolicy")[0]?.request).toMatchObject({
      project_id: projectB,
      aggregate_id: projectB,
      expected_revision: 12,
      payload: { scope_kind: "project", scope_id: projectB, isolation_mode: "standard" },
    });
  });

  it.each([true, false])(
    "révoque seulement avec la portée exacte de la référence (projet renseigné : %s)",
    async (hasScope) => {
      const user = userEvent.setup();
      const projectId = "00000000-0000-4000-8000-000000000243";
      const referenceId = "00000000-0000-4000-8000-000000000244";
      const transport = new FixtureTransport({
        queries: {
          ListProjects: query([{ project_id: projectId, name: "Atelier B" }]),
          GetSecretReferenceStatus: query({
            items: [
              {
                secret_ref_id: referenceId,
                namespace: "provider",
                purpose: "api_key",
                status: "active",
                revision: 7,
                ...(hasScope ? { scope_kind: "project", scope_id: projectId } : {}),
              },
            ],
          }),
        },
        commands: { RevokeSecretReference: completed },
      });
      render(<SettingsSpace transport={transport} initialSubView="secrets" />);
      expect(await screen.findByText("provider")).toBeVisible();
      const revoke = screen.getByRole("button", { name: "Révoquer la référence" });
      if (hasScope) {
        expect(await screen.findByText("Projet · Atelier B")).toBeVisible();
        await user.click(revoke);
        expect(transport.commands("RevokeSecretReference")).toHaveLength(1);
        expect(transport.commands("RevokeSecretReference")[0]?.request).toMatchObject({
          project_id: projectId,
          aggregate_id: referenceId,
          expected_revision: 7,
          payload: { secret_ref_id: referenceId, revocation: "local_only" },
        });
      } else {
        expect(revoke).toBeDisabled();
        await user.click(revoke);
        expect(transport.commands("RevokeSecretReference")).toHaveLength(0);
      }
    },
  );

  it("propose l’adresse locale du fournisseur et affiche l’issue autoritaire de la dernière sonde", async () => {
    const user = userEvent.setup();
    const profile = {
      profile_id: GENERATION,
      profile_version: 1,
      profile_version_ref: `${GENERATION}@1`,
      model: "modèle-local-fixture",
      provider_kind: "lmstudio",
      data_locality: "local_only",
      qualification: "required",
    };
    const transport = new FixtureTransport({
      queries: {
        ListProjects: query([]),
        ListProviderProfiles: query({ profiles: [profile], next_after_profile_id: null }),
        GetProviderProfile: query({
          ...profile,
          configuration_receipt_id: GENERATION,
          latest_probe_outcome: {
            probe_id: GENERATION,
            phase: "generation_probe",
            state: "failed",
            outcome: "refused",
            reason: "inference_locality_unknown",
          },
          observations: [],
        }),
      },
    });
    render(<SettingsSpace transport={transport} />);

    await user.click(await screen.findByRole("button", { name: /^modèle-local-fixture/ }));
    const lastProbe = screen.getByRole("region", { name: "Dernière sonde" });
    expect(await within(lastProbe).findByText("Sonde refusée")).toBeVisible();
    expect(within(lastProbe).getByText(/attesté comme local/)).toBeVisible();
    expect(screen.getAllByText(/LM Studio · Local uniquement/)).toHaveLength(2);
    expect(screen.getAllByText("Qualification requise")).toHaveLength(2);
    expect(screen.queryByText("Prêt")).not.toBeInTheDocument();

    await user.click(screen.getByRole("button", { name: "Plus d’actions profils" }));
    await user.click(await screen.findByRole("menuitem", { name: "Ajouter un profil local" }));
    const provider = screen.getByRole("combobox", { name: "Fournisseur" });
    const endpoint = screen.getByLabelText("Adresse du serveur");
    expect(endpoint).toHaveValue("http://127.0.0.1:11434");
    expect(endpoint).toHaveAccessibleDescription(/sans \/api\/chat/);
    await user.selectOptions(provider, "lmstudio");
    expect(endpoint).toHaveValue("http://127.0.0.1:1234/v1");
    await user.selectOptions(provider, "llama_cpp");
    expect(endpoint).toHaveValue("http://127.0.0.1:8080/v1");
    await user.clear(endpoint);
    await user.type(endpoint, "http://127.0.0.1:9090/v1");
    await user.selectOptions(provider, "lmstudio");
    expect(endpoint).toHaveValue("http://127.0.0.1:9090/v1");
    expect(transport.commands("TestProviderProfile")).toHaveLength(0);
  });

  it.each(["completed", "cancelled"] as const)(
    "utilise le coffre natif et la version observée pour le cloud (%s)",
    async (state) => {
      const user = userEvent.setup();
      const nativeImport = vi.fn((spec: NativeSecretImportSpec) =>
        Promise.resolve({
          state,
          secret_ref_id: spec.secret_ref_id,
          import_session_id: spec.import_session_id,
          byte_length_accepted: state === "completed" ? 1 : 0,
        }),
      );
      const transport = Object.assign(
        new FixtureTransport({
          queries: {
            ListProjects: query([]),
            ListProviderProfiles: query({ profiles: [], next_after_profile_id: null }),
            GetProviderProfile: ({ payload }) => {
              const profileId = payload.profile_id;
              return query({
                profile_id: profileId,
                profile_version: 1,
                profile_version_ref: `${String(profileId)}@1`,
                configuration_receipt_id: GENERATION,
                qualification: "required",
                observations: [],
              });
            },
          },
          commands: {
            BeginSecretImport: completed,
            SetSecretReference: completed,
            SetProviderProfile: completed,
          },
        }),
        { completeNativeSecretImport: nativeImport },
      );
      transport.hold("GetProviderProfile");
      const { container } = render(<SettingsSpace transport={transport} />);
      await user.click(screen.getByRole("button", { name: "Plus d’actions profils" }));
      await user.click(await screen.findByRole("menuitem", { name: "Ajouter un profil cloud" }));
      expect(container.querySelector('input[type="password"]')).toBeNull();

      const date = new Date(Date.now() + 2 * 86_400_000).toISOString().slice(0, 10);
      await user.type(screen.getByRole("combobox", { name: "Modèle" }), "modele-fixture");
      await user.type(screen.getByLabelText("Tarif d’entrée"), "1,23");
      await user.type(screen.getByLabelText("Tarif de sortie"), "4,56789");
      fireEvent.change(screen.getByLabelText("Valables jusqu’au"), { target: { value: date } });
      await user.click(screen.getByRole("button", { name: "Importer la clé et enregistrer" }));

      const begin = transport.commands("BeginSecretImport")[0]?.request;
      expect(begin).toMatchObject({
        project_id: null,
        payload: {
          namespace: "provider",
          purpose: "api_key",
          target_kind: "provider_profile",
        },
      });
      const profileId = begin?.payload.target_id;
      expect(profileId).toBeTypeOf("string");
      expect(nativeImport).toHaveBeenCalledExactlyOnceWith({
        import_session_id: begin?.aggregate_id,
        secret_ref_id: profileId,
        purpose: "api_key",
        max_bytes: null,
        prompt_label: "Clé API OpenAI",
      });

      if (state === "cancelled") {
        expect(await screen.findByRole("alert")).toHaveTextContent("Import de la clé annulé.");
        expect(transport.commands("SetSecretReference")).toHaveLength(0);
        expect(transport.commands("SetProviderProfile")).toHaveLength(0);
      } else {
        expect(transport.commands("SetSecretReference")[0]?.request).toMatchObject({
          aggregate_id: profileId,
          project_id: null,
          payload: {
            secret_ref_id: profileId,
            opaque_secret_ref: profileId,
            target_id: profileId,
          },
        });
        expect(transport.commands("SetProviderProfile")[0]?.request).toMatchObject({
          aggregate_id: profileId,
          project_id: null,
          expected_revision: 0,
          payload: {
            model: "modele-fixture",
            provider_kind: "openai",
            dialect: { kind: "openai_responses", version: 1 },
            auth: { kind: "secret_ref", secret_ref: profileId },
            pricing: {
              kind: "user_declared",
              entry: {
                input_micros_per_million: 1230000,
                output_micros_per_million: 4567890,
                valid_until_ms: Date.parse(`${date}T23:59:59.999Z`),
              },
            },
          },
        });
        expect(screen.queryByText("Profil enregistré.")).not.toBeInTheDocument();
        await act(() => transport.release("GetProviderProfile"));
        expect(await screen.findByText("Profil enregistré.")).toBeVisible();
      }
      expect(transport.commands("TestProviderProfile")).toHaveLength(0);
    },
  );

  it("privilégie la session active attestée et conserve le journal de chaque session", async () => {
    const user = userEvent.setup();
    const unknownId = "00000000-0000-4000-8000-000000000234";
    const runningId = "00000000-0000-4000-8000-000000000230";
    const suspectId = "00000000-0000-4000-8000-000000000236";
    const closedId = "00000000-0000-4000-8000-000000000231";
    const transport = new FixtureTransport({
      queries: {
        ListProjects: query([{ project_id: GENERATION, name: "Atlas" }]),
        ListProcesses: query({
          items: [
            {
              terminal_id: unknownId,
              process_run_uuid: "00000000-0000-4000-8000-000000000235",
              cwd_canonical: "/projets/atlas/atelier-sans-statut",
              lease_id: GENERATION,
            },
            {
              terminal_id: closedId,
              process_run_uuid: "00000000-0000-4000-8000-000000000232",
              cwd_canonical: "/projets/atlas/atelier-ferme",
              worktree: GENERATION,
              state: "exited",
            },
            {
              terminal_id: runningId,
              process_run_uuid: "00000000-0000-4000-8000-000000000233",
              cwd_canonical: "/projets/atlas/atelier-actif",
              worktree: GENERATION,
              lease_id: GENERATION,
              state: "live",
              revision: 4,
              control_revision: 0,
            },
            {
              terminal_id: suspectId,
              process_run_uuid: "00000000-0000-4000-8000-000000000237",
              cwd_canonical: "/projets/atlas/atelier-a-verifier",
              lease_id: GENERATION,
              control_revision: 8,
              state: "suspect",
            },
          ],
        }),
        InspectRecovery: query({ items: [] }),
        ReadTerminalLog: ({ payload }) =>
          query({
            text:
              payload.terminal_id === runningId ? "Sortie session active" : "Sortie session fermée",
          }),
      },
      commands: { StopProcess: completed, AcquireTerminal: completed },
    });

    render(<TerminalsSpace transport={transport} />);
    const sessions = await screen.findByRole("combobox", { name: "Session" });
    expect(sessions).toHaveValue("atelier-actif");
    expect(screen.getByRole("status", { name: "État de la session" })).toHaveTextContent(
      "Dernier état observé : En cours",
    );
    expect(screen.getByRole("status", { name: "État de la session" })).toHaveTextContent(
      "Contrôle terminal : bail référencé",
    );
    expect(screen.getByTestId("terminals-pty-input")).toBeEnabled();
    expect(screen.queryByText("Lecture seule", { exact: true })).not.toBeInTheDocument();
    expect(await screen.findByRole("region", { name: "Vue émulateur terminal" })).toBeVisible();
    await user.click(screen.getByText("Sortie en texte", { selector: "summary" }));
    const mirror = screen.getByLabelText("Journal textuel borné du terminal");
    expect(mirror).toBeVisible();
    await waitFor(() => {
      expect(mirror).toHaveTextContent("Sortie session active");
    });

    await user.click(screen.getByRole("button", { name: "Arrêter le processus" }));
    expect(transport.commands("StopProcess")).toHaveLength(1);
    expect(transport.commands("StopProcess")[0]?.request).toMatchObject({
      project_id: GENERATION,
      aggregate_id: runningId,
      expected_revision: 4,
      payload: {
        terminal_id: runningId,
        process_run_uuid: "00000000-0000-4000-8000-000000000233",
      },
    });
    await waitFor(() => {
      expect(screen.getByTestId("terminals-pty-input")).toBeEnabled();
    });

    const chooseSession = async (label: string) => {
      const field = screen.getByRole("combobox", { name: "Session" });
      field.focus();
      await user.keyboard("{ArrowDown}");
      await user.click(await screen.findByRole("option", { name: new RegExp(label) }));
      expect(field).toHaveValue(label);
    };

    transport.hold("ReadTerminalLog");
    await chooseSession("atelier-ferme");
    expect(mirror).not.toHaveTextContent("Sortie session active");
    expect(transport.queries("ReadTerminalLog").at(-1)?.request).toMatchObject({
      project_id: GENERATION,
      payload: { terminal_id: closedId, after_offset: 0 },
    });

    await act(() => transport.release("ReadTerminalLog"));
    await waitFor(() => {
      expect(mirror).toHaveTextContent("Sortie session fermée");
    });
    expect(screen.getByTestId("terminals-pty-input")).toBeDisabled();

    await chooseSession("atelier-sans-statut");
    expect(screen.getByRole("status", { name: "État de la session" })).toHaveTextContent(
      "Dernier état observé : État inconnu",
    );
    expect(screen.getByRole("button", { name: "Prendre le contrôle" })).toBeDisabled();
    expect(screen.getByRole("button", { name: "Arrêter le processus" })).toBeDisabled();
    expect(screen.getByTestId("terminals-pty-input")).toBeDisabled();

    await chooseSession("atelier-a-verifier");
    expect(screen.getByRole("status", { name: "État de la session" })).toHaveTextContent(
      "Dernier état observé : Identité à vérifier",
    );
    expect(screen.getByTestId("terminals-pty-input")).toBeDisabled();
    await user.click(screen.getByRole("button", { name: "Prendre le contrôle" }));
    expect(transport.commands("AcquireTerminal")).toHaveLength(1);
    expect(transport.commands("AcquireTerminal")[0]?.request).toMatchObject({
      project_id: GENERATION,
      aggregate_id: suspectId,
      expected_revision: 8,
      payload: {
        terminal_id: suspectId,
        process_run_uuid: "00000000-0000-4000-8000-000000000237",
      },
    });
  });

  it("présente le terminal en premier et laisse les sauvegardes repliées jusqu’à leur ouverture", async () => {
    const user = userEvent.setup();
    const transport = new FixtureTransport({
      queries: {
        ListProjects: query([]),
        InspectRecovery: query({ items: [] }),
        SearchEvents: query({ items: [] }),
      },
    });

    render(<TerminalsSpace transport={transport} />);
    expect(screen.getByTestId("terminal-empty-state")).toBeVisible();
    const summary = screen.getByText("Sauvegardes et restauration", { selector: "summary" });
    const details = summary.closest("details");
    expect(details).not.toHaveAttribute("open");
    await user.click(summary);
    expect(details).toHaveAttribute("open");
    expect(
      within(await screen.findByRole("region", { name: "Sauvegardes et restauration" })).getByRole(
        "button",
        { name: "Créer une sauvegarde" },
      ),
    ).toBeVisible();
    expect(transport.commands("RequestBackup")).toHaveLength(0);
  });
});
