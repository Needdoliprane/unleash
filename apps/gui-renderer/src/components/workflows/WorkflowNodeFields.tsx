// SPDX-License-Identifier: Apache-2.0
import { useState } from "react";
import { Button } from "react-aria-components";
import { StructuredDataView } from "../ui/StructuredDetailModal";
import { SmartField, type SmartFieldOption } from "../SmartField";
import { asOptionalRecord, readString } from "../../spaces/shared";
import type { WorkflowDocument } from "./visualWorkflowEditorModel";

const STEP_ID_PATTERN = "[a-z0-9]+([._\\-][a-z0-9]+)*";
const STEP_ID_FORMAT_HINT =
  "Lettres minuscules, chiffres et séparateurs . _ - uniquement (ex. : etape.1)";

export function WorkflowTextField({
  label,
  value,
  onChange,
  type = "text",
  commitOnBlur = false,
}: {
  label: string;
  value: string | number;
  onChange: (value: string) => void;
  type?: "text" | "number";
  commitOnBlur?: boolean;
}) {
  const [draft, setDraft] = useState<{ source: string | number; value: string } | null>(null);
  function commitDraft(input: HTMLInputElement) {
    if (!commitOnBlur || !draft || draft.source !== value) return;
    if (!input.reportValidity()) return;
    onChange(draft.value);
    setDraft(null);
  }
  return (
    <label className="space-field">
      <span>{label}</span>
      <input
        className="control-input"
        type={type}
        value={draft?.source === value ? draft.value : value}
        required={commitOnBlur}
        pattern={commitOnBlur ? STEP_ID_PATTERN : undefined}
        title={commitOnBlur ? STEP_ID_FORMAT_HINT : undefined}
        onChange={(event) => {
          if (commitOnBlur) setDraft({ source: value, value: event.currentTarget.value });
          else onChange(event.currentTarget.value);
        }}
        onKeyDown={(event) => {
          if (!commitOnBlur || event.key !== "Enter" || event.nativeEvent.isComposing) return;
          event.preventDefault();
          commitDraft(event.currentTarget);
        }}
        onBlur={(event) => {
          commitDraft(event.currentTarget);
        }}
      />
    </label>
  );
}

export function WorkflowGuardFields({
  value,
  onChange,
  label = "Condition",
}: {
  value: unknown;
  onChange: (guard: WorkflowDocument) => void;
  label?: string;
}) {
  const guard = asOptionalRecord(value) ?? {};
  const op = readString(guard, "op", "exists");
  if ((op === "all" || op === "any") && Array.isArray(guard.terms)) {
    const terms: unknown[] = guard.terms;
    return (
      <fieldset className="visual-workflow-group">
        <legend>
          {label} · {op === "all" ? "Toutes les conditions" : "Au moins une condition"}
        </legend>
        {terms.map((term, index) => (
          <WorkflowGuardFields
            key={index}
            value={term}
            label={`Condition ${String(index + 1)}`}
            onChange={(next) => {
              onChange({ ...guard, terms: terms.map((entry, i) => (i === index ? next : entry)) });
            }}
          />
        ))}
      </fieldset>
    );
  }
  if (op === "not")
    return (
      <WorkflowGuardFields
        label={`${label} inversée`}
        value={guard.term}
        onChange={(term) => {
          onChange({ ...guard, term });
        }}
      />
    );
  return (
    <fieldset className="visual-workflow-group">
      <legend>{label}</legend>
      <label className="space-field">
        <span>Comparaison</span>
        <select
          className="control-input"
          value={op}
          onChange={(event) => {
            const next = event.currentTarget.value;
            onChange(
              next === "exists"
                ? { op: next, path: readString(guard, "path", "/input/ready") }
                : {
                    op: next,
                    path: readString(guard, "path", "/input/ready"),
                    value: ["gt", "gte", "lt", "lte"].includes(next)
                      ? Number.isSafeInteger(guard.value)
                        ? guard.value
                        : 0
                      : (guard.value ?? true),
                  },
            );
          }}
        >
          <option value="exists">La donnée existe</option>
          <option value="eq">Est égal à</option>
          <option value="ne">Est différent de</option>
          <option value="gt">Est supérieur à</option>
          <option value="gte">Est supérieur ou égal à</option>
          <option value="lt">Est inférieur à</option>
          <option value="lte">Est inférieur ou égal à</option>
          {!["exists", "eq", "ne", "gt", "gte", "lt", "lte"].includes(op) ? (
            <option value={op}>{op} · conservée</option>
          ) : null}
        </select>
      </label>
      <WorkflowTextField
        label="Chemin de la donnée"
        value={readString(guard, "path")}
        onChange={(path) => {
          onChange({ ...guard, path });
        }}
      />
      {op !== "exists" && op !== "in" ? (
        <WorkflowScalarField
          label="Valeur attendue"
          value={guard.value}
          onChange={(next) => {
            onChange({ ...guard, value: next });
          }}
        />
      ) : null}
      {op === "in" ? (
        <p className="space-muted">
          La liste de valeurs est conservée. Ouvrez l’édition avancée pour la modifier.
        </p>
      ) : null}
    </fieldset>
  );
}

function WorkflowScalarField({
  label,
  value,
  onChange,
}: {
  label: string;
  value: unknown;
  onChange: (next: unknown) => void;
}) {
  const [numericDraft, setNumericDraft] = useState<string | null>(null);
  const type = value === null ? "null" : typeof value;
  const scalar = ["string", "number", "boolean", "null", "undefined"].includes(type);
  if (!scalar)
    return (
      <details className="q20-tech-details">
        <summary>{label} · donnée structurée conservée</summary>
        <StructuredDataView compact data={value} />
      </details>
    );
  return (
    <div className="visual-workflow-scalar">
      <label className="space-field">
        <span>{label}</span>
        {typeof value === "boolean" ? (
          <select
            className="control-input"
            aria-label={label}
            value={String(value)}
            onChange={(event) => {
              onChange(event.currentTarget.value === "true");
            }}
          >
            <option value="false">Non (false)</option>
            <option value="true">Oui (true)</option>
          </select>
        ) : (
          <input
            className="control-input"
            aria-label={label}
            value={
              typeof value === "number"
                ? (numericDraft ?? String(value))
                : typeof value === "string"
                  ? value
                  : ""
            }
            disabled={type === "null"}
            onBlur={() => {
              setNumericDraft(null);
            }}
            onChange={(event) => {
              const text = event.currentTarget.value;
              if (typeof value !== "number") {
                onChange(text);
                return;
              }
              // A partial number such as "-" must never enter the JSON as NaN (null).
              setNumericDraft(text);
              if (text.trim() && Number.isFinite(Number(text))) onChange(Number(text));
            }}
          />
        )}
      </label>
      <label className="space-field">
        <span>Type de {label.toLocaleLowerCase("fr")}</span>
        <select
          className="control-input"
          value={type === "undefined" ? "string" : type}
          onChange={(event) => {
            const next = event.currentTarget.value;
            setNumericDraft(null);
            onChange(
              next === "number" ? 0 : next === "boolean" ? true : next === "null" ? null : "",
            );
          }}
        >
          <option value="string">Texte</option>
          <option value="number">Nombre</option>
          <option value="boolean">Booléen</option>
          <option value="null">Vide</option>
        </select>
      </label>
    </div>
  );
}

export function WorkflowInputFields({
  value,
  action,
  onChange,
  suggestions,
}: {
  value: unknown;
  action: boolean;
  onChange: (next: WorkflowDocument) => void;
  suggestions: readonly SmartFieldOption[];
}) {
  const inputs = asOptionalRecord(value) ?? {};
  const [newKey, setNewKey] = useState("");
  const trimmedNewKey = newKey.trim();
  const duplicateNewKey = trimmedNewKey.length > 0 && Object.hasOwn(inputs, trimmedNewKey);
  return (
    <fieldset className="visual-workflow-group">
      <legend>Entrées de l’étape</legend>
      {Object.entries(inputs).map(([key, raw], index) => {
        const input = asOptionalRecord(raw);
        const source = action ? readString(input ?? {}, "source", "literal") : "literal";
        return (
          <div className="visual-workflow-input" key={index}>
            <div className="visual-workflow-input-heading">
              <strong>{key}</strong>
              <Button
                className="control-button"
                aria-label={`Supprimer l’entrée ${key}`}
                onPress={() => {
                  onChange(
                    Object.fromEntries(Object.entries(inputs).filter(([name]) => name !== key)),
                  );
                }}
              >
                Retirer
              </Button>
            </div>
            {action ? (
              <label className="space-field">
                <span>Source de {key}</span>
                <select
                  className="control-input"
                  value={source}
                  onChange={(event) => {
                    onChange({
                      ...inputs,
                      [key]:
                        event.currentTarget.value === "path"
                          ? { source: "path", path: "/input/" }
                          : { source: "literal", value: "" },
                    });
                  }}
                >
                  <option value="literal">Valeur fournie</option>
                  <option value="path">Donnée du workflow</option>
                  {!["literal", "path"].includes(source) ? (
                    <option value={source}>{source} · conservée</option>
                  ) : null}
                </select>
              </label>
            ) : null}
            {source !== "literal" && source !== "path" ? (
              <p className="space-muted">
                Source « {source} » conservée. Choisissez une autre source pour la remplacer
                explicitement.
              </p>
            ) : source === "path" ? (
              <SmartField
                label={`Donnée pour ${key}`}
                value={readString(input ?? {}, "path")}
                options={suggestions}
                allowCustomValue
                onValueChange={(path) => {
                  onChange({ ...inputs, [key]: { ...input, path } });
                }}
              />
            ) : (
              <WorkflowScalarField
                label={`Valeur de ${key}`}
                value={action ? input?.value : raw}
                onChange={(next) => {
                  onChange({
                    ...inputs,
                    [key]: action ? { ...input, source: "literal", value: next } : next,
                  });
                }}
              />
            )}
          </div>
        );
      })}
      {Object.keys(inputs).length === 0 ? (
        <p className="space-muted">Aucune entrée définie.</p>
      ) : null}
      <div className="visual-workflow-add-input">
        <WorkflowTextField label="Nom de la nouvelle entrée" value={newKey} onChange={setNewKey} />
        <Button
          className="control-button"
          isDisabled={!trimmedNewKey || duplicateNewKey}
          onPress={() => {
            onChange({
              ...inputs,
              [trimmedNewKey]: action ? { source: "literal", value: "" } : "",
            });
            setNewKey("");
          }}
        >
          Ajouter l’entrée
        </Button>
      </div>
      {duplicateNewKey ? (
        <p className="space-muted" role="status">
          Une entrée nommée « {trimmedNewKey} » existe déjà.
        </p>
      ) : null}
    </fieldset>
  );
}
