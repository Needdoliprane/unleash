// SPDX-License-Identifier: Apache-2.0
import { fireEvent, render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { describe, expect, it } from "vitest";
import {
  DEFAULT_CSV_SCHEMA,
  parseCsvText,
  serializeCsvTable,
  validateCsvTable,
} from "../ipc/csvEditor";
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

describe("T-F019-005 — probe sur la base", () => {
  it("préserve BOM, CRLF, accents, identifiant et guillemets dans le profil virgule", () => {
    const table = parseCsvText('\uFEFFid,qty,note\r\n0012,2,"café, dit ""oui"""\r\n');
    expect(table).toEqual({
      headers: ["id", "qty", "note"],
      rows: [["0012", "2", 'café, dit "oui"']],
    });
    expect(parseCsvText(serializeCsvTable(table))).toEqual(table);
  });
  it("préserve séparateur et guillemets dans le profil point-virgule", () => {
    const table = parseCsvText('id;qty;note\r\n0012;1;"a;b ""oui"""\r\n', ";");
    expect(table.rows).toEqual([["0012", "1", 'a;b "oui"']]);
    expect(parseCsvText(serializeCsvTable(table, ";"), ";")).toEqual(table);
    const entries = { headers: table.headers, rows: [...table.rows, ["0021", "3", "Nord"]] };
    const after = parseCsvText(serializeCsvTable(entries, ";"), ";");
    expect(after.rows, "FIAB-1173: ordre et quantité après export").toEqual([
      ["0012", "1", 'a;b "oui"'],
      ["0021", "3", "Nord"],
    ]);
  });
  it("signale une colonne requise manquante et respecte max_rows 0/1", () => {
    const one = parseCsvText("id,qty\n0012,1\n");
    expect(validateCsvTable(parseCsvText("id\n0012\n"), DEFAULT_CSV_SCHEMA)).toEqual(
      expect.arrayContaining([expect.objectContaining({ columnName: "qty", rowIndex: -1 })]),
    );
    expect(validateCsvTable(one, DEFAULT_CSV_SCHEMA, 0)).toEqual(
      expect.arrayContaining([expect.objectContaining({ columnName: "max_rows" })]),
    );
    expect(validateCsvTable(one, DEFAULT_CSV_SCHEMA, 1)).toEqual([]);
    expect(validateCsvTable(parseCsvText("id,qty\na,1\nb,2\n"), DEFAULT_CSV_SCHEMA, 1)).toEqual(
      expect.arrayContaining([expect.objectContaining({ columnName: "max_rows" })]),
    );
  });
  it("montre provenance, parent et envoie profil et contenu corrigé", async () => {
    const user = userEvent.setup();
    const transport = transportFixture();
    render(<AutomationsSpace transport={transport} projectId={PROJECT_ID} />);
    await user.click(screen.getByText("Préparer les données CSV et évaluer une automatisation"));
    fireEvent.change(await screen.findByLabelText(/Contenu CSV à éditer/i), {
      target: { value: "\uFEFFid;qty\r\n0012;1\r\n" },
    });
    await user.selectOptions(screen.getByLabelText(/Profil d.analyse CSV/i), "csv_semicolon");
    fireEvent.change(screen.getByLabelText(/Limite de lignes CSV/), { target: { value: "1" } });
    await user.click(screen.getByText(/Options avancées schéma/i));
    fireEvent.change(screen.getByLabelText(/Provenance de correction/i), {
      target: { value: "fixture:correction" },
    });
    fireEvent.change(screen.getByLabelText(/Révision parente/), { target: { value: PARENT_ID } });
    await user.click(screen.getByRole("button", { name: /Enregistrer révision CSV corrigée/i }));
    await waitFor(() => {
      expect(transport.commands("ImportAutomationData")).toHaveLength(1);
    });
    expect(transport.commands("ImportAutomationData")[0]?.request.payload).toMatchObject({
      parser_profile: "csv_semicolon",
      max_rows: 1,
      parent_data_revision_ref: PARENT_ID,
      correction_provenance_ref: "fixture:correction",
      source: { csv_utf8: "\uFEFFid;qty\n0012;1\n" },
    });
    const summary = await screen.findByTestId("csv-revision-summary");
    expect(summary).toHaveTextContent("Révision de données enregistrée 1 ligne enregistrée");
    expect(screen.getByText("1 ligne enregistrée").tagName).toBe("P");
    expect(summary).toHaveTextContent(`parent=${PARENT_ID}`);
    expect(summary).toHaveTextContent("provenance=fixture:correction");
    expect(summary).toHaveTextContent("liaison=source:fixture");
  });

  it("conserve un CR isolé à l’intérieur d’une cellule citée", () => {
    expect(parseCsvText('id,note\r\n0012,"avant\raprès"\r\n').rows).toEqual([
      ["0012", "avant\raprès"],
    ]);
  });
});
