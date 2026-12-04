// SPDX-License-Identifier: Apache-2.0

import { useCallback, useEffect, useId, useMemo, useRef, useState, type RefObject } from "react";
import { Button } from "react-aria-components";
import { useWorkflowCommand } from "../components/workflows/useWorkflowCommand";
import { SmartField } from "../components/SmartField";
import { WorkflowGraph } from "../components/workflows/WorkflowGraph";
import { WorkflowStartChoices } from "../components/workflows/WorkflowStartChoices";
import { setupWorkflowGraph } from "../components/workflows/workflowGraphModel";
import { profilePage } from "../ipc/providerProfileViews";
import { AutomationDataTools } from "../components/workflows/AutomationDataTools";
import { modeBadge } from "../components/workflows/automationLabels";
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
  decodeProjectList,
  decodeRecordList,
  extractErrorDetails,
  formatEnumLabel,
  isSuccessReceiptState,
  readNumber,
  readOptionalNumber,
  readOptionalString,
  readString,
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
  readonly requiredSources: readonly string[];
  readonly recommended: boolean;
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

const prerequisiteLabels = new Map([
  ["registered_repository", "Dépôt Git enregistré"],
  ["active_provider_profile", "Profil de modèle actif"],
  ["browser_runtime", "Navigateur configuré"],
  ["published_workflow", "Workflow publié"],
]);

function prerequisiteLabel(reference: string) {
  return prerequisiteLabels.get(reference) ?? formatEnumLabel(reference);
}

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
      summary: meta?.summary ?? readOptionalString(row, "description") ?? "Préparation guidée",
      prerequisites,
      requiredSources: readStringArray(row, "required_sources"),
      recommended: row.recommended === true || meta?.recommended === true,
    };
  });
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

function decodeSourceOptions(value: unknown) {
  const sources = decodeProjectList([value])[0]?.sources ?? [];
  return sources
    .filter((source) => Boolean(source.pathOrUri.trim()))
    .map((source) => ({
      value: source.pathOrUri,
      label: source.label || source.pathOrUri,
      keywords: [source.pathOrUri],
    }));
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
  onNavigateWorkflows,
  onDescribeWorkflow,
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
  onNavigateWorkflows?: () => void;
  onDescribeWorkflow?: () => void;
}) {
  const headingId = useId();
  const internalHeadingRef = useRef<HTMLHeadingElement | null>(null);
  const headingElRef = externalHeadingRef ?? internalHeadingRef;
  const templateStepRef = useRef<HTMLFieldSetElement>(null);

  const [attempt, setAttempt] = useState(0);
  const proofVersion = useRef(0);
  const scopeRef = useRef(projectId);
  scopeRef.current = projectId;
  const [step, setStep] = useState<StepNumber>(1);
  const [templateChoice, setSelectedTemplate] = useState<string | null>(null);
  const [draftName, setDraftName] = useState("");
  const [goalText, setGoalText] = useState("Rapprocher deux fichiers CSV sans appel modèle");
  const [completionCriteriaText, setCompletionCriteriaText] = useState(
    "Écarts rapprochés sans anomalie bloquante",
  );
  const [sourcesText, setSourcesText] = useState("");
  const [pickedSource, setPickedSource] = useState("");
  const [templateSearch, setTemplateSearch] = useState("");
  const [parametersJson, setParametersJson] = useState("{}");
  const [policyMode, setPolicyMode] = useState<GuidedPolicyModeChoice>("");
  const [providerProfileRef, setProviderProfileRef] = useState("");
  const [budgetMicrosText, setBudgetMicrosText] = useState("");
  const [policyRefsText, setPolicyRefsText] = useState("");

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
  const availableTemplates =
    templatesRead.state === "ready" ? templatesRead.data : templatesRead.previousData;
  const defaultTemplate =
    availableTemplates?.find((tpl) => tpl.recommended) ?? availableTemplates?.[0];
  const selectedTemplate = templateChoice ?? defaultTemplate?.id ?? "template.reconcile-csv";
  const selectedTemplateRow = availableTemplates?.find((tpl) => tpl.id === selectedTemplate);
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
      const proofsVerified = verifiedValidation?.status === "valid" && snap.validationId !== null;
      const retainedValidationId = proofsVerified ? snap.validationId : null;
      const retainedPreviewDigest = proofsVerified ? snap.previewDigest : null;
      ++proofVersion.current;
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
        ++proofVersion.current;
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
        const hasName = "name" in rec;
        const serverName = readOptionalString(rec, "name");
        const resolvedName = hasName
          ? serverName && serverName !== targetDraftId
            ? serverName
            : ""
          : (cached?.name ?? "");
        const rawTplVer =
          readOptionalString(rec, "template_version_id") ?? readOptionalString(rec, "template_id");
        const fallbackTpl = fallbackMeta?.templateVersionId
          ? stripTemplateVersion(fallbackMeta.templateVersionId)
          : selectedTemplate;
        const resolvedTemplate = rawTplVer
          ? stripTemplateVersion(rawTplVer)
          : (cached?.templateId ?? fallbackTpl);
        const defaults = defaultFieldsForTemplate(resolvedTemplate);

        // `GUI-002` : lorsque la projection `GetGuidedSetupDraft` provient du daemon (`draft_id` +
        // `revision`), l'absence de `provider_profile_ref` ou `budget_micros` (omis par
        // `skip_serializing_if = "Option::is_none"`) traduit un effacement réel et ne doit jamais
        // retomber sur `cached` ni sur les valeurs par défaut du template.
        const hasDaemonDraftRecord = typeof rec.draft_id === "string" && rawServerRev !== null;
        const serverGoal =
          "goal" in rec
            ? typeof rec.goal === "string"
              ? rec.goal
              : ""
            : (cached?.goalText ?? defaults.goalText);
        const serverCriteria =
          "completion_criteria" in rec
            ? (stringListField(rec, "completion_criteria") ?? "")
            : (cached?.completionCriteriaText ?? defaults.completionCriteriaText);
        const serverSources =
          "sources" in rec
            ? (stringListField(rec, "sources") ?? "")
            : (cached?.sourcesText ?? defaults.sourcesText);
        const serverParams =
          "parameters" in rec
            ? asOptionalRecord(rec.parameters)
              ? JSON.stringify(rec.parameters, null, 2)
              : "{}"
            : (cached?.parametersJson ?? defaults.parametersJson);
        const serverPolicyMode =
          "model_policy" in rec
            ? normalizePolicyChoice(readOptionalString(rec, "model_policy"))
            : (cached?.policyMode ?? defaults.policyMode);
        const serverProvider =
          "provider_profile_ref" in rec
            ? (readOptionalString(rec, "provider_profile_ref") ?? "")
            : hasDaemonDraftRecord
              ? ""
              : (cached?.providerProfileRef ?? defaults.providerProfileRef);
        const serverBudget = readOptionalNumber(rec, "budget_micros");
        const resolvedBudget =
          "budget_micros" in rec
            ? serverBudget !== null
              ? String(serverBudget)
              : ""
            : hasDaemonDraftRecord
              ? ""
              : (cached?.budgetMicrosText ?? defaults.budgetMicrosText);
        const serverPolicyRefs =
          "policy_refs" in rec
            ? (stringListField(rec, "policy_refs") ?? "")
            : (cached?.policyRefsText ?? defaults.policyRefsText);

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
                readOptionalString(rec, "preview_hash") ?? cached?.previewDigest ?? null;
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
        return rev;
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

  const buildLocalDraftSnapshot = useCallback(
    (
      targetDraftId: string,
      revision: number,
      state: "draft" | "applied",
      contentHash: string | null,
    ): GuidedDraftFormSnapshot => ({
      draftId: targetDraftId,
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
      revision,
      state,
      contentHash,
      validationId: null,
      previewDigest: null,
    }),
    [
      budgetMicrosText,
      completionCriteriaText,
      draftName,
      goalText,
      parametersJson,
      policyMode,
      policyRefsText,
      projectId,
      providerProfileRef,
      selectedTemplate,
      sourcesText,
    ],
  );

  const cmd = useWorkflowCommand(
    projectId,
    transport,
    (operation, receipt) => {
      if (!isSuccessReceiptState(receipt.state)) {
        return;
      }
      if (operation === "CreateGuidedSetupDraft") {
        ++proofVersion.current;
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
        const snap = buildLocalDraftSnapshot(targetId, nextRev, "draft", draftContentHash);
        saveGuidedDraftSnapshot(transport, snap);
        setLastSavedSnapshot(snap);
        onDraftChanged?.();
      } else if (operation === "SaveGuidedSetupDraft") {
        ++proofVersion.current;
        const nextRev = receipt.new_revision > 0 ? receipt.new_revision : setupDraftRevision + 1;
        setSetupDraftRevision(nextRev);
        setHasUnsavedEdits(false);
        setDraftContentHash(null);
        setValidationId(null);
        setValidationReport(null);
        setValidationQueryError(null);
        setPreviewDigest(null);
        setSetupPreview({ status: "idle" });
        setReceiptRejection(null);
        setStaleRecoveryError(null);
        const snap = buildLocalDraftSnapshot(draftId, nextRev, "draft", null);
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
        ++proofVersion.current;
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

  const sourcesRequest = useMemo<GuiQueryInput | null>(
    () => (step === 2 && projectId ? { project_id: projectId, payload: {} } : null),
    [step, projectId],
  );
  const projectSources = useIpcRead(transport, "GetProject", sourcesRequest, decodeSourceOptions);
  const knownSources = projectSources.state === "ready" ? projectSources.data : [];
  const effectiveMode = policyMode || selectedTemplateRow?.mode || null;
  const effectiveModelPolicy = mapModeToModelPolicy(effectiveMode);
  const profileRequest = useMemo<GuiQueryInput | null>(
    () =>
      step === 3 && effectiveModelPolicy === "allowed_bounded"
        ? { project_id: null, payload: { limit: 50 } }
        : null,
    [step, effectiveModelPolicy],
  );
  const projectProfileRequest = useMemo<GuiQueryInput | null>(
    () => (profileRequest && projectId ? { ...profileRequest, project_id: projectId } : null),
    [profileRequest, projectId],
  );
  const personalProfiles = useIpcRead(
    transport,
    "ListProviderProfiles",
    profileRequest,
    profilePage,
  );
  const projectProfiles = useIpcRead(
    transport,
    "ListProviderProfiles",
    projectProfileRequest,
    profilePage,
  );
  const profiles = [
    ...(projectProfiles.state === "ready" ? projectProfiles.data.profiles : []),
    ...(personalProfiles.state === "ready" ? personalProfiles.data.profiles : []),
  ];
  const profileOptions = Array.from(
    new Map(
      profiles.map((profile) => [
        profile.reference,
        {
          value: profile.reference,
          label: profile.model,
          description: `${formatEnumLabel(profile.provider)} · ${formatEnumLabel(profile.qualification)} · v${String(profile.version)}`,
          keywords: [profile.id, profile.reference],
        },
      ]),
    ).values(),
  );
  const parsedParameters = parseParametersObject(parametersJson);
  const parsedBudget = parseOptionalMicros(budgetMicrosText);
  const formValidationError = !parsedParameters.ok
    ? parsedParameters.error
    : !parsedBudget.ok
      ? parsedBudget.error
      : null;

  const invalidateValidationAndPreview = useCallback(
    (markUnsaved: boolean) => {
      ++proofVersion.current;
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
      if (nextTemplateId === selectedTemplate) return;
      ++proofVersion.current;
      const previousDefaults = defaultFieldsForTemplate(selectedTemplate);
      const nextDefaults = defaultFieldsForTemplate(nextTemplateId);
      const nextTemplate =
        templatesRead.state === "ready"
          ? templatesRead.data.find((tpl) => tpl.id === nextTemplateId)
          : undefined;
      setGoalText((value) =>
        value === previousDefaults.goalText || !value.trim()
          ? nextDefaults.goalText || nextTemplate?.label || ""
          : value,
      );
      setCompletionCriteriaText((value) =>
        value === previousDefaults.completionCriteriaText
          ? nextDefaults.completionCriteriaText
          : value,
      );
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
    [draftState, setupDraftRevision, selectedTemplate, templatesRead],
  );

  const buildDraftPayload = useCallback(
    (includeTemplate: boolean): Record<string, unknown> => {
      const payload: Record<string, unknown> = {};
      if (includeTemplate) {
        payload.template_id = selectedTemplate;
      }
      if (draftName.trim().length > 0 || !includeTemplate) {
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
      if (providerProfileRef.trim().length > 0 || !includeTemplate) {
        payload.provider_profile_ref = providerProfileRef.trim() ? providerProfileRef.trim() : null;
      }
      if (parsedBudget.ok && (parsedBudget.value !== null || !includeTemplate)) {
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
    async (
      targetDraftId: string,
      adopt = true,
    ): Promise<{ revision: number; state: string } | null> => {
      try {
        const resp = await transport.executeQuery("GetGuidedSetupDraft", {
          project_id: projectId,
          payload: { draft_id: targetDraftId },
        });
        const rec = asRecord(resp.result);
        const rev = readOptionalNumber(rec, "revision");
        const state = readString(rec, "state", "draft");
        const hash = readOptionalString(rec, "content_hash");
        if (adopt && hash) {
          setDraftContentHash(hash);
          updateGuidedDraftProofs(transport, targetDraftId, { contentHash: hash });
        }
        if (rev !== null && rev > 0) {
          if (adopt) {
            setSetupDraftRevision(rev);
            if (state === "applied") {
              setDraftState("applied");
            }
            updateGuidedDraftProofs(transport, targetDraftId, {
              revision: rev,
              state: state === "applied" ? "applied" : "draft",
            });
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
      const proofRequest = ++proofVersion.current;
      const current = () =>
        proofRequest === proofVersion.current &&
        scopeRef.current === projectId &&
        activeDraftIdRef.current === targetDraftId;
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
      if (!receipt || !current()) {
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
        if (!current()) return null;
        const result = asRecord(valResponse.result);
        const decoded = decodeGuidedValidationResult(result, receiptValId);
        if (
          (typeof result.draft_id === "string" && result.draft_id !== targetDraftId) ||
          (decoded.draftRevision !== null && decoded.draftRevision !== effectiveRev)
        ) {
          throw new Error("La validation relue ne correspond pas à cette révision.");
        }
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
        if (!current()) return null;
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
      const proofRequest = ++proofVersion.current;
      const current = () =>
        proofRequest === proofVersion.current &&
        scopeRef.current === projectId &&
        activeDraftIdRef.current === targetDraftId;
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
        if (!current()) return null;
        const data = asRecord(response.result);
        const revFromPreview = extractPreviewRevision(data);
        if (
          (typeof data.draft_id === "string" && data.draft_id !== targetDraftId) ||
          (typeof data.template_id === "string" &&
            stripTemplateVersion(data.template_id) !== selectedTemplate) ||
          (targetRevision > 0 && revFromPreview !== null && revFromPreview !== targetRevision)
        ) {
          throw new Error("L’aperçu relu ne correspond pas à cette préparation.");
        }
        setSetupPreview({ status: "ready", data });
        const digest = readOptionalString(data, "preview_digest");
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
        if (!current()) return null;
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
      const synced = await syncDraftProjection(draftId, false);
      if (!synced) {
        setStaleRecoveryError({
          code: null,
          reasonCode: null,
          message: "Lecture de la révision distante impossible ; réessayez avant de poursuivre.",
        });
        return;
      }
      if (synced.state === "applied") {
        setStaleRecoveryError(null);
        setDraftState("applied");
        return;
      }
      if (synced.revision !== setupDraftRevision) {
        if (hasUnsavedEdits) {
          setStaleRecoveryError({
            code: "RevisionConflict",
            reasonCode: null,
            message:
              "Le brouillon a changé ailleurs. Vos modifications locales sont conservées ; relevez-les avant de recharger la version enregistrée.",
          });
          return;
        }
        const loadedRevision = await hydrateDraftFromDaemon(draftId);
        if (loadedRevision !== synced.revision) {
          setStaleRecoveryError({
            code: "RevisionConflict",
            reasonCode: null,
            message: "La version distante a changé ou n'a pas pu être relue. Réessayez.",
          });
          return;
        }
      }
      currentRev = synced.revision;
      if (hasUnsavedEdits) {
        if (formValidationError) {
          setStaleRecoveryError({
            code: null,
            reasonCode: null,
            message: formValidationError,
          });
          return;
        }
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
        setSetupDraftRevision(currentRev);
        setHasUnsavedEdits(false);
        setDraftContentHash(null);
        const savedSnap = buildLocalDraftSnapshot(draftId, currentRev, "draft", null);
        saveGuidedDraftSnapshot(transport, savedSnap);
        setLastSavedSnapshot(savedSnap);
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
    buildLocalDraftSnapshot,
    cmd,
    draftId,
    draftState,
    formValidationError,
    hasUnsavedEdits,
    hydrateDraftFromDaemon,
    inspectSetupPreview,
    projectId,
    recovering,
    runValidateStep,
    setupDraftRevision,
    syncDraftProjection,
    transport,
  ]);

  const handleResetNewDraft = useCallback(() => {
    ++proofVersion.current;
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

  const isValidationPassing = validationReport?.status === "valid" && validationQueryError === null;
  const commandBusy =
    cmd.state.kind === "submitting" ||
    cmd.state.kind === "outcome_unknown" ||
    cmd.state.kind === "stale_lineage" ||
    cmd.state.kind === "retryable";
  const canSaveDraft =
    draftState === "draft" && setupDraftRevision > 0 && !formValidationError && !commandBusy;
  const canValidate =
    draftState === "draft" &&
    setupDraftRevision > 0 &&
    !hasUnsavedEdits &&
    !formValidationError &&
    !commandBusy;
  const canApply =
    draftState === "draft" &&
    setupDraftRevision > 0 &&
    !hasUnsavedEdits &&
    !commandBusy &&
    !formValidationError &&
    validationId !== null &&
    isValidationPassing &&
    previewDigest !== null;

  const previewData = setupPreview.status === "ready" ? setupPreview.data : null;
  const plannedEffects = previewData
    ? [
        ...readStringArray(previewData, "potential_effects"),
        ...readStringArray(previewData, "planned_effects"),
      ]
    : [];
  const previewUncertainties = previewData
    ? [
        ...readStringArray(previewData, "unknown_or_stale_items"),
        ...readStringArray(previewData, "missing_permissions"),
        ...readStringArray(previewData, "uncertainties"),
      ]
    : [];
  const guidedGraph = selectedTemplateRow ? (
    <WorkflowGraph
      title={previewData ? "Étapes de la préparation" : "Sources et modèle choisis"}
      description={
        previewData
          ? "Étapes annoncées par le daemon dans l’aperçu."
          : "Suivez la sélection des données à mesure que vous les ajoutez."
      }
      graph={setupWorkflowGraph(
        selectedTemplateRow.label,
        goalText,
        previewData && Array.isArray(previewData.selected_sources)
          ? readStringArray(previewData, "selected_sources")
          : splitNonEmptyLines(sourcesText),
        previewData ? readStringArray(previewData, "steps") : [],
      )}
    />
  ) : null;

  const visiblePreviewPanel =
    setupPreview.status !== "idle" || step >= 4 ? (
      <div className="space-mt-3" data-testid="setup-preview-panel" aria-live="polite">
        {setupPreview.status === "loading" ? (
          <p role="status" className="badge">
            Lecture de l&apos;aperçu avant application…
          </p>
        ) : null}
        {setupPreview.status === "error" ? (
          <p className="badge badge-danger" role="alert">
            {setupPreview.message}
          </p>
        ) : null}
        {setupPreview.status === "ready" ? (
          <div className="space-receipt-card">
            <strong>Aperçu de la préparation</strong>
            {plannedEffects.length > 0 ? (
              <ul className="space-list space-mt-1">
                {plannedEffects.map((effect, idx) => (
                  <li key={idx}>{effect}</li>
                ))}
              </ul>
            ) : null}
            {previewUncertainties.length > 0 ? (
              <p className="space-muted space-mt-1">
                Incertitudes : {previewUncertainties.join(" · ")}
              </p>
            ) : null}
            {guidedGraph}
          </div>
        ) : null}
      </div>
    ) : null;

  const technicalDetailsBlock = (
    <details className="q20-tech-details" data-testid="guided-technical-details">
      <summary>Détails techniques</summary>

      <div className="header-meta space-mt-2" data-testid="guided-draft-status-strip">
        <span className="badge mono">
          Brouillon : {draftId} · rev {String(setupDraftRevision)} ({formatEnumLabel(draftState)})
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

      {setupPreview.status === "ready" ? (
        <div className="space-receipt-card space-mt-2">
          <strong>Aperçu GetSetupPreview (JSON)</strong>
          <pre className="mono space-code-preview">
            {JSON.stringify(setupPreview.data, null, 2)}
          </pre>
        </div>
      ) : null}
    </details>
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
            {draftState === "applied"
              ? "Préparation appliquée"
              : step === 5
                ? "Prêt à appliquer"
                : `Étape ${String(step)} sur 4`}
          </p>
        </div>
        <div className="header-meta">
          {hasUnsavedEdits && lastSavedSnapshot !== null ? (
            <Button
              className="control-button"
              isDisabled={recovering || commandBusy}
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
            <Button
              className="control-button"
              isDisabled={recovering || commandBusy}
              onPress={handleResetNewDraft}
            >
              Nouvelle préparation
            </Button>
          ) : null}
          <Button className="control-button" onPress={refresh}>
            Actualiser les modèles
          </Button>
        </div>
      </div>

      {resumeNotice ? (
        <p className="badge badge-attention space-mt-2" role="status">
          {resumeNotice}
        </p>
      ) : null}

      {onDescribeWorkflow && step === 1 && draftState === "uncreated" ? (
        <WorkflowStartChoices
          onIntent={onDescribeWorkflow}
          onTemplate={() => {
            templateStepRef.current?.focus();
            templateStepRef.current?.scrollIntoView({ block: "nearest" });
          }}
        />
      ) : null}

      <div className="q20-step-nav" role="group" aria-label="Étapes de préparation">
        {(
          [
            [1, "Étape 1 · Objectif et données"],
            [2, "Étape 2 · Étapes sur le graphe"],
            [3, "Étape 3 · Vérification"],
            [4, "Étape 4 · Lancer"],
          ] as const
        ).map(([stepNum, stepLabel]) => (
          <button
            key={stepNum}
            type="button"
            className="q20-step-pill"
            aria-current={Math.min(step, 4) === stepNum ? "step" : undefined}
            onClick={() => {
              setStep(stepNum === 4 && previewDigest ? 5 : stepNum);
            }}
          >
            {stepLabel}
          </button>
        ))}
      </div>

      <fieldset
        className="space-subcard q20-recovery-fieldset"
        ref={templateStepRef}
        tabIndex={-1}
        aria-label={`Préparation guidée étape ${String(step)}`}
        disabled={recovering || commandBusy}
      >
        {step === 1 ? (
          <>
            <h3>Choisir un modèle</h3>
            {availableTemplates && availableTemplates.length > 2 ? (
              <label className="space-field workflow-template-search">
                <span>Rechercher un modèle</span>
                <input
                  type="search"
                  className="control-input"
                  value={templateSearch}
                  onChange={(event) => {
                    setTemplateSearch(event.currentTarget.value);
                  }}
                />
              </label>
            ) : null}
            <QueryStateView
              reading={templatesRead}
              emptyCheck={(items) => items.length === 0}
              emptyLabel="Aucun gabarit disponible."
              onRetry={refresh}
            >
              {(templates) => {
                const query = templateSearch.trim().toLocaleLowerCase("fr");
                const matches = query
                  ? templates.filter((template) =>
                      `${template.label} ${template.summary}`
                        .toLocaleLowerCase("fr")
                        .includes(query),
                    )
                  : templates;
                if (matches.length === 0)
                  return <p className="space-empty-note">Aucun modèle correspondant.</p>;
                const mainTemplate =
                  matches.find((tpl) => tpl.id === selectedTemplate) ?? matches[0];
                const visiblePrimary = query ? matches : mainTemplate ? [mainTemplate] : [];
                const primaryIds = new Set(visiblePrimary.map((tpl) => tpl.id));
                const otherTemplates = matches.filter((tpl) => !primaryIds.has(tpl.id));
                const renderTemplateRow = (tpl: TemplateRow) => {
                  const badge = modeBadge(tpl.mode);
                  return (
                    <li
                      key={tpl.id}
                      className="space-list-row workflow-template-card"
                      data-selected={selectedTemplateRow?.id === tpl.id}
                    >
                      <div className="space-row-main">
                        <strong>{tpl.label}</strong>
                        <span className="space-muted">{tpl.summary}</span>
                        {tpl.prerequisites.length > 0 ? (
                          <span className="space-muted">
                            Prérequis · {tpl.prerequisites.map(prerequisiteLabel).join(", ")}
                          </span>
                        ) : null}
                      </div>
                      <div className="header-meta">
                        <span className={badge.className}>{badge.label}</span>
                        <Button
                          className="control-button"
                          aria-pressed={selectedTemplateRow?.id === tpl.id}
                          aria-label={`Sélectionner (${tpl.label})`}
                          onPress={() => {
                            handleSelectTemplate(tpl.id);
                          }}
                        >
                          {selectedTemplateRow?.id === tpl.id ? "Choisi" : "Choisir"}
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
                isDisabled={Boolean(formValidationError) || !selectedTemplateRow}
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
            <h3>Préparer les données et le résultat</h3>
            {selectedTemplateRow?.requiredSources.length ? (
              <p className="space-muted">
                Sources attendues ·{" "}
                {selectedTemplateRow.requiredSources.map(formatEnumLabel).join(", ")}
              </p>
            ) : null}
            {knownSources.length > 0 ? (
              <div className="space-actions space-mb-2">
                <SmartField
                  label="Source enregistrée"
                  value={pickedSource}
                  options={knownSources}
                  onValueChange={setPickedSource}
                  clearable
                />
                <Button
                  className="control-button"
                  isDisabled={
                    !pickedSource || splitNonEmptyLines(sourcesText).includes(pickedSource)
                  }
                  onPress={() => {
                    setSourcesText((previous) =>
                      [...splitNonEmptyLines(previous), pickedSource].join("\n"),
                    );
                    setPickedSource("");
                    invalidateValidationAndPreview(true);
                  }}
                >
                  Ajouter cette source
                </Button>
              </div>
            ) : null}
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

            {guidedGraph}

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
                <SmartField
                  label="Profil fournisseur"
                  value={providerProfileRef}
                  options={profileOptions}
                  allowCustomValue
                  clearable
                  loading={
                    personalProfiles.state === "loading" || projectProfiles.state === "loading"
                  }
                  emptyMessage="Aucun profil fournisseur dans cette portée. Les modèles se configurent dans les Paramètres."
                  onValueChange={(value) => {
                    setProviderProfileRef(value);
                    invalidateValidationAndPreview(true);
                  }}
                />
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
            <h3>
              {draftState === "applied"
                ? "Récapitulatif de la préparation"
                : "Appliquer la préparation"}
            </h3>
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
            <div>
              <strong>Préparation appliquée · le run restera à démarrer</strong>
              <details className="q20-tech-details">
                <summary>Reçu d’application</summary>
                <code>
                  draft={draftId} · rev={String(appliedReceipt.new_revision)} ·{" "}
                  {appliedReceipt.result_ref ?? appliedReceipt.receipt_id}
                </code>
              </details>
            </div>
            {onNavigateWorkflows ? (
              <Button
                className="control-button control-button-primary space-mt-2"
                onPress={onNavigateWorkflows}
              >
                Aller aux exécutions (Runs)
              </Button>
            ) : null}
          </div>
        ) : null}

        {visiblePreviewPanel}

        {technicalDetailsBlock}
      </fieldset>

      <details className="q20-tech-details workflow-data-section">
        <summary>Préparer les données CSV et évaluer une automatisation</summary>
        <AutomationDataTools
          transport={transport}
          projectId={projectId}
          setAutomationId={setAutomationId}
          template={selectedTemplate}
          goal={goalText}
          parameters={parsedParameters.ok ? parsedParameters.value : {}}
          modelPolicy={effectiveModelPolicy}
        />
      </details>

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
