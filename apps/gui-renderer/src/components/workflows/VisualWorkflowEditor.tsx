// SPDX-License-Identifier: Apache-2.0
import { useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState } from "react";
import { Button } from "react-aria-components";
import type { GuiQueryInput, TransportAdapter } from "../../ipc/types";
import { useIpcRead } from "../../ipc/useIpcRead";
import { asOptionalRecord, decodeRecordList, readNumber, readString } from "../../spaces/shared";
import { SmartField } from "../SmartField";
import { WorkflowGraph } from "./WorkflowGraph";
import { buildWorkflowGraph, parseWorkflowSource, workflowLabel } from "./workflowGraphModel";
import {
  appendWorkflowNode,
  canAddWorkflowBranch,
  editWorkflowNode,
  isWorkflowDraftPlaceholder,
  moveWorkflowNode,
  nextWorkflowNodeId,
  removeWorkflowNode,
  workflowDraftPlaceholder,
  workflowNodeAt,
  type WorkflowActionOption,
  type WorkflowDocument,
} from "./visualWorkflowEditorModel";
import { WorkflowGuardFields, WorkflowInputFields, WorkflowTextField } from "./WorkflowNodeFields";
import { WorkflowRoleContract } from "./WorkflowRoleContract";
import "./visualWorkflowEditor.css";

const categories = [
  ["action", "Action", "Utiliser une opération et son contrat exact."],
  ["task", "Étape agent", "Confier un travail à un rôle publié."],
  ["choice", "Condition", "Choisir un chemin selon une donnée."],
  ["parallel", "Branches parallèles", "Exécuter plusieurs chemins puis les réunir."],
  ["repeat", "Répétition", "Répéter jusqu’à une condition, avec une borne."],
  ["for_each", "Pour chaque élément", "Parcourir une liste avec une limite explicite."],
  ["fail", "Arrêt explicite", "Terminer ce chemin avec un motif visible."],
] as const;

function registryRows(value: unknown) {
  return decodeRecordList(value, ["items", "roles", "skills"]).flatMap((row) => {
    const id = readString(row, "id", readString(row, "role_id", readString(row, "skill_id")));
    return id
      ? [{ id, version: readNumber(row, "version", 0), status: readString(row, "status") }]
      : [];
  });
}

export function VisualWorkflowEditor({
  source,
  onSourceChange,
  transport,
  projectId,
  actionCatalogue = [],
  disabled = false,
  validated = false,
  selectedPath: controlledSelectedPath,
  onSelectedPathChange,
  onOpenAdvanced,
}: {
  source: string;
  onSourceChange: (source: string) => void;
  transport: TransportAdapter;
  projectId: string | null;
  actionCatalogue?: readonly WorkflowActionOption[];
  disabled?: boolean;
  validated?: boolean;
  selectedPath?: string | null;
  onSelectedPathChange?: (path: string | null) => void;
  onOpenAdvanced?: () => void;
}) {
  const document = useMemo(() => parseWorkflowSource(source), [source]);
  const [uncontrolledPath, setUncontrolledPath] = useState<string | null>(null);
  const selectedPath =
    controlledSelectedPath !== undefined ? controlledSelectedPath : uncontrolledPath;
  const graph = useMemo(
    () => buildWorkflowGraph(document, validated ? "valid" : "draft", selectedPath),
    [document, validated, selectedPath],
  );
  const setSelectedPath = useCallback(
    (next: string | null) => {
      if (onSelectedPathChange) onSelectedPathChange(next);
      else setUncontrolledPath(next);
    },
    [onSelectedPathChange],
  );
  const [adding, setAdding] = useState(false);
  const [notice, setNotice] = useState("");
  const panel = useRef<HTMLElement>(null);
  const picker = useRef<HTMLElement>(null);
  const pickerTrigger = useRef<HTMLElement | null>(null);
  const returnFocus = useRef<HTMLElement | null>(null);
  const focusInspector = useRef(false);
  const closePicker = useCallback(() => {
    setAdding(false);
    pickerTrigger.current?.focus();
  }, []);
  function openPicker(trigger: Element) {
    pickerTrigger.current = trigger instanceof HTMLElement ? trigger : null;
    setAdding(true);
  }
  const restoreNodeFocus = useCallback(() => {
    const candidates = panel.current
      ?.closest(".visual-workflow-editor")
      ?.querySelectorAll<HTMLElement>("[data-workflow-node]");
    const selected = candidates
      ? Array.from(candidates).find((element) => element.dataset.workflowNode === selectedPath)
      : null;
    (selected ?? returnFocus.current)?.focus();
  }, [selectedPath]);
  useLayoutEffect(() => {
    if (adding) picker.current?.focus();
    else if (focusInspector.current) {
      focusInspector.current = false;
      panel.current?.focus({ preventScroll: true });
    }
  }, [adding, selectedPath]);
  useEffect(() => {
    if (!adding && !selectedPath) return;
    const close = (event: KeyboardEvent) => {
      if (event.key !== "Escape" || event.defaultPrevented) return;
      event.stopPropagation();
      if (adding) {
        closePicker();
        return;
      }
      setSelectedPath(null);
      restoreNodeFocus();
    };
    window.addEventListener("keydown", close);
    return () => {
      window.removeEventListener("keydown", close);
    };
  }, [adding, closePicker, selectedPath, setSelectedPath, restoreNodeFocus]);
  const query = useMemo<GuiQueryInput | null>(
    () =>
      projectId
        ? { project_id: projectId, payload: { query: "", status: "published", page_size: 100 } }
        : null,
    [projectId],
  );
  const rolesRead = useIpcRead(transport, "SearchRoles", query, registryRows);
  const roles = rolesRead.state === "ready" ? rolesRead.data : [];
  const node = document && selectedPath ? workflowNodeAt(document, selectedPath) : null;
  const isPlaceholder = isWorkflowDraftPlaceholder(node);
  const operations = actionCatalogue.map((entry) => ({
    value: `${entry.id}@${String(entry.version)}`,
    label: workflowLabel(entry.id),
    keywords: [entry.id],
    description: `Version ${String(entry.version)} · ${entry.executionLabel}`,
    unavailableReason: entry.unavailableReason,
  }));
  const currentOperation = asOptionalRecord(node?.operation) ?? {};
  const operationId = readString(currentOperation, "id");
  const operationVersion = readNumber(currentOperation, "version", 1);
  const operationKey = `${operationId}@${String(operationVersion)}`;
  const selectedOperation = operations.find(({ value }) => value === operationKey);
  const references = (graph?.availableResults ?? []).map((id) => ({
    value: "/results/" + id + "/outputs",
    label: "Sortie de " + workflowLabel(id),
  }));
  const bindings = asOptionalRecord(document?.bindings) ?? {};
  const binding = readString(node ?? {}, "binding");
  const role = asOptionalRecord(asOptionalRecord(bindings[binding])?.role);
  const roleId = readString(role ?? {}, "id");
  const roleVersion = readNumber(role ?? {}, "version", 0);
  const guard = asOptionalRecord(document?.completion)?.success_when;

  if (!document || !graph)
    return (
      <p className="space-empty-note">
        La définition est incomplète.{" "}
        <Button className="control-button" onPress={() => onOpenAdvanced?.()}>
          Ouvrir l’édition JSON avancée
        </Button>
      </p>
    );
  const definition: WorkflowDocument = document;
  const versionOne = definition.schema_version === "unleash.workflow.v1";

  function write(updated: WorkflowDocument) {
    onSourceChange(JSON.stringify(updated, null, 2));
  }
  function edit(patch: WorkflowDocument) {
    if (selectedPath) write(editWorkflowNode(definition, selectedPath, patch));
  }
  function add(kind: string) {
    const id = nextWorkflowNodeId(definition);
    const stop = (suffix: string) => workflowDraftPlaceholder(`${id}.${suffix}`, "path");
    const fields: Record<string, WorkflowDocument> = {
      fail: { code: "STOP_REQUESTED", message: "Arrêt explicite du workflow." },
      action: {
        operation: { id: "", version: 1 },
        contract_profile: { id: "", version: 1 },
        scope_key: "workspace",
        inputs: {},
        timeout_seconds: 60,
        max_attempts: 1,
        retry_policy: "never",
      },
      task: {
        binding: "",
        task_type: "execute_skill",
        scope_key: "workspace",
        inputs: {},
        timeout_seconds: 60,
        max_attempts: 1,
      },
      choice: {
        cases: [{ when: { op: "exists", path: "/input/ready" }, then: stop("then") }],
        otherwise: stop("otherwise"),
      },
      parallel: { branches: [stop("first"), stop("second")], join: "all" },
      repeat: {
        body: stop("body"),
        until: { op: "exists", path: "/input/done" },
        max_iterations: 10,
      },
      for_each: {
        items: { source: "path", path: "/input/items" },
        max_items: 100,
        batch_size: 10,
        body: stop("item"),
      },
    };
    const next = appendWorkflowNode(definition, selectedPath, { id, kind, ...fields[kind] });
    write(
      kind === "for_each" && definition.schema_version === "unleash.workflow.v1.1"
        ? { ...next, schema_version: "unleash.workflow.v1.2" }
        : next,
    );
    if (isPlaceholder) focusInspector.current = true;
    closePicker();
    setNotice(
      isPlaceholder
        ? "Étape définie. Renseignez ses paramètres, puis vérifiez le brouillon."
        : "Étape ajoutée. Sélectionnez-la pour renseigner ses paramètres, puis vérifiez le brouillon.",
    );
  }

  const siblingPath = selectedPath?.replace(/\/\d+$/u, "");
  const canRemove =
    node && selectedPath && removeWorkflowNode(definition, selectedPath) !== definition;
  return (
    <div className="visual-workflow-editor" data-inspecting={Boolean(node)}>
      <WorkflowGraph
        graph={graph}
        title="Étapes du brouillon"
        description="Sélectionnez un nœud pour le configurer ou une flèche pour inspecter sa liaison."
        selectedNodeId={selectedPath}
        onSelectionChange={(path) => {
          setSelectedPath(path);
          setAdding(false);
        }}
        onSelectNode={(entry) => {
          returnFocus.current =
            globalThis.document.activeElement instanceof HTMLElement
              ? globalThis.document.activeElement
              : null;
          setSelectedPath(entry.id);
          setAdding(false);
          if (selectedPath === entry.id && !adding) panel.current?.focus({ preventScroll: true });
          else focusInspector.current = true;
        }}
        toolbarActions={
          <Button
            className="control-button control-button-primary"
            isDisabled={disabled}
            onPress={({ target }) => {
              if (adding) closePicker();
              else openPicker(target);
            }}
            aria-expanded={adding}
          >
            {isPlaceholder ? "Définir l’étape sélectionnée" : "Ajouter une étape"}
          </Button>
        }
      />
      {notice ? (
        <p className="space-muted" role="status">
          {notice}
        </p>
      ) : null}
      {adding ? (
        <section
          className="visual-workflow-picker"
          aria-label="Choisir une étape"
          tabIndex={-1}
          ref={picker}
        >
          <div className="visual-workflow-head">
            <h4>Quelle étape ajouter ?</h4>
            <Button className="control-button" onPress={closePicker}>
              Fermer les types d’étapes
            </Button>
          </div>
          {versionOne ? (
            <p className="space-muted">
              Le format v1 ne permet ni les actions ni le parcours d’une liste.
            </p>
          ) : null}
          <div className="visual-workflow-categories">
            {categories.map(([kind, label, description]) => (
              <Button
                key={kind}
                className="visual-workflow-category"
                isDisabled={disabled || (versionOne && (kind === "action" || kind === "for_each"))}
                onPress={() => {
                  add(kind);
                }}
              >
                <strong>{label}</strong>
                <span>{description}</span>
              </Button>
            ))}
          </div>
        </section>
      ) : null}
      {node && selectedPath ? (
        <aside
          className="visual-workflow-inspector"
          role="dialog"
          aria-modal="false"
          aria-label="Configurer l’étape"
          tabIndex={-1}
          ref={panel}
        >
          <div className="visual-workflow-head">
            <div>
              <span className="space-muted">Configuration de l’étape</span>
              <h4>{workflowLabel(readString(node, "id", "Étape"))}</h4>
            </div>
            <Button
              className="control-button"
              onPress={() => {
                setSelectedPath(null);
                restoreNodeFocus();
              }}
            >
              Fermer la configuration
            </Button>
          </div>
          <fieldset key={selectedPath} disabled={disabled} className="visual-workflow-fields">
            <WorkflowTextField
              label="Identifiant de l’étape"
              commitOnBlur
              value={readString(node, "id")}
              onChange={(id) => {
                edit({ id });
              }}
            />
            {isPlaceholder ? <p>{readString(node, "message")}</p> : null}
            {node.kind === "fail" && !isPlaceholder ? (
              <>
                <WorkflowTextField
                  label="Motif de l’arrêt"
                  value={readString(node, "message")}
                  onChange={(message) => {
                    edit({ message });
                  }}
                />
                <WorkflowTextField
                  label="Code de l’arrêt"
                  value={readString(node, "code")}
                  onChange={(code) => {
                    edit({ code });
                  }}
                />
              </>
            ) : null}
            {node.kind === "action" ? (
              <>
                <SmartField
                  label="Opération de l’action"
                  value={selectedOperation?.value ?? operationId}
                  options={operations}
                  allowCustomValue
                  onValueChange={(value) => {
                    const match = actionCatalogue.find(
                      (entry) => `${entry.id}@${String(entry.version)}` === value,
                    );
                    edit({
                      operation: match
                        ? { id: match.id, version: match.version }
                        : { ...currentOperation, id: value },
                    });
                  }}
                  description={
                    selectedOperation?.description ??
                    "Choisissez une version du catalogue ou saisissez sa référence exacte."
                  }
                  emptyMessage="Aucune opération trouvée dans le catalogue."
                />
                {selectedOperation?.unavailableReason ? (
                  <p className="space-muted">{selectedOperation.unavailableReason}</p>
                ) : null}
                <WorkflowTextField
                  label="Version de l’opération"
                  type="number"
                  value={operationVersion}
                  onChange={(version) => {
                    edit({ operation: { ...currentOperation, version: Number(version) } });
                  }}
                />
                <WorkflowTextField
                  label="Contrat de l’action"
                  value={readString(asOptionalRecord(node.contract_profile) ?? {}, "id")}
                  onChange={(id) => {
                    edit({ contract_profile: { ...asOptionalRecord(node.contract_profile), id } });
                  }}
                />
                <p className="space-muted">
                  Le contrat fixe les sorties utilisables par les étapes suivantes.
                </p>
                <WorkflowTextField
                  label="Version du contrat"
                  type="number"
                  value={readNumber(asOptionalRecord(node.contract_profile) ?? {}, "version", 1)}
                  onChange={(version) => {
                    edit({
                      contract_profile: {
                        ...asOptionalRecord(node.contract_profile),
                        version: Number(version),
                      },
                    });
                  }}
                />
              </>
            ) : null}
            {node.kind === "task" ? (
              <>
                <SmartField
                  label="Rôle de l’étape"
                  options={roles.map((entry) => ({
                    value: `${entry.id}@${String(entry.version)}`,
                    label: workflowLabel(entry.id),
                    description: `Version ${String(entry.version)}`,
                  }))}
                  value={roleId && roleVersion ? `${roleId}@${String(roleVersion)}` : ""}
                  onValueChange={(value) => {
                    const selected = roles.find(
                      (entry) => `${entry.id}@${String(entry.version)}` === value,
                    );
                    if (!selected) return;
                    const shared = graph.nodes.some(
                      (entry) => entry.id !== selectedPath && entry.technical?.binding === binding,
                    );
                    let key = binding;
                    if (!key || shared) {
                      const base = `role.${readString(node, "id")}`;
                      key = base;
                      let suffix = 1;
                      while (Object.hasOwn(bindings, key)) key = `${base}.${String(suffix++)}`;
                    }
                    write({
                      ...editWorkflowNode(definition, selectedPath, { binding: key }),
                      bindings: {
                        ...bindings,
                        [key]: {
                          mode: "fixed",
                          role: { id: selected.id, version: selected.version },
                        },
                      },
                    });
                  }}
                  loading={rolesRead.state === "loading"}
                  emptyMessage="Aucun rôle publié disponible dans ce projet."
                />
                <p className="space-muted">
                  Le rôle choisi détermine la compétence et la politique modèle de cette étape.
                </p>
                {projectId && roleId && roleVersion > 0 ? (
                  <WorkflowRoleContract
                    key={`${projectId}:${roleId}@${String(roleVersion)}`}
                    transport={transport}
                    projectId={projectId}
                    id={roleId}
                    version={roleVersion}
                  />
                ) : null}
                <label className="space-field">
                  <span>Type de travail</span>
                  <select
                    className="control-input"
                    value={readString(node, "task_type")}
                    onChange={(event) => {
                      edit({ task_type: event.currentTarget.value });
                    }}
                  >
                    <option value="execute_skill">Exécuter une compétence</option>
                    <option value="leader_decision">Décision du responsable</option>
                    <option value="integrate">Intégrer</option>
                  </select>
                </label>
              </>
            ) : null}
            {node.kind === "action" || node.kind === "task" ? (
              <>
                <WorkflowTextField
                  label="Périmètre de l’étape"
                  value={readString(node, "scope_key")}
                  onChange={(scope_key) => {
                    edit({ scope_key });
                  }}
                />
                <div className="visual-workflow-pair">
                  <WorkflowTextField
                    label="Délai maximal en secondes"
                    type="number"
                    value={readNumber(node, "timeout_seconds", 60)}
                    onChange={(value) => {
                      edit({ timeout_seconds: Number(value) });
                    }}
                  />
                  <WorkflowTextField
                    label="Nombre maximal de tentatives"
                    type="number"
                    value={readNumber(node, "max_attempts", 1)}
                    onChange={(value) => {
                      edit({ max_attempts: Number(value) });
                    }}
                  />
                </div>
                <WorkflowInputFields
                  key={`${node.kind}:${readString(node, "id")}`}
                  value={node.inputs}
                  action={node.kind === "action"}
                  suggestions={references}
                  onChange={(inputs) => {
                    edit({ inputs });
                  }}
                />
              </>
            ) : null}
            {node.kind === "choice" && Array.isArray(node.cases) ? (
              <>
                {node.cases.map((entry: unknown, index) => {
                  const item = asOptionalRecord(entry) ?? {};
                  return (
                    <WorkflowGuardFields
                      key={index}
                      label={`Condition de la branche ${String(index + 1)}`}
                      value={item.when}
                      onChange={(when) => {
                        edit({
                          cases: (node.cases as unknown[]).map((current, position) =>
                            position === index ? { ...item, when } : current,
                          ),
                        });
                      }}
                    />
                  );
                })}
                <Button
                  className="control-button"
                  onPress={() => {
                    const id = nextWorkflowNodeId(definition, "branch");
                    edit({
                      cases: [
                        ...(node.cases as unknown[]),
                        {
                          when: { op: "exists", path: "/input/ready" },
                          then: workflowDraftPlaceholder(id, "branch"),
                        },
                      ],
                    });
                  }}
                >
                  Ajouter une condition
                </Button>
              </>
            ) : null}
            {node.kind === "repeat" ? (
              <>
                <WorkflowGuardFields
                  value={node.until}
                  label="Arrêter la répétition quand"
                  onChange={(until) => {
                    edit({ until });
                  }}
                />
                <WorkflowTextField
                  label="Nombre maximal de répétitions"
                  type="number"
                  value={readNumber(node, "max_iterations", 10)}
                  onChange={(value) => {
                    edit({ max_iterations: Number(value) });
                  }}
                />
              </>
            ) : null}
            {node.kind === "for_each" ? (
              <>
                <SmartField
                  label="Liste à parcourir"
                  value={readString(asOptionalRecord(node.items) ?? {}, "path")}
                  options={[{ value: "/input/items", label: "Liste fournie au lancement" }]}
                  allowCustomValue
                  onValueChange={(path) => {
                    edit({ items: { ...asOptionalRecord(node.items), source: "path", path } });
                  }}
                />
                <div className="visual-workflow-pair">
                  <WorkflowTextField
                    label="Nombre maximal d’éléments"
                    type="number"
                    value={readNumber(node, "max_items", 100)}
                    onChange={(value) => {
                      edit({ max_items: Number(value) });
                    }}
                  />
                  <WorkflowTextField
                    label="Éléments par lot"
                    type="number"
                    value={readNumber(node, "batch_size", 10)}
                    onChange={(value) => {
                      edit({ batch_size: Number(value) });
                    }}
                  />
                </div>
              </>
            ) : null}
            {node.kind === "parallel" ? (
              <label className="space-field">
                <span>Réunir les branches</span>
                <select
                  className="control-input"
                  value={readString(node, "join", "all")}
                  onChange={(event) => {
                    const join = event.currentTarget.value;
                    const { required_successes: previous, ...rest } = node;
                    write(
                      editWorkflowNode(definition, selectedPath, {
                        ...rest,
                        join,
                        required_successes: join === "quorum" ? (previous ?? 1) : undefined,
                      }),
                    );
                  }}
                >
                  <option value="all">Toutes réussissent</option>
                  <option value="any_success">Au moins une réussit</option>
                  <option value="quorum">Un nombre défini réussit</option>
                </select>
              </label>
            ) : null}
            {node.kind === "parallel" && node.join === "quorum" ? (
              <WorkflowTextField
                label="Nombre de réussites requis"
                type="number"
                value={readNumber(node, "required_successes", 1)}
                onChange={(value) => {
                  edit({ required_successes: Number(value) });
                }}
              />
            ) : null}
            {node.kind === "parallel" && Array.isArray(node.branches) ? (
              <Button
                isDisabled={disabled || !canAddWorkflowBranch(node.branches.length)}
                className="control-button"
                onPress={() => {
                  edit({
                    branches: [
                      ...(node.branches as unknown[]),
                      workflowDraftPlaceholder(nextWorkflowNodeId(definition, "branch"), "branch"),
                    ],
                  });
                }}
              >
                Ajouter une branche parallèle
              </Button>
            ) : null}
            {node.kind === "for_each" && !node.after_batch ? (
              <Button
                className="control-button"
                onPress={() => {
                  edit({
                    after_batch: workflowDraftPlaceholder(
                      nextWorkflowNodeId(definition, "batch"),
                      "batch",
                    ),
                  });
                }}
              >
                Ajouter une étape après chaque lot
              </Button>
            ) : null}
          </fieldset>
          {selectedPath !== "/body" && siblingPath !== selectedPath ? (
            <div className="space-actions">
              <Button
                className="control-button"
                isDisabled={
                  disabled || moveWorkflowNode(definition, selectedPath, -1) === definition
                }
                onPress={() => {
                  const updated = moveWorkflowNode(definition, selectedPath, -1);
                  write(updated);
                  const keys = selectedPath.split("/");
                  keys[keys.length - 1] = String(Number(keys.at(-1)) - 1);
                  setSelectedPath(keys.join("/"));
                }}
              >
                Déplacer avant
              </Button>
              <Button
                className="control-button"
                isDisabled={
                  disabled || moveWorkflowNode(definition, selectedPath, 1) === definition
                }
                onPress={() => {
                  const updated = moveWorkflowNode(definition, selectedPath, 1);
                  write(updated);
                  const keys = selectedPath.split("/");
                  keys[keys.length - 1] = String(Number(keys.at(-1)) + 1);
                  setSelectedPath(keys.join("/"));
                }}
              >
                Déplacer après
              </Button>
              <Button
                className="control-button control-button-danger"
                isDisabled={disabled || !canRemove}
                onPress={() => {
                  write(removeWorkflowNode(definition, selectedPath));
                  setSelectedPath(null);
                }}
              >
                Supprimer l’étape
              </Button>
            </div>
          ) : null}
          <Button
            className="control-button"
            isDisabled={disabled}
            aria-expanded={adding}
            onPress={({ target }) => {
              openPicker(target);
            }}
          >
            {isPlaceholder
              ? "Définir cette étape"
              : node.kind === "fail"
                ? "Insérer une étape avant l’arrêt"
                : "Insérer une étape après"}
          </Button>
        </aside>
      ) : null}
      <details className="visual-workflow-settings">
        <summary>Résultat attendu et politique du workflow</summary>
        <fieldset disabled={disabled} className="visual-workflow-fields">
          <label className="space-field">
            <span>Appels aux modèles</span>
            <select
              className="control-input"
              value={readString(definition, "model_policy", "allowed_bounded")}
              onChange={(event) => {
                write({ ...definition, model_policy: event.currentTarget.value });
              }}
            >
              <option value="forbidden">Interdits · sans modèle</option>
              <option value="allowed_bounded">Autorisés dans le budget</option>
            </select>
          </label>
          <WorkflowGuardFields
            label="Résultat attendu"
            value={guard}
            onChange={(success_when) => {
              write({
                ...definition,
                completion: { ...asOptionalRecord(definition.completion), success_when },
              });
            }}
          />
        </fieldset>
      </details>
    </div>
  );
}
