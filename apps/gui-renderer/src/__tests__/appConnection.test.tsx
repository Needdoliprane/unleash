// SPDX-License-Identifier: Apache-2.0

import { act, render, screen, waitFor, within } from "@testing-library/react";
import { expect, it } from "vitest";
import { App } from "../App";
import { FixtureTransport } from "../test/fixtureTransport";

// Le statut initial est un prérequis de T-F014-008.
it("attend une réponse du daemon avant d'afficher la connexion IPC", async () => {
    const transport = new FixtureTransport({
        queries: {
            GetDaemonStatus: {
                request_id: "00000000-0000-4000-8000-000000000001",
                result: { mode: "ready" },
            },
        },
    });
    transport.hold("GetDaemonStatus");

    render(<App transport={transport} agentCount={12} eventTotalCount={50} diffLineCount={40} />);

    const header = within(screen.getByRole("banner"));
    const connected = "IPC unleash.ipc.v2 · connected";
    expect(header.queryByText(connected)).not.toBeInTheDocument();
    await waitFor(() => {
        expect(transport.queries("GetDaemonStatus")).toHaveLength(1);
    });
    expect(header.queryByText(connected)).not.toBeInTheDocument();
    expect(header.getByText("IPC unleash.ipc.v2 · connecting")).toBeInTheDocument();

    await act(async () => {
        await transport.release("GetDaemonStatus");
    });

    expect(header.getByText(connected)).toBeInTheDocument();
});
