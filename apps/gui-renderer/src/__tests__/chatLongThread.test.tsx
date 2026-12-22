// SPDX-License-Identifier: Apache-2.0

import { act, render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeEach, describe, expect, it, vi } from "vitest";
import type { CommandReceipt, GuiCommandInput, QueryResponse } from "../ipc/types";
import { ChatSpace } from "../spaces/ChatSpace";
import { FixtureTransport } from "../test/fixtureTransport";

const projectId = "c50acd00-0000-4000-8000-000000000001";
const threadId = "c50acd00-0000-4000-8000-000000000002";
const invocationId = "c50acd00-0000-4000-8000-000000000003";
const profileId = "c50acd00-0000-4000-8000-000000000004";
const otherProjectId = "c50acd00-0000-4000-8000-000000000005";
const cursor = "fixture-next-page";
const epoch = 1767221280000;
function makeMessages(count: number) {
  return Array.from({ length: count }, (_, index) => ({
    message_id: `message-${String(index + 1)}`,
    author: "uid:0",
    body: `Note de la conversation ${String(index + 1)}`,
    created_at_ms: epoch + index,
    attachments: [],
  }));
}

const messages = makeMessages(43);

function response(result: unknown): QueryResponse {
  return {
    request_id: "chat-pagination",
    watermark: { stream_id: projectId, sequence: 10 },
    result,
  };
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
    event_cursor: { stream_id: projectId, sequence: 11 },
  };
}

function conversation() {
  return {
    conversation_id: threadId,
    project_id: projectId,
    title: "Conversation de 43 messages",
    state: "open",
    revision: 44,
    created_at_ms: epoch,
    updated_at_ms: epoch + 42,
  };
}

function turn(state: "running" | "cancelled" | "failed", messageId = "message-43") {
  return {
    turn_id: "turn-43",
    message_id: messageId,
    response_message_id: null,
    invocation_id: invocationId,
    state,
    profile_id: profileId,
    profile_version: 1,
    model_id: "fixture-local",
    data_locality: "local_only",
  };
}

describe("Historique long de Poser une question", () => {
  beforeEach(() => {
    window.sessionStorage.clear();
    window.sessionStorage.setItem(`unleash.chat.thread.${projectId}`, threadId);
  });

  it("ouvre le dernier tour et permet de relire les premières notes puis d’arrêter le tour", async () => {
    const user = userEvent.setup();
    let interrupted = false;
    const transport = new FixtureTransport({
      queries: {
        GetConversation: ({ payload }) => {
          expect(payload.conversation_id).toBe(threadId);
          if (payload.opaque_cursor === undefined) {
            return response({
              conversation: conversation(),
              messages: messages.slice(0, 40),
              next_cursor: cursor,
              assistant_turns: [],
            });
          }
          expect(payload.opaque_cursor).toBe(cursor);
          return response({
            conversation: conversation(),
            messages: messages.slice(40),
            next_cursor: null,
            assistant_turns: [turn(interrupted ? "cancelled" : "running")],
          });
        },
        GetInvocation: response({ invocation_id: invocationId, revision: 7 }),
      },
      commands: {
        RequestInterruption: (input) => {
          interrupted = true;
          return receipt(input);
        },
      },
    });

    render(
      <ChatSpace
        transport={transport}
        projectId={projectId}
        operatorUid={0}
        onConfigureModel={vi.fn()}
      />,
    );

    expect(await screen.findByText("Note de la conversation 43")).toBeVisible();
    expect(screen.queryByText("Note de la conversation 1")).toBeNull();
    expect(screen.getByRole("button", { name: "Arrêter" })).toBeVisible();

    await user.click(screen.getByRole("button", { name: "Afficher les messages précédents" }));
    const transcript = screen.getByRole("group", { name: "Messages de la conversation" });
    expect(within(transcript).getAllByRole("article")).toHaveLength(43);
    const notes = within(transcript).getAllByText(/^Note de la conversation \d+$/);
    expect(
      notes.map((note) => note.textContent),
      "R3-12: preserve chronology across pages",
    ).toEqual(Array.from({ length: 43 }, (_, i) => `Note de la conversation ${String(i + 1)}`));
    expect(within(transcript).getByText("Note de la conversation 1")).toBeVisible();
    expect(within(transcript).getByText("Note de la conversation 43")).toBeVisible();

    await user.click(screen.getByRole("button", { name: "Arrêter" }));
    expect(await screen.findByText("Génération arrêtée")).toBeVisible();
    expect(transport.commands("RequestInterruption")[0]?.request).toMatchObject({
      project_id: projectId,
      aggregate_id: invocationId,
      expected_revision: 7,
    });
  });

  it("restitue les références de la question au lieu de celles du brouillon avant un nouvel envoi", async () => {
    const user = userEvent.setup();
    const digest = "sha256:dcef826168347ba9ece5e47f0dc93a910256a87cf48fd79d900999635dc2615c2";
    const originalAttachments = [
      { kind: "workflow_version", id: threadId, digest },
      { kind: "provider_profile", id: profileId, version: "2" },
    ];
    const profile = {
      profile_id: profileId,
      profile_version: 1,
      profile_version_ref: "fixture:1",
      provider_kind: "ollama",
      model: "fixture-local",
      qualification: "required",
      data_locality: "local_only",
      configuration_digest: digest,
      configuration_receipt_id: "profile-receipt",
      observations: [],
    };
    const transport = new FixtureTransport({
      queries: {
        GetConversation: response({
          conversation: conversation(),
          messages: [{ ...messages[42], attachments: originalAttachments }],
          assistant_turns: [turn("failed")],
        }),
        ListProviderProfiles: response({ profiles: [profile], next_after_profile_id: null }),
        GetProviderProfile: response(profile),
        ListProjects: response([{ project_id: otherProjectId, name: "Autre projet" }]),
        ListWorkflows: response({ items: [] }),
        SearchSkills: response({ items: [] }),
        SearchKnowledge: response({ items: [] }),
      },
      commands: { SendHumanMessage: receipt },
    });
    render(
      <ChatSpace
        transport={transport}
        projectId={projectId}
        operatorUid={0}
        onConfigureModel={vi.fn()}
      />,
    );
    const retry = await screen.findByRole("button", { name: "Réessayer" });
    const composer = screen.getByRole("textbox", { name: "Votre question" });
    await user.type(composer, "Un autre brouillon @");
    const picker = await screen.findByRole("dialog", { name: "Ajouter une référence" });
    const search = within(picker).getByRole("combobox", { name: "Rechercher une référence" });
    await user.type(search, "Autre projet");
    await user.click(await screen.findByRole("option", { name: /Autre projet/u }));

    const chips = screen.getByRole("list", { name: "Références jointes" });
    expect(within(chips).getByText("Autre projet")).toBeVisible();
    await user.click(retry);
    expect(composer).toHaveValue("Note de la conversation 43");
    expect(composer).toHaveFocus();
    expect(within(chips).queryByText("Autre projet")).toBeNull();
    expect(within(chips).getAllByRole("listitem")).toHaveLength(2);
    expect(transport.commands("SendHumanMessage")).toHaveLength(0);

    await user.click(screen.getByRole("button", { name: "Envoyer" }));
    expect(transport.commands("SendHumanMessage")[0]?.request.payload).toMatchObject({
      body: "Note de la conversation 43",
      attachments: originalAttachments,
    });
  });

  it("sonde le dernier curseur et relit le début quand un autre client déplace sa frontière", async () => {
    const page2 = "continuation-a";
    const page3 = "continuation-b";
    const reads: (string | undefined)[] = [];
    const notes = makeMessages(83);
    let tailReads = 0;
    let revision = 100;
    const transport = new FixtureTransport({
      queries: {
        GetConversation: ({ payload }) => {
          const current = payload.opaque_cursor;
          if (current !== undefined && current !== page2 && current !== page3) {
            throw new Error("Curseur inattendu");
          }
          reads.push(current);
          if (current === page3) {
            tailReads++;
            if (tailReads === 3) {
              notes.unshift({
                message_id: "inserted",
                author: "uid:0",
                body: "Note insérée au début",
                created_at_ms: epoch - 1,
                attachments: [],
              });
              revision++;
            }
          }
          const start = current === page3 ? 80 : current === page2 ? 40 : 0;
          return response({
            conversation: { ...conversation(), revision },
            messages: notes.slice(start, start + 40),
            next_cursor: current === page3 ? null : current === page2 ? page3 : page2,
            assistant_turns:
              current === page3
                ? [turn(tailReads >= 3 ? "cancelled" : "running", "message-83")]
                : [],
          });
        },
      },
    });

    render(
      <ChatSpace
        transport={transport}
        projectId={projectId}
        operatorUid={0}
        onConfigureModel={vi.fn()}
      />,
    );
    expect(await screen.findByRole("button", { name: "Arrêter" })).toBeVisible();
    expect(reads).toEqual([undefined, page2, page3]);
    await waitFor(
      () => {
        expect(reads).toHaveLength(4);
      },
      { timeout: 1_500 },
    );
    expect(reads).toEqual([undefined, page2, page3, page3]);
    expect(await screen.findByText("Génération arrêtée", {}, { timeout: 2_500 })).toBeVisible();
    expect(reads).toEqual([undefined, page2, page3, page3, page3, undefined, page2, page3]);

    const user = userEvent.setup();
    await user.click(screen.getByRole("button", { name: "Afficher les messages précédents" }));
    await user.click(screen.getByRole("button", { name: "Afficher les messages précédents" }));
    const transcript = screen.getByRole("group", { name: "Messages de la conversation" });
    expect(within(transcript).getAllByRole("article")).toHaveLength(84);
    expect(within(transcript).getByText("Note insérée au début")).toBeVisible();
    expect(within(transcript).getByText("Note de la conversation 83")).toBeVisible();
  });

  it("ignore la page retardée d’un fil après le passage à un autre projet", async () => {
    const otherThreadId = "c50acd00-0000-4000-8000-000000000006";
    window.sessionStorage.setItem(`unleash.chat.thread.${otherProjectId}`, otherThreadId);
    let finishPage: ((result: QueryResponse) => void) | undefined;
    const delayedPage = new Promise<QueryResponse>((resolve) => {
      finishPage = resolve;
    });
    const transport = new FixtureTransport({
      queries: {
        GetConversation: ({ project_id, payload }) => {
          if (project_id === projectId) {
            if (payload.opaque_cursor === cursor) return delayedPage;
            return response({
              conversation: conversation(),
              messages: messages.slice(0, 40),
              next_cursor: cursor,
            });
          }
          expect(project_id).toBe(otherProjectId);
          expect(payload.conversation_id).toBe(otherThreadId);
          return response({
            conversation: {
              ...conversation(),
              conversation_id: otherThreadId,
              project_id: otherProjectId,
              title: "Conversation du deuxième projet",
            },
            messages: [
              { ...messages[0], message_id: "other-msg", body: "Note du deuxième projet" },
            ],
          });
        },
      },
    });
    const props = { transport, operatorUid: 0, onConfigureModel: vi.fn() };
    const { rerender } = render(<ChatSpace {...props} projectId={projectId} />);
    await waitFor(() => {
      expect(transport.queries("GetConversation")).toHaveLength(2);
    });
    rerender(<ChatSpace {...props} projectId={otherProjectId} />);
    expect(await screen.findByText("Note du deuxième projet")).toBeVisible();

    await act(async () => {
      finishPage?.(
        response({
          conversation: conversation(),
          messages: messages.slice(40),
          assistant_turns: [turn("running")],
        }),
      );
      await delayedPage;
    });
    expect(screen.getByText("Note du deuxième projet")).toBeVisible();
    expect(screen.queryByText("Note de la conversation 43")).toBeNull();
    expect(screen.queryByRole("button", { name: "Arrêter" })).toBeNull();
    expect(transport.queries("GetConversation")).toHaveLength(3);
  });
});
