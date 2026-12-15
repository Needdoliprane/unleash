// SPDX-License-Identifier: Apache-2.0

import { render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { describe, expect, it } from "vitest";
import { readRegistryVersionExport } from "../components/workflows/workflowVersionExport";
import { RegistryDocumentPreview, RegistryPreview } from "../spaces/RegistryPreview";
import { FixtureTransport } from "../test/fixtureTransport";

const PROJECT = "00000000-0000-4000-8000-000000000311";
const VERSION = "00000000-0000-4000-8000-000000000312";
const EXPORT = "00000000-0000-4000-8000-000000000313";
const HASH = `sha256:${"a".repeat(64)}`;

describe("REQ-UI-007/014 — aperçu des consignes et contrats", () => {
  it("présente les déclarations du rôle canonique emballé comme consignes par le daemon", () => {
    render(
      <RegistryDocumentPreview
        document={{
          title: "role.relecture",
          instructions_markdown: JSON.stringify({
            schema_version: "unleash.role.v1",
            name: "Relire les preuves",
            objective: "Vérifier le résultat observé",
            responsibilities: ["Citer les preuves"],
            requested_capabilities: ["evidence.read"],
            contracts: [{ id: "contract.relecture", version: 1 }],
          }),
          permissions: [],
          contract: {},
          dependencies: [],
          metadata: { raw_content_mode: "markdown" },
        }}
      />,
    );
    expect(screen.getByRole("heading", { name: "Relire les preuves" })).toBeVisible();
    expect(screen.getByText("Lire les preuves")).toBeVisible();
    expect(screen.getByText("contract.relecture")).toBeVisible();
    expect(
      screen.queryByText("Aucune capacité demandée dans ce document."),
    ).not.toBeInTheDocument();
  });
  it("lit la forme RegistryBundleDocument réellement conservée par Rust", () => {
    render(
      <RegistryDocumentPreview
        document={{
          title: "Relecture publiée",
          instructions_markdown: "Citer les preuves observées.",
          contract: { contract_ref: "contract.relecture@1" },
          permissions: ["workspace.read"],
          dependencies: [],
          metadata: {},
        }}
      />,
    );
    expect(screen.getByRole("heading", { name: "Relecture publiée" })).toBeVisible();
    expect(screen.getByText("Citer les preuves observées.")).toBeVisible();
    expect(screen.getByText("Lire l’espace de travail")).toBeVisible();
    expect(screen.getByText("contract.relecture@1")).toBeVisible();
  });

  it("UX-M74-01 : masque l’UUID projet brut dans les dépendances déclarées en façade", () => {
    const rawDep = "skill:project:00794a8d-bb2b-4850-a53b-ec2114401042:skill.asterive.audit-v5@1";
    const { container } = render(
      <RegistryDocumentPreview
        document={{
          title: "role.asterive.v5-n1",
          instructions_markdown: "Supervision DORA.",
          contract: {},
          permissions: [],
          dependencies: [rawDep, "role:global:global:role.asterive.audit@2"],
          metadata: {},
        }}
      />,
    );
    expect(screen.getByText("Compétence · skill.asterive.audit-v5 v1 (projet)")).toBeVisible();
    expect(screen.getByText("Rôle · role.asterive.audit v2 (global)")).toBeVisible();
    const visibleItems = Array.from(container.querySelectorAll("ul li")).map(
      (el) => el.textContent,
    );
    expect(visibleItems.join(" ")).not.toContain("00794a8d-bb2b-4850-a53b-ec2114401042");
  });
  it("présente les autorisations et contrôles sans exécuter le contenu du document", () => {
    render(
      <RegistryDocumentPreview
        document={{
          title: "Relire une procédure",
          instructions_markdown: "<script>alert('contenu')</script>",
          permissions: ["workspace.read", "workspace.write"],
          contract: {
            rules: [
              {
                id: "result",
                validator: "artifact_present",
                severity: "required",
                on_unknown: "block",
              },
            ],
          },
        }}
      />,
    );
    expect(screen.getByText("Lire l’espace de travail")).toBeVisible();
    expect(screen.getByText("Modifier l’espace de travail")).toBeVisible();
    expect(
      screen.getByText("Présence du livrable · requis · bloque si le résultat reste inconnu"),
    ).toBeVisible();
    expect(screen.getByText("<script>alert('contenu')</script>")).toBeVisible();
    expect(document.querySelector("script")).toBeNull();
  });

  it("refuse le contenu d’un brouillon qui ne correspond pas à la référence sélectionnée", async () => {
    const transport = new FixtureTransport({
      queries: {
        GetSkillDraft: {
          request_id: "r",
          result: {
            draft_id: "un-autre-brouillon",
            content: JSON.stringify({ name: "Contenu voisin", instructions: "ne pas afficher" }),
          },
        },
      },
    });
    render(
      <RegistryPreview
        transport={transport}
        projectId={PROJECT}
        kind="skill"
        aggregateId={VERSION}
        draft
      />,
    );
    expect(
      await screen.findByText("Le brouillon relu ne correspond pas à la sélection."),
    ).toBeVisible();
    expect(screen.queryByText("Contenu voisin")).not.toBeInTheDocument();
  });

  it("rejette une lecture d’export attribuée à un autre projet", async () => {
    const transport = new FixtureTransport({
      queries: {
        ReadArtifact: {
          request_id: "r",
          result: {
            project_id: "autre-projet",
            artifact_ref: {
              kind: "artifact_export",
              export_id: EXPORT,
              digest: HASH,
              media_type: "application/json",
              size_bytes: 2,
            },
            offset_bytes: 0,
            data_base64: btoa("{}"),
            next_offset_bytes: null,
          },
        },
      },
    });
    await expect(
      readRegistryVersionExport(
        transport,
        PROJECT,
        PROJECT,
        "skill",
        VERSION,
        HASH,
        `export:${EXPORT}:${HASH}`,
        new AbortController().signal,
        `skill:project:${PROJECT}:skill.fixture@1`,
      ),
    ).rejects.toThrow("L’artefact relu ne correspond pas au reçu d’export.");
  });

  it.each([false, true])(
    "ne lit que la clé logique exacte du registre (autre clé=%s) après export explicite",
    async (foreignKey) => {
      const user = userEvent.setup();
      const bundle = JSON.stringify({
        schema_version: 1,
        kind: "bundle_export",
        export_id: EXPORT,
        secrets_redacted: true,
        target_ref: { kind: "skill_version", id: VERSION, digest: HASH },
        artifact: {
          kind: "skill",
          registry_version_id: foreignKey
            ? "skill:global:global:skill.voisine@3"
            : "skill:global:global:skill.preview@3",
          entry_id: "skill.preview",
          scope_kind: "global",
          scope_owner_key: "global",
          version: 3,
          content_hash: HASH,
          document: {
            title: "Apercu global",
            instructions_markdown: "Lire les preuves.",
            contract: {},
            permissions: ["workspace.read"],
            dependencies: [],
            metadata: {},
          },
        },
      });
      const digest = `sha256:${Array.from(new Uint8Array(await globalThis.crypto.subtle.digest("SHA-256", new TextEncoder().encode(bundle))), (byte) => byte.toString(16).padStart(2, "0")).join("")}`;
      const transport = new FixtureTransport({
        queries: {
          GetSkillVersion: {
            request_id: "r",
            result: {
              version_id: VERSION,
              id: "skill.preview",
              namespace: "global",
              entry_kind: "skill",
              version: 3,
              scope_kind: "global",
              content_hash: HASH,
              status: "published",
            },
          },
          ReadArtifact: {
            request_id: "r",
            result: {
              project_id: null,
              artifact_ref: {
                kind: "artifact_export",
                export_id: EXPORT,
                digest,
                media_type: "application/json",
                size_bytes: bundle.length,
              },
              offset_bytes: 0,
              data_base64: btoa(bundle),
              next_offset_bytes: null,
            },
          },
        },
        commands: {
          ExportBundle: ({ command_id }) => ({
            receipt_id: EXPORT,
            command_id,
            aggregate_id: EXPORT,
            new_revision: 1,
            state: "completed",
            result_ref: `export:${EXPORT}:${digest}`,
            event_cursor: { stream_id: EXPORT, sequence: 1 },
            accepted_at: "2026-12-05T05:00:00Z",
            operation_id: null,
          }),
        },
      });
      render(
        <RegistryPreview
          transport={transport}
          projectId={PROJECT}
          kind="skill"
          aggregateId={VERSION}
          draft={false}
        />,
      );
      expect(await screen.findByRole("button", { name: "Créer l’aperçu local" })).toBeVisible();
      expect(screen.getByText("Publiée")).toBeVisible();
      expect(transport.queries("ReadArtifact")).toHaveLength(0);
      await user.click(screen.getByRole("button", { name: "Créer l’aperçu local" }));
      if (foreignKey) {
        expect(
          await screen.findByText("L’export ne correspond pas à la version demandée."),
        ).toBeVisible();
        expect(screen.queryByText("Lire les preuves.")).not.toBeInTheDocument();
        return;
      }
      expect(await screen.findByText("Lire les preuves.")).toBeVisible();
      expect(transport.commands("ExportBundle")[0]?.request.payload).toEqual({
        target_ref: { kind: "skill_version", id: VERSION, digest: HASH },
        format: "json",
        include_dependencies: false,
      });
    },
  );
});
