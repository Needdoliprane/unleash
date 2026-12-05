// SPDX-License-Identifier: Apache-2.0
import { fireEvent, render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { describe, expect, it } from "vitest";
import { parseCsvText } from "../ipc/csvEditor";
import type { CommandReceipt, QueryResponse } from "../ipc/types";
import { AutomationsSpace } from "../spaces/AutomationsSpace";
import { FixtureTransport } from "../test/fixtureTransport";

const PROJECT_ID = "00000000-0000-4000-8000-000000000101";
const STREAM_ID = "00000000-0000-4000-8000-000000000001";
const DATA_ID = "00000000-0000-4000-8000-000000000501";
const PARENT_ID = "00000000-0000-4000-8000-000000000502";
function okQuery(result: unknown): QueryResponse {
  return { request_id: PROJECT_ID, watermark: { stream_id: STREAM_ID, sequence: 10 }, result };
}
function receipt(commandId: string): CommandReceipt {
  return {
    receipt_id: PROJECT_ID,
    command_id: commandId,
    accepted_at: "2026-12-03T12:00:00Z",
    aggregate_id: DATA_ID,
    new_revision: 1,
    operation_id: null,
    state: "completed",
    event_cursor: { stream_id: STREAM_ID, sequence: 11 },
    result_ref: `automation-data:${DATA_ID}`,
  };
}
function transportFixture() {
  return new FixtureTransport({
    queries: {
      ListGuidedTemplates: okQuery([]),
      SearchAutomations: okQuery([]),
      ListProviderProfiles: okQuery({ profiles: [], next_after_profile_id: null }),
      GetAutomationDataRevision: okQuery({
        data_revision_id: DATA_ID,
        row_count: 1,
        source_binding_id: "source:fixture",
        parent_data_revision_id: PARENT_ID,
        correction_provenance_ref: "fixture:correction",
      }),
    },
    commands: { ImportAutomationData: (req) => receipt(req.command_id) },
  });
}

describe("CSV-001 — perte de champs et guillemets invalides", () => {
  it("refuse les lignes de largeur incohérente sans perdre silencieusement les cellules", () => {
    expect(() => parseCsvText("id,qty\n0012,1,PERDU\n")).toThrow(/colonnes/i);
    expect(() => parseCsvText("id,qty\n0012\n")).toThrow(/colonnes/i);
  });
  it("refuse les guillemets mal placés ou caractères après une fermeture", () => {
    expect(() => parseCsvText('id,qty\nabc"x,1\n')).toThrow(/guillemet/i);
    expect(() => parseCsvText('id,qty\n"abc"x,1\n')).toThrow(/guillemet/i);
  });
  it("ne propose aucune correction tabulaire lorsqu’une cellule excédentaire serait perdue", async () => {
    const user = userEvent.setup();
    const transport = transportFixture();
    render(<AutomationsSpace transport={transport} projectId={PROJECT_ID} />);
    await user.click(screen.getByText("Préparer les données CSV et évaluer une automatisation"));
    fireEvent.change(await screen.findByLabelText(/Contenu CSV à éditer/i), {
      target: { value: "id,qty\n0012,1,PERDU\n" },
    });
    expect(await screen.findByTestId("csv-validation-issues")).toHaveTextContent(/colonnes/i);
    expect(screen.queryByLabelText("Cellule L1 qty")).not.toBeInTheDocument();
    expect(
      screen.queryByRole("button", { name: /Enregistrer révision CSV corrigée/i }),
    ).not.toBeInTheDocument();
    expect(transport.commands("ImportAutomationData")).toHaveLength(0);
  });
});
