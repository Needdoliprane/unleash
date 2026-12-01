// SPDX-License-Identifier: Apache-2.0

import { useCallback, useId, useMemo, useState } from "react";
import { Button } from "react-aria-components";
import type { CommandReceipt, GuiQueryInput, TransportAdapter } from "../ipc/types";
import { useIpcRead } from "../ipc/useIpcRead";
import { newUuid } from "../ipc/uuid";
import {
  CommandFeedbackBox,
  ParityOperationDrawer,
  QueryStateView,
  asOptionalRecord,
  asRecord,
  decodeRecordList,
  extractErrorDetails,
  isSuccessReceiptState,
  readNumber,
  readOptionalNumber,
  readOptionalString,
  readString,
  useSpaceCommand,
} from "./shared";

type TemplateRow = {
  readonly id: string;
  readonly version: number;
  readonly mode: string | null;
  readonly status: string;
  readonly label: string;
  readonly summary: string;
  readonly prerequisites: readonly string[];
  readonly recommended: boolean;
};

type AutomationRow = {
  readonly id: string;
  readonly version: number;
  readonly mode: string | null;
  readonly status: string;
};

type SetupPreviewState =
  | { readonly status: "idle" }
  | { readonly status: "loading" }
  | { readonly status: "ready"; readonly data: Record<string, unknown> }
  | { readonly status: "error"; readonly message: string };

type ValidationStatusKind = "valid" | "invalid" | "needs_prerequisites" | "unknown";

type ValidationDiagnosticItem = {
  readonly code: string;
  readonly path: string;
  readonly severity: string;
  readonly message: string;
};

type ValidationReportSummary = {
  readonly status: ValidationStatusKind;
  readonly diagnostics: readonly ValidationDiagnosticItem[];
  readonly missingPrerequisites: readonly string[];
};

type GuidedDraftLifecycleState = "uncreated" | "draft" | "applied";

type StaleRecoveryError = {
  readonly code: string | null;
  readonly reasonCode: string | null;
  readonly message: string;
};

type GuidedReceiptRejection = {
  readonly operation: string;
  readonly state: CommandReceipt["state"];
  readonly receiptId: string;
  readonly resultRef: string | null;
};

const Q20_TEMPLATE_META: Readonly<Record<string, { label: string; summary: string }>> = {
  "template.reconcile-csv": {
    label: "Rapprocher deux exports CSV (recommandé par défaut)",
    summary: "Sans dépôt ni agent · complétion mécanique",
  },
  "template.replay-rows": {
    label: "Rejouer une procédure publiée ligne par ligne",
    summary: "Profil v1.2 for_each · runtime navigateur si requis",
  },
  "template.supervised-report": {
    label: "Rapport avec supervision par blocs",
    summary: "Max 1 appel / 1 USD · fournisseur actif requis",
  },
  "template.learn-browser": {
    label: "Apprendre une procédure navigateur (LearnAutomation)",
    summary: "Mandat de conception 2 USD · runtime navigateur requis",
  },
  "template.dev-merge-only": {
    label: "Développer puis intégrer (workflow.merge-only)",
    summary: "Workflow de développement sans test ni audit imposé · dépôt enregistré requis",
  },
  "template.dev-feature": {
    label: "Feature parallèle et intégration décidée (workflow.feature)",
    summary: "Workflow de développement parallèle · dépôt enregistré requis",
  },
};

function decodeTemplates(value: unknown): TemplateRow[] {
  const rows = decodeRecordList(value, ["templates", "items"]);
  return rows.map((row) => {
    const id = readOptionalString(row, "template_id") ?? readOptionalString(row, "id");
    if (!id) {
      throw new Error("template_id absent");
    }
    const meta = Q20_TEMPLATE_META[id];
    const mode = readOptionalString(row, "mode") ?? readOptionalString(row, "model_policy");
    const prerequisites = Array.isArray(row.prerequisites)
      ? row.prerequisites.filter((item): item is string => typeof item === "string")
      : [];
    return {
      id,
      version: readNumber(row, "version", 1),
      mode,
      status: readString(row, "status", "ready"),
      label: readOptionalString(row, "label") ?? meta?.label ?? id,
      summary: readOptionalString(row, "description") ?? meta?.summary ?? "Template guidé Q-20",
      prerequisites,
      recommended: row.recommended === true,
    };
  });
}

function decodeAutomations(value: unknown): AutomationRow[] {
  const rows = decodeRecordList(value, ["automations", "items"]);
  return rows.map((row) => {
    const id = readOptionalString(row, "automation_id") ?? readOptionalString(row, "id");
    if (!id) {
      throw new Error("automation_id absent");
    }
    const mode = readOptionalString(row, "mode") ?? readOptionalString(row, "model_policy");
    return {
      id,
      version: readNumber(row, "version", 1),
      mode,
      status: readString(row, "status", "draft"),
    };
  });
}

function modeBadge(mode: string | null): { label: string; className: string } {
  if (mode === "forbidden" || mode === "replay_forbidden") {
    return {
      label: "Replay sans modèle · model_policy=forbidden",
      className: "badge badge-success",
    };
  }
  if (mode === "allowed_bounded" || mode === "supervised") {
    return {
      label: "Supervision par blocs · allowed_bounded",
      className: "badge badge-attention",
    };
  }
  if (mode === "dev_workflow" || mode === "development") {
    return {
      label: "Workflow de développement · dépôt enregistré requis",
      className: "badge",
    };
  }
  return {
    label: mode ? `Mode non qualifié : ${mode}` : "Politique modèle non renseignée",
    className: "badge badge-unknown",
  };
}

function splitNonEmptyLines(raw: string): string[] {
  return raw
    .split(/\r?\n/)
    .map((line) => line.trim())
    .filter((line) => line.length > 0);
}

function parseParametersObject(
  raw: string,
): { ok: true; value: Record<string, unknown> } | { ok: false; error: string } {
  const trimmed = raw.trim();
  if (!trimmed) {
    return { ok: true, value: {} };
  }
  try {
    const parsed: unknown = JSON.parse(trimmed);
    if (typeof parsed !== "object" || parsed === null || Array.isArray(parsed)) {
      return { ok: false, error: "Les paramètres doivent être un objet JSON (ex: {})." };
    }
    return { ok: true, value: parsed as Record<string, unknown> };
  } catch {
    return { ok: false, error: "JSON des paramètres invalide." };
  }
}

function parseOptionalMicros(
  raw: string,
): { ok: true; value: number | null } | { ok: false; error: string } {
  const trimmed = raw.trim();
  if (!trimmed) {
    return { ok: true, value: null };
  }
  const num = Number(trimmed);
  if (!Number.isSafeInteger(num) || num < 0) {
    return { ok: false, error: "Le budget maximal doit être un entier >= 0 (micro-USD)." };
  }
  return { ok: true, value: num };
}

function mapModeToModelPolicy(mode: string | null): "forbidden" | "allowed_bounded" | null {
  if (mode === "forbidden" || mode === "replay_forbidden" || mode === "replay") {
    return "forbidden";
  }
  if (
    mode === "supervised" ||
    mode === "allowed_bounded" ||
    mode === "dev_workflow" ||
    mode === "development"
  ) {
    return "allowed_bounded";
  }
  return null;
}

function extractValidationIdFromReceipt(receipt: CommandReceipt | null): string | null {
  if (!receipt?.result_ref) {
    return null;
  }
  const prefix = "guided-validation:";
  if (receipt.result_ref.startsWith(prefix)) {
    const id = receipt.result_ref.slice(prefix.length).trim();
    return id.length > 0 ? id : null;
  }
  return null;
}

function extractPreviewRevision(data: Record<string, unknown>): number | null {
  const direct = readOptionalNumber(data, "draft_revision");
  if (direct !== null && direct > 0) {
    return direct;
  }
  const inputRefs = Array.isArray(data.input_refs) ? data.input_refs : [];
  for (const entry of inputRefs) {
    const rec = asOptionalRecord(entry);
    if (rec && readOptionalString(rec, "kind") === "guided_setup_draft") {
      const verStr = readOptionalString(rec, "version");
      if (verStr) {
        const parsed = Number(verStr);
        if (Number.isSafeInteger(parsed) && parsed > 0) {
          return parsed;
        }
      }
    }
  }
  return null;
}

function isGuidedStaleError(details: {
  code: string | null;
  reasonCode: string | null;
  retryClass: string | null;
  message: string;
}): boolean {
  const reasonUpper = details.reasonCode?.toUpperCase() ?? "";
  if (
    details.code === "OutcomeUnknown" ||
    details.retryClass === "after_reconciliation" ||
    reasonUpper === "APPLIED_DRAFT_IMMUTABLE"
  ) {
    return false;
  }
  if (
    details.code === "RevisionConflict" ||
    reasonUpper === "VALIDATION_MISSING" ||
    details.reasonCode === "ValidationMissing" ||
    reasonUpper === "APPLIED_DRAFT_CONFLICT" ||
    details.reasonCode === "AppliedDraftConflict" ||
    reasonUpper === "CONTRACT_REJECTED" ||
    details.code === "ContractViolation"
  ) {
    return true;
  }
  const msgLower = details.message.toLowerCase();
  return (
    msgLower.includes("validation") ||
    msgLower.includes("preview_digest") ||
    msgLower.includes("aperçu") ||
    msgLower.includes("revision") ||
    msgLower.includes("révision")
  );
}

export function AutomationsSpace({
  transport,
  projectId = null,
  showParityDrawer = true,
  onApplied,
}: {
  transport: TransportAdapter;
  projectId?: string | null;
  showParityDrawer?: boolean;
  onApplied?: (receipt: CommandReceipt) => void;
}) {
  const headingId = useId();
  const [attempt, setAttempt] = useState(0);
  const [selectedTemplate, setSelectedTemplate] = useState("template.reconcile-csv");
  const [draftName, setDraftName] = useState("");
  const [goalText, setGoalText] = useState("Rapprocher deux fichiers CSV sans appel modèle");
  const [completionCriteriaText, setCompletionCriteriaText] = useState(
    "Écarts rapprochés sans anomalie bloquante",
  );
  const [sourcesText, setSourcesText] = useState("");
  const [parametersJson, setParametersJson] = useState("{}");
  const [policyMode, setPolicyMode] = useState<"" | "forbidden" | "supervised" | "dev_workflow">(
    "",
  );
  const [providerProfileRef, setProviderProfileRef] = useState("");
  const [budgetMicrosText, setBudgetMicrosText] = useState("");
  const [policyRefsText, setPolicyRefsText] = useState("");

  const [csvPath, setCsvPath] = useState("data/input.csv");
  const [evalTarget, setEvalTarget] = useState<"fixture" | "test_service" | "live">("fixture");
  const [confirmRealTarget, setConfirmRealTarget] = useState(false);

  const [draftId, setDraftId] = useState(() => newUuid());
  const [setupDraftRevision, setSetupDraftRevision] = useState<number>(0);
  const [draftState, setDraftState] = useState<GuidedDraftLifecycleState>("uncreated");
  const [hasUnsavedEdits, setHasUnsavedEdits] = useState(false);
  const [draftContentHash, setDraftContentHash] = useState<string | null>(null);
  const [validationId, setValidationId] = useState<string | null>(null);
  const [validationReport, setValidationReport] = useState<ValidationReportSummary | null>(null);
  const [validationQueryError, setValidationQueryError] = useState<string | null>(null);
  const [previewDigest, setPreviewDigest] = useState<string | null>(null);
  const [setupPreview, setSetupPreview] = useState<SetupPreviewState>({ status: "idle" });
  const [appliedReceipt, setAppliedReceipt] = useState<CommandReceipt | null>(null);
  const [receiptRejection, setReceiptRejection] = useState<GuidedReceiptRejection | null>(null);
  const [staleRecoveryError, setStaleRecoveryError] = useState<StaleRecoveryError | null>(null);
  const [recovering, setRecovering] = useState(false);
  const [automationId, setAutomationId] = useState<string | null>(null);

  const queryRequest = useMemo<GuiQueryInput>(
    () => ({ project_id: projectId, payload: {} }),
    [projectId],
  );
  const templatesRead = useIpcRead(
    transport,
    "ListGuidedTemplates",
    queryRequest,
    decodeTemplates,
    attempt,
  );
  const automationsRead = useIpcRead(
    transport,
    "SearchAutomations",
    queryRequest,
    decodeAutomations,
    attempt,
  );
  const refresh = useCallback(() => {
    setAttempt((n) => n + 1);
  }, []);

  const cmd = useSpaceCommand(
    transport,
    (operation, receipt) => {
      if (!isSuccessReceiptState(receipt.state)) {
        return;
      }
      if (operation === "CreateGuidedSetupDraft") {
        const nextRev = receipt.new_revision > 0 ? receipt.new_revision : 1;
        setDraftId(receipt.aggregate_id || draftId);
        setSetupDraftRevision(nextRev);
        setDraftState("draft");
        setHasUnsavedEdits(false);
        setValidationId(null);
        setValidationReport(null);
        setValidationQueryError(null);
        setPreviewDigest(null);
        setSetupPreview({ status: "idle" });
        setAppliedReceipt(null);
        setReceiptRejection(null);
        setStaleRecoveryError(null);
      } else if (operation === "SaveGuidedSetupDraft") {
        const nextRev = receipt.new_revision > 0 ? receipt.new_revision : setupDraftRevision + 1;
        setSetupDraftRevision(nextRev);
        setHasUnsavedEdits(false);
        setValidationId(null);
        setValidationReport(null);
        setValidationQueryError(null);
        setPreviewDigest(null);
        setSetupPreview({ status: "idle" });
        setReceiptRejection(null);
        setStaleRecoveryError(null);
      } else if (operation === "ValidateGuidedSetup") {
        if (receipt.new_revision > 0) {
          setSetupDraftRevision(receipt.new_revision);
        }
        setReceiptRejection(null);
        setStaleRecoveryError(null);
      } else if (operation === "ApplyGuidedSetup") {
        if (receipt.new_revision > 0) {
          setSetupDraftRevision(receipt.new_revision);
        }
        setDraftState("applied");
        setAppliedReceipt(receipt);
        setReceiptRejection(null);
        setStaleRecoveryError(null);
        onApplied?.(receipt);
      }
      if (
        (operation === "ImportAutomationData" || operation === "CreateAutomationDraft") &&
        receipt.aggregate_id
      ) {
        setAutomationId(receipt.aggregate_id);
      }
      refresh();
    },
    (operation, details) => {
      if (
        (operation === "ApplyGuidedSetup" ||
          operation === "ValidateGuidedSetup" ||
          operation === "SaveGuidedSetupDraft") &&
        isGuidedStaleError(details)
      ) {
        setValidationId(null);
        setValidationReport(null);
        setValidationQueryError(null);
        setPreviewDigest(null);
        setReceiptRejection(null);
        setStaleRecoveryError({
          code: details.code,
          reasonCode: details.reasonCode,
          message: details.message,
        });
      }
    },
    (operation, receipt) => {
      if (
        operation === "CreateGuidedSetupDraft" ||
        operation === "SaveGuidedSetupDraft" ||
        operation === "ValidateGuidedSetup" ||
        operation === "ApplyGuidedSetup"
      ) {
        if (operation === "ApplyGuidedSetup") {
          setAppliedReceipt(null);
        }
        setReceiptRejection({
          operation,
          state: receipt.state,
          receiptId: receipt.receipt_id,
          resultRef: receipt.result_ref ?? null,
        });
      }
      refresh();
    },
  );

  const selectedTemplateRow =
    templatesRead.state === "ready"
      ? (templatesRead.data.find((tpl) => tpl.id === selectedTemplate) ?? null)
      : null;

  const effectiveMode = policyMode || selectedTemplateRow?.mode || null;
  const effectiveModelPolicy = mapModeToModelPolicy(effectiveMode);
  const parsedParameters = parseParametersObject(parametersJson);
  const parsedBudget = parseOptionalMicros(budgetMicrosText);
  const formValidationError = !parsedParameters.ok
    ? parsedParameters.error
    : !parsedBudget.ok
      ? parsedBudget.error
      : null;

  const invalidateValidationAndPreview = useCallback(
    (markUnsaved: boolean) => {
      setValidationId(null);
      setValidationReport(null);
      setValidationQueryError(null);
      setPreviewDigest(null);
      setSetupPreview({ status: "idle" });
      setReceiptRejection(null);
      setStaleRecoveryError(null);
      if (markUnsaved && draftState === "draft") {
        setHasUnsavedEdits(true);
      }
    },
    [draftState],
  );

  const handleSelectTemplate = useCallback(
    (nextTemplateId: string) => {
      setSelectedTemplate(nextTemplateId);
      if (draftState !== "uncreated" || setupDraftRevision > 0) {
        setDraftId(newUuid());
        setSetupDraftRevision(0);
        setDraftState("uncreated");
        setDraftContentHash(null);
        setAppliedReceipt(null);
      }
      setHasUnsavedEdits(false);
      setValidationId(null);
      setValidationReport(null);
      setValidationQueryError(null);
      setPreviewDigest(null);
      setSetupPreview({ status: "idle" });
      setReceiptRejection(null);
      setStaleRecoveryError(null);
    },
    [draftState, setupDraftRevision],
  );

  const buildDraftPayload = useCallback(
    (includeTemplate: boolean): Record<string, unknown> => {
      const payload: Record<string, unknown> = {};
      if (includeTemplate) {
        payload.template_id = selectedTemplate;
      }
      if (draftName.trim().length > 0) {
        payload.name = draftName.trim();
      }
      payload.goal = goalText;
      payload.completion_criteria = splitNonEmptyLines(completionCriteriaText);
      const sources = splitNonEmptyLines(sourcesText);
      if (sources.length > 0 || !includeTemplate) {
        payload.sources = sources;
      }
      if (
        parsedParameters.ok &&
        (Object.keys(parsedParameters.value).length > 0 || !includeTemplate)
      ) {
        payload.parameters = parsedParameters.value;
      }
      if (effectiveMode) {
        payload.mode = effectiveMode;
      }
      if (effectiveModelPolicy) {
        payload.model_policy = effectiveModelPolicy;
      }
      if (providerProfileRef.trim().length > 0) {
        payload.provider_profile_ref = providerProfileRef.trim();
      }
      if (parsedBudget.ok && parsedBudget.value !== null) {
        payload.budget_micros = parsedBudget.value;
      }
      const policyRefs = splitNonEmptyLines(policyRefsText);
      if (policyRefs.length > 0 || !includeTemplate) {
        payload.policy_refs = policyRefs;
      }
      return payload;
    },
    [
      completionCriteriaText,
      draftName,
      effectiveMode,
      effectiveModelPolicy,
      goalText,
      parsedBudget,
      parsedParameters,
      policyRefsText,
      providerProfileRef,
      selectedTemplate,
      sourcesText,
    ],
  );

  const syncDraftProjection = useCallback(
    async (targetDraftId: string): Promise<{ revision: number; state: string } | null> => {
      try {
        const resp = await transport.executeQuery("GetGuidedSetupDraft", {
          project_id: projectId,
          payload: { draft_id: targetDraftId },
        });
        const rec = asRecord(resp.result);
        const rev = readOptionalNumber(rec, "revision");
        const state = readString(rec, "state", "draft");
        const hash = readOptionalString(rec, "content_hash");
        if (hash) {
          setDraftContentHash(hash);
        }
        if (rev !== null && rev > 0) {
          setSetupDraftRevision(rev);
          if (state === "applied") {
            setDraftState("applied");
          }
          return { revision: rev, state };
        }
        return null;
      } catch {
        return null;
      }
    },
    [projectId, transport],
  );

  const runValidateStep = useCallback(
    async (
      targetDraftId: string,
      expectedRevision: number,
    ): Promise<{ validationId: string; effectiveRevision: number } | null> => {
      setValidationQueryError(null);
      setReceiptRejection(null);
      const receipt = await cmd.submitReceipt("ValidateGuidedSetup", {
        projectId,
        aggregateId: targetDraftId,
        expectedRevision,
        payload: {
          draft_id: targetDraftId,
          template_id: selectedTemplate,
        },
      });
      if (!receipt) {
        return null;
      }
      const effectiveRev = receipt.new_revision > 0 ? receipt.new_revision : expectedRevision;
      const receiptValId = extractValidationIdFromReceipt(receipt);

      try {
        const valQueryPayload: Record<string, unknown> = {
          draft_id: targetDraftId,
          draft_revision: effectiveRev,
        };
        if (receiptValId) {
          valQueryPayload.validation_id = receiptValId;
        }
        const valResponse = await transport.executeQuery("GetGuidedSetupValidation", {
          project_id: projectId,
          payload: valQueryPayload,
        });
        const valRec = asRecord(valResponse.result);
        const resolvedValidationId = readOptionalString(valRec, "validation_id") ?? receiptValId;
        const rawStatus = readOptionalString(valRec, "status");
        const status: ValidationStatusKind =
          rawStatus === "valid" || rawStatus === "invalid" || rawStatus === "needs_prerequisites"
            ? rawStatus
            : "unknown";
        const contentHash = readOptionalString(valRec, "content_hash");
        if (contentHash) {
          setDraftContentHash(contentHash);
        }
        const parsedDiagnostics = Array.isArray(valRec.diagnostics)
          ? valRec.diagnostics.flatMap((entry) => {
              const d = asOptionalRecord(entry);
              if (!d) {
                return [];
              }
              return [
                {
                  code: readString(d, "code", "DIAGNOSTIC"),
                  path: readString(d, "path", ""),
                  severity: readString(d, "severity", "info"),
                  message: readString(d, "message", ""),
                },
              ];
            })
          : [];
        const diagnostics =
          status === "unknown" && parsedDiagnostics.length === 0
            ? [
                {
                  code: "VALIDATION_STATUS_UNKNOWN",
                  path: "status",
                  severity: "error",
                  message: `Statut de validation absent ou inconnu (${rawStatus ?? "absent"}) — application bloquée.`,
                },
              ]
            : parsedDiagnostics;
        const missingPrerequisites = Array.isArray(valRec.missing_prerequisites)
          ? valRec.missing_prerequisites.filter((p): p is string => typeof p === "string")
          : [];
        setValidationId(resolvedValidationId);
        setValidationReport({ status, diagnostics, missingPrerequisites });
        setValidationQueryError(null);
        return status === "valid" && resolvedValidationId !== null
          ? { validationId: resolvedValidationId, effectiveRevision: effectiveRev }
          : null;
      } catch (error) {
        const details = extractErrorDetails(error);
        setValidationId(null);
        setValidationReport(null);
        setValidationQueryError(
          `Lecture de validation impossible (${details.message}) — application bloquée.`,
        );
        return null;
      }
    },
    [cmd, projectId, selectedTemplate, transport],
  );

  const inspectSetupPreview = useCallback(
    async (
      overrideDraftId?: string,
      overrideDraftRevision?: number,
      allowStoreDigest = true,
      assumeSaved = false,
    ): Promise<string | null> => {
      const targetDraftId = overrideDraftId ?? draftId;
      const targetRevision = overrideDraftRevision ?? setupDraftRevision;
      setSetupPreview({ status: "loading" });
      try {
        const queryPayload: Record<string, unknown> = {
          draft_id: targetDraftId,
          template_id: selectedTemplate,
        };
        if (targetRevision > 0) {
          queryPayload.draft_revision = targetRevision;
        }
        const response = await transport.executeQuery("GetSetupPreview", {
          project_id: projectId,
          payload: queryPayload,
        });
        const data = asRecord(response.result);
        setSetupPreview({ status: "ready", data });
        const digest = readOptionalString(data, "preview_digest");
        const revFromPreview = extractPreviewRevision(data);
        if (revFromPreview !== null && revFromPreview > 0) {
          setSetupDraftRevision(revFromPreview);
        }
        if (
          allowStoreDigest &&
          targetRevision > 0 &&
          (assumeSaved || !hasUnsavedEdits) &&
          digest !== null
        ) {
          setPreviewDigest(digest);
          setStaleRecoveryError(null);
        }
        return digest;
      } catch (error) {
        const details = extractErrorDetails(error);
        setSetupPreview({
          status: "error",
          message: `Aperçu indisponible (${details.message})`,
        });
        return null;
      }
    },
    [draftId, hasUnsavedEdits, projectId, selectedTemplate, setupDraftRevision, transport],
  );

  const handleCreateDraft = useCallback(async () => {
    if (formValidationError) {
      return;
    }
    const targetId = draftState === "applied" ? newUuid() : draftId;
    if (draftState === "applied") {
      setDraftId(targetId);
    }
    const ok = await cmd.submit("CreateGuidedSetupDraft", {
      projectId,
      aggregateId: targetId,
      expectedRevision: 0,
      payload: buildDraftPayload(true),
    });
    if (ok) {
      await syncDraftProjection(targetId);
    }
  }, [
    buildDraftPayload,
    cmd,
    draftId,
    draftState,
    formValidationError,
    projectId,
    syncDraftProjection,
  ]);

  const handleSaveDraft = useCallback(async () => {
    if (draftState !== "draft" || setupDraftRevision <= 0 || formValidationError) {
      return;
    }
    const ok = await cmd.submit("SaveGuidedSetupDraft", {
      projectId,
      aggregateId: draftId,
      expectedRevision: setupDraftRevision,
      payload: buildDraftPayload(false),
    });
    if (ok) {
      await syncDraftProjection(draftId);
    }
  }, [
    buildDraftPayload,
    cmd,
    draftId,
    draftState,
    formValidationError,
    projectId,
    setupDraftRevision,
    syncDraftProjection,
  ]);

  const handleRecoverStaleSetup = useCallback(async () => {
    if (recovering || draftState === "uncreated") {
      return;
    }
    setRecovering(true);
    setValidationId(null);
    setValidationReport(null);
    setValidationQueryError(null);
    setPreviewDigest(null);
    setReceiptRejection(null);
    let assumeCleanSave = !hasUnsavedEdits;
    try {
      let currentRev = setupDraftRevision;
      const synced = await syncDraftProjection(draftId);
      if (synced) {
        if (synced.state === "applied") {
          setStaleRecoveryError(null);
          return;
        }
        currentRev = synced.revision;
      }
      if (hasUnsavedEdits && !formValidationError) {
        const saveReceipt = await cmd.submitReceipt("SaveGuidedSetupDraft", {
          projectId,
          aggregateId: draftId,
          expectedRevision: currentRev,
          payload: buildDraftPayload(false),
        });
        if (!saveReceipt) {
          return;
        }
        currentRev = saveReceipt.new_revision > 0 ? saveReceipt.new_revision : currentRev + 1;
        setHasUnsavedEdits(false);
        assumeCleanSave = true;
      }
      const valResult = await runValidateStep(draftId, currentRev);
      if (!valResult) {
        return;
      }
      await inspectSetupPreview(draftId, valResult.effectiveRevision, true, assumeCleanSave);
    } finally {
      setRecovering(false);
    }
  }, [
    buildDraftPayload,
    cmd,
    draftId,
    draftState,
    formValidationError,
    hasUnsavedEdits,
    inspectSetupPreview,
    projectId,
    recovering,
    runValidateStep,
    setupDraftRevision,
    syncDraftProjection,
  ]);

  const isRealEvalTarget = evalTarget === "live" || evalTarget === "test_service";
  const isValidationPassing = validationReport?.status === "valid" && validationQueryError === null;
  const canSaveDraft = draftState === "draft" && setupDraftRevision > 0 && !formValidationError;
  const canValidate =
    draftState === "draft" && setupDraftRevision > 0 && !hasUnsavedEdits && !formValidationError;
  const canApply =
    draftState === "draft" &&
    setupDraftRevision > 0 &&
    !hasUnsavedEdits &&
    !formValidationError &&
    validationId !== null &&
    isValidationPassing &&
    previewDigest !== null;

  return (
    <section className="panel-card space-panel" aria-labelledby={headingId}>
      <div className="panel-header">
        <div>
          <h2 id={headingId} className="panel-title">
            Démarrage guidé Q-20 &amp; Procédures F019
          </h2>
          <p className="space-subtitle">
            Distinction explicite entre Replay sans modèle (<code>model_policy=forbidden</code>),
            Supervision par blocs (checkpoints bornés) et workflows de développement.
          </p>
        </div>
        <Button className="control-button" onPress={refresh}>
          Actualiser catalogue
        </Button>
      </div>

      <div className="space-grid">
        <section className="space-subcard" aria-label="Catalogue guidé Q-20">
          <h3>Catalogue guidé Q-20 (6 templates intégrés)</h3>
          <QueryStateView
            reading={templatesRead}
            emptyCheck={(items) => items.length === 0}
            emptyLabel="Aucun template guidé retourné par le daemon."
            onRetry={refresh}
          >
            {(templates) => (
              <ul className="space-list">
                {templates.map((tpl) => {
                  const badge = modeBadge(tpl.mode);
                  return (
                    <li
                      key={tpl.id}
                      className="space-list-row"
                      data-selected={selectedTemplate === tpl.id}
                    >
                      <div className="space-row-main">
                        <strong className="mono">{tpl.id}</strong>
                        <span>{tpl.label}</span>
                        <span className="space-muted">{tpl.summary}</span>
                        {tpl.prerequisites.length > 0 ? (
                          <span className="space-muted mono">
                            Prérequis : {tpl.prerequisites.join(", ")}
                          </span>
                        ) : null}
                      </div>
                      <div className="header-meta">
                        <span className={badge.className}>{badge.label}</span>
                        <span className="badge">{tpl.status}</span>
                        <Button
                          className="control-button"
                          aria-pressed={selectedTemplate === tpl.id}
                          onPress={() => {
                            handleSelectTemplate(tpl.id);
                          }}
                        >
                          Sélectionner
                        </Button>
                      </div>
                    </li>
                  );
                })}
              </ul>
            )}
          </QueryStateView>

          <div className="header-meta space-mt-3" data-testid="guided-draft-status-strip">
            <span className="badge mono">
              Brouillon : {draftId} · rev {String(setupDraftRevision)} ({draftState})
            </span>
            {hasUnsavedEdits ? (
              <span className="badge badge-attention">Modifications non enregistrées</span>
            ) : null}
            {validationQueryError ? (
              <span className="badge badge-danger">Validation en échec</span>
            ) : validationId ? (
              <span
                className={`badge mono ${isValidationPassing ? "badge-success" : "badge-danger"}`}
              >
                validation_id={validationId} ({validationReport?.status ?? "unknown"})
              </span>
            ) : (
              <span className="badge">Validation requise</span>
            )}
            {previewDigest ? (
              <span className="badge badge-success mono">preview_digest={previewDigest}</span>
            ) : (
              <span className="badge">Aperçu requis</span>
            )}
          </div>

          <div className="space-form-grid">
            <label className="space-field">
              <span>Template sélectionné</span>
              <input
                className="control-input mono"
                value={selectedTemplate}
                onChange={(e) => {
                  handleSelectTemplate(e.currentTarget.value);
                }}
              />
            </label>
            <label className="space-field">
              <span>Nom du brouillon (optionnel)</span>
              <input
                className="control-input"
                value={draftName}
                placeholder="Ex : Rapprochement factures Q4"
                onChange={(e) => {
                  setDraftName(e.currentTarget.value);
                  invalidateValidationAndPreview(true);
                }}
              />
            </label>
            <label className="space-field">
              <span>Objectif du setup guidé</span>
              <input
                className="control-input"
                value={goalText}
                onChange={(e) => {
                  setGoalText(e.currentTarget.value);
                  invalidateValidationAndPreview(true);
                }}
              />
            </label>
            <label className="space-field">
              <span>Mode / Politique modèle</span>
              <select
                className="control-input"
                value={policyMode}
                onChange={(e) => {
                  const val = e.currentTarget.value;
                  if (
                    val === "" ||
                    val === "forbidden" ||
                    val === "supervised" ||
                    val === "dev_workflow"
                  ) {
                    setPolicyMode(val);
                    invalidateValidationAndPreview(true);
                  }
                }}
              >
                <option value="">
                  Défaut du template ({selectedTemplateRow?.mode ?? "non renseigné"})
                </option>
                <option value="forbidden">forbidden (Replay sans modèle)</option>
                <option value="supervised">supervised (Supervision par blocs)</option>
                <option value="dev_workflow">dev_workflow (Workflow de développement)</option>
              </select>
            </label>
            <label className="space-field">
              <span>Critères de fin (un par ligne)</span>
              <textarea
                className="control-input"
                rows={2}
                value={completionCriteriaText}
                onChange={(e) => {
                  setCompletionCriteriaText(e.currentTarget.value);
                  invalidateValidationAndPreview(true);
                }}
              />
            </label>
            <label className="space-field">
              <span>Sources (une par ligne)</span>
              <textarea
                className="control-input mono"
                rows={2}
                value={sourcesText}
                placeholder="file:left.csv"
                onChange={(e) => {
                  setSourcesText(e.currentTarget.value);
                  invalidateValidationAndPreview(true);
                }}
              />
            </label>
            <label className="space-field">
              <span>Paramètres JSON</span>
              <textarea
                className="control-input mono"
                rows={2}
                value={parametersJson}
                onChange={(e) => {
                  setParametersJson(e.currentTarget.value);
                  invalidateValidationAndPreview(true);
                }}
              />
            </label>
            <label className="space-field">
              <span>Profil fournisseur (si modèle requis)</span>
              <input
                className="control-input mono"
                value={providerProfileRef}
                placeholder="ex : openai:default@1"
                onChange={(e) => {
                  setProviderProfileRef(e.currentTarget.value);
                  invalidateValidationAndPreview(true);
                }}
              />
            </label>
            <label className="space-field">
              <span>Budget maximal (micro-USD, optionnel)</span>
              <input
                className="control-input mono"
                value={budgetMicrosText}
                placeholder="ex : 1000000"
                onChange={(e) => {
                  setBudgetMicrosText(e.currentTarget.value);
                  invalidateValidationAndPreview(true);
                }}
              />
            </label>
            <label className="space-field">
              <span>Références de politique (une par ligne)</span>
              <textarea
                className="control-input mono"
                rows={2}
                value={policyRefsText}
                onChange={(e) => {
                  setPolicyRefsText(e.currentTarget.value);
                  invalidateValidationAndPreview(true);
                }}
              />
            </label>
          </div>

          {formValidationError ? (
            <p className="badge badge-danger space-mt-2" role="alert">
              {formValidationError}
            </p>
          ) : null}

          <div className="space-actions space-mt-3">
            <Button
              className="control-button control-button-primary"
              isDisabled={Boolean(formValidationError) || draftState === "draft"}
              onPress={() => {
                void handleCreateDraft();
              }}
            >
              Préparer le setup guidé
            </Button>
            <Button
              className="control-button"
              isDisabled={!canSaveDraft}
              onPress={() => {
                void handleSaveDraft();
              }}
            >
              Sauvegarder le brouillon
            </Button>
            <Button
              className="control-button"
              isDisabled={!canValidate}
              onPress={() => {
                void runValidateStep(draftId, setupDraftRevision);
              }}
            >
              Valider le setup
            </Button>
            <Button
              className="control-button"
              onPress={() => {
                void inspectSetupPreview();
              }}
            >
              Lire l&apos;aperçu (GetSetupPreview)
            </Button>
            <Button
              className="control-button control-button-primary"
              isDisabled={!canApply}
              onPress={() => {
                if (!canApply || !validationId || !previewDigest) {
                  return;
                }
                void cmd.submit("ApplyGuidedSetup", {
                  projectId,
                  aggregateId: draftId,
                  expectedRevision: setupDraftRevision,
                  payload: {
                    draft_id: draftId,
                    template_id: selectedTemplate,
                    draft_revision: setupDraftRevision,
                    validation_id: validationId,
                    preview_digest: previewDigest,
                    ...(draftContentHash ? { content_hash: draftContentHash } : {}),
                    ...(effectiveModelPolicy ? { model_policy: effectiveModelPolicy } : {}),
                  },
                });
              }}
            >
              Appliquer sans StartRun implicite
            </Button>
            {draftState !== "uncreated" ? (
              <Button
                className="control-button"
                onPress={() => {
                  setDraftId(newUuid());
                  setSetupDraftRevision(0);
                  setDraftState("uncreated");
                  setHasUnsavedEdits(false);
                  setDraftContentHash(null);
                  setValidationId(null);
                  setValidationReport(null);
                  setValidationQueryError(null);
                  setPreviewDigest(null);
                  setSetupPreview({ status: "idle" });
                  setAppliedReceipt(null);
                  setReceiptRejection(null);
                  setStaleRecoveryError(null);
                }}
              >
                Nouveau setup guidé
              </Button>
            ) : null}
          </div>

          {validationQueryError ? (
            <div
              className="space-error-box space-mt-3"
              role="alert"
              data-testid="guided-validation-error"
            >
              <span>{validationQueryError}</span>
            </div>
          ) : null}

          {validationReport &&
          (validationReport.diagnostics.length > 0 ||
            validationReport.missingPrerequisites.length > 0 ||
            !isValidationPassing) ? (
            <div
              className="space-warning-box space-mt-3"
              role="alert"
              data-testid="guided-validation-diagnostics"
            >
              <div>
                <strong>Validation : {validationReport.status}</strong>
                {validationReport.missingPrerequisites.length > 0 ? (
                  <p className="mono space-mt-1">
                    Prérequis manquants : {validationReport.missingPrerequisites.join(", ")}
                  </p>
                ) : null}
                {validationReport.diagnostics.length > 0 ? (
                  <ul className="space-list space-mt-1">
                    {validationReport.diagnostics.map((diag, idx) => (
                      <li key={`${diag.code}-${String(idx)}`}>
                        <span className="mono">
                          [{diag.severity}] {diag.code}
                        </span>{" "}
                        : {diag.message}
                      </li>
                    ))}
                  </ul>
                ) : null}
              </div>
            </div>
          ) : null}

          {staleRecoveryError ? (
            <div
              className="space-error-box space-mt-3"
              role="alert"
              data-testid="guided-setup-recovery-alert"
            >
              <div>
                <strong>Aperçu ou validation obsolète</strong> ({staleRecoveryError.code ?? "Refus"}
                {staleRecoveryError.reasonCode ? `/${staleRecoveryError.reasonCode}` : ""}) :{" "}
                {staleRecoveryError.message}
              </div>
              <Button
                className="control-button control-button-primary"
                isDisabled={recovering || draftState === "uncreated"}
                onPress={() => {
                  void handleRecoverStaleSetup();
                }}
              >
                {recovering ? "Revalidation en cours…" : "Revalider et prévisualiser"}
              </Button>
            </div>
          ) : null}

          {receiptRejection ? (
            <div
              className="space-error-box space-mt-3"
              role="alert"
              data-testid="guided-receipt-rejected-alert"
            >
              <div>
                <strong>
                  Commande {receiptRejection.operation} non appliquée ({receiptRejection.state})
                </strong>{" "}
                <span className="mono">
                  {receiptRejection.resultRef ?? receiptRejection.receiptId}
                </span>
              </div>
            </div>
          ) : null}

          {appliedReceipt && isSuccessReceiptState(appliedReceipt.state) ? (
            <div
              className="space-receipt-card space-mt-3"
              role="status"
              data-testid="guided-applied-banner"
            >
              <strong>Setup guidé appliqué sans StartRun implicite</strong>
              <div className="mono space-muted">
                draft={draftId} · rev={String(appliedReceipt.new_revision)} ·{" "}
                {appliedReceipt.result_ref ?? appliedReceipt.receipt_id}
              </div>
            </div>
          ) : null}

          <div className="space-mt-3" data-testid="setup-preview-panel" aria-live="polite">
            {setupPreview.status === "loading" ? (
              <p role="status" className="badge">
                Lecture de l&apos;aperçu GetSetupPreview…
              </p>
            ) : null}
            {setupPreview.status === "error" ? (
              <p className="badge badge-danger" role="alert">
                {setupPreview.message}
              </p>
            ) : null}
            {setupPreview.status === "ready" ? (
              <div className="space-receipt-card">
                <strong>Aperçu GetSetupPreview</strong>
                <pre className="mono space-code-preview">
                  {JSON.stringify(setupPreview.data, null, 2)}
                </pre>
              </div>
            ) : null}
          </div>
        </section>

        <section className="space-subcard" aria-label="Procédures F019, Replay et Supervision">
          <h3>Procédures F019, données CSV &amp; évaluation</h3>
          <QueryStateView
            reading={automationsRead}
            emptyCheck={(items) => items.length === 0}
            emptyLabel="Aucune procédure F019 enregistrée dans ce scope."
            onRetry={refresh}
          >
            {(automations) => (
              <ul className="space-list">
                {automations.map((item) => {
                  const badge = modeBadge(item.mode);
                  return (
                    <li
                      key={`${item.id}-${String(item.version)}`}
                      className="space-list-row"
                      data-selected={automationId === item.id}
                    >
                      <div className="space-row-main">
                        <strong className="mono">
                          {item.id} v{String(item.version)}
                        </strong>
                        <span className={badge.className}>{badge.label}</span>
                      </div>
                      <span className="badge">{item.status}</span>
                    </li>
                  );
                })}
              </ul>
            )}
          </QueryStateView>

          <div className="space-form-grid">
            <label className="space-field">
              <span>Source données CSV (project_file)</span>
              <input
                className="control-input mono"
                value={csvPath}
                onChange={(e) => {
                  setCsvPath(e.currentTarget.value);
                }}
              />
            </label>
            <label className="space-field">
              <span>Cible d&apos;évaluation</span>
              <select
                className="control-input"
                value={evalTarget}
                onChange={(e) => {
                  const v = e.currentTarget.value;
                  if (v === "fixture" || v === "test_service" || v === "live") {
                    setEvalTarget(v);
                    setConfirmRealTarget(false);
                  }
                }}
              >
                <option value="fixture">fixture (dry-run déterministe)</option>
                <option value="test_service">test_service (cible de test réelle)</option>
                <option value="live">live (effets réels explicites)</option>
              </select>
            </label>
          </div>

          {isRealEvalTarget ? (
            <div className="space-warning-box space-mt-2" role="alert">
              <span>
                Attention : la cible <code>{evalTarget}</code> peut exécuter de véritables effets
                externes ; elle n&apos;est pas un dry-run sans effet.
              </span>
              <label className="space-checkbox">
                <input
                  type="checkbox"
                  checked={confirmRealTarget}
                  onChange={(e) => {
                    setConfirmRealTarget(e.currentTarget.checked);
                  }}
                />
                <span>Confirmer l&apos;évaluation sur cible réelle</span>
              </label>
            </div>
          ) : null}

          <div className="space-actions space-mt-3">
            <Button
              className="control-button"
              isDisabled={!projectId || !csvPath.trim()}
              onPress={() => {
                if (!projectId) {
                  return;
                }
                void cmd.submit("ImportAutomationData", {
                  projectId,
                  aggregateId: newUuid(),
                  expectedRevision: 0,
                  payload: { source: { kind: "project_file", path: csvPath.trim() } },
                });
              }}
            >
              Importer données CSV
            </Button>
            <Button
              className="control-button"
              isDisabled={!projectId || (isRealEvalTarget && !confirmRealTarget)}
              onPress={() => {
                if (!projectId) {
                  return;
                }
                void cmd.submit("EvaluateAutomationDraft", {
                  projectId,
                  aggregateId: automationId ?? draftId,
                  expectedRevision: 1,
                  payload: {
                    target: evalTarget,
                    dry_run: !isRealEvalTarget,
                    explicit_real_target_confirmed: isRealEvalTarget ? confirmRealTarget : false,
                  },
                });
              }}
            >
              {isRealEvalTarget
                ? "Lancer l'évaluation sur cible réelle (effets explicites)"
                : "Lancer l'évaluation dry-run"}
            </Button>
            <Button
              className="control-button"
              isDisabled={!projectId || !automationId}
              onPress={() => {
                if (!projectId || !automationId) {
                  return;
                }
                void cmd.submit("PublishAutomationVersion", {
                  projectId,
                  aggregateId: automationId,
                  expectedRevision: 1,
                  payload: {},
                });
              }}
            >
              Publier la version
            </Button>
            <Button
              className="control-button"
              isDisabled={!projectId}
              onPress={() => {
                if (!projectId) {
                  return;
                }
                void cmd.submit("AcceptStep", {
                  projectId,
                  aggregateId: automationId ?? draftId,
                  expectedRevision: 2,
                  payload: { reason: "AUTOMATION_HUMAN_STEP_REQUIRED résolu par l'utilisateur" },
                });
              }}
            >
              Reprendre après étape humaine (AcceptStep)
            </Button>
          </div>
        </section>
      </div>

      <CommandFeedbackBox
        state={cmd.state}
        testId="automations-command-feedback"
        onRetryPreserved={() => {
          void cmd.retryPreserved();
        }}
        onInspectReceipt={() => {
          void cmd.inspectReceipt();
        }}
      />

      {showParityDrawer ? (
        <ParityOperationDrawer
          spaceId="workflows"
          transport={transport}
          projectId={projectId}
          defaultAggregateId={automationId ?? draftId}
        />
      ) : null}
    </section>
  );
}
