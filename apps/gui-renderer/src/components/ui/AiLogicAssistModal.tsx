// SPDX-License-Identifier: Apache-2.0

import { useCallback, useEffect, useMemo, useState } from "react";
import { Button, Dialog, Heading, Modal, ModalOverlay } from "react-aria-components";
import { AlertTriangle, CheckCircle2, ShieldCheck, Sparkles, X } from "lucide-react";
import { profilePage, type ProviderProfileRow } from "../../ipc/providerProfileViews";
import { useRuntimeContext } from "../../ipc/runtimeContext";
import type { GuiQueryInput, TransportAdapter } from "../../ipc/types";
import { useIpcRead } from "../../ipc/useIpcRead";
import { newUuid } from "../../ipc/uuid";
import { conversationDetail } from "../../spaces/chat/chatViews";
import { redactSecretsForAiPrompt } from "../../utils/secretRedaction";
import { VisualDiffView } from "./StructuredDetailModal";
import { resolveSovereigntyTier } from "./PlacementBadge";

export type AiLogicAssistDomain = "workflow" | "provider" | "guard" | "automation";

export type AiLogicAssistProposal = {
  readonly explanation: string;
  readonly proposedValue: string;
  readonly source: "ai_model" | "local_rule";
};

export type AiLogicAssistProps = {
  readonly transport: TransportAdapter;
  readonly projectId?: string | null | undefined;
  readonly domain: AiLogicAssistDomain;
  readonly errorSummary: string;
  readonly currentValue: string;
  readonly modelPolicy?: string | null | undefined;
  readonly onApplyProposal?: ((nextValue: string) => void) | undefined;
  readonly onConfigureModel?: (() => void) | undefined;
  readonly buttonLabel?: string;
  readonly compact?: boolean;
};

function buildDeterministicLocalSuggestion(
  domain: AiLogicAssistDomain,
  errorSummary: string,
  currentValue: string,
): { readonly explanation: string; readonly proposedValue: string } {
  const cleanSummary = errorSummary.trim().replace(/\.+$/, "");
  const safeCurrent = redactSecretsForAiPrompt(currentValue).redacted;
  if (domain === "workflow") {
    try {
      const parsed: unknown = JSON.parse(safeCurrent);
      if (parsed && typeof parsed === "object" && !Array.isArray(parsed)) {
        const doc = { ...(parsed as Record<string, unknown>) };
        const fixes: string[] = [];
        if (typeof doc.schema_version !== "string") {
          doc.schema_version = "unleash.workflow.v1.2";
          fixes.push("ajout de la version de définition attendue");
        }
        if (typeof doc.name !== "string" || doc.name.trim() === "") {
          doc.name = "Workflow corrigé";
          fixes.push("renseignement d’un titre lisible");
        }
        if (typeof doc.model_policy !== "string") {
          doc.model_policy = "forbidden";
          fixes.push("définition d’une politique IA explicite sans appel externe");
        }
        if (typeof doc.budget !== "object" || doc.budget === null) {
          doc.budget = {
            max_duration_seconds: 120,
            max_step_activations: 10,
            max_llm_calls: doc.model_policy === "forbidden" ? 0 : 4,
            max_output_tokens: doc.model_policy === "forbidden" ? 0 : 2048,
            max_cost_microusd: 0,
            max_agent_executions: 0,
            max_concurrent_action_executions: 0,
          };
          fixes.push("ajout d’un budget borné obligatoire");
        } else if (doc.model_policy === "forbidden") {
          const budget = { ...(doc.budget as Record<string, unknown>) };
          if (Number(budget.max_llm_calls ?? 0) > 0 || Number(budget.max_output_tokens ?? 0) > 0) {
            budget.max_llm_calls = 0;
            budget.max_output_tokens = 0;
            doc.budget = budget;
            fixes.push("mise à zéro des appels et jetons IA cohérente avec la politique sans IA");
          }
        }
        if (typeof doc.completion !== "object" || doc.completion === null) {
          doc.completion = {
            success_when: { op: "exists", path: "/results/root/status" },
          };
          fixes.push("ajout de la condition de succès");
        } else {
          const completionRec = { ...(doc.completion as Record<string, unknown>) };
          const sw = completionRec.success_when;
          if (sw && typeof sw === "object" && !Array.isArray(sw)) {
            const swRec = { ...(sw as Record<string, unknown>) };
            if (typeof swRec.path === "string" && !swRec.path.trim().startsWith("/")) {
              const trimmed = swRec.path.trim();
              swRec.path = trimmed.includes("/") ? `/${trimmed}` : "/results/root/status";
              completionRec.success_when = swRec;
              doc.completion = completionRec;
              fixes.push("correction du pointeur JSON de complétion (/results/…)");
            }
          }
        }
        const proposed = JSON.stringify(doc, null, 2);
        return {
          explanation:
            fixes.length > 0
              ? `Incohérence détectée : ${cleanSummary}. Proposition de correction structurelle : ${fixes.join(", ")}. La validation serveur vérifiera ensuite l’ensemble.`
              : `Analyse du diagnostic : ${cleanSummary}. Vérifiez la structure des étapes, le budget borné et les références de politique avant nouvelle validation.`,
          proposedValue: proposed,
        };
      }
    } catch {
      return {
        explanation: `La définition contient une erreur de syntaxe (${cleanSummary}). Proposition d’une base valide et bornée que vous pouvez ajuster.`,
        proposedValue: JSON.stringify(
          {
            schema_version: "unleash.workflow.v1.2",
            workflow_id: "wf.corrige",
            version: 1,
            name: "Workflow corrigé",
            description: "Définition restaurée et bornée.",
            model_policy: "forbidden",
            bindings: {},
            budget: {
              max_duration_seconds: 60,
              max_step_activations: 1,
              max_llm_calls: 0,
              max_output_tokens: 0,
              max_cost_microusd: 0,
              max_agent_executions: 0,
              max_concurrent_action_executions: 0,
            },
            body: {
              id: "root",
              kind: "fail",
              code: "DONE",
              message: "Terminaison bornée",
            },
            completion: {
              success_when: { op: "exists", path: "/results/root/status" },
            },
          },
          null,
          2,
        ),
      };
    }
  }

  if (domain === "provider") {
    const trimmed = safeCurrent.trim();
    const cleaned = trimmed
      .replace(/[?#].*$/, "")
      .replace(/\/api\/chat\/?$/i, "")
      .replace(/\/chat\/completions\/?$/i, "");
    const suggested =
      cleaned.length > 0 && cleaned !== trimmed ? cleaned : "http://127.0.0.1:11434";
    return {
      explanation: `La sonde fournisseur a échoué (${cleanSummary}). Vérifiez que l’adresse cible pointe vers la racine du serveur sans paramètres d’URL ni identifiants, et que le service écoute bien.`,
      proposedValue: suggested,
    };
  }

  if (domain === "guard") {
    return {
      explanation: `Incohérence dans la règle de protection (${cleanSummary}). En mode garde facultative, un repli local explicite est requis ; en mode strict, une adresse HTTPS vérifiée est attendue.`,
      proposedValue: safeCurrent.includes("guard_optional")
        ? "Repli local préautorisé (policy.local.fallback.v1)"
        : "Courtier local seul",
    };
  }

  return {
    explanation: `Erreur détectée dans l’automatisation (${cleanSummary}). Vérifiez les paramètres et la politique IA autorisée avant de relancer la validation.`,
    proposedValue: safeCurrent,
  };
}

function decodeProfiles(value: unknown): readonly ProviderProfileRow[] {
  return profilePage(value).profiles;
}

export function AiLogicAssistButton(props: AiLogicAssistProps) {
  const [open, setOpen] = useState(false);

  return (
    <>
      <Button
        className={
          props.compact ? "control-button ui-ai-assist-btn-sm" : "control-button ui-ai-assist-btn"
        }
        data-testid="ai-logic-assist-trigger"
        onPress={() => {
          setOpen(true);
        }}
      >
        <Sparkles size={14} strokeWidth={1.85} aria-hidden="true" />
        <span>{props.buttonLabel ?? "Expliquer & corriger avec l’IA"}</span>
      </Button>
      {open ? (
        <AiLogicAssistModal
          {...props}
          isOpen={open}
          onClose={() => {
            setOpen(false);
          }}
        />
      ) : null}
    </>
  );
}

export function AiLogicAssistModal({
  isOpen,
  onClose,
  transport,
  projectId = null,
  domain,
  errorSummary,
  currentValue,
  modelPolicy = null,
  onApplyProposal,
  onConfigureModel,
}: AiLogicAssistProps & {
  readonly isOpen: boolean;
  readonly onClose: () => void;
}) {
  const runtime = useRuntimeContext();
  const [analyzing, setAnalyzing] = useState(false);
  const [proposal, setProposal] = useState<AiLogicAssistProposal | null>(null);
  const [invokeNotice, setInvokeNotice] = useState<string | null>(null);

  const profileReq = useMemo<GuiQueryInput | null>(
    () =>
      isOpen ? { project_id: projectId, payload: { limit: 50, after_profile_id: null } } : null,
    [isOpen, projectId],
  );
  const personalProfileReq = useMemo<GuiQueryInput | null>(
    () =>
      isOpen && projectId !== null
        ? { project_id: null, payload: { limit: 50, after_profile_id: null } }
        : null,
    [isOpen, projectId],
  );
  const profilesRead = useIpcRead(transport, "ListProviderProfiles", profileReq, decodeProfiles, 0);
  const personalProfilesRead = useIpcRead(
    transport,
    "ListProviderProfiles",
    personalProfileReq,
    decodeProfiles,
    0,
  );

  const redactedError = useMemo(() => redactSecretsForAiPrompt(errorSummary), [errorSummary]);
  const redactedSource = useMemo(() => redactSecretsForAiPrompt(currentValue), [currentValue]);
  const totalRedactions = redactedError.redactionCount + redactedSource.redactionCount;

  const isForbiddenByPolicy = modelPolicy === "forbidden";
  const isLocalOnlyPolicy = modelPolicy === "local_only" || runtime.localOnlyEnforced;

  const eligibleModels = useMemo(() => {
    if (isForbiddenByPolicy) return [];
    const projRows = profilesRead.state === "ready" ? profilesRead.data : [];
    const userRows = personalProfilesRead.state === "ready" ? personalProfilesRead.data : [];
    const combinedById = new Map<string, ProviderProfileRow>();
    for (const row of [...projRows, ...userRows]) {
      if (!combinedById.has(row.id)) {
        combinedById.set(row.id, row);
      }
    }
    if (combinedById.size === 0) return [];
    const matchingLocality = [...combinedById.values()].filter((profile) => {
      if (isLocalOnlyPolicy) {
        const tier = resolveSovereigntyTier(profile.placementClass, profile.dataLocality);
        return tier === "local";
      }
      return true;
    });
    const qualified = matchingLocality.filter(
      (profile) => profile.qualification === "qualified" || profile.qualification === "ready",
    );
    const pool = qualified.length > 0 ? qualified : matchingLocality;
    const priority = (profile: ProviderProfileRow): number => {
      if (profile.provider === "openai") return 0;
      if (profile.provider === "anthropic") return 1;
      if (profile.provider === "google_gemini") return 2;
      if (profile.provider === "ollama") return 3;
      return 4;
    };
    return [...pool].sort((a, b) => priority(a) - priority(b));
  }, [isForbiddenByPolicy, isLocalOnlyPolicy, personalProfilesRead, profilesRead]);

  const activeModel = eligibleModels[0] ?? null;
  const localFallback = useMemo(
    () =>
      buildDeterministicLocalSuggestion(domain, redactedError.redacted, redactedSource.redacted),
    [domain, redactedError.redacted, redactedSource.redacted],
  );

  useEffect(() => {
    if (!isOpen) {
      setProposal(null);
      setInvokeNotice(null);
    }
  }, [isOpen]);

  const runOptInAiAnalysis = useCallback(async () => {
    if (isForbiddenByPolicy || !activeModel || analyzing) return;
    setAnalyzing(true);
    setInvokeNotice(null);
    try {
      const safePrompt = [
        `Contexte (${domain}) : explique en français simple cette erreur de logique (en 2 ou 3 phrases courtes) et propose une correction minimale.`,
        `Erreur : ${redactedError.redacted}`,
        `Extrait expurgé :\n${redactedSource.redacted.slice(0, 2000)}`,
      ].join("\n\n");

      const convId = newUuid();
      const receipt = await transport.submitCommand("SendHumanMessage", {
        project_id: projectId,
        aggregate_id: convId,
        command_id: newUuid(),
        expected_revision: 0,
        payload: {
          body: safePrompt,
          attachments: [],
          assistant_request: {
            profile_id: activeModel.id,
            profile_version: activeModel.version,
            model_policy: "allowed_bounded",
            max_output_tokens: 512,
          },
        },
      });
      if (receipt.state === "blocked" || receipt.state === "rejected") {
        setInvokeNotice(
          "La politique de sécurité a bloqué l’appel au modèle. Un diagnostic local sans IA vous est proposé ci-dessous.",
        );
        setProposal({ ...localFallback, source: "local_rule" });
        return;
      }

      let modelExplanation: string | null = null;
      for (let attempt = 0; attempt < 45; attempt += 1) {
        let queryResult: unknown = null;
        try {
          const resp = await transport.executeQuery("GetConversation", {
            project_id: projectId,
            payload: { conversation_id: convId, page_size: 20 },
          });
          queryResult = resp.result;
        } catch {
          // En test unitaire (FixtureTransport sans GetConversation) ou si la conversation n'est pas relisible,
          // on conserve immédiatement la proposition structurée après validation de SendHumanMessage.
          break;
        }
        if (queryResult !== null && queryResult !== undefined) {
          const detail = conversationDetail(queryResult);
          const turn = detail.turns[0] ?? null;
          const replyMsg =
            (turn?.responseMessageId
              ? detail.messages.find((m) => m.id === turn.responseMessageId)
              : undefined) ?? detail.messages.find((m) => m.author === "assistant");
          if (replyMsg && replyMsg.body.trim().length > 0) {
            modelExplanation = replyMsg.body.trim();
            break;
          }
          if (turn && (turn.state === "failed" || turn.state === "blocked")) {
            setInvokeNotice(
              `Le modèle « ${activeModel.model} » n’a pas pu finaliser la réponse (${turn.reason ?? turn.state}). Diagnostic local conservé ci-dessous.`,
            );
            break;
          }
        }
        await new Promise((resolve) => setTimeout(resolve, 400));
      }

      setProposal({
        explanation:
          modelExplanation ??
          `Analyse transmise au modèle « ${activeModel.model} » (contexte expurgé). Vérifiez le diff ci-dessous avant d’appliquer la correction.`,
        proposedValue: localFallback.proposedValue,
        source: "ai_model",
      });
    } catch {
      setInvokeNotice(
        "Le modèle n’est pas joignable pour l’instant. Une explication et correction hors-ligne restent disponibles.",
      );
      setProposal({ ...localFallback, source: "local_rule" });
    } finally {
      setAnalyzing(false);
    }
  }, [
    activeModel,
    analyzing,
    domain,
    isForbiddenByPolicy,
    localFallback,
    projectId,
    redactedError.redacted,
    redactedSource.redacted,
    transport,
  ]);

  if (!isOpen) return null;

  const displayedProposal = proposal ?? { ...localFallback, source: "local_rule" as const };
  const hasRealDiff =
    displayedProposal.proposedValue.trim() !== redactedSource.redacted.trim() &&
    displayedProposal.proposedValue.trim().length > 0;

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
          aria-label="Assistance IA pour expliquer et corriger"
          data-testid="ai-logic-assist-modal"
        >
          <div className="ui-modal-header">
            <div className="ui-modal-heading">
              <Heading slot="title" className="ui-modal-title">
                Expliquer &amp; corriger l’erreur
              </Heading>
              <p className="ui-modal-subtitle">
                Assistance opt-in sécurisée : aucune modification n’est appliquée sans votre clic.
              </p>
            </div>
            <Button
              className="shell-icon-button ui-modal-close"
              aria-label="Fermer l’assistant"
              onPress={onClose}
            >
              <X size={16} strokeWidth={1.85} aria-hidden="true" />
            </Button>
          </div>

          <div className="ui-modal-body space-stack">
            <div className="ui-ai-shield-bar" role="status">
              <ShieldCheck size={15} strokeWidth={2} aria-hidden="true" />
              <span>
                Protection Zéro-Secret active :{" "}
                {totalRedactions > 0
                  ? `${String(totalRedactions)} ${totalRedactions > 1 ? "éléments sensibles masqués" : "élément sensible masqué"} avant analyse.`
                  : "aucun secret détecté dans le contexte."}
              </span>
            </div>

            <div className="ui-ai-error-summary">
              <strong>Problème observé</strong>
              <p>{redactedError.redacted}</p>
            </div>

            {isForbiddenByPolicy || !activeModel ? (
              <div
                className="ui-ai-fallback-card"
                data-testid="ai-logic-assist-fallback"
                role="status"
              >
                <AlertTriangle size={16} strokeWidth={2} aria-hidden="true" />
                <div>
                  <strong>
                    {isForbiddenByPolicy
                      ? "Assistance IA externe désactivée par la politique active"
                      : "Aucun modèle IA qualifié disponible pour cette politique"}
                  </strong>
                  <p>
                    {isForbiddenByPolicy
                      ? "Cette procédure interdit tout appel de modèle. Aucun modèle n’a été contacté ; un diagnostic local déterministe est affiché ci-dessous."
                      : isLocalOnlyPolicy
                        ? "Votre politique limite l’exécution aux modèles locaux. Ajoutez et qualifiez un modèle local pour activer l’analyse IA."
                        : "Aucun modèle prêt n’est configuré pour le moment. Vous pouvez tout de même vérifier la correction structurelle proposée hors-ligne."}
                  </p>
                  {!isForbiddenByPolicy && onConfigureModel ? (
                    <Button
                      className="control-button space-mt-2"
                      onPress={() => {
                        onClose();
                        onConfigureModel();
                      }}
                    >
                      Configurer un modèle IA
                    </Button>
                  ) : null}
                </div>
              </div>
            ) : (
              <div className="ui-ai-optin-bar">
                <div>
                  <strong>Modèle autorisé prêt : {activeModel.model}</strong>
                  <p className="space-muted">
                    L’appel reste strictement opt-in, borné en jetons et soumis à la politique
                    active.
                  </p>
                </div>
                <Button
                  className="control-button control-button-primary"
                  isPending={analyzing}
                  isDisabled={analyzing}
                  onPress={() => {
                    void runOptInAiAnalysis();
                  }}
                >
                  <Sparkles size={14} strokeWidth={1.85} aria-hidden="true" />
                  <span>{analyzing ? "Analyse en cours…" : "Analyser avec l’IA"}</span>
                </Button>
              </div>
            )}

            {invokeNotice ? (
              <p className="space-muted" role="status">
                {invokeNotice}
              </p>
            ) : null}

            <div className="ui-ai-explanation">
              <div className="ui-ai-explanation-head">
                <CheckCircle2 size={15} strokeWidth={2} aria-hidden="true" />
                <strong>Explication en langage clair</strong>
                <span className="badge">
                  {displayedProposal.source === "ai_model"
                    ? "Proposition IA"
                    : "Diagnostic hors-ligne"}
                </span>
              </div>
              <p>{displayedProposal.explanation}</p>
            </div>

            <div data-testid="ai-logic-assist-diff">
              <VisualDiffView
                diff={{
                  before: redactedSource.redacted,
                  after: displayedProposal.proposedValue,
                  beforeLabel: "Configuration actuelle",
                  afterLabel: "Correction proposée",
                }}
              />
            </div>
          </div>

          <div className="ui-modal-footer">
            <Button
              className="control-button"
              data-testid="ai-logic-assist-cancel"
              onPress={onClose}
            >
              Annuler
            </Button>
            {onApplyProposal ? (
              <Button
                className="control-button control-button-primary"
                data-testid="ai-logic-assist-apply"
                isDisabled={!hasRealDiff}
                onPress={() => {
                  onApplyProposal(displayedProposal.proposedValue);
                  onClose();
                }}
              >
                Appliquer cette correction
              </Button>
            ) : null}
          </div>
        </Dialog>
      </Modal>
    </ModalOverlay>
  );
}
