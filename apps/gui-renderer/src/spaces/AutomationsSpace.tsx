// SPDX-License-Identifier: Apache-2.0

import { useCallback, useEffect, useId, useMemo, useRef, useState, type RefObject } from "react";
import { Button } from "react-aria-components";
import {
  clearLastGuidedDraftId,
  getLastGuidedDraftId,
  loadGuidedDraftSnapshot,
  saveGuidedDraftSnapshot,
  stripTemplateVersion,
  updateGuidedDraftProofs,
  type GuidedDraftFormSnapshot,
  type GuidedPolicyModeChoice,
} from "../ipc/guidedSetupSession";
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

export type GuidedResumeTarget = {
  readonly draftId: string;
  readonly name?: string;
  readonly templateVersionId?: string;
  readonly revision?: number;
  readonly state?: string;
  readonly nonce: number;
};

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

type StepNumber = 1 | 2 | 3 | 4 | 5;

const Q20_TEMPLATE_META: Readonly<
  Record<string, { label: string; summary: string; recommended?: boolean }>
> = {
  "template.reconcile-csv": {
    label: "Rapprocher deux fichiers CSV",
    summary: "Sans dépôt ni agent · complétion mécanique",
    recommended: true,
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
    label: "Apprendre une procédure navigateur",
    summary: "Mandat de conception 2 USD · runtime navigateur requis",
  },
  "template.dev-merge-only": {
    label: "Développer puis intégrer (merge-only)",
    summary: "Workflow de développement sans test ni audit imposé · dépôt enregistré requis",
  },
  "template.dev-feature": {
    label: "Feature parallèle et intégration décidée",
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
      recommended: row.recommended === true || meta?.recommended === true,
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
      label: "Sans modèle · replay déterministe",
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

function normalizePolicyChoice(raw: string | null): GuidedPolicyModeChoice {
  if (raw === "forbidden" || raw === "supervised" || raw === "dev_workflow") {
    return raw;
  }
  if (raw === "allowed_bounded") {
    return "supervised";
  }
  return "";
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

function stringListField(rec: Record<string, unknown>, key: string): string | null {
  const val = rec[key];
  if (!Array.isArray(val)) {
    return null;
  }
  const items = val.filter((entry): entry is string => typeof entry === "string");
  return items.join("\n");
}

function readStringArray(rec: Record<string, unknown>, key: string): string[] {
  const raw = rec[key];
  if (!Array.isArray(raw)) {
    return [];
  }
  return raw.filter((v): v is string => typeof v === "string" && v.length > 0);
}

type DecodedGuidedValidation = {
  readonly validationId: string | null;
  readonly draftRevision: number | null;
  readonly contentHash: string | null;
  readonly previewDigest: string | null;
  readonly report: ValidationReportSummary;
};

function defaultFieldsForTemplate(templateId: string): {
  readonly goalText: string;
  readonly completionCriteriaText: string;
  readonly sourcesText: string;
  readonly parametersJson: string;
  readonly policyMode: GuidedPolicyModeChoice;
  readonly providerProfileRef: string;
  readonly budgetMicrosText: string;
  readonly policyRefsText: string;
} {
  if (templateId === "template.reconcile-csv") {
    return {
      goalText: "Rapprocher deux fichiers CSV sans appel modèle",
      completionCriteriaText: "Écarts rapprochés sans anomalie bloquante",
      sourcesText: "",
      parametersJson: "{}",
      policyMode: "",
      providerProfileRef: "",
      budgetMicrosText: "",
      policyRefsText: "",
    };
  }
  return {
    goalText: "",
    completionCriteriaText: "",
    sourcesText: "",
    parametersJson: "{}",
    policyMode: "",
    providerProfileRef: "",
    budgetMicrosText: "",
    policyRefsText: "",
  };
}

function decodeGuidedValidationResult(
  result: unknown,
  fallbackValidationId: string | null = null,
): DecodedGuidedValidation {
  const valRec = asRecord(result);
  const validationId = readOptionalString(valRec, "validation_id") ?? fallbackValidationId;
  const rawStatus = readOptionalString(valRec, "status");
  const status: ValidationStatusKind =
    rawStatus === "valid" || rawStatus === "invalid" || rawStatus === "needs_prerequisites"
      ? rawStatus
      : "unknown";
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
  return {
    validationId,
    draftRevision: readOptionalNumber(valRec, "draft_revision"),
    contentHash: readOptionalString(valRec, "content_hash"),
    previewDigest: readOptionalString(valRec, "preview_digest"),
    report: { status, diagnostics, missingPrerequisites },
  };
}

export function AutomationsSpace({
  transport,
  projectId = null,
  showParityDrawer = true,
  embeddedInOverview = false,
  autoFocusHeading = false,
  headingRef: externalHeadingRef,
  resumeDraft = null,
  onApplied,
  onDraftChanged,
}: {
  transport: TransportAdapter;
  projectId?: string | null;
  showParityDrawer?: boolean;
  embeddedInOverview?: boolean;
  autoFocusHeading?: boolean;
  headingRef?: RefObject<HTMLHeadingElement | null>;
  resumeDraft?: GuidedResumeTarget | null;
  onApplied?: (receipt: CommandReceipt) => void;
  onDraftChanged?: () => void;
}) {
  const headingId = useId();
  const internalHeadingRef = useRef<HTMLHeadingElement | null>(null);
  const headingElRef = externalHeadingRef ?? internalHeadingRef;

  const [attempt, setAttempt] = useState(0);
  const [step, setStep] = useState<StepNumber>(1);
  const [selectedTemplate, setSelectedTemplate] = useState("template.reconcile-csv");
  const [draftName, setDraftName] = useState("");
  const [goalText, setGoalText] = useState("Rapprocher deux fichiers CSV sans appel modèle");
  const [completionCriteriaText, setCompletionCriteriaText] = useState(
    "Écarts rapprochés sans anomalie bloquante",
  );
  const [sourcesText, setSourcesText] = useState("");
  const [parametersJson, setParametersJson] = useState("{}");
  const [policyMode, setPolicyMode] = useState<GuidedPolicyModeChoice>("");
  const [providerProfileRef, setProviderProfileRef] = useState("");
  const [budgetMicrosText, setBudgetMicrosText] = useState("");
  const [policyRefsText, setPolicyRefsText] = useState("");

  const [csvPath, setCsvPath] = useState("data/input.csv");
  const [evalTarget, setEvalTarget] = useState<"fixture" | "test_service" | "live">("fixture");
  const [confirmRealTarget, setConfirmRealTarget] = useState(false);

  const [draftId, setDraftId] = useState(() => newUuid());
  const activeDraftIdRef = useRef(draftId);
  activeDraftIdRef.current = draftId;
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
  const [resumeNotice, setResumeNotice] = useState<string | null>(null);
  const [lastSavedSnapshot, setLastSavedSnapshot] = useState<GuidedDraftFormSnapshot | null>(null);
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

  useEffect(() => {
    if (!autoFocusHeading) {
      return;
    }
    const el = headingElRef.current;
    if (el) {
      el.focus();
      if (typeof el.scrollIntoView === "function") {
        el.scrollIntoView({ block: "start" });
      }
    }
  }, [autoFocusHeading, headingElRef, resumeDraft?.nonce]);

  const applySnapshotToForm = useCallback(
    (snap: GuidedDraftFormSnapshot, verifiedValidation: ValidationReportSummary | null) => {
      const proofsVerified =
        verifiedValidation?.status === "valid" && snap.validationId !== null;
      const retainedValidationId = proofsVerified ? snap.validationId : null;
      const retainedPreviewDigest = proofsVerified ? snap.previewDigest : null;
      activeDraftIdRef.current = snap.draftId;
      setDraftId(snap.draftId);
      setSelectedTemplate(snap.templateId);
      setDraftName(snap.name);
      setGoalText(snap.goalText);
      setCompletionCriteriaText(snap.completionCriteriaText);
      setSourcesText(snap.sourcesText);
      setParametersJson(snap.parametersJson);
      setPolicyMode(snap.policyMode);
      setProviderProfileRef(snap.providerProfileRef);
      setBudgetMicrosText(snap.budgetMicrosText);
      setPolicyRefsText(snap.policyRefsText);
      setSetupDraftRevision(snap.revision);
      setDraftState(snap.state);
      setDraftContentHash(snap.contentHash);
      setValidationId(retainedValidationId);
      setValidationReport(verifiedValidation);
      setValidationQueryError(null);
      setPreviewDigest(retainedPreviewDigest);
      setHasUnsavedEdits(false);
      setLastSavedSnapshot({
        ...snap,
        validationId: retainedValidationId,
        previewDigest: retainedPreviewDigest,
      });
    },
    [],
  );

  const hydrateDraftFromDaemon = useCallback(
    async (targetDraftId: string, fallbackMeta?: GuidedResumeTarget | null) => {
      const switchingDraft = activeDraftIdRef.current !== targetDraftId;
      activeDraftIdRef.current = targetDraftId;
      const cached = loadGuidedDraftSnapshot(transport, targetDraftId);
      if (switchingDraft) {
        setValidationId(null);
        setValidationReport(null);
        setValidationQueryError(null);
        setPreviewDigest(null);
        setSetupPreview({ status: "idle" });
        setAppliedReceipt(null);
        setReceiptRejection(null);
        setStaleRecoveryError(null);
        setResumeNotice(null);
        setHasUnsavedEdits(false);
        if (cached && fallbackMeta) {
          applySnapshotToForm({ ...cached, validationId: null, previewDigest: null }, null);
        } else if (fallbackMeta) {
          const fallbackTpl = fallbackMeta.templateVersionId
            ? stripTemplateVersion(fallbackMeta.templateVersionId)
            : "template.reconcile-csv";
          const defaults = defaultFieldsForTemplate(fallbackTpl);
          setDraftId(fallbackMeta.draftId);
          setSelectedTemplate(fallbackTpl);
          setDraftName(
            fallbackMeta.name && fallbackMeta.name !== fallbackMeta.draftId
              ? fallbackMeta.name
              : "",
          );
          setGoalText(defaults.goalText);
          setCompletionCriteriaText(defaults.completionCriteriaText);
          setSourcesText(defaults.sourcesText);
          setParametersJson(defaults.parametersJson);
          setPolicyMode(defaults.policyMode);
          setProviderProfileRef(defaults.providerProfileRef);
          setBudgetMicrosText(defaults.budgetMicrosText);
          setPolicyRefsText(defaults.policyRefsText);
          setDraftContentHash(null);
          if (fallbackMeta.revision && fallbackMeta.revision > 0) {
            setSetupDraftRevision(fallbackMeta.revision);
            setDraftState(fallbackMeta.state === "applied" ? "applied" : "draft");
          } else {
            setSetupDraftRevision(0);
            setDraftState("draft");
          }
          setLastSavedSnapshot(null);
        }
      }

      try {
        const resp = await transport.executeQuery("GetGuidedSetupDraft", {
          project_id: projectId,
          payload: { draft_id: targetDraftId },
        });
        if (activeDraftIdRef.current !== targetDraftId) {
          return;
        }
        const rec = asRecord(resp.result);
        const rawServerRev = readOptionalNumber(rec, "revision");
        if (!fallbackMeta && (rawServerRev === null || rawServerRev <= 0)) {
          return;
        }
        const rev = rawServerRev ?? cached?.revision ?? 1;
        const stateRaw = readString(rec, "state", cached?.state ?? "draft");
        const nextState: "draft" | "applied" = stateRaw === "applied" ? "applied" : "draft";
        if (!fallbackMeta && nextState === "applied") {
          return;
        }
        const serverHash = readOptionalString(rec, "content_hash") ?? cached?.contentHash ?? null;
        const serverName = readOptionalString(rec, "name");
        const resolvedName =
          serverName && serverName !== targetDraftId ? serverName : (cached?.name ?? "");
        const rawTplVer =
          readOptionalString(rec, "template_version_id") ?? readOptionalString(rec, "template_id");
        const fallbackTpl = fallbackMeta?.templateVersionId
          ? stripTemplateVersion(fallbackMeta.templateVersionId)
          : selectedTemplate;
        const resolvedTemplate = rawTplVer
          ? stripTemplateVersion(rawTplVer)
          : (cached?.templateId ?? fallbackTpl);
        const defaults = defaultFieldsForTemplate(resolvedTemplate);

        const serverGoal =
          readOptionalString(rec, "goal") ?? cached?.goalText ?? defaults.goalText;
        const serverCriteria =
          stringListField(rec, "completion_criteria") ??
          cached?.completionCriteriaText ??
          defaults.completionCriteriaText;
        const serverSources =
          stringListField(rec, "sources") ?? cached?.sourcesText ?? defaults.sourcesText;
        const serverParams = asOptionalRecord(rec.parameters)
          ? JSON.stringify(rec.parameters, null, 2)
          : (cached?.parametersJson ?? defaults.parametersJson);
        const serverPolicyMode =
          normalizePolicyChoice(readOptionalString(rec, "model_policy")) ||
          (cached?.policyMode ?? defaults.policyMode);
        const serverProvider =
          readOptionalString(rec, "provider_profile_ref") ??
          cached?.providerProfileRef ??
          defaults.providerProfileRef;
        const serverBudget = readOptionalNumber(rec, "budget_micros");
        const resolvedBudget =
          serverBudget !== null
            ? String(serverBudget)
            : (cached?.budgetMicrosText ?? defaults.budgetMicrosText);
        const serverPolicyRefs =
          stringListField(rec, "policy_refs") ??
          cached?.policyRefsText ??
          defaults.policyRefsText;

        const sameRevision = cached === null ? true : cached.revision === rev;
        const sameHash =
          cached === null
            ? true
            : !serverHash || !cached.contentHash || cached.contentHash === serverHash;
        const proofsStillValid = sameRevision && sameHash;

        // S-01 : jamais rec.validation_receipt_id comme validation_id ; vérifier GetGuidedSetupValidation
        let resolvedValidationId: string | null = null;
        let resolvedValidationReport: ValidationReportSummary | null = null;
        let resolvedPreviewDigest: string | null = null;
        let validationMismatch = false;

        if (proofsStillValid && rev > 0) {
          try {
            const valResp = await transport.executeQuery("GetGuidedSetupValidation", {
              project_id: projectId,
              payload: {
                draft_id: targetDraftId,
                draft_revision: rev,
              },
            });
            if (activeDraftIdRef.current !== targetDraftId) {
              return;
            }
            const decodedVal = decodeGuidedValidationResult(valResp.result);
            const valRevMatches =
              decodedVal.draftRevision === null || decodedVal.draftRevision === rev;
            const valHashMatches =
              !serverHash ||
              (decodedVal.contentHash !== null && decodedVal.contentHash === serverHash);
            if (
              decodedVal.report.status === "valid" &&
              decodedVal.validationId !== null &&
              valRevMatches &&
              valHashMatches
            ) {
              resolvedValidationId = decodedVal.validationId;
              resolvedValidationReport = decodedVal.report;
              const candidateDigest =
                readOptionalString(rec, "preview_hash") ?? (cached?.previewDigest ?? null);
              if (
                candidateDigest !== null &&
                (!decodedVal.previewDigest || candidateDigest === decodedVal.previewDigest)
              ) {
                resolvedPreviewDigest = candidateDigest;
              }
            } else {
              validationMismatch = true;
              if (decodedVal.report.status !== "valid" && valRevMatches && valHashMatches) {
                resolvedValidationReport = decodedVal.report;
              }
            }
          } catch {
            validationMismatch = true;
          }
        }

        const nextSnapshot: GuidedDraftFormSnapshot = {
          draftId: targetDraftId,
          projectId,
          templateId: resolvedTemplate,
          name: resolvedName,
          goalText: serverGoal,
          completionCriteriaText: serverCriteria,
          sourcesText: serverSources,
          parametersJson: serverParams,
          policyMode: serverPolicyMode,
          providerProfileRef: serverProvider,
          budgetMicrosText: resolvedBudget,
          policyRefsText: serverPolicyRefs,
          revision: rev,
          state: nextState,
          contentHash: serverHash,
          validationId: resolvedValidationId,
          previewDigest: resolvedPreviewDigest,
        };
        saveGuidedDraftSnapshot(transport, nextSnapshot);
        applySnapshotToForm(nextSnapshot, resolvedValidationReport);
        if (
          (cached !== null && (!sameRevision || !sameHash)) ||
          (validationMismatch && cached?.validationId)
        ) {
          setResumeNotice(
            `Version distante relue (rév ${String(rev)}) — revalidation requise avant application.`,
          );
        } else {
          setResumeNotice(null);
        }
      } catch {
        if (activeDraftIdRef.current === targetDraftId && cached && fallbackMeta) {
          applySnapshotToForm({ ...cached, validationId: null, previewDigest: null }, null);
        }
      }
    },
    [applySnapshotToForm, projectId, selectedTemplate, transport],
  );

  const hydratedNonceRef = useRef<number | null>(null);
  useEffect(() => {
    if (resumeDraft && hydratedNonceRef.current !== resumeDraft.nonce) {
      hydratedNonceRef.current = resumeDraft.nonce;
      void hydrateDraftFromDaemon(resumeDraft.draftId, resumeDraft);
      return;
    }
    if (!resumeDraft && embeddedInOverview && hydratedNonceRef.current === null) {
      hydratedNonceRef.current = -1;
      const lastId = getLastGuidedDraftId(transport, projectId);
      if (lastId) {
        void hydrateDraftFromDaemon(lastId, null);
      }
    }
  }, [embeddedInOverview, hydrateDraftFromDaemon, projectId, resumeDraft, transport]);

  const cmd = useSpaceCommand(
    transport,
    (operation, receipt) => {
      if (!isSuccessReceiptState(receipt.state)) {
        return;
      }
      if (operation === "CreateGuidedSetupDraft") {
        const nextRev = receipt.new_revision > 0 ? receipt.new_revision : 1;
        const targetId = receipt.aggregate_id || draftId;
        setDraftId(targetId);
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
        const snap: GuidedDraftFormSnapshot = {
          draftId: targetId,
          projectId,
          templateId: selectedTemplate,
          name: draftName.trim(),
          goalText,
          completionCriteriaText,
          sourcesText,
          parametersJson,
          policyMode,
          providerProfileRef,
          budgetMicrosText,
          policyRefsText,
          revision: nextRev,
          state: "draft",
          contentHash: draftContentHash,
          validationId: null,
          previewDigest: null,
        };
        saveGuidedDraftSnapshot(transport, snap);
        setLastSavedSnapshot(snap);
        onDraftChanged?.();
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
        const snap: GuidedDraftFormSnapshot = {
          draftId,
          projectId,
          templateId: selectedTemplate,
          name: draftName.trim(),
          goalText,
          completionCriteriaText,
          sourcesText,
          parametersJson,
          policyMode,
          providerProfileRef,
          budgetMicrosText,
          policyRefsText,
          revision: nextRev,
          state: "draft",
          contentHash: draftContentHash,
          validationId: null,
          previewDigest: null,
        };
        saveGuidedDraftSnapshot(transport, snap);
        setLastSavedSnapshot(snap);
        onDraftChanged?.();
      } else if (operation === "ValidateGuidedSetup") {
        if (receipt.new_revision > 0) {
          setSetupDraftRevision(receipt.new_revision);
        }
        setReceiptRejection(null);
        setStaleRecoveryError(null);
        onDraftChanged?.();
      } else if (operation === "ApplyGuidedSetup") {
        const nextRev = receipt.new_revision > 0 ? receipt.new_revision : setupDraftRevision;
        if (receipt.new_revision > 0) {
          setSetupDraftRevision(receipt.new_revision);
        }
        setDraftState("applied");
        setAppliedReceipt(receipt);
        setReceiptRejection(null);
        setStaleRecoveryError(null);
        updateGuidedDraftProofs(transport, draftId, { revision: nextRev, state: "applied" });
        onApplied?.(receipt);
        onDraftChanged?.();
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
        setLastSavedSnapshot(null);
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
          updateGuidedDraftProofs(transport, targetDraftId, { contentHash: hash });
        }
        if (rev !== null && rev > 0) {
          setSetupDraftRevision(rev);
          if (state === "applied") {
            setDraftState("applied");
          }
          updateGuidedDraftProofs(transport, targetDraftId, {
            revision: rev,
            state: state === "applied" ? "applied" : "draft",
          });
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
        const decoded = decodeGuidedValidationResult(valResponse.result, receiptValId);
        if (decoded.contentHash) {
          setDraftContentHash(decoded.contentHash);
        }
        const resolvedValidationId =
          decoded.report.status === "valid" ? decoded.validationId : null;
        setValidationId(resolvedValidationId);
        setValidationReport(decoded.report);
        setValidationQueryError(null);
        if (decoded.report.status === "valid" && resolvedValidationId !== null) {
          updateGuidedDraftProofs(transport, targetDraftId, {
            revision: effectiveRev,
            ...(decoded.contentHash ? { contentHash: decoded.contentHash } : {}),
            validationId: resolvedValidationId,
          });
          return { validationId: resolvedValidationId, effectiveRevision: effectiveRev };
        }
        updateGuidedDraftProofs(transport, targetDraftId, { validationId: null });
        return null;
      } catch (error) {
        const details = extractErrorDetails(error);
        setValidationId(null);
        setValidationReport(null);
        setValidationQueryError(
          `Lecture de validation impossible (${details.message}) — application bloquée.`,
        );
        updateGuidedDraftProofs(transport, targetDraftId, { validationId: null });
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
          updateGuidedDraftProofs(transport, targetDraftId, {
            previewDigest: digest,
            revision: revFromPreview ?? targetRevision,
          });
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

  const handleCreateDraft = useCallback(async (): Promise<boolean> => {
    if (formValidationError) {
      return false;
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
    return ok;
  }, [
    buildDraftPayload,
    cmd,
    draftId,
    draftState,
    formValidationError,
    projectId,
    syncDraftProjection,
  ]);

  const handleSaveDraft = useCallback(async (): Promise<boolean> => {
    if (draftState !== "draft" || setupDraftRevision <= 0 || formValidationError) {
      return false;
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
    return ok;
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

  const handleStepSaveAndContinue = useCallback(
    async (nextStep: StepNumber) => {
      if (formValidationError) {
        return;
      }
      if (draftState === "uncreated") {
        const created = await handleCreateDraft();
        if (created) {
          setStep(nextStep);
        }
        return;
      }
      if (hasUnsavedEdits) {
        const saved = await handleSaveDraft();
        if (saved) {
          setStep(nextStep);
        }
        return;
      }
      setStep(nextStep);
    },
    [draftState, formValidationError, handleCreateDraft, handleSaveDraft, hasUnsavedEdits],
  );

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

  const handleResetNewDraft = useCallback(() => {
    clearLastGuidedDraftId(transport, projectId);
    setDraftId(newUuid());
    setSetupDraftRevision(0);
    setDraftState("uncreated");
    setDraftName("");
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
    setResumeNotice(null);
    setLastSavedSnapshot(null);
    setStep(1);
  }, [projectId, transport]);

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

  const previewData = setupPreview.status === "ready" ? setupPreview.data : null;
  const plannedEffects = previewData ? readStringArray(previewData, "planned_effects") : [];
  const previewUncertainties = previewData ? readStringArray(previewData, "uncertainties") : [];

  const technicalDetailsBlock = (
    <details className="q20-tech-details" data-testid="guided-technical-details">
      <summary>Détails techniques</summary>

      <div className="header-meta space-mt-2" data-testid="guided-draft-status-strip">
        <span className="badge mono">
          Brouillon : {draftId} · rev {String(setupDraftRevision)} ({draftState})
        </span>
        {hasUnsavedEdits ? (
          <span className="badge badge-attention">Modifications non enregistrées</span>
        ) : null}
        {validationQueryError ? (
          <span className="badge badge-danger">Validation en échec</span>
        ) : validationId ? (
          <span className={`badge mono ${isValidationPassing ? "badge-success" : "badge-danger"}`}>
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

      <div className="space-form-grid space-mt-2">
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
      </div>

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
            <strong>Aperçu GetSetupPreview (JSON)</strong>
            <pre className="mono space-code-preview">
              {JSON.stringify(setupPreview.data, null, 2)}
            </pre>
          </div>
        ) : null}
      </div>
    </details>
  );

  const f019Section = (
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
  );

  return (
    <section className="panel-card space-panel q20-guide-section" aria-labelledby={headingId}>
      <div className="panel-header">
        <div>
          <h2
            id={headingId}
            ref={headingElRef}
            tabIndex={-1}
            data-testid="q20-guide-heading"
            className="panel-title"
          >
            Préparer une automatisation
          </h2>
          <p className="space-subtitle">
            {draftName.trim() ? `${draftName.trim()} · ` : ""}
            Étape {String(step)} sur 5
            {setupDraftRevision > 0 ? ` · révision ${String(setupDraftRevision)}` : ""}
          </p>
        </div>
        <div className="header-meta">
          {hasUnsavedEdits && lastSavedSnapshot !== null ? (
            <Button
              className="control-button"
              onPress={() => {
                void hydrateDraftFromDaemon(lastSavedSnapshot.draftId, {
                  draftId: lastSavedSnapshot.draftId,
                  name: lastSavedSnapshot.name,
                  revision: lastSavedSnapshot.revision,
                  state: lastSavedSnapshot.state,
                  nonce: Date.now(),
                });
              }}
            >
              Recharger la version enregistrée
            </Button>
          ) : null}
          {draftState !== "uncreated" ? (
            <Button className="control-button" onPress={handleResetNewDraft}>
              Nouvelle préparation
            </Button>
          ) : null}
          <Button className="control-button" onPress={refresh}>
            Actualiser catalogue
          </Button>
        </div>
      </div>

      {resumeNotice ? (
        <p className="badge badge-attention space-mt-2" role="status">
          {resumeNotice}
        </p>
      ) : null}

      <div className="q20-step-nav" role="group" aria-label="Étapes de préparation">
        {(
          [
            [1, "Étape 1 · Modèle et nom"],
            [2, "Étape 2 · Sources et critères"],
            [3, "Étape 3 · Contrôle"],
            [4, "Étape 4 · Aperçu"],
            [5, "Étape 5 · Application"],
          ] as const
        ).map(([stepNum, stepLabel]) => (
          <button
            key={stepNum}
            type="button"
            className="q20-step-pill"
            aria-current={step === stepNum ? "step" : undefined}
            onClick={() => {
              setStep(stepNum);
            }}
          >
            {stepLabel}
          </button>
        ))}
      </div>

      <section className="space-subcard" aria-label={`Préparation guidée étape ${String(step)}`}>
        {step === 1 ? (
          <>
            <h3>Choisir le gabarit et nommer la préparation</h3>
            <QueryStateView
              reading={templatesRead}
              emptyCheck={(items) => items.length === 0}
              emptyLabel="Aucun gabarit disponible."
              onRetry={refresh}
            >
              {(templates) => {
                const primaryTemplates = templates.filter(
                  (tpl) => tpl.recommended || tpl.id === selectedTemplate,
                );
                const visiblePrimary =
                  primaryTemplates.length > 0 ? primaryTemplates : templates.slice(0, 1);
                const primaryIds = new Set(visiblePrimary.map((tpl) => tpl.id));
                const otherTemplates = templates.filter((tpl) => !primaryIds.has(tpl.id));
                const renderTemplateRow = (tpl: TemplateRow) => {
                  const badge = modeBadge(tpl.mode);
                  return (
                    <li
                      key={tpl.id}
                      className="space-list-row"
                      data-selected={selectedTemplate === tpl.id}
                    >
                      <div className="space-row-main">
                        <strong>{tpl.label}</strong>
                        <span className="space-muted">{tpl.summary}</span>
                        {tpl.prerequisites.length > 0 ? (
                          <span className="space-muted">
                            Prérequis : {tpl.prerequisites.join(", ")}
                          </span>
                        ) : null}
                      </div>
                      <div className="header-meta">
                        {tpl.recommended ? (
                          <span className="badge badge-success">Recommandé</span>
                        ) : null}
                        <span className={badge.className}>{badge.label}</span>
                        <Button
                          className="control-button"
                          aria-pressed={selectedTemplate === tpl.id}
                          onPress={() => {
                            handleSelectTemplate(tpl.id);
                          }}
                        >
                          Sélectionner ({tpl.label})
                        </Button>
                      </div>
                    </li>
                  );
                };
                return (
                  <>
                    <ul className="space-list">{visiblePrimary.map(renderTemplateRow)}</ul>
                    {otherTemplates.length > 0 ? (
                      <details className="q20-tech-details" data-testid="q20-other-templates">
                        <summary>
                          Autres gabarits disponibles ({String(otherTemplates.length)})
                        </summary>
                        <ul className="space-list space-mt-2">
                          {otherTemplates.map(renderTemplateRow)}
                        </ul>
                      </details>
                    ) : null}
                  </>
                );
              }}
            </QueryStateView>

            <div className="space-form-grid">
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
            </div>

            <div className="space-actions space-mt-3">
              <Button
                className="control-button control-button-primary"
                isDisabled={Boolean(formValidationError)}
                onPress={() => {
                  void handleStepSaveAndContinue(2);
                }}
              >
                Enregistrer et continuer
              </Button>
            </div>
          </>
        ) : null}

        {step === 2 ? (
          <>
            <h3>Définir les sources et les critères de réussite</h3>
            <div className="space-form-grid">
              <label className="space-field">
                <span>Sources (une par ligne)</span>
                <textarea
                  className="control-input mono"
                  rows={3}
                  value={sourcesText}
                  placeholder="ventes.csv"
                  onChange={(e) => {
                    setSourcesText(e.currentTarget.value);
                    invalidateValidationAndPreview(true);
                  }}
                />
              </label>
              <label className="space-field">
                <span>Critères de fin (un par ligne)</span>
                <textarea
                  className="control-input"
                  rows={3}
                  value={completionCriteriaText}
                  onChange={(e) => {
                    setCompletionCriteriaText(e.currentTarget.value);
                    invalidateValidationAndPreview(true);
                  }}
                />
              </label>
            </div>

            <div className="space-actions space-mt-3">
              <Button
                className="control-button"
                onPress={() => {
                  setStep(1);
                }}
              >
                Retour
              </Button>
              <Button
                className="control-button control-button-primary"
                isDisabled={Boolean(formValidationError)}
                onPress={() => {
                  void handleStepSaveAndContinue(3);
                }}
              >
                Enregistrer et continuer
              </Button>
            </div>
          </>
        ) : null}

        {step === 3 ? (
          <>
            <h3>Contrôle de la procédure et vérification</h3>
            <div className="space-form-grid">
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
                    Défaut du modèle choisi (
                    {selectedTemplateRow?.mode === "forbidden"
                      ? "sans modèle"
                      : (selectedTemplateRow?.mode ?? "non renseigné")}
                    )
                  </option>
                  <option value="forbidden">Sans modèle (replay déterministe)</option>
                  <option value="supervised">Supervision par blocs (modèle borné)</option>
                  <option value="dev_workflow">Workflow de développement</option>
                </select>
              </label>
              {effectiveModelPolicy === "allowed_bounded" ? (
                <label className="space-field">
                  <span>Profil fournisseur</span>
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
              ) : null}
            </div>

            <div className="space-actions space-mt-3">
              <Button
                className="control-button"
                onPress={() => {
                  setStep(2);
                }}
              >
                Retour
              </Button>
              {hasUnsavedEdits && canSaveDraft ? (
                <Button
                  className="control-button"
                  onPress={() => {
                    void handleSaveDraft();
                  }}
                >
                  Sauvegarder le brouillon
                </Button>
              ) : null}
              <Button
                className="control-button control-button-primary"
                isDisabled={!canValidate}
                onPress={() => {
                  void runValidateStep(draftId, setupDraftRevision).then((res) => {
                    if (res) {
                      setStep(4);
                    }
                  });
                }}
              >
                Valider
              </Button>
            </div>
          </>
        ) : null}

        {step === 4 ? (
          <>
            <h3>Aperçu avant application</h3>
            {previewData ? (
              <div className="space-receipt-card space-mt-2">
                <strong>Créations prévues · sources lues · incertitudes</strong>
                {plannedEffects.length > 0 ? (
                  <ul className="space-list space-mt-1">
                    {plannedEffects.map((effect, idx) => (
                      <li key={idx} className="space-list-row">
                        <span>{effect}</span>
                      </li>
                    ))}
                  </ul>
                ) : (
                  <p className="space-muted">Aucun effet externe déclenché par l&apos;aperçu.</p>
                )}
                {previewUncertainties.length > 0 ? (
                  <p className="space-muted space-mt-1">
                    Incertitudes : {previewUncertainties.join(" · ")}
                  </p>
                ) : null}
              </div>
            ) : (
              <p className="space-empty-note">
                Vérifiez les effets prévus avant d&apos;appliquer la préparation (aucun appel modèle
                ni effet externe).
              </p>
            )}

            <div className="space-actions space-mt-3">
              <Button
                className="control-button"
                onPress={() => {
                  setStep(3);
                }}
              >
                Retour
              </Button>
              <Button
                className="control-button control-button-primary"
                onPress={() => {
                  void inspectSetupPreview().then((digest) => {
                    if (digest && isValidationPassing && !hasUnsavedEdits) {
                      setStep(5);
                    }
                  });
                }}
              >
                Prévisualiser
              </Button>
            </div>
          </>
        ) : null}

        {step === 5 ? (
          <>
            <h3>Appliquer la préparation</h3>
            <dl className="space-kv-list">
              <div>
                <dt>Modèle choisi</dt>
                <dd>{selectedTemplateRow?.label ?? selectedTemplate}</dd>
              </div>
              <div>
                <dt>Nom</dt>
                <dd>{draftName.trim() || "Sans nom"}</dd>
              </div>
              <div>
                <dt>Sources</dt>
                <dd className="mono">{splitNonEmptyLines(sourcesText).join(" · ") || "aucune"}</dd>
              </div>
              <div>
                <dt>Procédure</dt>
                <dd>{modeBadge(effectiveMode).label}</dd>
              </div>
            </dl>
            <p className="q20-helper-text">
              Le run restera à démarrer : appliquer crée l&apos;automatisation préparée sans
              exécuter ni lancer d&apos;agent.
            </p>
            <div className="space-actions space-mt-3">
              <Button
                className="control-button"
                onPress={() => {
                  setStep(4);
                }}
              >
                Retour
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
                Appliquer la préparation
              </Button>
            </div>
          </>
        ) : null}

        {formValidationError ? (
          <p className="badge badge-danger space-mt-2" role="alert">
            {formValidationError}
          </p>
        ) : null}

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
            <strong>Préparation appliquée · le run restera à démarrer</strong>
            <div className="mono space-muted">
              draft={draftId} · rev={String(appliedReceipt.new_revision)} ·{" "}
              {appliedReceipt.result_ref ?? appliedReceipt.receipt_id}
            </div>
          </div>
        ) : null}

        {technicalDetailsBlock}
      </section>

      {embeddedInOverview ? (
        <details className="q20-tech-details">
          <summary>Procédures F019 &amp; évaluation avancée</summary>
          {f019Section}
        </details>
      ) : (
        <div className="space-mt-3">{f019Section}</div>
      )}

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
