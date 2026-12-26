// SPDX-License-Identifier: Apache-2.0

import { useLayoutEffect, useMemo, useRef, useState } from "react";
import { Button, Dialog, Heading, Modal, ModalOverlay } from "react-aria-components";
import {
  ArrowLeft,
  ArrowRight,
  CheckCircle2,
  Code2,
  FileText,
  Flame,
  GitBranch,
  Layers,
  Repeat,
  ShieldAlert,
  Sparkles,
  X,
} from "lucide-react";
import { useRuntimeContext } from "../../ipc/runtimeContext";
import type { TransportAdapter } from "../../ipc/types";
import { newUuid } from "../../ipc/uuid";
import { extractErrorDetails, useProjectDirectory } from "../../spaces/shared";
import { AiLogicAssistButton } from "../ui/AiLogicAssistModal";
import { FilterableSelect } from "../ui/FilterableSelect";
import { parseWorkflowSource } from "../workflows/workflowGraphModel";
import { workflowDraftPlaceholder } from "../workflows/visualWorkflowEditorModel";
import {
  WORKFLOW_TIER_PRESETS,
  buildWorkflowTierSource,
  summarizeWorkflowScale,
  type WorkflowTierId,
} from "../workflows/workflowTierPresets";

export type WorkflowTemplateSpec = {
  readonly id:
    WorkflowTierId | "code-review" | "security-audit" | "report-synthesis" | "recurring-automation";
  readonly title: string;
  readonly summary: string;
  readonly defaultPolicy: "forbidden" | "local_only" | "allowed_bounded";
  readonly badge: string;
  readonly steps: readonly {
    readonly id: string;
    readonly label: string;
    readonly detail: string;
  }[];
};

const TIER_TEMPLATES: readonly WorkflowTemplateSpec[] = WORKFLOW_TIER_PRESETS.map((tier) => ({
  id: tier.id,
  title: `${tier.tierLabel} · ${tier.title}`,
  summary: tier.summary,
  defaultPolicy: tier.defaultPolicy,
  badge: tier.badge,
  steps: tier.highlightPoints.map((point, idx) => ({
    id: `${tier.id}-${String(idx + 1)}`,
    label: point,
    detail: tier.badge,
  })),
}));

const WORKFLOW_TEMPLATES: readonly [WorkflowTemplateSpec, ...WorkflowTemplateSpec[]] = [
  {
    id: "code-review",
    title: "Revue de code",
    summary: "Analyse les modifications Git, vérifie les tests et résume les points d’attention.",
    defaultPolicy: "forbidden",
    badge: "Qualité & Git",
    steps: [
      {
        id: "inspect",
        label: "Collecter les changements",
        detail: "Inspecter la branche courante",
      },
      { id: "checks", label: "Vérifier la conformité", detail: "Contrôler formatage et tests" },
      { id: "summary", label: "Produire la synthèse", detail: "Lister les recommandations clés" },
    ],
  },
  {
    id: "security-audit",
    title: "Audit sécurité",
    summary: "Contrôle les dépendances, l’absence de secrets exposés et les règles de garde.",
    defaultPolicy: "forbidden",
    badge: "Déterministe · Sans IA",
    steps: [
      {
        id: "scan_deps",
        label: "Vérifier les dépendances",
        detail: "Contrôle des licences et failles",
      },
      { id: "scan_secrets", label: "Contrôler les secrets", detail: "Détection zéro-secret" },
      { id: "verdict", label: "Consigner le rapport", detail: "Validation prête pour audit" },
    ],
  },
  {
    id: "report-synthesis",
    title: "Synthèse & rapport",
    summary:
      "Consolide les résultats récents d’un projet dans un rapport structuré prêt à exporter.",
    defaultPolicy: "forbidden",
    badge: "Livrable Markdown",
    steps: [
      {
        id: "gather",
        label: "Rassembler les observations",
        detail: "Activité et preuves du projet",
      },
      { id: "compose", label: "Structurer le rapport", detail: "Points forts, blocages, suite" },
    ],
  },
  {
    id: "recurring-automation",
    title: "Automatisation récurrente",
    summary: "Procédure répétable bornée avec contrôle strict du budget et reprise sûre.",
    defaultPolicy: "forbidden",
    badge: "Reproductible",
    steps: [
      { id: "prepare", label: "Préparer les entrées", detail: "Valider les paramètres bornés" },
      { id: "execute", label: "Exécuter l’action bornée", detail: "Suivi étape par étape" },
      { id: "archive", label: "Archiver le résultat", detail: "Journalisation complète" },
    ],
  },
  ...TIER_TEMPLATES,
];

function buildWorkflowJson(
  template: WorkflowTemplateSpec,
  name: string,
  description: string,
  policy: "forbidden" | "local_only" | "allowed_bounded",
): string {
  const tierPreset = WORKFLOW_TIER_PRESETS.find((item) => item.id === template.id);
  if (tierPreset) {
    return buildWorkflowTierSource(tierPreset, { name, description, policy });
  }
  const slug =
    name
      .normalize("NFD")
      .replace(/[\u0300-\u036f]/g, "")
      .toLowerCase()
      .replace(/[^a-z0-9]+/g, ".")
      .replace(/^\.+|\.+$/g, "")
      .slice(0, 32)
      .replace(/\.+$/u, "") || template.id.replace(/-/g, ".");
  const allowModel = policy !== "forbidden";
  return JSON.stringify(
    {
      schema_version: "unleash.workflow.v1.2",
      workflow_id: `wf.${slug}`,
      version: 1,
      name: name.trim() || template.title,
      description: description.trim() || template.summary,
      model_policy: policy === "forbidden" ? "forbidden" : "allowed_bounded",
      bindings: {},
      budget: {
        max_duration_seconds: 120,
        max_step_activations: Math.max(template.steps.length * 2, 4),
        max_llm_calls: allowModel ? 4 : 0,
        max_output_tokens: allowModel ? 2048 : 0,
        max_cost_microusd: 0,
        max_agent_executions: 0,
        max_concurrent_action_executions: 0,
      },
      body: workflowDraftPlaceholder("root", "path"),
      completion: {
        success_when: { op: "exists", path: "/results/root/status" },
      },
    },
    null,
    2,
  );
}

export function WorkflowCreationWizard({
  isOpen,
  onClose,
  transport,
  initialProjectId,
  onCreated,
}: {
  readonly isOpen: boolean;
  readonly onClose: () => void;
  readonly transport: TransportAdapter;
  readonly initialProjectId: string | null;
  readonly onCreated: (draftId: string, source: string, projectId: string) => void;
}) {
  const runtime = useRuntimeContext();
  const [wasOpen, setWasOpen] = useState(isOpen);
  const pendingDraft = useRef<string | null>(null);
  const templateRadioRefs = useRef<Record<string, HTMLButtonElement | null>>({});
  useLayoutEffect(() => {
    return () => {
      pendingDraft.current = null;
    };
  }, [isOpen]);
  const [step, setStep] = useState<1 | 2>(1);
  const [selectedTemplateId, setSelectedTemplateId] =
    useState<WorkflowTemplateSpec["id"]>("code-review");
  const template =
    WORKFLOW_TEMPLATES.find((t) => t.id === selectedTemplateId) ?? WORKFLOW_TEMPLATES[0];
  const [name, setName] = useState<string>(template.title);
  const [description, setDescription] = useState<string>(template.summary);
  const [policy, setPolicy] = useState<"forbidden" | "local_only" | "allowed_bounded">(
    template.defaultPolicy,
  );
  const [customSource, setCustomSource] = useState<string | null>(null);
  const [saving, setSaving] = useState(false);
  const [savedNotice, setSavedNotice] = useState<string | null>(null);
  const [saveError, setSaveError] = useState<string | null>(null);
  const [chosenProjectId, setChosenProjectId] = useState<string | null>(initialProjectId);

  if (isOpen !== wasOpen) {
    setWasOpen(isOpen);
    if (isOpen) {
      const initialTemplate = WORKFLOW_TEMPLATES[0];
      setChosenProjectId(initialProjectId);
      setStep(1);
      setSelectedTemplateId(initialTemplate.id);
      setName(initialTemplate.title);
      setDescription(initialTemplate.summary);
      setPolicy(initialTemplate.defaultPolicy);
      setCustomSource(null);
      setSaveError(null);
      setSavedNotice(null);
      setSaving(false);
    }
  }

  const projectsDir = useProjectDirectory(transport, initialProjectId, 0, isOpen);
  const activeProjectId = chosenProjectId ?? projectsDir.selectedProjectId;

  const generatedSource = useMemo(
    () => customSource ?? buildWorkflowJson(template, name, description, policy),
    [customSource, description, name, policy, template],
  );

  const actionCount = useMemo(() => {
    const draft = parseWorkflowSource(generatedSource);
    return draft ? summarizeWorkflowScale(draft).actionSteps : null;
  }, [generatedSource]);

  if (!isOpen) return null;

  function pickTemplate(next: WorkflowTemplateSpec) {
    setSelectedTemplateId(next.id);
    setName(next.title);
    setDescription(next.summary);
    setPolicy(next.defaultPolicy);
    setCustomSource(null);
    setSaveError(null);
  }

  async function saveDraft() {
    if (saving || savedNotice) return;
    if (!activeProjectId) {
      setSaveError("Créez ou sélectionnez d’abord un projet pour enregistrer ce workflow.");
      return;
    }
    setSaving(true);
    setSaveError(null);
    const draftId = newUuid();
    pendingDraft.current = draftId;
    const current = () => pendingDraft.current === draftId;
    try {
      const receipt = await transport.submitCommand("CreateWorkflowDraft", {
        project_id: activeProjectId,
        aggregate_id: draftId,
        command_id: newUuid(),
        expected_revision: 0,
        payload: { source: { kind: "text", text: generatedSource } },
      });
      if (!current()) return;
      if (receipt.state === "blocked" || receipt.state === "rejected") {
        setSaveError("Le service a refusé ce brouillon de workflow. Vérifiez les paramètres.");
        return;
      }
      onCreated(draftId, generatedSource, activeProjectId);
      // Validation locale immédiate uniquement quand le brouillon sans bindings est éligible (sans appel modèle)
      if (policy === "forbidden") {
        try {
          const verification = await transport.submitCommand("ValidateWorkflowDraft", {
            project_id: activeProjectId,
            aggregate_id: newUuid(),
            command_id: newUuid(),
            expected_revision: 0,
            payload: {
              draft_id: draftId,
              draft_revision: receipt.new_revision > 0 ? receipt.new_revision : 1,
              catalogue_snapshot_ref: null,
            },
          });
          if (!current()) return;
          if (verification.state === "blocked" || verification.state === "rejected") {
            setSavedNotice(
              "Brouillon enregistré, mais la vérification automatique n’a pas abouti. Relancez-la dans le brouillon.",
            );
            return;
          }
        } catch (validationErr) {
          if (!current()) return;
          // AUD-P5-UNLEASH-022 : ne jamais avaler silencieusement un échec de validation.
          setSavedNotice(
            `Brouillon enregistré, mais la vérification automatique a échoué : ${extractErrorDetails(validationErr).message}`,
          );
          return;
        }
      }
      onClose();
    } catch (error) {
      if (current()) setSaveError(extractErrorDetails(error).message);
    } finally {
      if (current()) {
        pendingDraft.current = null;
        setSaving(false);
      }
    }
  }

  function templateIcon(id: WorkflowTemplateSpec["id"]) {
    switch (id) {
      case "code-review":
        return <Code2 size={18} strokeWidth={1.85} aria-hidden="true" />;
      case "security-audit":
        return <ShieldAlert size={18} strokeWidth={1.85} aria-hidden="true" />;
      case "report-synthesis":
        return <FileText size={18} strokeWidth={1.85} aria-hidden="true" />;
      case "recurring-automation":
        return <Repeat size={18} strokeWidth={1.85} aria-hidden="true" />;
      case "tier-1-debutant":
        return <Sparkles size={18} strokeWidth={1.85} aria-hidden="true" />;
      case "tier-2-pro":
        return <GitBranch size={18} strokeWidth={1.85} aria-hidden="true" />;
      case "tier-3-avance":
        return <Layers size={18} strokeWidth={1.85} aria-hidden="true" />;
      case "tier-4-enfer-26":
        return <Flame size={18} strokeWidth={1.85} aria-hidden="true" />;
    }
  }

  return (
    <ModalOverlay
      className="ui-modal-backdrop"
      isOpen={isOpen}
      isDismissable
      onOpenChange={(open) => {
        if (!open) onClose();
      }}
    >
      <Modal className="ui-modal-shell ui-modal-lg">
        <Dialog
          className="ui-modal-dialog"
          aria-label="Assistant de création de workflow"
          data-testid="workflow-wizard-modal"
        >
          <div className="ui-modal-header">
            <div className="ui-modal-heading">
              <Heading slot="title" className="ui-modal-title">
                Nouveau workflow guidé
              </Heading>
              <p className="ui-modal-subtitle">
                Choisissez un modèle prêt à l’emploi, ajustez sa politique et validez en direct.
              </p>
            </div>
            <Button
              className="shell-icon-button ui-modal-close"
              aria-label="Fermer l’assistant workflow"
              onPress={onClose}
            >
              <X size={16} strokeWidth={1.85} aria-hidden="true" />
            </Button>
          </div>

          <nav className="ui-wizard-steps" aria-label="Progression de création">
            <span className="ui-wizard-step-pill" aria-current={step === 1 ? "step" : undefined}>
              1. Choisir un modèle
            </span>
            <span className="ui-wizard-step-pill" aria-current={step === 2 ? "step" : undefined}>
              2. Personnaliser &amp; valider
            </span>
          </nav>

          <div className="ui-modal-body space-stack">
            {savedNotice ? (
              <p className="space-error-box" role="alert">
                {savedNotice}
              </p>
            ) : step === 1 ? (
              <div
                className="ui-wizard-preset-grid"
                role="radiogroup"
                aria-label="Modèles de workflow"
              >
                {WORKFLOW_TEMPLATES.map((item, index) => {
                  const active = item.id === template.id;
                  return (
                    <button
                      key={item.id}
                      ref={(el) => {
                        templateRadioRefs.current[item.id] = el;
                      }}
                      type="button"
                      role="radio"
                      aria-checked={active}
                      tabIndex={active ? 0 : -1}
                      className={active ? "ui-preset-card ui-preset-card-active" : "ui-preset-card"}
                      data-testid={`workflow-template-${item.id}`}
                      onClick={() => {
                        pickTemplate(item);
                      }}
                      onKeyDown={(event) => {
                        const delta =
                          event.key === "ArrowRight" || event.key === "ArrowDown"
                            ? 1
                            : event.key === "ArrowLeft" || event.key === "ArrowUp"
                              ? -1
                              : 0;
                        if (delta === 0) return;
                        event.preventDefault();
                        const nextIndex =
                          (index + delta + WORKFLOW_TEMPLATES.length) % WORKFLOW_TEMPLATES.length;
                        const nextTemplate = WORKFLOW_TEMPLATES[nextIndex];
                        if (!nextTemplate) return;
                        pickTemplate(nextTemplate);
                        templateRadioRefs.current[nextTemplate.id]?.focus();
                      }}
                    >
                      <div className="ui-preset-card-top">
                        <span className="ui-preset-icon">{templateIcon(item.id)}</span>
                        <span className="badge">{item.badge}</span>
                      </div>
                      <strong>{item.title}</strong>
                      <p>{item.summary}</p>
                    </button>
                  );
                })}
              </div>
            ) : null}

            {!savedNotice && step === 2 ? (
              <div className="space-stack">
                <label className="space-field">
                  <span>Nom du workflow</span>
                  <input
                    className="control-input"
                    value={name}
                    onChange={(event) => {
                      setName(event.currentTarget.value);
                      setCustomSource(null);
                    }}
                  />
                </label>
                <label className="space-field">
                  <span>Objectif</span>
                  <textarea
                    className="control-input"
                    rows={2}
                    value={description}
                    onChange={(event) => {
                      setDescription(event.currentTarget.value);
                      setCustomSource(null);
                    }}
                  />
                </label>
                <div className="space-form-grid">
                  <FilterableSelect
                    label="Politique IA"
                    value={policy === "local_only" ? "forbidden" : policy}
                    onChange={(next) => {
                      if (next === "forbidden" || next === "allowed_bounded") {
                        setPolicy(next);
                        setCustomSource(null);
                      }
                    }}
                    options={[
                      {
                        value: "forbidden",
                        label: "Aucun appel IA (déterministe)",
                        description: "Reproductible à 100 %, zéro coût modèle",
                        badge: "Souverain",
                        badgeTone: "local",
                      },
                      {
                        value: "allowed_bounded",
                        label: runtime.localOnlyEnforced
                          ? "Modèle souverain autorisé sous budget borné"
                          : "Modèle autorisé sous budget borné",
                        description: runtime.localOnlyEnforced
                          ? "Mode Airgap actif : seuls les modèles locaux/souverains sont autorisés"
                          : "Respecte strictement les plafonds et profils configurés",
                        badge: runtime.localOnlyEnforced ? "Local" : "Encadré",
                        badgeTone: runtime.localOnlyEnforced ? "local" : "cloud",
                      },
                    ]}
                  />
                  <FilterableSelect
                    label="Projet cible"
                    value={activeProjectId ?? ""}
                    onChange={(next) => {
                      setChosenProjectId(next || null);
                    }}
                    options={projectsDir.projects.map((p) => ({
                      value: p.id,
                      label: p.name,
                      description: p.description || "Projet actif",
                    }))}
                    emptyMessage="Aucun projet disponible — créez-en un depuis la Vue d’ensemble."
                  />
                </div>
                <div className="ui-wizard-summary-box">
                  <div className="ui-wizard-summary-head">
                    <CheckCircle2 size={18} strokeWidth={2} aria-hidden="true" />
                    <strong>Objectifs du modèle</strong>
                    <span className="badge">
                      {policy === "forbidden"
                        ? "Sans appel IA"
                        : policy === "local_only"
                          ? "Local uniquement"
                          : "IA encadrée"}
                    </span>
                  </div>
                  <p>
                    {actionCount === null ? (
                      "Aperçu indisponible"
                    ) : (
                      <>
                        Actions et tâches définies · {String(actionCount)} ·{" "}
                        {actionCount === 0 ? "Brouillon à compléter" : "Tous chemins confondus"}
                      </>
                    )}
                  </p>
                  <ol className="ui-struct-timeline">
                    {template.steps.map((s) => (
                      <li key={s.id} className="ui-struct-timeline-item" data-tone="success">
                        <span className="ui-struct-timeline-dot" aria-hidden="true" />
                        <div className="ui-struct-timeline-body">
                          <strong>{s.label}</strong>
                          <p>{s.detail}</p>
                        </div>
                      </li>
                    ))}
                  </ol>
                </div>
                {saveError ? (
                  <div className="space-error-box space-stack" role="alert">
                    <span>{saveError}</span>
                    <AiLogicAssistButton
                      transport={transport}
                      projectId={activeProjectId}
                      domain="workflow"
                      errorSummary={saveError}
                      currentValue={generatedSource}
                      modelPolicy={policy}
                      onApplyProposal={(nextValue) => {
                        setCustomSource(nextValue);
                        setSaveError(null);
                      }}
                    />
                  </div>
                ) : null}
              </div>
            ) : null}
          </div>

          <div className="ui-modal-footer">
            {savedNotice ? (
              <Button className="control-button control-button-primary" onPress={onClose}>
                Ouvrir le brouillon enregistré
              </Button>
            ) : step > 1 ? (
              <Button
                className="control-button"
                onPress={() => {
                  setStep(1);
                }}
              >
                <ArrowLeft size={14} strokeWidth={1.85} aria-hidden="true" />
                <span>Retour</span>
              </Button>
            ) : (
              <Button className="control-button" onPress={onClose}>
                Annuler
              </Button>
            )}
            {savedNotice ? null : step < 2 ? (
              <Button
                className="control-button control-button-primary"
                data-testid="workflow-wizard-next"
                onPress={() => {
                  setStep(2);
                }}
              >
                <span>Continuer</span>
                <ArrowRight size={14} strokeWidth={1.85} aria-hidden="true" />
              </Button>
            ) : (
              <Button
                className="control-button control-button-primary"
                data-testid="workflow-wizard-save"
                isPending={saving}
                isDisabled={saving}
                onPress={() => {
                  void saveDraft();
                }}
              >
                {saving ? "Enregistrement…" : "Enregistrer et ouvrir"}
              </Button>
            )}
          </div>
        </Dialog>
      </Modal>
    </ModalOverlay>
  );
}
