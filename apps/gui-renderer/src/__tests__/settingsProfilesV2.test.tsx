// SPDX-License-Identifier: Apache-2.0
import { act, render, screen, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { describe, expect, it } from "vitest";
import { ProviderProfilesPanel } from "../components/ProviderProfilesPanel";
import type { GuiCommandInput, QueryResponse } from "../ipc/types";
import { FixtureTransport } from "../test/fixtureTransport";

const ID = "00000000-0000-4000-8000-000000000221";
const MANDATE = "00000000-0000-4000-8000-000000000222";
function reply(result: unknown): QueryResponse {
  return { result, request_id: ID, watermark: null };
}
function setup(
  hasMandate: boolean,
  previousProbe = {
    phase: "generation_probe",
    state: "failed",
    outcome: "refused",
    reason: "inference_locality_unknown",
  },
) {
  let probe: string | null = null;
  let defaultProfile: {
    profile_id: string;
    profile_version: number;
    configuration_digest: string;
  } | null = null;
  const profile = {
    profile_id: ID,
    profile_version: 2,
    profile_version_ref: `${ID}@2`,
    model: "Fixture locale",
    provider_kind: "ollama",
    data_locality: "local_only",
    qualification: "required",
  };
  return new FixtureTransport({
    queries: {
      ListProjects: reply([]),
      GetDaemonStatus: reply({ authority_generation: ID, revision: 1 }),
      ReadSettings: () => reply({ revision: 17, chat_default_profile: defaultProfile }),
      ListProviderProfiles: reply({ profiles: [profile], next_after_profile_id: null }),
      GetProviderProfile: () =>
        reply({
          ...profile,
          configuration_receipt_id: ID,
          configuration_digest: "hash-config",
          observations: probe
            ? [
                {
                  probe_id: probe,
                  phase: "inventory",
                  status: "inventory_observed",
                  result_ref: "result",
                  observed_at_ms: 1796423798535,
                  inventory: { models: [{ name: "fixture-qwen", details: null }] },
                },
              ]
            : [],
          latest_probe_outcome: probe
            ? {
                probe_id: probe,
                phase: "inventory",
                state: "ended",
                outcome: "succeeded",
                observed_at_ms: 1796423798535,
              }
            : {
                probe_id: ID,
                ...previousProbe,
              },
        }),
      ReadPolicySummary: reply({
        provider_probe_mandates: hasMandate
          ? [
              {
                mandate_ref: MANDATE,
                principal_id: "user",
                scope_kind: "global",
                scope_id: "global",
                profile_id: ID,
                profile_version: 2,
                configuration_digest: "hash-config",
                phase: "inventory",
                status: "active",
                locality: "local_only",
                limits: { timeout_ms: 2000 },
              },
            ]
          : [],
      }),
    },
    commands: {
      SetSettings: (command: GuiCommandInput) => {
        defaultProfile = {
          profile_id: ID,
          profile_version: 2,
          configuration_digest: "hash-config",
        };
        return {
          receipt_id: ID,
          command_id: command.command_id,
          aggregate_id: command.aggregate_id,
          new_revision: 18,
          state: "completed",
          result_ref: null,
          event_cursor: { stream_id: ID, sequence: 1 },
          accepted_at: "2026-12-05T05:30:00Z",
          operation_id: null,
        };
      },
      TestProviderProfile: (command: GuiCommandInput) => {
        probe = command.aggregate_id;
        return {
          receipt_id: ID,
          command_id: command.command_id,
          aggregate_id: command.aggregate_id,
          new_revision: 1,
          state: "completed",
          result_ref: null,
          event_cursor: { stream_id: ID, sequence: 1 },
          accepted_at: "2026-12-05T05:30:00Z",
          operation_id: null,
        };
      },
    },
  });
}
describe("F-05 actions directes des profils", () => {
  it("enregistre la version par défaut à la révision lue et attend sa relecture sans modifier la qualification", async () => {
    const user = userEvent.setup();
    const transport = setup(true);
    render(<ProviderProfilesPanel transport={transport} />);
    const button = await screen.findByRole("button", { name: "Définir Fixture locale par défaut" });
    await screen.findByText("Sonde refusée");
    transport.hold("ReadSettings");
    await user.click(button);
    expect(transport.commands("SetSettings")[0]?.request).toMatchObject({
      project_id: null,
      aggregate_id: ID,
      expected_revision: 17,
      payload: {
        scope_kind: "user",
        scope_id: "default",
        patch: { chat_default_profile: { operation: "set", profile_id: ID, profile_version: 2 } },
      },
    });
    expect(screen.queryByText("Par défaut pour cette portée")).not.toBeInTheDocument();
    await act(() => transport.release("ReadSettings"));
    expect(await screen.findByText("Par défaut pour cette portée")).toBeVisible();
    expect(screen.getByText("Qualification requise")).toBeVisible();
    expect(screen.queryByText("Prêt")).not.toBeInTheDocument();
    expect(transport.commands("TestProviderProfile")).toHaveLength(0);
  });
  it("affiche le refus expliqué sur la ligne puis lance l’inventaire réel sous le mandat exact en un clic", async () => {
    const user = userEvent.setup();
    const transport = setup(true);
    render(<ProviderProfilesPanel transport={transport} />);
    expect(await screen.findByText("Sonde refusée")).toBeVisible();
    expect(screen.getByText(/attesté comme local/)).toBeVisible();
    const button = screen.getByRole("button", { name: "Tester Fixture locale" });
    await user.click(button);
    expect(transport.commands("TestProviderProfile")).toHaveLength(1);
    expect(transport.commands("TestProviderProfile")[0]?.request).toMatchObject({
      project_id: null,
      payload: {
        profile_id: ID,
        profile_version: 2,
        phase: "inventory",
        mandate_ref: MANDATE,
        locality: "local_only",
        limits: { timeout_ms: 2000, max_calls: 0, max_output_tokens: 0, max_cost_usd_micros: 0 },
      },
    });
    expect(await screen.findByText("Sonde réussie")).toBeVisible();
    expect(await screen.findByText("Test observé et enregistré.")).toBeVisible();
  });
  it("explique une expiration de sonde sur la ligne et conserve son motif technique dans le détail", async () => {
    const user = userEvent.setup();
    const explanation = "Le délai autorisé pour la sonde est dépassé.";
    const transport = setup(false, {
      phase: "inventory",
      state: "failed",
      outcome: "refused",
      reason: "deadline_expired",
    });
    render(<ProviderProfilesPanel transport={transport} />);

    const profiles = within(await screen.findByRole("list", { name: "Profils configurés" }));
    expect(await profiles.findByText("Sonde refusée")).toBeVisible();
    expect(profiles.getByText(explanation)).toBeVisible();
    await user.click(profiles.getByRole("button", { name: "Actions pour Fixture locale" }));
    await user.click(await screen.findByRole("menuitem", { name: "Détails" }));

    const latestProbe = within(await screen.findByRole("region", { name: "Dernière sonde" }));
    expect(await latestProbe.findByText(explanation)).toBeVisible();
    await user.click(latestProbe.getByText("Motif technique", { selector: "summary" }));
    expect(latestProbe.getByText("deadline_expired", { selector: "code" })).toBeVisible();
    expect(screen.queryByText("Test observé et enregistré.")).not.toBeInTheDocument();
  });
  it("demande une autorisation lorsqu’aucun mandat n’est applicable et ne soumet aucune sonde", async () => {
    const user = userEvent.setup();
    const transport = setup(false);
    render(<ProviderProfilesPanel transport={transport} />);
    await screen.findByText("Sonde refusée");
    await user.click(screen.getByRole("button", { name: "Tester Fixture locale" }));
    expect(await screen.findByText(/Accordez une autorisation de test/)).toBeVisible();
    expect(transport.commands("TestProviderProfile")).toHaveLength(0);
    expect(
      within(screen.getByRole("region", { name: "Dernière sonde" })).getByText("Sonde refusée"),
    ).toBeVisible();
  });
});
