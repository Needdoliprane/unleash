import type {
    CommandReceipt,
    ConnectionState,
    EventCursor,
    GuiCommandInput,
    GuiQueryInput,
    GuiStreamNotification,
    GuiSubscribeInput,
    MarkdownDocumentAst,
    OperationName,
    QueryResponse,
    StreamSubscription,
    TransportAdapter,
} from "../ipc/types";

/**
 * Transport de test des espaces GUI : second adaptateur de l'interface `TransportAdapter`, à
 * côté de `createTauriTransportAdapter`.
 *
 * Il sert des données, il ne les interprète jamais : ni règle métier, ni calcul d'état, ni
 * libellé. Il n'applique aucune politique (opération interdite, ordre des séquences, identité
 * du flux) : une notification est délivrée telle que le test la pousse, et un appel reçoit
 * exactement la réponse configurée.
 *
 * - Journal : chaque appel est enregistré dès son arrivée (`calls`, `queries`, `commands`,
 *   `subscriptions`, `clearCalls`).
 * - Attente : `hold(operation)` parque les appels suivants de l'opération ; `release(operation)`
 *   les règle avec la réponse configurée à ce moment. Sans `release`, ils ne se règlent jamais.
 * - Flux : `pushNotification` délivre aux abonnés ouverts ; `cutStream` termine le flux comme
 *   l'hôte `unleash-gui` à son interruption (une notification `disconnected`, puis plus rien).
 * - Connexion : `connectionState` est une donnée du test (connectée par défaut), sans effet sur
 *   les appels ni les abonnés.
 */

/** Fonction de réponse : reçoit la requête transmise et renvoie la réponse, éventuellement plus tard. */
export type FixtureResponder<Input, Value> = (input: Input) => Value | Promise<Value>;

/**
 * Réponse configurée d'un appel : une valeur préparée, servie telle quelle à chaque appel, ou une
 * fonction de réponse.
 */
export type FixtureReply<Input, Value> = Value | FixtureResponder<Input, Value>;

/** Flux servi à un abonnement `SubscribeEvents`. */
export type FixtureStream = {
    /** Curseur rendu par l'abonnement et porté par la notification initiale. */
    readonly cursor: EventCursor;
    /** Snapshot de la notification initiale (`null` par défaut). */
    readonly snapshot?: unknown;
    /** Motif de resynchronisation de la notification initiale (`null` par défaut). */
    readonly resync_reason?: string | null;
};

/** Réponses du transport, lues à chaque appel. Un appel sans réponse configurée est rejeté. */
export type FixtureConfig = {
    readonly queries?: Partial<Record<OperationName, FixtureReply<GuiQueryInput, QueryResponse>>>;
    readonly commands?: Partial<Record<OperationName, FixtureReply<GuiCommandInput, CommandReceipt>>>;
    readonly stream?: FixtureReply<GuiSubscribeInput, FixtureStream>;
    readonly markdown?: FixtureReply<string, MarkdownDocumentAst>;
    readonly exposedOperations?: FixtureReply<void, OperationName[]>;
};

type FixtureCallInput =
    | { method: "executeQuery"; operation: OperationName; request: GuiQueryInput }
    | { method: "submitCommand"; operation: OperationName; request: GuiCommandInput }
    | { method: "subscribeEvents"; request: GuiSubscribeInput }
    | { method: "renderMarkdownAst"; request: string }
    | { method: "listExposedOperations" };

type Ranked<Call> = Call extends unknown ? Call & { rank: number } : never;

/** Appel journalisé : rang dans le journal (à partir de 0), méthode du transport et requête reçue. */
export type FixtureCall = Ranked<FixtureCallInput>;

export type FixtureQueryCall = Extract<FixtureCall, { method: "executeQuery" }>;
export type FixtureCommandCall = Extract<FixtureCall, { method: "submitCommand" }>;
export type FixtureSubscribeCall = Extract<FixtureCall, { method: "subscribeEvents" }>;

type Subscriber = {
    readonly notify: (notification: GuiStreamNotification) => void;
};

type Parked = {
    readonly operation: OperationName;
    readonly resume: () => Promise<void>;
};

function isResponder<Input, Value>(
    reply: FixtureReply<Input, Value>,
): reply is FixtureResponder<Input, Value> {
    return typeof reply === "function";
}

export class FixtureTransport implements TransportAdapter {
    /** État de connexion du scénario : donnée du test, jamais déduit ni appliqué par le transport. */
    connectionState: ConnectionState = "connected";

    readonly #config: FixtureConfig;
    readonly #calls: FixtureCall[] = [];
    readonly #held = new Set<OperationName>();
    #parked: Parked[] = [];
    #subscribers: Subscriber[] = [];

    constructor(config: FixtureConfig = {}) {
        this.#config = config;
    }

    async executeQuery(operation: OperationName, request: GuiQueryInput): Promise<QueryResponse> {
        this.#journal({ method: "executeQuery", operation, request });
        return this.#dispatch(operation, () =>
            this.#serve(this.#config.queries?.[operation], request, `executeQuery ${operation}`),
        );
    }

    async submitCommand(operation: OperationName, request: GuiCommandInput): Promise<CommandReceipt> {
        this.#journal({ method: "submitCommand", operation, request });
        return this.#dispatch(operation, () =>
            this.#serve(this.#config.commands?.[operation], request, `submitCommand ${operation}`),
        );
    }

    async subscribeEvents(
        request: GuiSubscribeInput,
        onNotification: (notification: GuiStreamNotification) => void,
    ): Promise<StreamSubscription> {
        this.#journal({ method: "subscribeEvents", request });
        return this.#dispatch("SubscribeEvents", async () => {
            const stream = await this.#serve(
                this.#config.stream,
                request,
                "l'abonnement SubscribeEvents",
            );
            const subscriber: Subscriber = { notify: onNotification };
            this.#subscribers.push(subscriber);
            onNotification({
                kind: "snapshot_loaded",
                watermark: stream.cursor,
                snapshot: stream.snapshot ?? null,
                resync_reason: stream.resync_reason ?? null,
            });
            return {
                cursor: stream.cursor,
                close: () => {
                    this.#subscribers = this.#subscribers.filter((open) => open !== subscriber);
                },
            };
        });
    }

    async renderMarkdownAst(markdown: string): Promise<MarkdownDocumentAst> {
        this.#journal({ method: "renderMarkdownAst", request: markdown });
        return this.#dispatch(undefined, () =>
            this.#serve(this.#config.markdown, markdown, "renderMarkdownAst"),
        );
    }

    async listExposedOperations(): Promise<OperationName[]> {
        this.#journal({ method: "listExposedOperations" });
        return this.#dispatch(undefined, () =>
            this.#serve(this.#config.exposedOperations, undefined, "listExposedOperations"),
        );
    }

    /** Journal complet, dans l'ordre d'arrivée : `calls[rank]`. */
    get calls(): readonly FixtureCall[] {
        return this.#calls;
    }

    /** Lectures `executeQuery` journalisées pour une opération. */
    queries(operation: OperationName): readonly FixtureQueryCall[] {
        return this.#calls.filter(
            (call): call is FixtureQueryCall =>
                call.method === "executeQuery" && call.operation === operation,
        );
    }

    /** Commandes `submitCommand` journalisées pour une opération. */
    commands(operation: OperationName): readonly FixtureCommandCall[] {
        return this.#calls.filter(
            (call): call is FixtureCommandCall =>
                call.method === "submitCommand" && call.operation === operation,
        );
    }

    /** Abonnements `subscribeEvents` journalisés. */
    subscriptions(): readonly FixtureSubscribeCall[] {
        return this.#calls.filter(
            (call): call is FixtureSubscribeCall => call.method === "subscribeEvents",
        );
    }

    /** Vide le journal ; le rang du prochain appel repart à zéro. Les appels parqués restent en attente. */
    clearCalls(): void {
        this.#calls.length = 0;
    }

    /**
     * Parque les appels suivants de l'opération : ils sont journalisés mais ne se règlent pas
     * avant `release`. Les appels déjà en vol ne sont pas touchés.
     */
    hold(operation: OperationName): void {
        this.#held.add(operation);
    }

    /**
     * Lève l'attente de l'opération et règle chacun de ses appels parqués avec la réponse
     * configurée à cet instant. Se règle quand ces appels sont réglés.
     */
    async release(operation: OperationName): Promise<void> {
        this.#held.delete(operation);
        const parked = this.#parked.filter((entry) => entry.operation === operation);
        this.#parked = this.#parked.filter((entry) => entry.operation !== operation);
        await Promise.allSettled(parked.map((entry) => entry.resume()));
    }

    /** Délivre la notification à chaque abonné ouvert, dans l'ordre des abonnements, telle quelle. */
    pushNotification(notification: GuiStreamNotification): void {
        for (const subscriber of this.#subscribers) {
            subscriber.notify(notification);
        }
    }

    /**
     * Termine le flux comme l'hôte `unleash-gui` à son interruption : une notification
     * `disconnected` portant le motif, puis plus aucune délivrance jusqu'à un nouvel abonnement.
     */
    cutStream(reason: string): void {
        const subscribers = this.#subscribers;
        this.#subscribers = [];
        for (const subscriber of subscribers) {
            subscriber.notify({ kind: "disconnected", reason });
        }
    }

    #journal(input: FixtureCallInput): void {
        this.#calls.push({ ...input, rank: this.#calls.length });
    }

    #dispatch<Value>(operation: OperationName | undefined, run: () => Promise<Value>): Promise<Value> {
        if (operation === undefined || !this.#held.has(operation)) {
            return run();
        }
        return new Promise<Value>((resolve, reject) => {
            this.#parked.push({
                operation,
                resume: () => run().then(resolve, reject),
            });
        });
    }

    /** Sert la réponse configurée : valeur préparée telle quelle, ou résultat de la fonction. */
    #serve<Input, Value>(
        reply: FixtureReply<Input, Value> | undefined,
        input: Input,
        target: string,
    ): Promise<Value> {
        try {
            if (reply === undefined) {
                throw new Error(`FixtureTransport : aucune réponse configurée pour ${target}.`);
            }
            return Promise.resolve(isResponder(reply) ? reply(input) : reply);
        } catch (error) {
            return Promise.reject(error);
        }
    }
}
