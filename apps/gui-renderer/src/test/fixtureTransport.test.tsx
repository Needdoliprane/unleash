import { act, render, screen } from "@testing-library/react";
import { describe, expect, it, vi, type Mock } from "vitest";
import type {
    CommandReceipt,
    EventCursor,
    EventEnvelope,
    GuiCommandInput,
    GuiQueryInput,
    GuiStreamNotification,
    GuiSubscribeInput,
    MarkdownDocumentAst,
    QueryResponse,
    ReceiptState,
    TransportAdapter,
} from "../ipc/types";
import { useIpcRead } from "../ipc/useIpcRead";
import { FixtureTransport, type FixtureStream } from "./fixtureTransport";

// Socle M5 (étape C0) : transport de test des espaces GUI. Point d'entrée éprouvé : l'interface
// publique de `FixtureTransport`, appelée comme n'importe quel `TransportAdapter` du renderer.
// Aucun test `T-…` du dossier n'est réalisé ici ; ces cas vérifient l'outil dont les tranches
// d'écrans ont besoin pour éprouver le reçu tardif (AC-F014-006) et la reconnexion (AC-F014-008).

const streamId = "00000000-0000-4000-8000-000000000a01";
const otherStreamId = "00000000-0000-4000-8000-000000000a02";
const projectId = "00000000-0000-4000-8000-000000000009";
const missionId = "00000000-0000-4000-8000-000000000041";
const commandId = "00000000-0000-4000-8000-000000000031";

function cursor(sequence: number, stream = streamId): EventCursor {
    return { stream_id: stream, sequence };
}

function response(result: unknown): QueryResponse {
    return { request_id: "00000000-0000-4000-8000-000000000001", result };
}

function receipt(state: ReceiptState): CommandReceipt {
    return {
        receipt_id: "00000000-0000-4000-8000-000000000021",
        command_id: commandId,
        accepted_at: "2026-11-25T12:00:00Z",
        aggregate_id: missionId,
        new_revision: 4,
        operation_id: null,
        state,
        event_cursor: cursor(40),
    };
}

function event(sequence: number, stream = streamId): EventEnvelope {
    return {
        event_id: `00000000-0000-4000-8000-${sequence.toString().padStart(12, "0")}`,
        stream_id: stream,
        sequence,
        event_type: "FixtureEvent",
        schema_version: 1,
        occurred_at: "2026-11-25T12:00:00Z",
        recorded_at: "2026-11-25T12:00:00Z",
        project_id: projectId,
        aggregate_id: missionId,
        aggregate_revision: sequence,
        actor_ref: "user:fixture",
        correlation_id: "00000000-0000-4000-8000-000000000001",
        causation: { kind: "command", id: "00000000-0000-4000-8000-000000000021" },
        command_id: commandId,
        payload_hash: `sha256:${"ab".repeat(32)}`,
        payload: {},
        sensitivity: "project",
    };
}

function snapshot(sequence: number, stream = streamId, resyncReason: string | null = null) {
    return {
        kind: "snapshot_loaded",
        watermark: cursor(sequence, stream),
        snapshot: null,
        resync_reason: resyncReason,
    } satisfies GuiStreamNotification;
}

type Notified = Mock<(notification: GuiStreamNotification) => void>;

function delivered(spy: Notified): GuiStreamNotification[] {
    return spy.mock.calls.map(([notification]) => notification);
}

/** Laisse s'écouler les microtâches et un tour de boucle d'événements. */
function flush(): Promise<void> {
    return new Promise((resolve) => {
        setTimeout(resolve, 0);
    });
}

const listProjects: GuiQueryInput = { project_id: null, payload: {} };
const readReceipt: GuiQueryInput = { project_id: null, payload: { command_id: commandId } };
const readMission: GuiQueryInput = { project_id: projectId, payload: {} };
const pauseMission: GuiCommandInput = {
    project_id: projectId,
    aggregate_id: missionId,
    expected_revision: 3,
    command_id: commandId,
    payload: {},
};
const subscribe: GuiSubscribeInput = { project_id: projectId, aggregate_id: null, batch_limit: 50 };
const initialStream: FixtureStream = {
    cursor: cursor(100),
    snapshot: { missions: 2 },
    resync_reason: null,
};
const ast: MarkdownDocumentAst = {
    truncated: false,
    total_nodes: 1,
    blocked_raw_html_count: 0,
    blocked_url_count: 0,
    blocks: [{ kind: "heading", level: 1, children: [{ kind: "text", text: "Rapport" }] }],
};

function readValue(value: unknown): unknown {
    return value;
}

function ReceiptReader({ transport }: { transport: TransportAdapter }) {
    const reading = useIpcRead(transport, "GetCommandReceipt", readReceipt, readValue);
    return <p>{reading.state}</p>;
}

describe("journal des appels — transport de test", () => {
    it("journalise chaque appel dans son ordre d'arrivée, avec son rang et sa requête", async () => {
        const transport = new FixtureTransport({
            queries: { ListProjects: response([]) },
            commands: { PauseMission: receipt("accepted") },
            stream: initialStream,
            markdown: ast,
            exposedOperations: ["ListProjects", "PauseMission"],
        });

        await transport.executeQuery("ListProjects", listProjects);
        await transport.submitCommand("PauseMission", pauseMission);
        await transport.subscribeEvents(subscribe, vi.fn());
        await transport.renderMarkdownAst("# Rapport");
        await transport.listExposedOperations();

        expect(transport.calls).toEqual([
            { rank: 0, method: "executeQuery", operation: "ListProjects", request: listProjects },
            { rank: 1, method: "submitCommand", operation: "PauseMission", request: pauseMission },
            { rank: 2, method: "subscribeEvents", request: subscribe },
            { rank: 3, method: "renderMarkdownAst", request: "# Rapport" },
            { rank: 4, method: "listExposedOperations" },
        ]);
        expect(transport.queries("ListProjects")).toEqual([
            { rank: 0, method: "executeQuery", operation: "ListProjects", request: listProjects },
        ]);
        expect(transport.commands("PauseMission")).toEqual([
            { rank: 1, method: "submitCommand", operation: "PauseMission", request: pauseMission },
        ]);
        expect(transport.subscriptions()).toEqual([
            { rank: 2, method: "subscribeEvents", request: subscribe },
        ]);
    });

    it("efface le journal et reprend les rangs à zéro", async () => {
        const transport = new FixtureTransport({
            queries: { ListProjects: response([]), GetMission: response({}) },
        });
        await transport.executeQuery("ListProjects", listProjects);

        transport.clearCalls();

        expect(transport.calls).toEqual([]);
        await transport.executeQuery("GetMission", readMission);
        expect(transport.calls).toEqual([
            { rank: 0, method: "executeQuery", operation: "GetMission", request: readMission },
        ]);
    });

    it("sert par opération une réponse préparée telle quelle, ou le résultat de sa fonction", async () => {
        const prepared = response({ projects: [] });
        const pause = vi.fn((_input: GuiCommandInput) => receipt("accepted"));
        const transport = new FixtureTransport({
            queries: { ListProjects: prepared },
            commands: { PauseMission: pause },
        });

        await expect(transport.executeQuery("ListProjects", listProjects)).resolves.toBe(prepared);
        await expect(transport.executeQuery("ListProjects", listProjects)).resolves.toBe(prepared);
        await expect(transport.submitCommand("PauseMission", pauseMission)).resolves.toEqual(
            receipt("accepted"),
        );

        expect(pause).toHaveBeenCalledTimes(1);
        expect(pause).toHaveBeenCalledWith(pauseMission);
    });

    it("rejette un appel sans réponse configurée et le journalise quand même", async () => {
        const transport = new FixtureTransport({});

        await expect(transport.executeQuery("ListProjects", listProjects)).rejects.toThrow(
            /aucune réponse configurée/u,
        );
        await expect(transport.subscribeEvents(subscribe, vi.fn())).rejects.toThrow(
            /aucune réponse configurée/u,
        );
        await expect(transport.renderMarkdownAst("# Rapport")).rejects.toThrow(
            /aucune réponse configurée/u,
        );

        expect(transport.calls.map((call) => call.method)).toEqual([
            "executeQuery",
            "subscribeEvents",
            "renderMarkdownAst",
        ]);
    });
});

describe("résolution différée et jamais résolue — transport de test", () => {
    it("retarde la réponse d'une opération mise en attente jusqu'à sa libération", async () => {
        let state: ReceiptState = "accepted";
        const transport = new FixtureTransport({
            queries: { GetCommandReceipt: () => response({ state }) },
        });
        const settled = vi.fn();
        transport.hold("GetCommandReceipt");

        const pending = transport.executeQuery("GetCommandReceipt", readReceipt).then(settled);

        await flush();
        expect(settled).not.toHaveBeenCalled();
        expect(transport.queries("GetCommandReceipt")).toHaveLength(1);

        state = "completed";
        await transport.release("GetCommandReceipt");
        await pending;

        expect(settled).toHaveBeenCalledTimes(1);
        expect(settled).toHaveBeenCalledWith(response({ state: "completed" }));
        await expect(transport.executeQuery("GetCommandReceipt", readReceipt)).resolves.toEqual(
            response({ state: "completed" }),
        );
    });

    it("libère tous les appels en attente d'une opération, et seulement les siens", async () => {
        const transport = new FixtureTransport({
            queries: {
                GetCommandReceipt: response({ state: "accepted" }),
                GetMission: response({ status: "running" }),
            },
        });
        const receipts = vi.fn();
        const missions = vi.fn();
        transport.hold("GetCommandReceipt");
        transport.hold("GetMission");

        void transport.executeQuery("GetCommandReceipt", readReceipt).then(receipts);
        void transport.executeQuery("GetCommandReceipt", readReceipt).then(receipts);
        void transport.executeQuery("GetMission", readMission).then(missions);
        await flush();
        await transport.release("GetCommandReceipt");

        expect(receipts).toHaveBeenCalledTimes(2);
        expect(missions).not.toHaveBeenCalled();
    });

    it("ne règle jamais un appel mis en attente tant que l'opération n'est pas libérée", async () => {
        const transport = new FixtureTransport({
            queries: { GetCommandReceipt: response({ state: "accepted" }), ListProjects: response([]) },
        });
        const settled = vi.fn();
        transport.hold("GetCommandReceipt");

        void transport.executeQuery("GetCommandReceipt", readReceipt).then(settled);
        await flush();
        await expect(transport.executeQuery("ListProjects", listProjects)).resolves.toEqual(response([]));
        await flush();

        expect(settled).not.toHaveBeenCalled();
        expect(transport.queries("GetCommandReceipt")).toHaveLength(1);
        expect(transport.queries("ListProjects")).toHaveLength(1);
    });

    it("laisse une lecture en attente en chargement, sans la déclarer acquise, jusqu'à sa libération", async () => {
        const transport = new FixtureTransport({
            queries: { GetCommandReceipt: response({ state: "completed" }) },
        });
        transport.hold("GetCommandReceipt");

        render(<ReceiptReader transport={transport} />);
        expect(screen.getByText("loading"));

        await act(flush);
        expect(screen.getByText("loading"));
        expect(transport.queries("GetCommandReceipt")).toHaveLength(1);

        await act(() => transport.release("GetCommandReceipt"));
        expect(screen.getByText("ready"));
    });
});

describe("abonnement et séquences — transport de test", () => {
    it("délivre à l'abonnement la notification initiale du flux configuré, puis son curseur", async () => {
        const transport = new FixtureTransport({ stream: initialStream });
        const notified = vi.fn<Notified>();

        const subscription = await transport.subscribeEvents(subscribe, notified);

        expect(notified).toHaveBeenCalledTimes(1);
        expect(notified).toHaveBeenCalledWith({
            kind: "snapshot_loaded",
            watermark: cursor(100),
            snapshot: { missions: 2 },
            resync_reason: null,
        });
        expect(subscription.cursor).toEqual(cursor(100));
    });

    it("pousse à chaque abonné ouvert les notifications dans l'ordre, sans contrôler séquence ni flux", async () => {
        const transport = new FixtureTransport({ stream: { cursor: cursor(100) } });
        const first = vi.fn<Notified>();
        const second = vi.fn<Notified>();
        await transport.subscribeEvents(subscribe, first);
        await transport.subscribeEvents(subscribe, second);
        const gap: GuiStreamNotification = { kind: "events", events: [event(104)], cursor: cursor(104) };
        const otherStream: GuiStreamNotification = {
            kind: "events",
            events: [event(7, otherStreamId)],
            cursor: cursor(7, otherStreamId),
        };

        transport.pushNotification(gap);
        transport.pushNotification(otherStream);

        expect(delivered(first)).toEqual([snapshot(100), gap, otherStream]);
        expect(delivered(second)).toEqual([snapshot(100), gap, otherStream]);
        expect(first.mock.calls[1]?.[0]).toBe(gap);
    });

    it("simule une coupure : un motif disconnected délivré une fois, puis plus rien jusqu'à un nouvel abonnement", async () => {
        let stream = initialStream;
        const transport = new FixtureTransport({ stream: () => stream });
        const before = vi.fn<Notified>();
        await transport.subscribeEvents(subscribe, before);
        const late: GuiStreamNotification = { kind: "events", events: [event(101)], cursor: cursor(101) };

        transport.cutStream("connexion au daemon perdue");
        transport.pushNotification(late);

        expect(delivered(before)).toEqual([
            { ...snapshot(100), snapshot: { missions: 2 } },
            { kind: "disconnected", reason: "connexion au daemon perdue" },
        ]);

        stream = { cursor: cursor(5, otherStreamId), snapshot: { missions: 3 }, resync_reason: "flux remplacé" };
        const after = vi.fn<Notified>();
        const subscription = await transport.subscribeEvents(subscribe, after);
        transport.pushNotification(late);

        expect(subscription.cursor).toEqual(cursor(5, otherStreamId));
        expect(delivered(after)).toEqual([
            { ...snapshot(5, otherStreamId), snapshot: { missions: 3 }, resync_reason: "flux remplacé" },
            late,
        ]);
        expect(before).toHaveBeenCalledTimes(2);
    });

    it("ferme un abonnement fermé sans toucher aux autres", async () => {
        const transport = new FixtureTransport({ stream: { cursor: cursor(100) } });
        const first = vi.fn<Notified>();
        const second = vi.fn<Notified>();
        const firstSubscription = await transport.subscribeEvents(subscribe, first);
        await transport.subscribeEvents(subscribe, second);
        const late: GuiStreamNotification = { kind: "events", events: [event(101)], cursor: cursor(101) };

        firstSubscription.close();
        firstSubscription.close();
        transport.pushNotification(late);

        expect(first).toHaveBeenCalledTimes(1);
        expect(delivered(second)).toEqual([snapshot(100), late]);
    });
});

describe("états de connexion — transport de test", () => {
    it("expose l'état de connexion, connecté par défaut, et le laisse changer sans l'interpréter", async () => {
        const transport = new FixtureTransport({
            queries: { ListProjects: response([]) },
            stream: { cursor: cursor(100) },
        });
        const notified = vi.fn<Notified>();
        await transport.subscribeEvents(subscribe, notified);
        expect(transport.connectionState).toBe("connected");

        transport.connectionState = "disconnected";
        expect(transport.connectionState).toBe("disconnected");
        await expect(transport.executeQuery("ListProjects", listProjects)).resolves.toEqual(response([]));
        transport.pushNotification(snapshot(101));
        expect(delivered(notified)).toEqual([snapshot(100), snapshot(101)]);

        transport.connectionState = "resync_required";
        expect(transport.connectionState).toBe("resync_required");

        transport.connectionState = "connected";
        transport.cutStream("connexion au daemon perdue");
        expect(transport.connectionState).toBe("connected");
    });
});
