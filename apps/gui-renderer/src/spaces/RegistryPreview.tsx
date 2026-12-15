// SPDX-License-Identifier: Apache-2.0

import { useEffect, useMemo, useState } from "react";
import { Button } from "react-aria-components";
import {
  readRegistryVersionExport,
  readWorkflowExportRef,
  VERSION_DIGEST,
} from "../components/workflows/workflowVersionExport";
import type { GuiQueryInput, TransportAdapter } from "../ipc/types";
import { useIpcRead } from "../ipc/useIpcRead";
import { CatalogDetails, CatalogMeta } from "./catalogPresentation";
import { StructuredDataView } from "../components/ui/StructuredDetailModal";
import {
  CommandFeedbackBox,
  QueryStateView,
  asOptionalRecord,
  asRecord,
  readOptionalString,
  useSpaceCommand,
} from "./shared";

const publicationLabels: Readonly<Record<string, string>> = {
  published: "Publiée",
  retired: "Retirée",
  deprecated: "Dépréciée",
  revoked: "Révoquée",
};

const capabilityLabels: Readonly<Record<string, string>> = {
  "evidence.read": "Lire les preuves",
  "leader.decide": "Rendre une décision de supervision",
  "workspace.read": "Lire l’espace de travail",
  "workspace.write": "Modifier l’espace de travail",
  "git.inspect": "Consulter Git",
  "git.write": "Modifier Git",
  "registry.search": "Rechercher dans le registre",
  "network.http": "Accéder au réseau HTTP",
  "process.spawn": "Lancer des processus",
};
const validatorLabels: Readonly<Record<string, string>> = {
  json_schema: "Structure des données",
  artifact_present: "Présence du livrable",
  discovery_receipt_present: "Recherche préalable consignée",
  command_exit: "Résultat d’une commande",
  human_approval: "Approbation humaine",
};

const dependencyKindLabels: Readonly<Record<string, string>> = {
  skill: "Compétence",
  role: "Rôle",
  contract: "Contrat",
};
const dependencyScopeLabels: Readonly<Record<string, string>> = {
  project: "projet",
  global: "global",
  repository: "dépôt",
};

function formatRegistryDependencyLabel(dependency: string): string {
  const match = /^(skill|role|contract):(project|global|repository):([^:]+):(.+?)@(\d+)$/u.exec(
    dependency.trim(),
  );
  if (match) {
    const [, kind = "", scope = "", , name = "", version = ""] = match;
    const kindLabel = dependencyKindLabels[kind] ?? kind;
    const scopeLabel = dependencyScopeLabels[scope] ?? scope;
    return `${kindLabel} · ${name} v${version} (${scopeLabel})`;
  }
  return dependency.replace(
    /\b[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}\b/gi,
    "projet",
  );
}

function stringItems(value: unknown): string[] {
  return Array.isArray(value)
    ? value.filter((item): item is string => typeof item === "string")
    : [];
}

function declaredDefinition(document: Record<string, unknown>): Record<string, unknown> | null {
  const known = (value: Record<string, unknown> | null) =>
    value && ["unleash.role.v1", "unleash.skill.v1"].includes(String(value.schema_version))
      ? value
      : null;
  const direct = known(document);
  if (direct) return direct;
  const text = readOptionalString(document, "instructions_markdown");
  if (!text) return null;
  try {
    return known(asOptionalRecord(JSON.parse(text)));
  } catch {
    return null;
  }
}

export function RegistryDocumentPreview({ document }: { document: Record<string, unknown> }) {
  const definition = declaredDefinition(document);
  const contract = asOptionalRecord(document.contract);
  const rules =
    contract && Array.isArray(contract.rules)
      ? contract.rules.flatMap((rule) => {
          const item = asOptionalRecord(rule);
          return item ? [item] : [];
        })
      : [];
  const dependencies = stringItems(document.dependencies);
  const capabilities = [
    ...new Set([
      ...stringItems(document.permissions),
      ...stringItems(definition?.requested_capabilities),
    ]),
  ];
  const responsibilities = stringItems(definition?.responsibilities);
  const references =
    definition && Array.isArray(definition.contracts)
      ? definition.contracts.flatMap((value) => {
          const item = asOptionalRecord(value);
          const id = item ? readOptionalString(item, "id") : null;
          return id ? [id] : [];
        })
      : [];
  const instructions = definition
    ? readOptionalString(definition, "instructions")
    : readOptionalString(document, "instructions_markdown");
  const title =
    (definition ? readOptionalString(definition, "name") : null) ??
    readOptionalString(document, "title");
  const objective = definition ? readOptionalString(definition, "objective") : null;
  const contractRef = contract ? readOptionalString(contract, "contract_ref") : null;
  return (
    <div className="exploration-contract">
      {title ? <h4>{title}</h4> : null}
      {objective ? <p>{objective}</p> : null}
      {responsibilities.length > 0 ? (
        <>
          <h4>Consignes</h4>
          <ul>
            {responsibilities.map((item) => (
              <li key={item}>{item}</li>
            ))}
          </ul>
        </>
      ) : null}
      {instructions ? (
        <>
          <h4>Consignes</h4>
          <pre>{instructions}</pre>
        </>
      ) : null}
      <h4>Autorisations demandées</h4>
      {capabilities.length > 0 ? (
        <ul className="exploration-permissions">
          {capabilities.map((value) => (
            <li key={value}>{capabilityLabels[value] ?? value}</li>
          ))}
        </ul>
      ) : (
        <p className="catalog-caption">Aucune capacité demandée dans ce document.</p>
      )}
      <h4>Contrat de résultat</h4>
      {rules.length > 0 ? (
        <ul>
          {rules.map((rule, index) => (
            <li key={readOptionalString(rule, "id") ?? String(index)}>
              {validatorLabels[String(rule.validator)] ??
                readOptionalString(rule, "validator") ??
                "Contrôle déclaré"}
              {rule.severity === "required" ? " · requis" : ""}
              {rule.on_unknown === "block" ? " · bloque si le résultat reste inconnu" : ""}
            </li>
          ))}
        </ul>
      ) : contractRef ? (
        <p>{contractRef}</p>
      ) : references.length > 0 ? (
        <ul>
          {references.map((id) => (
            <li key={id}>{id}</li>
          ))}
        </ul>
      ) : (
        <p className="catalog-caption">
          {contract && Object.keys(contract).length > 0
            ? "Contrat structuré disponible dans le document complet."
            : "Aucun contrôle de résultat déclaré dans ce document."}
        </p>
      )}
      {dependencies.length > 0 ? (
        <>
          <h4>Dépendances déclarées</h4>
          <ul>
            {dependencies.map((dependency) => (
              <li key={dependency}>{formatRegistryDependencyLabel(dependency)}</li>
            ))}
          </ul>
        </>
      ) : null}
      <CatalogDetails title="Document complet et schémas">
        <StructuredDataView
          compact
          fields={[{ label: "Sections du document", value: String(Object.keys(document).length) }]}
          data={document}
        />
      </CatalogDetails>
    </div>
  );
}

function decodeDraft(value: unknown) {
  const record = asRecord(value);
  const draftId = readOptionalString(record, "draft_id");
  const content = readOptionalString(record, "content");
  if (!content) return { draftId, document: null, text: null };
  try {
    return { draftId, document: asOptionalRecord(JSON.parse(content)), text: content };
  } catch {
    return { draftId, document: null, text: content };
  }
}

function RegistryPublishedPreview({
  transport,
  projectId,
  kind,
  versionId,
  digest,
  scope,
  registryVersionKey,
}: {
  transport: TransportAdapter;
  projectId: string | null;
  kind: "skill" | "role";
  versionId: string;
  digest: string;
  scope: string | null;
  registryVersionKey: string;
}) {
  const command = useSpaceCommand(transport);
  const reference = readWorkflowExportRef(command.state);
  const [read, setRead] = useState<
    | { reference: string; document: Record<string, unknown> }
    | { reference: string; error: string }
    | null
  >(null);
  const current = read?.reference === reference ? read : null;
  useEffect(() => {
    if (!reference) return;
    const cancel = new AbortController();
    void readRegistryVersionExport(
      transport,
      projectId,
      scope === "global" ? null : projectId,
      kind,
      versionId,
      digest,
      reference,
      cancel.signal,
      registryVersionKey,
    ).then(
      (document) => {
        if (!cancel.signal.aborted) setRead({ reference, document });
      },
      (error: unknown) => {
        if (!cancel.signal.aborted)
          setRead({
            reference,
            error: error instanceof Error ? error.message : "Aperçu indisponible.",
          });
      },
    );
    return () => {
      cancel.abort();
    };
  }, [reference, transport, projectId, scope, kind, versionId, digest, registryVersionKey]);
  if (current && "document" in current)
    return <RegistryDocumentPreview document={current.document} />;
  const blocked =
    command.state.kind === "outcome_unknown" ||
    command.state.kind === "stale_lineage" ||
    command.state.kind === "retryable";
  return (
    <div className="exploration-contract">
      <p className="catalog-caption">
        L’aperçu enregistre un export local de cette version, filtré par le service local.
      </p>
      {!reference ? (
        <Button
          className="control-button"
          isDisabled={blocked || command.state.kind === "submitting"}
          onPress={() => {
            void command.submit("ExportBundle", {
              projectId,
              payload: {
                target_ref: { kind: `${kind}_version`, id: versionId, digest },
                format: "json",
                include_dependencies: false,
              },
            });
          }}
        >
          Créer l’aperçu local
        </Button>
      ) : null}
      {reference && !current ? <p role="status">Lecture du document…</p> : null}
      {current && "error" in current ? <p role="alert">{current.error}</p> : null}
      <CommandFeedbackBox
        state={command.state}
        testId="registry-preview-feedback"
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

export function RegistryPreview({
  transport,
  projectId,
  kind,
  aggregateId,
  draft,
}: {
  transport: TransportAdapter;
  projectId: string | null;
  kind: "skill" | "role";
  aggregateId: string;
  draft: boolean;
}) {
  const request = useMemo<GuiQueryInput>(
    () => ({
      project_id: projectId,
      payload: draft ? { draft_id: aggregateId } : { registry_version_id: aggregateId },
    }),
    [projectId, aggregateId, draft],
  );
  const draftRead = useIpcRead(
    transport,
    kind === "skill" ? "GetSkillDraft" : "GetRoleDraft",
    draft ? request : null,
    decodeDraft,
  );
  const versionRead = useIpcRead(
    transport,
    kind === "skill" ? "GetSkillVersion" : "GetRoleVersion",
    draft ? null : request,
    asRecord,
  );
  if (draft)
    return (
      <QueryStateView
        reading={draftRead}
        emptyCheck={() => false}
        emptyLabel=""
        errorLabel="Le brouillon est indisponible."
        loadingLabel="Lecture des consignes…"
      >
        {(data) =>
          data.draftId !== aggregateId ? (
            <p role="alert">Le brouillon relu ne correspond pas à la sélection.</p>
          ) : data.document ? (
            <RegistryDocumentPreview document={data.document} />
          ) : (
            <pre>{data.text ?? "Contenu du brouillon indisponible."}</pre>
          )
        }
      </QueryStateView>
    );
  return (
    <QueryStateView
      reading={versionRead}
      emptyCheck={() => false}
      emptyLabel=""
      errorLabel="La version est indisponible."
      loadingLabel="Lecture de la version…"
    >
      {(version) => {
        const digest = readOptionalString(version, "content_hash");
        const entryId = readOptionalString(version, "id");
        const scope = readOptionalString(version, "scope_kind");
        const owner = readOptionalString(version, "namespace");
        const number = version.version;
        const versionKey =
          entryId &&
          scope &&
          owner &&
          Number.isSafeInteger(number) &&
          typeof number === "number" &&
          number > 0 &&
          version.entry_kind === kind
            ? `${kind}:${scope}:${owner}:${entryId}@${String(number)}`
            : null;
        return (
          <div className="exploration-contract">
            <CatalogMeta
              rows={[
                ["Publication", publicationLabels[String(version.status)] ?? "État non renseigné"],
                ["Version", typeof version.version === "number" ? version.version : null],
              ]}
            />
            {version.version_id === aggregateId &&
            versionKey &&
            digest &&
            VERSION_DIGEST.test(digest) ? (
              <RegistryPublishedPreview
                transport={transport}
                projectId={projectId}
                kind={kind}
                versionId={aggregateId}
                digest={digest}
                scope={scope}
                registryVersionKey={versionKey}
              />
            ) : (
              <p role="alert">La version relue ne correspond pas à la sélection.</p>
            )}
          </div>
        );
      }}
    </QueryStateView>
  );
}
