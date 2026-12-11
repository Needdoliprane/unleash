// SPDX-License-Identifier: Apache-2.0

import { render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeEach, describe, expect, it, vi } from "vitest";
import type { CommandReceipt, GuiCommandInput, QueryResponse } from "../ipc/types";
import { ChatSpace } from "../spaces/ChatSpace";
import { FixtureTransport } from "../test/fixtureTransport";

const alpha = "c50acd00-0000-4000-8000-000000000001";
const beta = "c50acd00-0000-4000-8000-000000000002";
const thread = "c50acd00-0000-4000-8000-000000000003";
const digest = "sha256:dcef826168347ba9ece5e47f0dc93a910256a87cf48fd79d900999635dc2615c2";
const stream = "c50acd00-0000-4000-8000-000000000004";
const profileId = "c50acd00-0000-4000-8000-000000000005";
const profileRef = "configured-profile:exact-version";
const personalId = "c50acd00-0000-4000-8000-000000000006";
const at = 1_767_221_280_000;

function ok(result: unknown): QueryResponse {
  return { request_id: "fixture-chat", watermark: { stream_id: stream, sequence: 10 }, result };
}

function conversation(id: string, projectId: string, revision = 1, title = "", missionId?: string) {
  return {
    conversation_id: id,
    project_id: projectId,
    title,
    ...(missionId ? { mission_id: missionId } : {}),
    state: "open",
    revision,
    created_at_ms: at,
    updated_at_ms: at,
  };
}

function completed(input: GuiCommandInput): CommandReceipt {
  return {
    receipt_id: input.command_id,
    command_id: input.command_id,
    accepted_at: "2026-01-01T10:00:00Z",
    aggregate_id: input.aggregate_id,
    new_revision: input.expected_revision + 1,
    operation_id: null,
    state: "completed",
    event_cursor: { stream_id: stream, sequence: 11 },
    result_ref: "message:" + input.command_id,
  };
}

function chatFixture(missionId?: string) {
  const submitted: GuiCommandInput[] = [];
  const profile = {
    profile_id: profileId,
    profile_version: 3,
    profile_version_ref: profileRef,
    provider_kind: "ollama",
    model: "modèle de test",
    data_locality: "local_only",
    qualification: "required",
  };
  const personalProfile = {
    ...profile,
    profile_id: personalId,
    profile_version: 2,
    profile_version_ref: "personal-profile:exact-version",
    model: "modèle personnel",
    provider_kind: "lmstudio",
    data_locality: "approved_remote",
  };
  const transport = new FixtureTransport({
    queries: {
      ListConversations: ok({ items: [] }),
      ReadSettings: ok({ chat_default_profile: null }),
      SearchConversations: ok({
        items: [conversation(thread, beta, 7, "Mission de recette", missionId)],
      }),
      GetConversation: ({ project_id, payload }) => {
        const aggregateId = String(payload.conversation_id);
        const messages = submitted.filter((command) => command.aggregate_id === aggregateId);
        return ok({
          conversation: conversation(
            aggregateId,
            project_id ?? alpha,
            messages.length || 7,
            messages.length ? "" : "Mission de recette",
            missionId,
          ),
          messages: messages.map(({ command_id, payload }) => ({
            message_id: command_id,
            author: "operator",
            body: payload.body,
            command_receipt_id: command_id,
            attachments: payload.attachments ?? [],
            created_at_ms: at,
          })),
        });
      },
      ListProviderProfiles: ({ project_id }) =>
        ok({
          profiles: project_id === alpha ? [profile] : project_id === null ? [personalProfile] : [],
          next_after_profile_id: null,
        }),
      GetProviderProfile: ({ project_id }) =>
        ok({
          ...(project_id === null ? personalProfile : profile),
          configuration_digest: digest,
          configuration_receipt_id: "receipt-profile",
          observations: [],
        }),
      ListProjects: ok([
        { project_id: alpha, name: "Alpha" },
        { project_id: beta, name: "Bêta" },
      ]),
      ListWorkflows: ok({ items: [] }),
      SearchSkills: ok({ items: [] }),
      SearchKnowledge: ok({ items: [] }),
    },
    commands: {
      SendHumanMessage: (input) => {
        submitted.push(input);
        return completed(input);
      },
    },
  });
  return { transport, submitted };
}

describe("ChatSpace", () => {
  beforeEach(() => {
    window.sessionStorage.clear();
  });
  it("crée un fil au premier envoi, lit le message et reprend à la révision du fil", async () => {
    const { transport, submitted } = chatFixture();
    const user = userEvent.setup();
    render(<ChatSpace transport={transport} projectId={alpha} onConfigureModel={vi.fn()} />);
    const textbox = screen.getByRole("textbox", { name: "Votre question" });
    await user.type(textbox, "Quel est le prochain jalon ?");
    await user.keyboard("{Shift>}{Enter}{/Shift}");
    await user.keyboard("Je termine la préparation.");
    expect(textbox).toHaveValue("Quel est le prochain jalon ?\nJe termine la préparation.");
    expect(submitted).toHaveLength(0);

    await user.keyboard("{Enter}");
    await waitFor(() => {
      expect(
        screen.getByText("Quel est le prochain jalon ? Je termine la préparation."),
      ).toBeVisible();
    });
    const first = submitted[0];
    expect(first).toMatchObject({
      project_id: alpha,
      expected_revision: 0,
      payload: {
        body: "Quel est le prochain jalon ?\nJe termine la préparation.",
        audience: "project",
      },
    });
    expect(transport.queries("GetConversation").at(-1)?.request).toMatchObject({
      project_id: alpha,
      payload: { conversation_id: first?.aggregate_id },
    });
    expect(screen.getByText("Message enregistré.")).toBeVisible();

    await user.type(textbox, "Et ce test ?");
    await user.keyboard("{Enter}");
    await screen.findByText("Et ce test ?");
    expect(submitted[1]).toMatchObject({
      aggregate_id: first?.aggregate_id,
      expected_revision: 1,
      payload: { body: "Et ce test ?" },
    });
    expect(submitted[1]?.command_id).not.toBe(first?.command_id);
  });

  it("charge le profil exact et engage la réponse IA avec la référence jointe", async () => {
    const { transport, submitted } = chatFixture();
    const user = userEvent.setup();
    render(<ChatSpace transport={transport} projectId={alpha} onConfigureModel={vi.fn()} />);
    await user.click(
      await screen.findByRole("button", { name: /Choisir un modèle, modèle de test/ }),
    );
    const field = await screen.findByRole("combobox", { name: "Profil de modèle" });
    expect(field).toBeVisible();
    await user.click(await screen.findByRole("button", { name: "Citer ce profil" }));
    expect(
      transport.queries("ListProviderProfiles").map(({ request }) => request.project_id),
    ).toEqual(expect.arrayContaining([alpha, null]));
    expect(transport.queries("GetProviderProfile").at(-1)?.request).toMatchObject({
      project_id: alpha,
      payload: { profile_id: profileId, profile_version: 3 },
    });
    await user.type(
      screen.getByRole("textbox", { name: "Votre question" }),
      "Quel est ce modèle ?",
    );
    await user.click(screen.getByRole("button", { name: "Envoyer" }));
    await screen.findByText("Quel est ce modèle ?");
    expect(submitted[0]?.payload).toMatchObject({
      body: "Quel est ce modèle ?",
      attachments: [{ kind: "provider_profile", id: profileRef, digest }],
      assistant_request: {
        profile_id: profileId,
        profile_version: 3,
        model_policy: "allowed_bounded",
      },
    });
    expect(transport.commands("SetSettings")).toHaveLength(0);
    expect(transport.commands("TestProviderProfile")).toHaveLength(0);
    expect(screen.queryByText("Réponse automatique indisponible pour ce fil.")).toBeNull();
  });

  it("relit la version personnelle exacte quand le choix change", async () => {
    const { transport } = chatFixture();
    const user = userEvent.setup();
    render(<ChatSpace transport={transport} projectId={alpha} onConfigureModel={vi.fn()} />);
    await user.click(
      await screen.findByRole("button", { name: /Choisir un modèle, modèle de test/ }),
    );
    const field = await screen.findByRole("combobox", { name: "Profil de modèle" });
    await screen.findByRole("button", { name: "Citer ce profil" });
    expect(field).toHaveValue("modèle de test");
    expect(screen.getByText("Ollama · serveur · Local uniquement · À qualifier")).toBeVisible();
    await user.click(screen.getByRole("button", { name: "Afficher les choix Profil de modèle" }));
    await user.click(await screen.findByRole("option", { name: /modèle personnel/ }));
    expect(field).toHaveValue("modèle personnel");
    expect(
      await screen.findByText(
        "LM Studio · serveur · Distant autorisé (cloud possible) · À qualifier",
      ),
    ).toBeVisible();
    expect(transport.queries("GetProviderProfile").at(-1)?.request).toMatchObject({
      project_id: null,
      payload: { profile_id: personalId, profile_version: 2 },
    });
    expect(transport.commands("SendHumanMessage")).toHaveLength(0);
    expect(transport.commands("SetSettings")).toHaveLength(0);
  });

  it("recherche l’historique dans le projet choisi et protège le brouillon lors d’un changement", async () => {
    const { transport } = chatFixture();
    const user = userEvent.setup();
    const configure = vi.fn();
    const { rerender } = render(
      <ChatSpace transport={transport} projectId={alpha} onConfigureModel={configure} />,
    );
    await user.type(screen.getByRole("textbox", { name: "Votre question" }), "Brouillon Alpha");
    rerender(<ChatSpace transport={transport} projectId={beta} onConfigureModel={configure} />);
    expect(screen.getByRole("textbox", { name: "Votre question" })).toHaveValue("");
    await user.click(screen.getByRole("button", { name: "Historique" }));
    await user.type(
      screen.getByRole("searchbox", { name: "Rechercher une conversation" }),
      "recette",
    );
    const result = await screen.findByRole("button", { name: /Mission de recette/ });
    await user.click(result);
    expect(transport.queries("SearchConversations").at(-1)?.request).toMatchObject({
      project_id: beta,
      payload: { query: "recette" },
    });
    await waitFor(() => {
      expect(transport.queries("GetConversation").at(-1)?.request).toMatchObject({
        project_id: beta,
        payload: { conversation_id: thread },
      });
    });
  });

  it("garde un fil de mission en lecture seule et focalise un nouveau brouillon sur demande", async () => {
    const { transport } = chatFixture("c50acd00-0000-4000-8000-000000000007");
    const user = userEvent.setup();
    const props = { transport, projectId: beta, onConfigureModel: vi.fn() };
    const { rerender } = render(<ChatSpace {...props} />);
    await user.click(screen.getByRole("button", { name: "Historique" }));
    await user.type(
      screen.getByRole("searchbox", { name: "Rechercher une conversation" }),
      "recette",
    );
    await user.click(await screen.findByRole("button", { name: /Mission de recette/ }));
    expect(await screen.findByRole("heading", { name: "Mission de recette" })).toBeVisible();
    expect(screen.getByText("Poursuivez ce fil depuis Missions.")).toBeVisible();
    expect(screen.queryByRole("textbox", { name: "Votre question" })).toBeNull();
    expect(transport.commands("SendHumanMessage")).toHaveLength(0);

    rerender(<ChatSpace {...props} active={false} />);
    rerender(<ChatSpace {...props} composeRequest={1} />);
    expect(await screen.findByRole("heading", { name: "Poser une question" })).toBeVisible();
    const textbox = screen.getByRole("textbox", { name: "Votre question" });
    expect(textbox).toHaveFocus();
    await user.click(screen.getByRole("button", { name: "Historique" }));
    rerender(<ChatSpace {...props} composeRequest={1} active={false} />);
    rerender(<ChatSpace {...props} composeRequest={1} />);
    expect(textbox).not.toHaveFocus();
    rerender(<ChatSpace {...props} projectId={alpha} composeRequest={1} />);
    expect(screen.getByRole("textbox", { name: "Votre question" })).not.toHaveFocus();
  });

  it("ouvre les suggestions @ au clavier et transmet la référence typée choisie", async () => {
    const { transport, submitted } = chatFixture();
    const user = userEvent.setup();
    render(<ChatSpace transport={transport} projectId={alpha} onConfigureModel={vi.fn()} />);
    const textbox = screen.getByRole("textbox", { name: "Votre question" });
    await user.type(textbox, "À vérifier @");
    const picker = await screen.findByRole("dialog", { name: "Ajouter une référence" });
    const input = within(picker).getByRole("combobox", { name: "Rechercher une référence" });
    await user.click(input);
    await user.type(input, "Alpha");
    await user.click(await screen.findByRole("option", { name: /Alpha/ }));
    await waitFor(() => {
      expect(screen.queryByRole("dialog", { name: "Ajouter une référence" })).toBeNull();
    });
    await user.click(screen.getByRole("button", { name: "Envoyer" }));
    await waitFor(() => {
      expect(submitted[0]?.payload).toMatchObject({
        body: "À vérifier",
        attachments: [{ kind: "project", id: alpha }],
      });
    });
  });

  it("conserve l’envoi incertain pendant la navigation et vérifie le reçu exact", async () => {
    const user = userEvent.setup();
    let submission: GuiCommandInput | undefined;
    let readback: "historical" | "expired" | "current" = "historical";
    const transport = new FixtureTransport({
      queries: {
        ListConversations: ok({ items: [] }),
        ReadSettings: ok({ chat_default_profile: null }),
        ListProviderProfiles: ok({
          profiles: [
            {
              profile_id: profileId,
              profile_version: 1,
              profile_version_ref: profileRef,
              provider_kind: "ollama",
              model: "modèle local",
              data_locality: "local_only",
              qualification: "required",
            },
          ],
          next_after_profile_id: null,
        }),
        GetProviderProfile: ok({
          profile_id: profileId,
          profile_version: 1,
          profile_version_ref: profileRef,
          provider_kind: "ollama",
          model: "modèle local",
          data_locality: "local_only",
          qualification: "required",
          configuration_receipt_id: "profile-receipt",
          configuration_digest: digest,
          observations: [],
        }),
        GetCommandReceipt: ({ payload }) => {
          if (!submission || payload.command_id !== submission.command_id) {
            throw new Error("Reçu absent");
          }
          if (readback === "expired") {
            throw Object.assign(new Error("Reçu expiré"), {
              reason_code: "IDEMPOTENCY_WINDOW_EXPIRED",
            });
          }
          return ok({ receipt: completed(submission), lineage_status: readback });
        },
        GetConversation: ({ payload }) =>
          ok({
            conversation: conversation(String(payload.conversation_id), alpha),
            messages: [
              {
                message_id: submission?.command_id ?? thread,
                author: "operator",
                body: "Un message à relire",
                command_receipt_id: submission?.command_id,
                attachments: [],
                created_at_ms: at,
              },
            ],
          }),
      },
      commands: {
        SendHumanMessage: (input) => {
          submission = input;
          throw new Error("Connexion perdue après l’envoi");
        },
      },
    });
    const configure = vi.fn();
    const { rerender } = render(
      <ChatSpace transport={transport} projectId={alpha} onConfigureModel={configure} />,
    );
    const textbox = screen.getByRole("textbox", { name: "Votre question" });
    await user.type(textbox, "Un message à relire");
    await user.keyboard("{Enter}");
    await screen.findByText("Envoi à vérifier.");
    expect(textbox).toHaveValue("Un message à relire");
    expect(screen.getByRole("button", { name: "Envoyer" })).toBeDisabled();
    expect(screen.getByRole("button", { name: /Choisir un modèle/ })).toBeDisabled();
    const callsBeforeHiding = transport.calls.length;
    rerender(
      <ChatSpace
        transport={transport}
        projectId={alpha}
        active={false}
        onConfigureModel={configure}
      />,
    );
    expect(screen.queryByRole("textbox", { name: "Votre question" })).toBeNull();
    expect(transport.calls).toHaveLength(callsBeforeHiding);
    rerender(<ChatSpace transport={transport} projectId={beta} onConfigureModel={configure} />);
    expect(screen.getByRole("textbox", { name: "Votre question" })).toHaveValue("");
    rerender(
      <ChatSpace
        transport={transport}
        projectId={alpha}
        composeRequest={1}
        onConfigureModel={configure}
      />,
    );
    expect(screen.getByRole("textbox", { name: "Votre question" })).toHaveValue(
      "Un message à relire",
    );
    const verify = screen.getByRole("button", { name: "Vérifier l’envoi" });
    await user.click(verify);
    expect(
      await screen.findByText(
        "Le reçu appartient à une lignée précédente. Le brouillon est conservé.",
      ),
    ).toBeVisible();
    readback = "expired";
    await user.click(verify);
    expect(
      await screen.findByText("Le reçu complet a expiré. Le brouillon est conservé."),
    ).toBeVisible();
    expect(screen.getByRole("button", { name: "Envoyer" })).toBeDisabled();
    expect(transport.commands("SendHumanMessage")).toHaveLength(1);
    readback = "current";
    await user.click(verify);
    await screen.findByText("Un message à relire");
    expect(transport.queries("GetCommandReceipt").at(-1)?.request).toMatchObject({
      project_id: alpha,
      payload: { command_id: submission?.command_id },
    });
    expect(transport.commands("SendHumanMessage")).toHaveLength(1);
    expect(textbox).toHaveValue("");
  });

  it("laisse découvrir le compositeur en démo sans présenter de faux reçu", async () => {
    const { transport } = chatFixture();
    const user = userEvent.setup();
    render(
      <ChatSpace transport={transport} projectId={alpha} demoMode onConfigureModel={vi.fn()} />,
    );
    await user.click(screen.getByRole("button", { name: /Faire le point/ }));
    expect(screen.getByRole("textbox", { name: "Votre question" })).not.toHaveValue("");
    expect(screen.getByRole("button", { name: "Envoyer" })).toBeDisabled();
    expect(transport.calls).toHaveLength(0);
  });

  it("ouvre les vrais parcours de workflow et de mission et conserve la question", async () => {
    const { transport } = chatFixture();
    const user = userEvent.setup();
    const onOpenJourney = vi.fn();
    const props = { transport, projectId: alpha, onConfigureModel: vi.fn(), onOpenJourney };
    const { rerender } = render(<ChatSpace {...props} />);
    const textbox = screen.getByRole("textbox", { name: "Votre question" });
    await user.click(screen.getByRole("button", { name: /Faire le point/ }));
    expect(textbox).toHaveValue("Résume l’état de mon projet et les prochaines étapes.");
    await user.click(screen.getByRole("button", { name: "Créer un workflow" }));
    expect(onOpenJourney).toHaveBeenLastCalledWith("workflows");
    rerender(<ChatSpace {...props} active={false} />);
    rerender(<ChatSpace {...props} />);
    expect(textbox).toHaveValue("Résume l’état de mon projet et les prochaines étapes.");
    await user.click(screen.getByRole("button", { name: "Organiser une mission" }));
    expect(onOpenJourney).toHaveBeenLastCalledWith("conversations");
    expect(transport.commands("SendHumanMessage")).toHaveLength(0);
    expect(transport.commands("CreateWorkflowDraft")).toHaveLength(0);
  });

  it("n’expose les sélecteurs de test actifs que sur le panneau de projet courant", async () => {
    const { transport } = chatFixture();
    const user = userEvent.setup();
    const configure = vi.fn();
    const { rerender } = render(
      <ChatSpace transport={transport} projectId={alpha} onConfigureModel={configure} />,
    );
    await user.type(screen.getByTestId("chat-composer-input"), "Brouillon Alpha");
    rerender(<ChatSpace transport={transport} projectId={beta} onConfigureModel={configure} />);
    expect(screen.getAllByTestId("chat-composer-input")).toHaveLength(1);
    expect(screen.getAllByTestId("chat-composer-send")).toHaveLength(1);
    expect(screen.getAllByTestId("chat-export-markdown")).toHaveLength(1);
    expect(screen.getByTestId("chat-composer-input")).toHaveValue("");

    rerender(
      <ChatSpace
        transport={transport}
        projectId={beta}
        active={false}
        onConfigureModel={configure}
      />,
    );
    expect(screen.queryAllByTestId("chat-composer-input")).toHaveLength(0);
    expect(screen.queryAllByTestId("chat-composer-send")).toHaveLength(0);
    expect(screen.queryAllByTestId("chat-export-markdown")).toHaveLength(0);

    rerender(<ChatSpace transport={transport} projectId={alpha} onConfigureModel={configure} />);
    expect(screen.getAllByTestId("chat-composer-input")).toHaveLength(1);
    expect(screen.getByTestId("chat-composer-input")).toHaveValue("Brouillon Alpha");
  });
});
