// SPDX-License-Identifier: Apache-2.0

import { render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeEach, describe, expect, it, vi } from "vitest";
import type { QueryResponse } from "../ipc/types";
import { ChatSpace } from "../spaces/ChatSpace";
import { ChatModelPicker } from "../spaces/chat/ChatModelPicker";
import chatStyles from "../spaces/chat/chat.css?raw";
import { FixtureTransport } from "../test/fixtureTransport";

const projectId = "a9c01f00-0000-4000-8000-000000000001";
const conversationId = "a9c01f00-0000-4000-8000-000000000002";
const profileId = "a9c01f00-0000-4000-8000-000000000003";
const defaultProfileId = "a9c01f00-0000-4000-8000-000000000004";
const firstPageProfileId = "00000000-0000-4000-8000-000000000001";
const at = 1767221280000;
const digest = `sha256:${"a".repeat(64)}`;
const otherDigest = `sha256:${"b".repeat(64)}`;
const profile = {
  profile_id: profileId,
  profile_version: 4,
  profile_version_ref: `provider-profile:${profileId}:4`,
  configuration_digest: digest,
  configuration_receipt_id: "profile-receipt",
  provider_kind: "ollama",
  model: "local-test",
  data_locality: "local_only",
  qualification: "required",
  observations: [],
};

function ok(result: unknown): QueryResponse {
  return { request_id: "chat-model-picker", result };
}

function inventory(probeId: string, observedAt: number, names: string[]) {
  return {
    probe_id: probeId,
    phase: "inventory",
    status: "inventory_observed",
    result_ref: `provider-probe:${probeId}`,
    observed_at_ms: observedAt,
    inventory: { models: names.map((name) => ({ name })) },
  };
}

const latestInventory = {
  probe_id: "a9c01f00-0000-4000-8000-000000000005",
  phase: "inventory",
  state: "ended",
  outcome: "succeeded",
  observed_at_ms: at,
};
const previousInventory = inventory("a9c01f00-0000-4000-8000-000000000006", at - 1000, [
  "ancien:1b",
]);

function renderPicker(transport: FixtureTransport, styles?: string) {
  render(
    <>
      {styles ? <style>{styles}</style> : null}
      <ChatModelPicker
        transport={transport}
        projectId={null}
        newConversation={false}
        writeLocked={false}
        onConfigureModel={vi.fn()}
        onReference={vi.fn()}
        onSelection={vi.fn()}
      />
    </>,
  );
}

async function openPicker(detail: unknown) {
  const user = userEvent.setup();
  const transport = new FixtureTransport({
    queries: {
      ListProviderProfiles: ok({ profiles: [profile], next_after_profile_id: null }),
      GetProviderProfile: ok(detail),
      ReadPolicySummary: ok({ provider_probe_mandates: [] }),
    },
  });
  renderPicker(transport);
  await user.click(await screen.findByRole("button", { name: "Choisir un modèle, local-test" }));
  return { user, dialog: within(screen.getByRole("dialog", { name: "Choisir un modèle" })) };
}

it("laisse le nom du modèle revenir à la ligne dans la pilule", async () => {
  const model = "smollm2:135m-instruct-q4_k_m";
  const selected = { ...profile, model };
  const transport = new FixtureTransport({
    queries: {
      ListProviderProfiles: ok({ profiles: [selected], next_after_profile_id: null }),
      GetProviderProfile: ok(selected),
    },
  });
  renderPicker(transport, chatStyles);
  const picker = await screen.findByRole("button", { name: `Choisir un modèle, ${model}` });
  const name = within(picker).getByText(model, { exact: true });
  const style = window.getComputedStyle(name);
  expect(style.whiteSpace).toBe("normal");
  expect(style.overflowWrap).toBe("anywhere");
  expect(within(picker).getByText("À qualifier")).toBeVisible();
});

describe("F05 · inventaire du profil dans le Chat", () => {
  it("affiche le nombre et les noms observés pour le probe exact", async () => {
    const { user, dialog } = await openPicker({
      ...profile,
      observations: [
        previousInventory,
        inventory(latestInventory.probe_id, at, ["qwen:0.5b", "llama:3b"]),
      ],
      latest_probe_outcome: latestInventory,
    });
    await user.click(await dialog.findByText("2 modèles détectés"));
    expect(dialog.getByText("qwen:0.5b")).toBeVisible();
    expect(dialog.getByText("llama:3b")).toBeVisible();
    expect(dialog.queryByText("ancien:1b")).not.toBeInTheDocument();
  });

  it("affiche une liste vide lorsque le dernier inventaire l’a observée", async () => {
    const { dialog } = await openPicker({
      ...profile,
      observations: [inventory(latestInventory.probe_id, at, [])],
      latest_probe_outcome: latestInventory,
    });
    expect(await dialog.findByText("Aucun modèle détecté")).toBeVisible();
  });

  it.each([
    {
      scenario: "un refus de connexion ultérieur",
      observations: [previousInventory],
      probe: {
        ...latestInventory,
        phase: "connect",
        outcome: "refused",
        reason: "inference_locality_unknown",
      },
      label: "Sonde refusée",
    },
    {
      scenario: "un probe différent",
      observations: [previousInventory],
      probe: latestInventory,
      label: "Sonde réussie",
    },
    {
      scenario: "un horodatage différent",
      observations: [inventory(latestInventory.probe_id, at - 1000, ["ancien:1b"])],
      probe: latestInventory,
      label: "Sonde réussie",
    },
  ])("retire le compte et les noms en cas d’écart avec $scenario", async (item) => {
    const { dialog } = await openPicker({
      ...profile,
      observations: item.observations,
      latest_probe_outcome: item.probe,
    });
    expect(await dialog.findByText(item.label)).toBeVisible();
    expect(dialog.queryByText(/modèles? détectés?/)).not.toBeInTheDocument();
    expect(dialog.queryByText("ancien:1b")).not.toBeInTheDocument();
  });
});

describe("profil du fil Chat restauré", () => {
  beforeEach(() => {
    window.sessionStorage.clear();
  });

  it.each([
    { scope: "projet", profileProject: projectId, listed: true },
    { scope: "personnel", profileProject: null, listed: true },
    { scope: "personnel hors page", profileProject: null, listed: false },
  ])(
    "conserve le profil $scope épinglé malgré une autre préférence et une version récente",
    async ({ profileProject, listed }) => {
      const user = userEvent.setup();
      window.sessionStorage.setItem(`unleash.chat.thread.${projectId}`, conversationId);
      const currentVersion = {
        ...profile,
        provider_kind: "openai",
        model: "local-test-version-4",
        data_locality: "approved_remote",
        qualification: "qualified",
      };
      const defaultProfile = {
        ...profile,
        profile_id: defaultProfileId,
        profile_version_ref: `provider-profile:${defaultProfileId}:4`,
        model: "nouvelles-conversations",
        configuration_digest: otherDigest,
      };
      const transport = new FixtureTransport({
        queries: {
          ListProviderProfiles: ({ project_id }) =>
            ok({
              profiles: [
                ...(listed && project_id === profileProject ? [currentVersion] : []),
                ...(!listed && project_id === profileProject
                  ? [
                      {
                        ...profile,
                        profile_id: firstPageProfileId,
                        profile_version_ref: "first-page",
                      },
                    ]
                  : []),
                ...(project_id === projectId ? [defaultProfile] : []),
              ],
              next_after_profile_id:
                !listed && project_id === profileProject ? firstPageProfileId : null,
            }),
          ReadSettings: ok({
            chat_default_profile: {
              profile_id: defaultProfileId,
              profile_version: 4,
              configuration_digest: otherDigest,
            },
          }),
          GetProviderProfile: ({ project_id, payload }) => {
            if (project_id !== profileProject || payload.profile_id !== profileId) {
              throw Object.assign(new Error("Profil indisponible"), { code: "NotFoundOrHidden" });
            }
            return ok({
              ...profile,
              profile_version: payload.profile_version,
              profile_version_ref: `provider-profile:${profileId}:${String(payload.profile_version)}`,
            });
          },
          ListConversations: ok({ items: [] }),
          GetConversation: ok({
            conversation: {
              conversation_id: conversationId,
              project_id: projectId,
              title: "Un fil épinglé",
              state: "open",
              revision: 3,
              created_at_ms: at,
              updated_at_ms: at,
            },
            messages: [
              {
                message_id: conversationId,
                author: "operator",
                body: "Ancienne question",
                created_at_ms: at,
                attachments: [],
              },
            ],
            next_cursor: null,
            assistant_turns: [
              {
                turn_id: "turn",
                message_id: conversationId,
                invocation_id: "invocation",
                state: "failed",
                profile_id: profileId,
                profile_version: 3,
                model_id: "local-test-version-3",
                data_locality: "local_only",
              },
            ],
          }),
        },
      });
      render(<ChatSpace transport={transport} projectId={projectId} onConfigureModel={vi.fn()} />);

      await screen.findByRole("button", { name: "Choisir un modèle, local-test-version-3" });
      await user.type(screen.getByRole("textbox", { name: "Votre question" }), "La suite du fil");
      await waitFor(() => {
        expect(screen.getByRole("button", { name: "Envoyer" })).toBeEnabled();
      });
      expect(transport.queries("GetProviderProfile").at(-1)?.request).toEqual({
        project_id: profileProject,
        payload: { profile_id: profileId, profile_version: 3 },
      });
      expect(transport.queries("ReadSettings")).toHaveLength(0);
      expect(transport.commands("SendHumanMessage")).toHaveLength(0);

      await user.click(
        screen.getByRole("button", { name: "Choisir un modèle, local-test-version-3" }),
      );
      const dialog = within(screen.getByRole("dialog", { name: "Choisir un modèle" }));
      expect(
        await dialog.findByText("Profil du fil · Local uniquement · À qualifier"),
      ).toBeVisible();
    },
  );
});
