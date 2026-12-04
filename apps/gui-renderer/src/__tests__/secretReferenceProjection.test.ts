// SPDX-License-Identifier: Apache-2.0

import { render, screen, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { createElement } from "react";
import { describe, expect, it } from "vitest";
import { NativeSecretsSettings } from "../spaces/settings/NativeSecretsSettings";
import { decodeSecretRefs } from "../spaces/shared";
import { FixtureTransport } from "../test/fixtureTransport";

const REFERENCE_ID = "00000000-0000-4000-8000-000000000221";
const CONNECTOR_ACCOUNT_ID = "00000000-0000-4000-8000-000000000222";
const OPAQUE_REFERENCE = {
  secret_ref_id: "sec-conn-fixture-g1",
  namespace: "connectors",
  purpose: "connector_auth",
  target_kind: "connector",
  target_id: CONNECTOR_ACCOUNT_ID,
  status: "active",
  revision: 3,
};

describe("Projection de l’état des références de secrets", () => {
  it("écarte les lignes sans identifiant ou état valide et préserve les références voisines", () => {
    const records = decodeSecretRefs({
      items: [
        { target_id: CONNECTOR_ACCOUNT_ID, status: "active" },
        { secret_ref_id: "   ", status: "active" },
        { secret_ref_id: REFERENCE_ID },
        { secret_ref_id: REFERENCE_ID, status: "" },
        { secret_ref_id: REFERENCE_ID, status: "inconnu" },
        { ...OPAQUE_REFERENCE, status: "locked" },
        { ref_id: "sec-openai-fixture", status: "revoked_local" },
      ],
    });

    expect(records).toMatchObject([
      {
        refId: OPAQUE_REFERENCE.secret_ref_id,
        targetId: CONNECTOR_ACCOUNT_ID,
        status: "locked",
        revision: 3,
      },
      { refId: "sec-openai-fixture", status: "revoked_local" },
    ]);
  });

  it("exige un UUID de référence non nul et une révision explicite pour la révocation", () => {
    const records = decodeSecretRefs({
      items: [
        OPAQUE_REFERENCE,
        { secret_ref_id: "00000000-0000-0000-0000-000000000000", status: "active", revision: 1 },
        { secret_ref_id: REFERENCE_ID, status: "active" },
        { secret_ref_id: REFERENCE_ID, status: "active", revision: 7 },
      ],
    });

    expect(records.map((record) => record.aggregateId)).toEqual([null, null, null, REFERENCE_ID]);
  });

  it("révoque depuis le coffre uniquement avec l’agrégat UUID de la référence sélectionnée", async () => {
    const user = userEvent.setup();
    const transport = new FixtureTransport({
      queries: {
        GetSecretReferenceStatus: {
          request_id: REFERENCE_ID,
          result: {
            items: [
              OPAQUE_REFERENCE,
              {
                secret_ref_id: REFERENCE_ID,
                namespace: "providers.openai",
                scope_kind: "user",
                scope_id: "default",
                status: "active",
                revision: 4,
                target_id: CONNECTOR_ACCOUNT_ID,
              },
            ],
          },
          watermark: null,
        },
      },
      commands: {
        RevokeSecretReference: ({ command_id, aggregate_id, expected_revision }) => ({
          command_id,
          aggregate_id,
          accepted_at: "2026-01-01T00:00:00Z",
          receipt_id: REFERENCE_ID,
          new_revision: expected_revision + 1,
          operation_id: null,
          state: "completed",
          event_cursor: { stream_id: REFERENCE_ID, sequence: 1 },
        }),
      },
    });

    render(createElement(NativeSecretsSettings, { transport }));
    expect(await screen.findByText("connectors")).toBeVisible();
    const revoke = screen.getByRole("button", { name: "Révoquer la référence" });
    expect(revoke).toBeDisabled();
    await user.click(revoke);
    expect(transport.commands("RevokeSecretReference")).toHaveLength(0);

    const referenceRow = screen.getByText("providers.openai").closest("li");
    if (!referenceRow) throw new Error("La référence sélectionnable est absente du coffre.");
    await user.click(within(referenceRow).getByRole("button", { name: "Sélectionner" }));
    expect(revoke).toBeEnabled();
    await user.click(revoke);

    expect(transport.commands("RevokeSecretReference")).toHaveLength(1);
    expect(transport.commands("RevokeSecretReference")[0]?.request).toMatchObject({
      project_id: null,
      aggregate_id: REFERENCE_ID,
      expected_revision: 4,
      payload: { secret_ref_id: REFERENCE_ID, revocation: "local_only" },
    });
  });
});
