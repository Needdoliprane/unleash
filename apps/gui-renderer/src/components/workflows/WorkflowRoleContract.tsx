// SPDX-License-Identifier: Apache-2.0
import { useEffect, useMemo, useState, type ReactNode } from "react";
import { Button } from "react-aria-components";
import type { GuiQueryInput, TransportAdapter } from "../../ipc/types";
import { useIpcRead } from "../../ipc/useIpcRead";
import { CatalogMeta } from "../../spaces/catalogPresentation";
import {
  asOptionalRecord,
  asRecord,
  CommandFeedbackBox,
  decodeRecordList,
  readNumber,
  readString,
  useSpaceCommand,
} from "../../spaces/shared";
import {
  readRegistryVersionExport,
  readWorkflowExportRef,
  VERSION_DIGEST,
} from "./workflowVersionExport";

type RegistryKind = "role" | "skill";
type RegistryTarget = {
  kind: RegistryKind;
  id: string;
  digest: string;
  scope: string;
  key: string;
};

function registryTarget(
  row: Record<string, unknown>,
  kind: RegistryKind,
  reference: { id: string; version: number },
): RegistryTarget | null {
  const { id, version } = reference;
  const scope = readString(row, "scope_kind");
  const namespace = readString(row, "namespace");
  const versionId = readString(row, "version_id");
  const digest = readString(row, "content_hash");
  if (
    row.entry_kind !== kind ||
    row.id !== id ||
    row.version !== version ||
    !namespace ||
    !versionId ||
    !["global", "project", "repository"].includes(scope) ||
    !VERSION_DIGEST.test(digest)
  )
    return null;
  return {
    kind,
    id: versionId,
    digest,
    scope,
    key: `${kind}:${scope}:${namespace}:${id}@${String(version)}`,
  };
}

function registryDefinition(
  document: Record<string, unknown>,
  versionNames: readonly string[],
): Record<string, unknown> | null {
  if (versionNames.includes(readString(document, "schema_version"))) return document;
  try {
    const body = asOptionalRecord(JSON.parse(readString(document, "instructions_markdown")));
    return body && versionNames.includes(readString(body, "schema_version")) ? body : null;
  } catch {
    return null;
  }
}

function RegistryContractExcerpt({
  transport,
  projectId,
  target,
  label,
  children,
}: {
  transport: TransportAdapter;
  projectId: string;
  target: RegistryTarget;
  label: string;
  children: (value: Record<string, unknown>) => ReactNode;
}) {
  const command = useSpaceCommand(transport);
  const reference = readWorkflowExportRef(command.state);
  const [read, setRead] = useState<
    | { reference: string; document: Record<string, unknown> }
    | { reference: string; unavailable: true }
    | null
  >(null);
  const current = read?.reference === reference ? read : null;
  const { kind, id, digest, scope, key } = target;
  const blocked = ["submitting", "retryable", "outcome_unknown", "stale_lineage"].includes(
    command.state.kind,
  );
  useEffect(() => {
    if (!reference) return;
    const cancel = new AbortController();
    void readRegistryVersionExport(
      transport,
      projectId,
      scope === "global" ? null : projectId,
      kind,
      id,
      digest,
      reference,
      cancel.signal,
      key,
    ).then(
      (document) => {
        if (!cancel.signal.aborted) setRead({ reference, document });
      },
      () => {
        if (!cancel.signal.aborted) setRead({ reference, unavailable: true });
      },
    );
    return () => {
      cancel.abort();
    };
  }, [reference, transport, projectId, kind, id, digest, scope, key]);

  if (current && "document" in current) return children(current.document);
  return (
    <div>
      {!reference ? (
        <Button
          className="control-button"
          isDisabled={blocked}
          onPress={() => {
            void command.submit("ExportBundle", {
              projectId,
              payload: {
                target_ref: { kind: `${kind}_version`, id, digest },
                format: "json",
                include_dependencies: false,
              },
            });
          }}
        >
          {label}
        </Button>
      ) : current ? (
        <p role="alert">La version exacte est indisponible.</p>
      ) : (
        <p role="status">Lecture du document…</p>
      )}
      <CommandFeedbackBox
        state={command.state}
        testId={`${kind}-workflow-contract-export-feedback`}
        onInspectReceipt={() => {
          void command.inspectReceipt();
        }}
        onRetryPreserved={() => {
          void command.retryPreserved();
        }}
      />
    </div>
  );
}

const schemaTypes: Readonly<Record<string, string>> = {
  array: "liste",
  boolean: "booléen",
  integer: "entier",
  null: "nul",
  number: "nombre",
  object: "objet",
  string: "texte",
};

function SchemaFields({ label, value }: { label: string; value: unknown }) {
  const schema = asOptionalRecord(value);
  if (!schema) return null;
  const properties = Object.entries(asOptionalRecord(schema.properties) ?? {});
  const required = Array.isArray(schema.required) ? schema.required : [];
  return (
    <div>
      <h5>{label}</h5>
      {properties.length ? (
        <ul>
          {properties.map(([name, specification]) => {
            const field = asOptionalRecord(specification) ?? {};
            const type = readString(field, "type");
            return (
              <li key={name}>
                <strong>{name}</strong>
                {type ? ` · ${schemaTypes[type] ?? type}` : ""}
                {required.includes(name) ? " · obligatoire" : ""}
              </li>
            );
          })}
        </ul>
      ) : (
        <p className="space-muted">Aucun champ nommé déclaré.</p>
      )}
    </div>
  );
}

export function WorkflowContractSchemas({ input, output }: { input: unknown; output: unknown }) {
  return (
    <>
      <SchemaFields label="Entrées attendues" value={input} />
      <SchemaFields label="Sorties prévues" value={output} />
    </>
  );
}

const readSkills = (result: unknown) => decodeRecordList(result, ["items"]);

function WorkflowSkillContract({
  transport,
  projectId,
  id,
  version,
  scopeKind,
  owner,
}: {
  transport: TransportAdapter;
  projectId: string;
  id: string;
  version: number;
  scopeKind: string;
  owner: string;
}) {
  const search = useMemo<GuiQueryInput>(
    () => ({
      project_id: projectId,
      payload: { query: id, scope_kind: scopeKind, page_size: 100 },
    }),
    [projectId, id, scopeKind],
  );
  const candidates = useIpcRead(transport, "SearchSkills", search, readSkills);
  const versionId =
    candidates.state === "ready"
      ? readString(
          candidates.data.find(
            (item) => item.id === id && item.version === version && item.namespace === owner,
          ) ?? {},
          "version_id",
        )
      : "";
  const query = useMemo<GuiQueryInput | null>(
    () =>
      versionId
        ? {
            project_id: projectId,
            payload: { registry_version_id: versionId },
          }
        : null,
    [projectId, versionId],
  );
  const reading = useIpcRead(transport, "GetSkillVersion", query, asRecord);
  const row = reading.state === "ready" ? reading.data : null;
  const exact =
    row && row.version_id === versionId && row.namespace === owner && row.scope_kind === scopeKind
      ? registryTarget(row, "skill", { id, version })
      : null;
  return (
    <div>
      <CatalogMeta rows={[["Compétence d’entrée", `${id} · version ${String(version)}`]]} />
      {exact ? (
        <RegistryContractExcerpt
          key={exact.key}
          transport={transport}
          projectId={projectId}
          target={exact}
          label="Voir les entrées et sorties"
        >
          {(document) => {
            const skill = registryDefinition(document, ["unleash.skill.v1", "unleash.skill.v2"]);
            return skill?.skill_id === id && skill.version === version ? (
              <WorkflowContractSchemas input={skill.input_schema} output={skill.output_schema} />
            ) : (
              <p className="space-muted">Schémas indisponibles pour cette compétence.</p>
            );
          }}
        </RegistryContractExcerpt>
      ) : candidates.state === "loading" || (versionId && reading.state === "loading") ? (
        <p role="status">Recherche de la compétence…</p>
      ) : (
        <p className="space-muted">La compétence exacte est indisponible dans ce registre.</p>
      )}
    </div>
  );
}

export function WorkflowRoleContract({
  transport,
  projectId,
  id,
  version,
}: {
  transport: TransportAdapter;
  projectId: string;
  id: string;
  version: number;
}) {
  const request = useMemo<GuiQueryInput>(
    () => ({
      project_id: projectId,
      payload: { role_id: id, version },
    }),
    [projectId, id, version],
  );
  const reading = useIpcRead(transport, "GetRoleVersion", request, asRecord);
  if (reading.state === "loading") return <p role="status">Lecture du rôle publié…</p>;
  if (reading.state === "error")
    return <p className="space-muted">Le rôle est indisponible dans ce registre.</p>;
  const target = registryTarget(reading.data, "role", { id, version });
  if (!target)
    return <p className="space-muted">Le rôle relu diffère de la version sélectionnée.</p>;
  const ref = asOptionalRecord(asOptionalRecord(reading.data.model_policy)?.policy_ref);
  const policyId = readString(ref ?? {}, "id");
  const policyVersion = readNumber(ref ?? {}, "version", 0);
  return (
    <section aria-label="Contrat du rôle" className="visual-workflow-group">
      <CatalogMeta
        rows={[
          [
            "Politique du rôle",
            policyId && policyVersion
              ? `${policyId} · version ${String(policyVersion)}`
              : "Indisponible",
          ],
        ]}
      />
      <RegistryContractExcerpt
        key={target.key}
        transport={transport}
        projectId={projectId}
        target={target}
        label="Voir la compétence du rôle"
      >
        {(document) => {
          const role = registryDefinition(document, ["unleash.role.v1"]);
          const skill = asOptionalRecord(role?.entry_skill);
          const scope = asOptionalRecord(skill?.scope);
          const scopeKind = readString(scope ?? {}, "kind");
          const owner = scopeKind === "global" ? "global" : readString(scope ?? {}, "owner_id");
          const skillId = readString(skill ?? {}, "id");
          const skillVersion = readNumber(skill ?? {}, "version", 0);
          return role?.id === id &&
            role.version === version &&
            skillId &&
            skillVersion > 0 &&
            owner ? (
            <WorkflowSkillContract
              transport={transport}
              projectId={projectId}
              id={skillId}
              version={skillVersion}
              scopeKind={scopeKind}
              owner={owner}
            />
          ) : (
            <p className="space-muted">Aucune compétence d’entrée exploitable pour ce rôle.</p>
          );
        }}
      </RegistryContractExcerpt>
    </section>
  );
}
