// SPDX-License-Identifier: Apache-2.0

import { render, screen, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { describe, expect, it } from "vitest";
import { ProviderProfilesPanel } from "../components/ProviderProfilesPanel";
import type { QueryResponse } from "../ipc/types";
import { FixtureTransport } from "../test/fixtureTransport";

const profileId = "a9c01f02-0000-4000-8000-000000000221";
const previousId = "a9c01f02-0000-4000-8000-000000000222";
const currentId = "a9c01f02-0000-4000-8000-000000000223";
const now = 1767221280000;
const profile = {
  profile_id: profileId,
  profile_version: 1,
  profile_version_ref: "fixture-version-1",
  model: "Profil local",
  provider_kind: "ollama",
  data_locality: "local_only",
  qualification: "required",
};

function reply(result: unknown): QueryResponse {
  return { request_id: profileId, result };
}

function inventory(probe: string, timestamp: number, names: string[]) {
  return {
    probe_id: probe,
    phase: "inventory",
    status: "inventory_observed",
    result_ref: `provider-probe:${probe}`,
    observed_at_ms: timestamp,
    inventory: { models: names.map((name) => ({ name })) },
  };
}

const oldInventory = inventory(previousId, now - 1000, ["ancien:1b"]);
const currentProbe = {
  probe_id: currentId,
  phase: "inventory",
  state: "ended",
  outcome: "succeeded",
  observed_at_ms: now,
};

async function openProfile(observations: unknown[], latestProbeOutcome: unknown) {
  const user = userEvent.setup();
  const transport = new FixtureTransport({
    queries: {
      ListProjects: reply([]),
      GetDaemonStatus: reply({ authority_generation: profileId }),
      ListProviderProfiles: reply({ profiles: [profile], next_after_profile_id: null }),
      ReadSettings: reply({ revision: 1, chat_default_profile: null }),
      ReadPolicySummary: reply({ provider_probe_mandates: [] }),
      GetProviderProfile: reply({
        ...profile,
        configuration_digest: "sha256:fixture-digest",
        configuration_receipt_id: profileId,
        observations,
        latest_probe_outcome: latestProbeOutcome,
      }),
    },
  });
  render(<ProviderProfilesPanel transport={transport} />);
  await user.click(await screen.findByRole("button", { name: "Actions pour Profil local" }));
  await user.click(await screen.findByRole("menuitem", { name: "Détails" }));
  return within(await screen.findByRole("region", { name: "Dernière sonde" }));
}

describe("F05 · inventaire dans le résultat de la dernière sonde des Paramètres", () => {
  it("nomme les modèles du résultat exact et conserve les observations antérieures", async () => {
    const region = await openProfile(
      [oldInventory, inventory(currentId, now, ["actuel:1b", "actuel:3b"])],
      currentProbe,
    );
    expect(await region.findByText("Sonde réussie")).toBeVisible();
    const models = within(region.getByRole("list", { name: "Modèles observés" }));
    expect(models.getByText("actuel:1b")).toBeVisible();
    expect(models.getByText("actuel:3b")).toBeVisible();
    expect(region.queryByText("ancien:1b")).not.toBeInTheDocument();
    expect(screen.getByText("ancien:1b")).toBeVisible();
    expect(screen.getAllByText("actuel:1b")).toHaveLength(1);
    expect(screen.getAllByText("Inventaire observé")).toHaveLength(2);
  });

  it("indique une liste vide observée dans la dernière sonde", async () => {
    const region = await openProfile([inventory(currentId, now, [])], currentProbe);
    expect(region.getByText("Aucun modèle dans cet inventaire.")).toBeVisible();
  });

  it.each([
    {
      phase: "connect",
      outcome: "refused",
      reason: "inference_locality_unknown",
      label: "Sonde refusée",
    },
    { phase: "generation_probe", outcome: "succeeded", label: "Sonde réussie" },
  ])(
    "laisse l’ancien inventaire dans les observations si la phase récente est $phase",
    async (item) => {
      const { label, ...latest } = item;
      const region = await openProfile([oldInventory], { ...currentProbe, ...latest });
      expect(region.getByText(label)).toBeVisible();
      expect(region.queryByRole("list", { name: "Modèles observés" })).not.toBeInTheDocument();
      expect(screen.getByText("ancien:1b")).toBeVisible();
    },
  );
});
