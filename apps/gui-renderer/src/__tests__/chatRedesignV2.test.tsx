// SPDX-License-Identifier: Apache-2.0

import { act, render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeEach, describe, expect, it, vi } from "vitest";
import type { CommandReceipt, GuiCommandInput, QueryResponse } from "../ipc/types";
import { ChatHistory } from "../spaces/chat/ChatHistory";
import { ChatSpace } from "../spaces/ChatSpace";
import { ChatTurnStatus } from "../spaces/chat/ChatTurnStatus";
import { ChatMessageView } from "../spaces/chat/ChatMessageView";
import {
  assistantTurn,
  chatMessage,
  relativeChatDate,
  operatorUidFromDaemonStatus,
} from "../spaces/chat/chatViews";
import { FixtureTransport } from "../test/fixtureTransport";

describe("T-F014-014 · réponse IA V2", () => {
  beforeEach(() => {
    window.sessionStorage.clear();
  });
  it("rend le Markdown analysé par Rust et permet de copier le code", async () => {
    const user = userEvent.setup();
    const transport = new FixtureTransport({
      markdown: {
        blocks: [
          {
            kind: "heading",
            level: 2,
            children: [{ kind: "text", text: "Votre prochaine étape" }],
          },
          { kind: "code_block", language: "rust", code: "fn main() {}" },
        ],
        total_nodes: 3,
        blocked_raw_html_count: 0,
        blocked_url_count: 0,
        truncated: false,
      },
    });
    const item = chatMessage({
      message_id: "answer",
      author: "assistant",
      body: "## Votre prochaine étape\n```rust\nfn main() {}\n```",
      attachments: [],
      created_at_ms: 1767221280000,
    });
    render(<ChatMessageView item={item} mine={false} transport={transport} />);
    expect(await screen.findByRole("heading", { name: "Votre prochaine étape" })).toBeVisible();
    await user.click(screen.getByRole("button", { name: "Copier le code" }));
    await expect(navigator.clipboard.readText()).resolves.toBe("fn main() {}");
    expect(screen.getByText("Assistant")).toBeVisible();
    expect(transport.calls.filter((call) => call.method === "renderMarkdownAst")).toHaveLength(1);
  });

  it("conserve le texte lorsqu’un rendu Markdown échoue et laisse les liens hostiles inertes", async () => {
    const transport = new FixtureTransport({
      markdown: () => {
        throw new Error("Parser unavailable");
      },
    });
    const item = chatMessage({
      message_id: "answer",
      author: "assistant",
      body: "<script>alert(1)</script>",
      attachments: [],
      created_at_ms: 1767221280000,
    });
    render(<ChatMessageView item={item} mine={false} transport={transport} />);
    expect(
      await screen.findByText("Mise en forme indisponible. Texte intégral conservé."),
    ).toBeVisible();
    expect(screen.getByText("<script>alert(1)</script>")).toBeVisible();
    expect(document.querySelector("script")).toBeNull();
  });
});

const project = "c50acd00-0000-4000-8000-000000000001";
const conversationId = "c50acd00-0000-4000-8000-000000000002";
const profileId = "c50acd00-0000-4000-8000-000000000003";
const invocationId = "c50acd00-0000-4000-8000-000000000004";
const profileDigest = "sha256:dcef826168347ba9ece5e47f0dc93a910256a87cf48fd79d900999635dc2615c2";
const profile = {
  profile_id: profileId,
  profile_version: 4,
  profile_version_ref: "exact-profile:4",
  provider_kind: "ollama",
  model: "local-test",
  qualification: "required",
  data_locality: "local_only",
  configuration_digest: profileDigest,
  configuration_receipt_id: "profile-receipt",
  observations: [],
};
const at = 1767221280000;

function ok(result: unknown): QueryResponse {
  return { request_id: "v2-chat", watermark: { stream_id: project, sequence: 10 }, result };
}

function receipt(input: GuiCommandInput): CommandReceipt {
  return {
    command_id: input.command_id,
    aggregate_id: input.aggregate_id,
    receipt_id: input.command_id,
    accepted_at: "2026-01-01T10:00:00Z",
    new_revision: input.expected_revision + 1,
    operation_id: null,
    state: "completed",
    result_ref: "message:" + input.command_id,
    event_cursor: { stream_id: project, sequence: 11 },
  };
}

function turn(state = "succeeded", messageId = conversationId) {
  return {
    turn_id: "turn",
    message_id: messageId,
    response_message_id: "assistant-message",
    invocation_id: invocationId,
    attempt_id: "attempt",
    state,
    profile_id: profileId,
    profile_version: 4,
    model_id: "local-test",
    data_locality: "local_only",
    observed_locality: "local",
    latency_ms: 1250,
    input_tokens: 8,
    output_tokens: 21,
  };
}

function conversation(id: string) {
  return {
    conversation_id: id,
    project_id: project,
    title: "Une vraie question",
    state: "open",
    revision: 3,
    created_at_ms: at,
    updated_at_ms: at,
  };
}

function profileQueries() {
  return {
    ListProviderProfiles: ({ project_id }: { project_id?: string | null }) =>
      ok({ profiles: project_id === project ? [profile] : [], next_after_profile_id: null }),
    GetProviderProfile: ok(profile),
    ListConversations: ok({ items: [] }),
    ReadSettings: ok({ chat_default_profile: null }),
  };
}

describe("T-F014-004 · conversation IA réelle projetée", () => {
  beforeEach(() => {
    window.sessionStorage.clear();
  });

  it("engage la version exacte, attend la réponse du daemon puis restaure le fil et sa provenance", async () => {
    const user = userEvent.setup();
    let sent: GuiCommandInput | null = null;
    const transport = new FixtureTransport({
      queries: {
        ...profileQueries(),
        GetConversation: ({ payload }) =>
          ok({
            conversation: conversation(String(payload.conversation_id)),
            messages: [
              {
                message_id: sent?.command_id ?? conversationId,
                author: "uid:0",
                body: "Une vraie question",
                created_at_ms: at,
                attachments: [],
              },
              {
                message_id: "other-operator-message",
                author: "uid:501",
                body: "Question d’un autre auteur",
                created_at_ms: at,
                attachments: [],
              },
              {
                message_id: "assistant-message",
                author: "assistant",
                body: "Réponse provenant du daemon",
                created_at_ms: at,
                attachments: [],
                scheduled_invocation_id: invocationId,
              },
            ],
            assistant_turns: [turn("succeeded", sent?.command_id)],
          }),
      },
      commands: {
        SendHumanMessage: (input) => {
          sent = input;
          return receipt(input);
        },
      },
      markdown: {
        blocks: [
          { kind: "paragraph", children: [{ kind: "text", text: "Réponse provenant du daemon" }] },
        ],
        total_nodes: 2,
        blocked_raw_html_count: 0,
        blocked_url_count: 0,
        truncated: false,
      },
    });
    transport.hold("GetConversation");
    const onOpenJourney = vi.fn();
    const props = {
      transport,
      projectId: project,
      operatorUid: 0,
      onConfigureModel: vi.fn(),
      onOpenJourney,
    };
    const first = render(<ChatSpace {...props} />);
    await user.type(screen.getByRole("textbox", { name: "Votre question" }), "Une vraie question");
    await user.click(screen.getByRole("button", { name: "Envoyer" }));
    await screen.findByText("Message enregistré.");
    expect(transport.commands("SendHumanMessage")[0]?.request.payload).toMatchObject({
      assistant_request: {
        profile_id: profileId,
        profile_version: 4,
        model_policy: "allowed_bounded",
      },
    });
    expect(screen.queryByText("Réponse provenant du daemon")).toBeNull();
    await act(() => transport.release("GetConversation"));
    await waitFor(() => {
      expect(screen.getByText("Réponse provenant du daemon")).toBeVisible();
    });
    const provenance = screen.getByLabelText("Provenance de la réponse");
    expect(within(provenance).getByText("local-test")).toBeVisible();
    expect(within(provenance).getByText("Local observé")).toBeVisible();
    expect(within(provenance).getByText("1,3 s")).toBeVisible();
    expect(within(provenance).getByText("21 jetons en sortie")).toBeVisible();
    await user.click(screen.getByRole("button", { name: "Transformer en workflow" }));
    expect(onOpenJourney).toHaveBeenLastCalledWith("workflows", {
      intent: "Réponse provenant du daemon",
      sourceMessageId: "assistant-message",
    });
    expect(transport.commands("CreateWorkflowDraft")).toHaveLength(0);
    first.unmount();
    render(<ChatSpace {...props} />);
    await waitFor(() => {
      expect(screen.getByText("Réponse provenant du daemon")).toBeVisible();
    });
    expect(screen.getByText("Vous")).toBeVisible();
    expect(screen.getByText("Participant")).toBeVisible();
    expect(
      screen.getByText("Une vraie question", { selector: ".chat-message-body" }).closest("article"),
    ).toHaveAttribute("data-mine", "true");
    expect(screen.getByText("Question d’un autre auteur").closest("article")).toHaveAttribute(
      "data-mine",
      "false",
    );
    expect(transport.commands("SendHumanMessage")).toHaveLength(1);
  });

  it("accepte l’UID zéro et garde un auteur non identifié comme participant", () => {
    expect(operatorUidFromDaemonStatus({ owner_uid: 0 })).toBe(0);
    expect(operatorUidFromDaemonStatus({})).toBeNull();
    expect(operatorUidFromDaemonStatus({ owner_uid: "0" })).toBeNull();
    render(
      <ChatMessageView
        item={chatMessage({
          message_id: conversationId,
          author: "uid:0",
          body: "Texte sans identité courante",
          created_at_ms: at,
          attachments: [],
        })}
        mine={false}
        transport={new FixtureTransport()}
        operatorUid={null}
      />,
    );
    expect(screen.getByText("Participant")).toBeVisible();
    expect(screen.getByText("Texte sans identité courante").closest("article")).toHaveAttribute(
      "data-mine",
      "false",
    );
  });

  it("demande l’arrêt à la révision relue et attend la confirmation durable", async () => {
    const user = userEvent.setup();
    const onRefresh = vi.fn();
    const transport = new FixtureTransport({
      queries: { GetInvocation: ok({ invocation_id: invocationId, revision: 7 }) },
      commands: { RequestInterruption: receipt },
    });
    const props = {
      turn: assistantTurn(turn("running")),
      transport,
      projectId: project,
      onRefresh,
      onRetry: vi.fn(),
    };
    const { rerender } = render(<ChatTurnStatus {...props} />);
    await user.click(screen.getByRole("button", { name: "Arrêter" }));
    expect(
      await screen.findByText("Arrêt demandé. En attente de confirmation du service local."),
    ).toBeVisible();
    expect(transport.commands("RequestInterruption")[0]?.request).toMatchObject({
      aggregate_id: invocationId,
      expected_revision: 7,
      project_id: project,
      payload: { target_kind: "invocation", target_id: invocationId },
    });
    expect(screen.queryByText("Génération arrêtée")).toBeNull();
    rerender(<ChatTurnStatus {...props} turn={assistantTurn(turn("cancelled"))} />);
    expect(screen.getByText("Génération arrêtée")).toBeVisible();
  });

  it("conserve le brouillon lors d’un refus de politique et affiche l’erreur du daemon", async () => {
    const user = userEvent.setup();
    const transport = new FixtureTransport({
      queries: profileQueries(),
      commands: {
        SendHumanMessage: () => {
          throw Object.assign(new Error("Les appels modèle sont interdits pour ce projet."), {
            code: "CapabilityDenied",
            reason_code: "MODEL_CALLS_FORBIDDEN",
            message: "Les appels modèle sont interdits pour ce projet.",
            retry_class: "never",
          });
        },
      },
    });
    render(<ChatSpace transport={transport} projectId={project} onConfigureModel={vi.fn()} />);
    const composer = screen.getByRole("textbox", { name: "Votre question" });
    await user.type(composer, "Question refusée");
    await user.click(screen.getByRole("button", { name: "Envoyer" }));
    expect(await screen.findByText("Le message a été refusé.")).toBeVisible();
    expect(composer).toHaveValue("Question refusée");
    expect(screen.queryByText("Assistant")).toBeNull();
    expect(transport.commands("SendHumanMessage")).toHaveLength(1);
  });

  it("relit les tours en cours puis s’arrête de sonder à leur état terminal", async () => {
    window.sessionStorage.setItem(`unleash.chat.thread.${project}`, conversationId);
    let reads = 0;
    const transport = new FixtureTransport({
      queries: {
        ...profileQueries(),
        GetConversation: () => {
          reads++;
          return ok({
            conversation: conversation(conversationId),
            messages: [
              {
                message_id: conversationId,
                author: "operator",
                body: "Question en cours",
                created_at_ms: at,
                attachments: [],
              },
            ],
            assistant_turns: [turn(reads < 2 ? "running" : "cancelled")],
          });
        },
      },
    });
    const rendered = render(
      <ChatSpace transport={transport} projectId={project} onConfigureModel={vi.fn()} />,
    );
    expect(await screen.findByText("L’assistant prépare sa réponse")).toBeVisible();
    expect(await screen.findByText("Génération arrêtée", {}, { timeout: 2500 })).toBeVisible();
    expect(reads).toBe(2);
    rendered.unmount();
  });

  it("n’offre aucun renvoi aveugle d’une génération dont le résultat est inconnu", () => {
    const transport = new FixtureTransport();
    render(
      <ChatTurnStatus
        turn={assistantTurn(turn("outcome_unknown"))}
        transport={transport}
        projectId={project}
        onRefresh={vi.fn()}
        onRetry={vi.fn()}
      />,
    );
    expect(screen.getByText("Vérifiez le résultat avant tout nouvel envoi.")).toBeVisible();
    expect(screen.queryByRole("button", { name: "Réessayer" })).toBeNull();
    expect(transport.calls).toHaveLength(0);
  });

  it("explique la limite de jetons sans relancer la génération", () => {
    const transport = new FixtureTransport();
    const onRetry = vi.fn();
    render(
      <ChatTurnStatus
        turn={assistantTurn({ ...turn("failed"), reason: "conversation_output_truncated" })}
        transport={transport}
        projectId={project}
        onRefresh={vi.fn()}
        onRetry={onRetry}
      />,
    );
    expect(screen.getByText("La réponse a atteint la limite de jetons.")).toBeVisible();
    expect(screen.getByText("conversation_output_truncated")).not.toBeVisible();
    expect(transport.calls).toHaveLength(0);
    expect(onRetry).not.toHaveBeenCalled();
  });

  it("explique le refus de localité et réserve son code aux détails techniques", () => {
    render(
      <ChatTurnStatus
        turn={assistantTurn({ ...turn("failed"), reason: "inference_locality_unknown" })}
        transport={new FixtureTransport()}
        projectId={project}
        onRefresh={vi.fn()}
        onRetry={vi.fn()}
      />,
    );
    expect(
      screen.getByText(
        "Le serveur n’a pas pu être attesté comme local. La génération a été bloquée.",
      ),
    ).toBeVisible();
    expect(screen.getByText("inference_locality_unknown")).not.toBeVisible();
  });

  it("qualifie en un clic avec un mandat exact et affiche seulement le résultat relu", async () => {
    const user = userEvent.setup();
    let completedProbe: string | null = null;
    let pendingReads = 0;
    const mandate = {
      mandate_ref: "provider-mandate:inventory",
      principal_id: "operator",
      scope_kind: "project",
      scope_id: project,
      profile_id: profileId,
      profile_version: 4,
      configuration_digest: profileDigest,
      phase: "inventory",
      status: "active",
      locality: "local_only",
      limits: { timeout_ms: 12000 },
    };
    const transport = new FixtureTransport({
      queries: {
        ...profileQueries(),
        ReadPolicySummary: ok({ provider_probe_mandates: [mandate] }),
        GetProviderProfile: () => {
          if (completedProbe) pendingReads += 1;
          return ok({
            ...profile,
            latest_probe_outcome: completedProbe
              ? {
                  probe_id: completedProbe,
                  phase: "inventory",
                  state: pendingReads === 1 ? "running" : "succeeded",
                  outcome: pendingReads === 1 ? "pending" : "succeeded",
                  observed_at_ms: at,
                }
              : null,
          });
        },
      },
      commands: {
        TestProviderProfile: (input) => {
          completedProbe = input.aggregate_id;
          return receipt(input);
        },
      },
    });
    render(<ChatSpace transport={transport} projectId={project} onConfigureModel={vi.fn()} />);
    await user.click(await screen.findByRole("button", { name: /Choisir un modèle, local-test/ }));
    expect(await screen.findByText("Aucune sonde enregistrée.")).toBeVisible();
    const qualify = screen.getByRole("button", { name: "Qualifier ce modèle" });
    await waitFor(() => {
      expect(qualify).toBeEnabled();
    });
    await user.click(qualify);
    await waitFor(() => {
      expect(transport.commands("TestProviderProfile")).toHaveLength(1);
    });
    expect(transport.commands("TestProviderProfile")[0]?.request.payload).toMatchObject({
      profile_id: profileId,
      profile_version: 4,
      phase: "inventory",
      mandate_ref: mandate.mandate_ref,
      locality: "local_only",
      limits: { max_calls: 0, max_output_tokens: 0 },
    });
    expect(await screen.findByText("Sonde en cours")).toBeVisible();
    expect(await screen.findByText("Sonde réussie", {}, { timeout: 3500 })).toBeVisible();
    expect(pendingReads).toBeGreaterThanOrEqual(2);
    expect(transport.commands("SetPolicy")).toHaveLength(0);
  });

  it("évite le doublon titre-aperçu et conserve le dernier message distinct dans l’historique", async () => {
    const transport = new FixtureTransport({
      queries: {
        ListConversations: ok({
          items: [
            {
              ...conversation(conversationId),
              title: "Première question",
              last_message_preview: "Première question",
            },
            {
              ...conversation("other-thread"),
              title: "Autre question",
              last_message_preview: "Réponse distincte",
            },
          ],
        }),
      },
    });
    render(
      <ChatHistory
        id="recent-chat"
        transport={transport}
        projectId={project}
        activeId={null}
        enabled
        selectionLocked={false}
        refresh={0}
        onSelect={vi.fn()}
        onNew={vi.fn()}
      />,
    );
    const duplicate = await screen.findByRole("button", { name: /^Première question/ });
    expect(within(duplicate).getAllByText("Première question")).toHaveLength(1);
    const distinct = screen.getByRole("button", { name: /^Autre question/ });
    expect(within(distinct).getByText("Réponse distincte")).toBeVisible();
    expect(duplicate.querySelector("time")).toHaveAttribute("datetime");
    expect(distinct.querySelector("time")).toHaveAttribute("datetime");
    expect(screen.getByRole("searchbox", { name: "Rechercher une conversation" })).toBeVisible();
  });

  it("présente un horaire relatif lisible et un titre à partir de la conversation", () => {
    expect(relativeChatDate(at - 120000, at)).toBe("il y a 2 minutes");
    expect(relativeChatDate(at - 86400000, at)).toBe("hier");
  });

  it("sélectionne la préférence de projet exacte avant tout envoi et consulte le personnel seulement si nécessaire", async () => {
    const user = userEvent.setup();
    const transport = new FixtureTransport({
      queries: {
        ...profileQueries(),
        ReadSettings: ({ payload }) =>
          ok({
            chat_default_profile:
              payload.scope_kind === "project"
                ? { profile_id: profileId, profile_version: 4, configuration_digest: profileDigest }
                : null,
          }),
        GetConversation: ({ payload }) =>
          ok({
            conversation: conversation(String(payload.conversation_id)),
            messages: [],
            assistant_turns: [],
          }),
      },
      commands: { SendHumanMessage: receipt },
    });
    render(<ChatSpace transport={transport} projectId={project} onConfigureModel={vi.fn()} />);
    await screen.findByRole("button", { name: /Choisir un modèle, local-test/ });
    expect(transport.queries("ReadSettings")).toHaveLength(1);
    expect(transport.queries("ReadSettings")[0]?.request).toEqual({
      project_id: project,
      payload: { scope_kind: "project", scope_id: project },
    });
    await user.type(
      screen.getByRole("textbox", { name: "Votre question" }),
      "Avec mon modèle choisi",
    );
    await user.click(screen.getByRole("button", { name: "Envoyer" }));
    await waitFor(() => {
      expect(transport.commands("SendHumanMessage")).toHaveLength(1);
    });
    expect(transport.commands("SendHumanMessage")[0]?.request.payload.assistant_request).toEqual({
      profile_id: profileId,
      profile_version: 4,
      model_policy: "allowed_bounded",
    });
  });

  it("signale une préférence périmée sans substituer un autre modèle avant le choix explicite", async () => {
    const user = userEvent.setup();
    const transport = new FixtureTransport({
      queries: {
        ...profileQueries(),
        ReadSettings: ok({
          chat_default_profile: {
            profile_id: profileId,
            profile_version: 3,
            configuration_digest: profileDigest,
          },
        }),
      },
    });
    render(<ChatSpace transport={transport} projectId={project} onConfigureModel={vi.fn()} />);
    await user.type(screen.getByRole("textbox", { name: "Votre question" }), "Quelle version ?");
    expect(screen.getByRole("button", { name: "Envoyer" })).toBeDisabled();
    await user.click(screen.getByRole("button", { name: "Choisir un modèle" }));
    expect(
      await screen.findByText(
        "La version du modèle par défaut n’est plus disponible. Choisissez un profil.",
      ),
    ).toBeVisible();
    await user.click(screen.getByRole("button", { name: "Afficher les choix Profil de modèle" }));
    await user.click(await screen.findByRole("option", { name: /local-test/ }));
    await user.keyboard("{Escape}");
    await waitFor(() => {
      expect(screen.getByRole("button", { name: "Envoyer" })).toBeEnabled();
    });
    expect(transport.commands("SendHumanMessage")).toHaveLength(0);
  });

  it("reprend la version engagée d’un fil existant même si le catalogue expose une version plus récente", async () => {
    window.sessionStorage.setItem(`unleash.chat.thread.${project}`, conversationId);
    const user = userEvent.setup();
    const transport = new FixtureTransport({
      queries: {
        ...profileQueries(),
        GetProviderProfile: ({ payload }) =>
          ok({
            ...profile,
            profile_version: payload.profile_version,
            profile_version_ref: `exact-profile:${String(payload.profile_version)}`,
          }),
        GetConversation: () =>
          ok({
            conversation: conversation(conversationId),
            messages: [
              {
                message_id: conversationId,
                author: "operator",
                body: "Ancienne question",
                created_at_ms: at,
                attachments: [],
              },
            ],
            assistant_turns: [{ ...turn(), profile_version: 3, model_id: "local-test-version-3" }],
          }),
      },
      commands: { SendHumanMessage: receipt },
    });
    render(<ChatSpace transport={transport} projectId={project} onConfigureModel={vi.fn()} />);
    await screen.findByRole("button", { name: /Choisir un modèle, local-test-version-3/ });
    await user.type(
      screen.getByRole("textbox", { name: "Votre question" }),
      "La suite sur la même version",
    );
    await user.click(screen.getByRole("button", { name: "Envoyer" }));
    await waitFor(() => {
      expect(transport.commands("SendHumanMessage")).toHaveLength(1);
    });
    expect(transport.commands("SendHumanMessage")[0]?.request.payload.assistant_request).toEqual({
      profile_id: profileId,
      profile_version: 3,
      model_policy: "allowed_bounded",
    });
    expect(transport.queries("ReadSettings")).toHaveLength(0);
  });

  it("transmet les options bornées choisies et garde un brouillon invalide sans commande", async () => {
    const user = userEvent.setup();
    const transport = new FixtureTransport({
      queries: {
        ...profileQueries(),
        ReadPolicySummary: ok({ provider_probe_mandates: [] }),
        GetConversation: ({ payload }) =>
          ok({
            conversation: conversation(String(payload.conversation_id)),
            messages: [],
            assistant_turns: [],
          }),
      },
      commands: { SendHumanMessage: receipt },
    });
    render(<ChatSpace transport={transport} projectId={project} onConfigureModel={vi.fn()} />);
    const composer = screen.getByRole("textbox", { name: "Votre question" });
    await user.type(composer, "Une réponse longue");
    await user.click(await screen.findByRole("button", { name: /Choisir un modèle, local-test/ }));
    await user.click(screen.getByText("Options de réponse"));
    const limit = screen.getByRole("spinbutton", { name: "Longueur maximale de réponse (jetons)" });
    await user.clear(limit);
    await user.type(limit, "4097");
    expect(
      await screen.findByText("Choisissez une valeur entière entre 1 et 4 096."),
    ).toBeVisible();
    await user.keyboard("{Escape}");
    expect(screen.getByRole("button", { name: "Envoyer" })).toBeDisabled();
    expect(transport.commands("SendHumanMessage")).toHaveLength(0);
    await user.click(screen.getByRole("button", { name: /Choisir un modèle, local-test/ }));
    await user.click(screen.getByText("Options de réponse"));
    const validLimit = screen.getByRole("spinbutton", {
      name: "Longueur maximale de réponse (jetons)",
    });
    await user.clear(validLimit);
    await user.type(validLimit, "4096");
    await user.keyboard("{Escape}");
    await user.click(screen.getByRole("button", { name: "Envoyer" }));
    await waitFor(() => {
      expect(transport.commands("SendHumanMessage")).toHaveLength(1);
    });
    expect(
      transport.commands("SendHumanMessage")[0]?.request.payload.assistant_request,
    ).toMatchObject({ max_output_tokens: 4096 });
  });
});
