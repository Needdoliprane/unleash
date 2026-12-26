// SPDX-License-Identifier: Apache-2.0

import { useMemo, useRef, useState } from "react";
import { Button, Dialog, Heading, Modal, ModalOverlay } from "react-aria-components";
import {
  ArrowLeft,
  ArrowRight,
  CheckCircle2,
  Cloud,
  HardDrive,
  Lock,
  Radar,
  Server,
  X,
} from "lucide-react";
import {
  PROFILE_LABEL_HEADER,
  currentProviderInventory,
  profileDetail,
  sanitizeProfileLabelHeader,
  transportProbeMandates,
  type InventoryModel,
  type ProviderPlacementClass,
  type ProviderProfileRow,
} from "../../ipc/providerProfileViews";
import { probeReasonLabel } from "../../ipc/providerProbePresentation";
import { useRuntimeContext } from "../../ipc/runtimeContext";
import type { GuiCommandInput, TransportAdapter } from "../../ipc/types";
import { usdToMicros } from "../../ipc/usdAmount";
import { newUuid } from "../../ipc/uuid";
import {
  asOptionalRecord,
  asRecord,
  extractErrorDetails,
  readOptionalNumber,
  readOptionalString,
} from "../../spaces/shared";
import { DEFAULT_PROVIDER_LIMITS, isEndpointWithoutCredentials } from "../profileCreation";
import { AiLogicAssistButton } from "../ui/AiLogicAssistModal";
import { FilterableSelect } from "../ui/FilterableSelect";
import { ModelCombobox, type ModelComboboxOption } from "../ui/ModelCombobox";
import {
  PROVIDER_WIZARD_PRESETS,
  findPresetByIdOrKind,
  inferModelCapabilities,
  type ProviderFamily,
  type ProviderWizardPreset,
} from "../ui/modelCatalog";

type AuthChoice = "none" | "secret_ref";

type ProbeFeedback =
  | { readonly kind: "idle" }
  | { readonly kind: "probing"; readonly stage: string }
  | { readonly kind: "success"; readonly count: number; readonly message: string }
  | { readonly kind: "error"; readonly message: string };

export type ProviderWizardInitialDraft = {
  readonly providerKind: string;
  readonly endpoint?: string | null | undefined;
  readonly model?: string | undefined;
  readonly placementClass?: ProviderPlacementClass | null | undefined;
  readonly maxInflight?: number | null | undefined;
  readonly nameHint?: string | undefined;
};

const FORBIDDEN_HEADER_NAMES = new Set([
  "authorization",
  "proxy-authorization",
  "cookie",
  "set-cookie",
  "x-api-key",
  "x-goog-api-key",
  "api-key",
  "x-auth-token",
  "host",
  "content-length",
  "transfer-encoding",
  "connection",
]);

function parseHeadersSafe(raw: string): { headers: Record<string, string>; error?: string } {
  const headers: Record<string, string> = {};
  const lines = raw
    .split("\n")
    .map((line) => line.trim())
    .filter((line) => line.length > 0);
  if (lines.length > 16) {
    return { headers, error: "Au plus 16 en-têtes personnalisés sont autorisés." };
  }
  for (const line of lines) {
    const colon = line.indexOf(":");
    if (colon <= 0) {
      return { headers, error: "Chaque en-tête doit suivre le format « Nom: Valeur »." };
    }
    const name = line.slice(0, colon).trim();
    const value = line.slice(colon + 1).trim();
    const lower = name.toLowerCase();
    if (
      !/^[A-Za-z0-9_.-]{1,64}$/u.test(name) ||
      FORBIDDEN_HEADER_NAMES.has(lower) ||
      /(?:secret|token|api-key|apikey|password)/i.test(lower)
    ) {
      return {
        headers,
        error: `En-tête refusé (« ${name} ») : les secrets doivent rester dans le coffre sécurisé.`,
      };
    }
    if (value.length === 0 || value.length > 512) {
      return { headers, error: `Valeur invalide pour l’en-tête « ${name} ».` };
    }
    headers[name] = value;
  }
  return { headers };
}

function defaultValidUntilDate(): string {
  const nextYear = new Date();
  nextYear.setFullYear(nextYear.getFullYear() + 1);
  return nextYear.toISOString().slice(0, 10);
}

function waitMs(ms: number): Promise<void> {
  return new Promise((resolve) => {
    window.setTimeout(resolve, ms);
  });
}

export function ProviderSetupWizard({
  isOpen,
  onClose,
  transport,
  scope,
  onSaved,
  existingProfiles = [],
  initialDraft = null,
}: {
  readonly isOpen: boolean;
  readonly onClose: () => void;
  readonly transport: TransportAdapter;
  readonly scope: string | null;
  readonly onSaved: () => void;
  readonly existingProfiles?: readonly ProviderProfileRow[];
  readonly initialDraft?: ProviderWizardInitialDraft | null;
}) {
  const runtime = useRuntimeContext();
  const defaultPreset = runtime.localOnlyEnforced
    ? (PROVIDER_WIZARD_PRESETS.find((item) => item.family !== "cloud") ??
      PROVIDER_WIZARD_PRESETS[0])
    : PROVIDER_WIZARD_PRESETS[0];
  const initialPreset =
    (initialDraft ? findPresetByIdOrKind(initialDraft.providerKind) : undefined) ?? defaultPreset;

  const [step, setStep] = useState<1 | 2 | 3>(initialDraft ? 2 : 1);
  const [familyFilter, setFamilyFilter] = useState<"all" | ProviderFamily>("all");
  const [preset, setPreset] = useState<ProviderWizardPreset>(initialPreset);
  const [profileName, setProfileName] = useState<string>(
    initialDraft?.nameHint ?? initialPreset.name,
  );
  const [endpoint, setEndpoint] = useState<string>(
    initialDraft?.endpoint ?? initialPreset.defaultEndpoint,
  );
  const [placement, setPlacement] = useState<ProviderPlacementClass>(
    initialDraft?.placementClass ?? initialPreset.defaultPlacement,
  );
  const [authChoice, setAuthChoice] = useState<AuthChoice>(
    initialPreset.defaultPlacement === "external_cloud" ? "secret_ref" : initialPreset.defaultAuth,
  );
  const [maxInflightInput, setMaxInflightInput] = useState<string>(
    String(initialDraft?.maxInflight ?? initialPreset.defaultMaxInflight),
  );
  const [caCertFile, setCaCertFile] = useState("");
  const [clientCertFile, setClientCertFile] = useState("");
  const [clientKeyFile, setClientKeyFile] = useState("");
  const [extraHeadersText, setExtraHeadersText] = useState("");
  const [selectedModel, setSelectedModel] = useState<string>(
    initialDraft?.model ?? initialPreset.models[0]?.id ?? "",
  );
  const [inputPrice, setInputPrice] = useState<string>(
    String(initialPreset.models[0]?.inputUsdPerMillion ?? 0.5),
  );
  const [outputPrice, setOutputPrice] = useState<string>(
    String(initialPreset.models[0]?.outputUsdPerMillion ?? 2.0),
  );
  const [validUntil, setValidUntil] = useState<string>(defaultValidUntilDate);

  const [detectedModels, setDetectedModels] = useState<readonly InventoryModel[]>([]);
  const [probeFeedback, setProbeFeedback] = useState<ProbeFeedback>({ kind: "idle" });
  const [saveError, setSaveError] = useState<string | null>(null);
  const [saving, setSaving] = useState(false);

  const profileIdRef = useRef<string>(newUuid());
  const presetRadioRefs = useRef<Record<string, HTMLButtonElement | null>>({});
  const probingLockRef = useRef(false);
  const savingLockRef = useRef(false);
  const savedFinalRef = useRef(false);
  const committedStateRef = useRef<{
    version: number;
    signature: string;
  }>({ version: 0, signature: "" });

  const visiblePresets = useMemo(
    () =>
      PROVIDER_WIZARD_PRESETS.filter((item) => {
        if (item.enterpriseOnly && !runtime.hasAifmConfigured) return false;
        if (runtime.localOnlyEnforced && item.family === "cloud") return false;
        if (familyFilter !== "all" && item.family !== familyFilter) return false;
        return true;
      }),
    [familyFilter, runtime.hasAifmConfigured, runtime.localOnlyEnforced],
  );

  const sovereigntyTier =
    placement === "local_loopback"
      ? "local"
      : placement === "self_hosted_private"
        ? "self_hosted"
        : "cloud";

  const openrouterFreeEnforced =
    runtime.openrouterFreeOnly === true && preset.providerKind === "openrouter";
  const isFreeOpenRouterId = (id: string): boolean => {
    const trimmed = id.trim();
    return trimmed.endsWith(":free") || trimmed.toLowerCase() === "openrouter/free";
  };

  const comboboxOptions = useMemo<ModelComboboxOption[]>(() => {
    const options: ModelComboboxOption[] = [];
    for (const live of detectedModels) {
      if (openrouterFreeEnforced && !isFreeOpenRouterId(live.name)) continue;
      options.push({
        id: live.name,
        label: live.name,
        providerLabel: preset.name,
        tier: sovereigntyTier,
        capabilities: inferModelCapabilities(live.name),
        detectedLive: true,
        format: live.format,
        quantization: live.quantization,
      });
    }
    for (const curated of preset.models) {
      if (openrouterFreeEnforced && !isFreeOpenRouterId(curated.id)) continue;
      if (!options.some((opt) => opt.id === curated.id)) {
        options.push({
          id: curated.id,
          label: curated.label ?? curated.id,
          providerLabel: preset.name,
          tier: sovereigntyTier,
          capabilities: curated.capabilities,
        });
      }
    }
    for (const existing of existingProfiles) {
      if (
        existing.provider === preset.providerKind &&
        existing.subjectStatus !== "revoked" &&
        !options.some((opt) => opt.id === existing.model)
      ) {
        options.push({
          id: existing.model,
          label: existing.model,
          providerLabel: `${preset.name} · déjà utilisé`,
          tier: sovereigntyTier,
          capabilities: inferModelCapabilities(existing.model, existing.declaredCapabilities),
        });
      }
    }
    return options;
  }, [detectedModels, existingProfiles, openrouterFreeEnforced, preset, sovereigntyTier]);

  if (!isOpen) return null;

  function choosePreset(next: ProviderWizardPreset) {
    setPreset(next);
    setProfileName(next.name);
    setEndpoint(next.defaultEndpoint);
    setPlacement(next.defaultPlacement);
    setAuthChoice(next.defaultAuth);
    setMaxInflightInput(String(next.defaultMaxInflight));
    const firstModel = next.models[0];
    setSelectedModel(firstModel?.id ?? "");
    if (firstModel?.inputUsdPerMillion !== undefined) {
      setInputPrice(String(firstModel.inputUsdPerMillion));
    }
    if (firstModel?.outputUsdPerMillion !== undefined) {
      setOutputPrice(String(firstModel.outputUsdPerMillion));
    }
    setDetectedModels([]);
    setProbeFeedback({ kind: "idle" });
    setSaveError(null);
  }

  function buildProfilePayload(modelId: string): {
    payload?: Record<string, unknown>;
    error?: string;
  } {
    const trimmedEndpoint = endpoint.trim();
    const trimmedModel = modelId.trim();
    const isLocal = placement === "local_loopback";
    const isCloud = placement === "external_cloud";

    if (!isEndpointWithoutCredentials(trimmedEndpoint)) {
      return {
        error: "Renseignez une adresse HTTP ou HTTPS valide sans identifiants ni paramètres.",
      };
    }
    if (!isLocal && !trimmedEndpoint.startsWith("https://")) {
      return {
        error: "Les serveurs distants et cloud exigent une adresse chiffrée en HTTPS.",
      };
    }
    const maxInflight = Number(maxInflightInput);
    if (!Number.isSafeInteger(maxInflight) || maxInflight < 1 || maxInflight > 50) {
      return {
        error: "Le nombre d’exécutions simultanées doit être un entier entre 1 et 50.",
      };
    }
    const ca = caCertFile.trim();
    const cert = clientCertFile.trim();
    const key = clientKeyFile.trim();
    if (cert.length > 0 !== key.length > 0) {
      return {
        error:
          "L’authentification mutuelle TLS nécessite à la fois le certificat client et sa clé privée.",
      };
    }
    const parsedHeaders = parseHeadersSafe(extraHeadersText);
    if (parsedHeaders.error) {
      return { error: parsedHeaders.error };
    }
    if (!trimmedModel) {
      return { error: "Choisissez un modèle dans la liste avant d’enregistrer." };
    }

    const requiresSecret = authChoice === "secret_ref" || isCloud;
    if (requiresSecret && !transport.completeNativeSecretImport) {
      return {
        error:
          "En mode Web sécurisé, les clés API cloud sont provisionnées côté hôte (jamais saisies dans le navigateur). Utilisez un fournisseur local ou auto-hébergé sans clé navigateur, ou importez la clé via la CLI hôte.",
      };
    }

    const pricingPayload = !isCloud
      ? { kind: "none_local" }
      : (() => {
          const inputMicros = usdToMicros(inputPrice) ?? 500_000;
          const outputMicros = usdToMicros(outputPrice) ?? 2_000_000;
          const noticedAt = Date.now();
          const endOfDay = Date.parse(`${validUntil}T23:59:59.999Z`);
          const safeValidUntil =
            Number.isSafeInteger(endOfDay) && endOfDay > noticedAt
              ? endOfDay
              : noticedAt + 365 * 86_400_000;
          return {
            kind: "user_declared",
            stale_policy: "warn",
            entry: {
              currency: "USD",
              input_micros_per_million: inputMicros,
              output_micros_per_million: outputMicros,
              cached_input_micros_per_million: null,
              cache_write_micros_per_million: null,
              observed_at_ms: noticedAt,
              valid_until_ms: safeValidUntil,
              source_url: null,
            },
          };
        })();

    const payload: Record<string, unknown> = {
      provider_kind: preset.providerKind,
      dialect: { kind: preset.dialect, version: 1 },
      endpoint: trimmedEndpoint,
      model: trimmedModel,
      locality: isLocal ? "local_only" : "approved_remote",
      placement_class: placement,
      server_management: "user_managed",
      auth: requiresSecret
        ? { kind: "secret_ref", secret_ref: profileIdRef.current }
        : { kind: "none" },
      limits: { ...DEFAULT_PROVIDER_LIMITS, max_inflight: maxInflight },
      declared_capabilities: [...inferModelCapabilities(trimmedModel)],
      pricing: pricingPayload,
    };

    if (ca.length > 0 || (cert.length > 0 && key.length > 0)) {
      const tls: Record<string, string> = {};
      if (ca.length > 0) tls.ca_cert_file = ca;
      if (cert.length > 0 && key.length > 0) {
        tls.client_cert_file = cert;
        tls.client_key_file = key;
      }
      payload.tls = tls;
    }

    const mergedHeaders: Record<string, string> = { ...parsedHeaders.headers };
    const cleanLabel = sanitizeProfileLabelHeader(profileName);
    if (cleanLabel.length > 0) {
      mergedHeaders[PROFILE_LABEL_HEADER] = cleanLabel;
    }
    if (Object.keys(mergedHeaders).length > 0) {
      payload.extra_headers = mergedHeaders;
    }

    return { payload };
  }

  async function ensureSecretCapturedIfNeeded(): Promise<string | null> {
    const requiresSecret = authChoice === "secret_ref" || placement === "external_cloud";
    if (!requiresSecret) return null;
    if (!transport.completeNativeSecretImport) {
      return "Les clés API cloud doivent être importées côté hôte ou via l’application bureau.";
    }
    const profileId = profileIdRef.current;
    const importSessionId = newUuid();
    const beginReceipt = await transport.submitCommand("BeginSecretImport", {
      project_id: scope,
      aggregate_id: importSessionId,
      command_id: newUuid(),
      expected_revision: 0,
      payload: {
        namespace: "provider",
        purpose: "api_key",
        secret_kind: "api_key",
        target_kind: "provider_profile",
        target_id: profileId,
      },
    });
    if (beginReceipt.state !== "accepted" && beginReceipt.state !== "completed") {
      return "Impossible d’ouvrir la fenêtre sécurisée d’import de clé.";
    }
    const outcome = await transport.completeNativeSecretImport({
      import_session_id: importSessionId,
      secret_ref_id: profileId,
      prompt_label: `Clé API ${preset.name}`,
      purpose: "api_key",
      max_bytes: null,
    });
    if (outcome.state !== "completed") {
      return "Import de clé annulé ou non confirmé.";
    }
    await transport.submitCommand("SetSecretReference", {
      project_id: scope,
      aggregate_id: profileId,
      command_id: newUuid(),
      expected_revision: 0,
      payload: {
        secret_ref_id: profileId,
        opaque_secret_ref: outcome.secret_ref_id,
        target_kind: "provider_profile",
        target_id: profileId,
        reason: "Clé fournisseur associée depuis l’assistant",
      },
    });
    return null;
  }

  async function persistProfileRevision(
    modelId: string,
  ): Promise<{ version: number } | { error: string }> {
    const built = buildProfilePayload(modelId);
    if (built.error || !built.payload) {
      return { error: built.error ?? "Configuration incomplète." };
    }
    const signature = JSON.stringify(built.payload);
    if (
      committedStateRef.current.version > 0 &&
      committedStateRef.current.signature === signature
    ) {
      return { version: committedStateRef.current.version };
    }
    const secretError = await ensureSecretCapturedIfNeeded();
    if (secretError) {
      return { error: secretError };
    }
    const command: GuiCommandInput = {
      project_id: scope,
      aggregate_id: profileIdRef.current,
      command_id: newUuid(),
      expected_revision: committedStateRef.current.version,
      payload: built.payload,
    };
    const receipt = await transport.submitCommand("SetProviderProfile", command);
    if (receipt.state === "blocked" || receipt.state === "rejected") {
      return {
        error:
          "Le service local a refusé cette configuration. Vérifiez l’adresse et la politique active.",
      };
    }
    const nextVersion =
      receipt.new_revision > 0 ? receipt.new_revision : committedStateRef.current.version + 1;
    committedStateRef.current = { version: nextVersion, signature };
    return { version: nextVersion };
  }

  async function handleTestAndDetect() {
    if (probingLockRef.current || probeFeedback.kind === "probing") return;
    probingLockRef.current = true;
    setSaveError(null);
    setProbeFeedback({ kind: "probing", stage: "Préparation de la sonde fournisseur…" });
    try {
      const seedModel = selectedModel.trim() || preset.models[0]?.id || "default";
      const persisted = await persistProfileRevision(seedModel);
      if ("error" in persisted) {
        setProbeFeedback({ kind: "error", message: persisted.error });
        return;
      }

      setProbeFeedback({ kind: "probing", stage: "Autorisation de la détection des modèles…" });
      const [statusRes, policyRes, profileRes] = await Promise.all([
        transport.executeQuery("GetDaemonStatus", { project_id: null, payload: {} }),
        transport.executeQuery("ReadPolicySummary", { project_id: scope, payload: {} }),
        transport.executeQuery("GetProviderProfile", {
          project_id: scope,
          payload: { profile_id: profileIdRef.current, profile_version: persisted.version },
        }),
      ]);

      const detail = profileDetail(profileRes.result);
      const statusRec = asRecord(statusRes.result);
      const ownerUid = readOptionalNumber(statusRec, "owner_uid");
      const actorId = readOptionalString(statusRec, "actor_id");
      const operatorPrincipal = actorId ?? (ownerUid !== null ? `uid:${String(ownerUid)}` : null);
      const authorityGeneration = readOptionalString(statusRec, "authority_generation");
      const policyRec = asRecord(policyRes.result);
      const globalPolicy = asOptionalRecord(policyRec.global_policy);
      const projectPolicy = asOptionalRecord(policyRec.project_policy);
      const effectiveIsolation =
        readOptionalString(policyRec, "effective_isolation_mode") === "strict"
          ? "strict"
          : "standard";

      const expectedLocality = placement === "local_loopback" ? "local_only" : "approved_remote";
      const existingMandate = transportProbeMandates(policyRes.result, "inventory").find(
        (m) =>
          m.scopeKind === (scope === null ? "global" : "project") &&
          m.scopeId === (scope ?? "global") &&
          (operatorPrincipal === null || m.principal === operatorPrincipal) &&
          m.profileId === detail.id &&
          m.profileVersion === detail.version &&
          m.configurationDigest === detail.configurationDigest,
      );

      let mandateRef = existingMandate?.reference ?? null;
      if (!mandateRef) {
        if (operatorPrincipal === null || !authorityGeneration) {
          setProbeFeedback({
            kind: "error",
            message: "Impossible d’identifier la session opérateur pour autoriser la détection.",
          });
          return;
        }
        const grantReceipt = await transport.submitCommand("SetPolicy", {
          project_id: scope,
          aggregate_id: scope ?? authorityGeneration,
          command_id: newUuid(),
          expected_revision:
            scope === null
              ? (readOptionalNumber(globalPolicy ?? {}, "revision") ?? 0)
              : (readOptionalNumber(projectPolicy ?? {}, "revision") ?? 0),
          payload: {
            scope_kind: scope === null ? "global" : "project",
            scope_id: scope ?? "global",
            isolation_mode: effectiveIsolation,
            policy_version: `wizard-probe-${String(Date.now())}`,
            reason: "Détection des modèles lancée par l’opérateur",
            provider_probe_mandate: {
              kind: "issue",
              principal_id: operatorPrincipal,
              profile_id: detail.id,
              profile_version: detail.version,
              phase: "inventory",
              locality: expectedLocality,
              capability_set: [],
              limits: {
                timeout_ms: 5000,
                max_calls: 0,
                max_output_tokens: 0,
                max_cost_usd_micros: 0,
              },
              expires_at_ms: Date.now() + 300_000,
            },
          },
        });
        if (grantReceipt.state === "blocked" || grantReceipt.state === "rejected") {
          setProbeFeedback({
            kind: "error",
            message: "L’autorisation de sonde a été refusée par la politique de sécurité active.",
          });
          return;
        }
        mandateRef = grantReceipt.receipt_id;
      }

      setProbeFeedback({ kind: "probing", stage: "Interrogation du serveur fournisseur…" });
      const probeId = newUuid();
      const probeReceipt = await transport.submitCommand("TestProviderProfile", {
        project_id: scope,
        aggregate_id: probeId,
        command_id: newUuid(),
        expected_revision: 0,
        payload: {
          profile_id: detail.id,
          profile_version: detail.version,
          phase: "inventory",
          capability_set: [],
          limits: {
            timeout_ms: 5000,
            max_calls: 0,
            max_output_tokens: 0,
            max_cost_usd_micros: 0,
          },
          locality: expectedLocality,
          mandate_ref: mandateRef,
        },
      });
      if (probeReceipt.state === "blocked" || probeReceipt.state === "rejected") {
        setProbeFeedback({
          kind: "error",
          message: "La détection a été bloquée par la politique active.",
        });
        return;
      }

      // Attente active bornée de l’observation réelle côté service
      for (let i = 0; i < 18; i += 1) {
        await waitMs(220);
        const pollRes = await transport.executeQuery("GetProviderProfile", {
          project_id: scope,
          payload: { profile_id: detail.id, profile_version: detail.version },
        });
        const polled = profileDetail(pollRes.result);
        const liveModels = currentProviderInventory(polled);
        if (liveModels !== null) {
          setDetectedModels(liveModels);
          const first = liveModels[0];
          if (first) {
            setSelectedModel(first.name);
          }
          setProbeFeedback({
            kind: "success",
            count: liveModels.length,
            message:
              liveModels.length > 0
                ? `Connexion réussie · ${String(liveModels.length)} ${liveModels.length > 1 ? "modèles détectés en direct" : "modèle détecté en direct"}.`
                : "Connexion établie, mais aucun modèle n’est actuellement exposé par ce serveur.",
          });
          if (liveModels.length > 0) {
            setStep(3);
          }
          return;
        }
        const latest = polled.latestProbeOutcome;
        if (latest && latest.probeId === probeId && latest.outcome !== "pending") {
          const reason =
            probeReasonLabel(latest.reason) ??
            "Le serveur n’a pas renvoyé la liste des modèles. Vérifiez l’adresse et que le serveur est démarré.";
          setProbeFeedback({ kind: "error", message: reason });
          return;
        }
      }

      setProbeFeedback({
        kind: "error",
        message:
          "Le serveur met trop de temps à répondre. Vous pouvez tout de même choisir un modèle suggéré.",
      });
    } catch (error) {
      setProbeFeedback({ kind: "error", message: extractErrorDetails(error).message });
    } finally {
      probingLockRef.current = false;
    }
  }

  async function handleSaveFinal() {
    if (savingLockRef.current || saving) return;
    savingLockRef.current = true;
    setSaving(true);
    setSaveError(null);
    try {
      const persisted = await persistProfileRevision(selectedModel);
      if ("error" in persisted) {
        setSaveError(persisted.error);
        return;
      }
      savedFinalRef.current = true;
      onSaved();
      onClose();
    } catch (error) {
      setSaveError(extractErrorDetails(error).message);
    } finally {
      savingLockRef.current = false;
      setSaving(false);
    }
  }

  function handleDismiss() {
    // AUD-P5-UNLEASH-017 : si un profil provisoire a été créé pendant « Tester & détecter »
    // mais que l'utilisateur annule avant « Enregistrer », révoquer le profil temporaire
    // pour éviter tout profil fantôme orphelin en SQLite.
    if (committedStateRef.current.version > 0 && !savedFinalRef.current) {
      const tempId = profileIdRef.current;
      committedStateRef.current = { version: 0, signature: "" };
      void transport
        .submitCommand("RevokeSubject", {
          project_id: scope,
          aggregate_id: tempId,
          command_id: newUuid(),
          expected_revision: 0,
          payload: {
            subject_kind: "provider_profile",
            subject_id: tempId,
            scope_kind: scope ? "project" : "global",
            scope_id: scope ?? "global",
            reason: "Nettoyage automatique après annulation de l’assistant fournisseur",
          },
        })
        .catch(() => {});
    }
    onClose();
  }

  return (
    <ModalOverlay
      className="ui-modal-backdrop"
      isOpen={isOpen}
      isDismissable
      onOpenChange={(open) => {
        if (!open) handleDismiss();
      }}
    >
      <Modal className="ui-modal-shell ui-modal-lg">
        <Dialog
          className="ui-modal-dialog"
          aria-label="Assistant d’ajout de fournisseur IA"
          data-testid="provider-wizard-modal"
        >
          <div className="ui-modal-header">
            <div className="ui-modal-heading">
              <Heading slot="title" className="ui-modal-title">
                {initialDraft ? "Dupliquer un profil IA" : "Ajouter un fournisseur IA"}
              </Heading>
              <p className="ui-modal-subtitle">
                Configurez votre serveur en 3 étapes et détectez automatiquement les modèles
                disponibles.
              </p>
            </div>
            <Button
              className="shell-icon-button ui-modal-close"
              aria-label="Fermer l’assistant fournisseur"
              onPress={handleDismiss}
            >
              <X size={16} strokeWidth={1.85} aria-hidden="true" />
            </Button>
          </div>

          <nav className="ui-wizard-steps" aria-label="Étapes de configuration">
            <span className="ui-wizard-step-pill" aria-current={step === 1 ? "step" : undefined}>
              1. Fournisseur
            </span>
            <span className="ui-wizard-step-pill" aria-current={step === 2 ? "step" : undefined}>
              2. Connexion &amp; Détection
            </span>
            <span className="ui-wizard-step-pill" aria-current={step === 3 ? "step" : undefined}>
              3. Choix du modèle
            </span>
          </nav>

          <div className="ui-modal-body space-stack">
            {step === 1 ? (
              <div className="space-stack" data-testid="provider-wizard-step-1">
                <div
                  className="ui-wizard-family-tabs"
                  role="group"
                  aria-label="Filtrer par hébergement"
                >
                  {(
                    [
                      ["all", "Tous"],
                      ["local", "Local (sur ce poste)"],
                      ["self_hosted", "Auto-hébergé privé"],
                      ...(runtime.localOnlyEnforced ? [] : ([["cloud", "Cloud chiffré"]] as const)),
                    ] as const
                  ).map(([id, label]) => (
                    <button
                      key={id}
                      type="button"
                      className={
                        familyFilter === id ? "ui-family-tab ui-family-tab-active" : "ui-family-tab"
                      }
                      aria-pressed={familyFilter === id}
                      onClick={() => {
                        setFamilyFilter(id);
                      }}
                    >
                      {label}
                    </button>
                  ))}
                </div>

                <div
                  className="ui-wizard-preset-grid"
                  role="radiogroup"
                  aria-label="Choisir un fournisseur"
                >
                  {(() => {
                    const enabledPresets = visiblePresets.filter(
                      (candidate) => !(runtime.localOnlyEnforced && candidate.family === "cloud"),
                    );
                    const focusablePresetId =
                      enabledPresets.find((candidate) => candidate.presetId === preset.presetId)
                        ?.presetId ??
                      enabledPresets[0]?.presetId ??
                      null;
                    return visiblePresets.map((item) => {
                      const active = item.presetId === preset.presetId;
                      const blockedByLocalOnly =
                        runtime.localOnlyEnforced && item.family === "cloud";
                      return (
                        <button
                          key={item.presetId}
                          ref={(el) => {
                            presetRadioRefs.current[item.presetId] = el;
                          }}
                          type="button"
                          role="radio"
                          aria-checked={active}
                          tabIndex={item.presetId === focusablePresetId ? 0 : -1}
                          disabled={blockedByLocalOnly}
                          className={
                            active ? "ui-preset-card ui-preset-card-active" : "ui-preset-card"
                          }
                          data-testid={`provider-preset-${item.presetId}`}
                          onClick={() => {
                            choosePreset(item);
                          }}
                          onKeyDown={(event) => {
                            const delta =
                              event.key === "ArrowRight" || event.key === "ArrowDown"
                                ? 1
                                : event.key === "ArrowLeft" || event.key === "ArrowUp"
                                  ? -1
                                  : 0;
                            if (delta === 0 || enabledPresets.length === 0) return;
                            event.preventDefault();
                            const currentIndex = enabledPresets.findIndex(
                              (candidate) => candidate.presetId === item.presetId,
                            );
                            const nextIndex =
                              ((currentIndex >= 0 ? currentIndex : 0) +
                                delta +
                                enabledPresets.length) %
                              enabledPresets.length;
                            const nextPreset = enabledPresets[nextIndex];
                            if (!nextPreset) return;
                            choosePreset(nextPreset);
                            presetRadioRefs.current[nextPreset.presetId]?.focus();
                          }}
                        >
                          <div className="ui-preset-card-top">
                            <span className="ui-preset-icon">
                              {item.family === "local" ? (
                                <HardDrive size={17} strokeWidth={1.85} aria-hidden="true" />
                              ) : item.family === "self_hosted" ? (
                                <Server size={17} strokeWidth={1.85} aria-hidden="true" />
                              ) : (
                                <Cloud size={17} strokeWidth={1.85} aria-hidden="true" />
                              )}
                            </span>
                            <span className="ui-placement-badge" data-tier={item.family}>
                              {item.family === "local"
                                ? "Local"
                                : item.family === "self_hosted"
                                  ? "Auto-hébergé"
                                  : "Cloud"}
                            </span>
                          </div>
                          <strong>{item.name}</strong>
                          <p>
                            {blockedByLocalOnly
                              ? "Désactivé par votre politique locale."
                              : item.subtitle}
                          </p>
                        </button>
                      );
                    });
                  })()}
                </div>
              </div>
            ) : null}

            {step === 2 ? (
              <div className="space-stack" data-testid="provider-wizard-step-2">
                <div className="space-form-grid">
                  <label className="space-field">
                    <span>Nom du profil</span>
                    <input
                      className="control-input"
                      data-testid="provider-wizard-name"
                      value={profileName}
                      placeholder={`Ex. ${preset.name}`}
                      onChange={(event) => {
                        setProfileName(event.currentTarget.value);
                      }}
                    />
                  </label>
                  <label className="space-field">
                    <span>
                      Adresse du serveur{" "}
                      {placement === "local_loopback" ? "(poste local)" : "(HTTPS)"}
                    </span>
                    <input
                      type="url"
                      className="control-input mono"
                      data-testid="provider-wizard-endpoint"
                      autoComplete="off"
                      autoCorrect="off"
                      autoCapitalize="none"
                      spellCheck={false}
                      value={endpoint}
                      onChange={(event) => {
                        setEndpoint(event.currentTarget.value);
                        setProbeFeedback({ kind: "idle" });
                      }}
                    />
                  </label>
                </div>

                <div className="space-form-grid">
                  <FilterableSelect
                    label="Mode de placement"
                    value={placement}
                    onChange={(next) => {
                      if (
                        next === "local_loopback" ||
                        next === "self_hosted_private" ||
                        next === "external_cloud"
                      ) {
                        setPlacement(next);
                        if (next === "external_cloud") setAuthChoice("secret_ref");
                        if (next === "local_loopback") setAuthChoice("none");
                      }
                    }}
                    options={[
                      {
                        value: "local_loopback",
                        label: "Local uniquement (sur ce poste)",
                        description: "Aucune donnée ne quitte cette machine",
                        badge: "Local",
                        badgeTone: "local",
                        disabled: preset.family === "cloud",
                      },
                      {
                        value: "self_hosted_private",
                        label: "Auto-hébergé privé (LAN / VPC)",
                        description: "Serveur d’entreprise chiffré en HTTPS",
                        badge: "Auto-hébergé",
                        badgeTone: "self_hosted",
                        disabled: preset.family === "local" || !preset.supportsSelfHosted,
                      },
                      ...(runtime.localOnlyEnforced
                        ? []
                        : [
                            {
                              value: "external_cloud",
                              label: "Cloud externe chiffré",
                              description: "API fournisseur avec clé API isolée",
                              badge: "Cloud",
                              badgeTone: "cloud" as const,
                              disabled: preset.family === "local",
                            },
                          ]),
                    ]}
                  />
                  <FilterableSelect
                    label="Authentification"
                    value={authChoice}
                    onChange={(next) => {
                      if (next === "none" || next === "secret_ref") {
                        setAuthChoice(next);
                      }
                    }}
                    options={[
                      {
                        value: "none",
                        label: "Aucune clé requise",
                        description: "Poste local ou réseau privé protégé",
                        disabled: placement === "external_cloud",
                      },
                      {
                        value: "secret_ref",
                        label: "Clé API (coffre sécurisé)",
                        description: "Jamais stockée dans le navigateur",
                        disabled: placement === "local_loopback",
                      },
                    ]}
                  />
                </div>

                {authChoice === "secret_ref" && !transport.completeNativeSecretImport ? (
                  <div className="ui-wizard-info-box" role="note">
                    <Lock size={15} strokeWidth={2} aria-hidden="true" />
                    <span>
                      Mode Web sécurisé actif : les clés API restent isolées côté hôte et ne sont
                      jamais saisies dans le navigateur. Pour tester immédiatement depuis ce
                      navigateur, choisissez un serveur local ou auto-hébergé.
                    </span>
                  </div>
                ) : null}

                <div className="ui-wizard-probe-box">
                  <div className="ui-wizard-probe-head">
                    <div>
                      <strong>Tester et détecter les modèles avant d’enregistrer</strong>
                      <p className="space-subtitle">
                        Crée un brouillon de sonde temporaire (nettoyé automatiquement si vous
                        annulez) pour interroger la liste des modèles exposés par ce serveur.
                      </p>
                    </div>
                    <Button
                      className="control-button control-button-primary"
                      data-testid="provider-wizard-test-detect"
                      isPending={probeFeedback.kind === "probing"}
                      isDisabled={probeFeedback.kind === "probing" || !endpoint.trim()}
                      onPress={() => {
                        void handleTestAndDetect();
                      }}
                    >
                      <Radar size={15} strokeWidth={1.85} aria-hidden="true" />
                      <span>
                        {probeFeedback.kind === "probing"
                          ? "Détection en cours…"
                          : "Tester la connexion & détecter les modèles"}
                      </span>
                    </Button>
                  </div>

                  {probeFeedback.kind === "probing" ? (
                    <p className="space-subtitle" role="status">
                      {probeFeedback.stage}
                    </p>
                  ) : null}

                  {probeFeedback.kind === "success" ? (
                    <div className="ui-wizard-probe-ok" role="status">
                      <CheckCircle2 size={16} strokeWidth={2} aria-hidden="true" />
                      <span>{probeFeedback.message}</span>
                    </div>
                  ) : null}

                  {probeFeedback.kind === "error" ? (
                    <div className="space-error-box space-stack" role="alert">
                      <span>{probeFeedback.message}</span>
                      <AiLogicAssistButton
                        transport={transport}
                        projectId={scope}
                        domain="provider"
                        errorSummary={probeFeedback.message}
                        currentValue={endpoint}
                        compact
                        onApplyProposal={(nextEndpoint) => {
                          setEndpoint(nextEndpoint);
                          setProbeFeedback({ kind: "idle" });
                        }}
                      />
                    </div>
                  ) : null}
                </div>

                <details className="local-disclosure">
                  <summary>Options avancées (certificats privés, en-têtes, concurrence)</summary>
                  <div className="space-form-grid space-mt-2">
                    <label className="space-field">
                      <span>Exécutions simultanées (1 à 50)</span>
                      <input
                        type="number"
                        min={1}
                        max={50}
                        step={1}
                        className="control-input"
                        value={maxInflightInput}
                        onChange={(event) => {
                          setMaxInflightInput(event.currentTarget.value);
                        }}
                      />
                    </label>
                    {placement !== "local_loopback" ? (
                      <>
                        <label className="space-field">
                          <span>Certificat d’autorité privée (PEM)</span>
                          <input
                            type="text"
                            className="control-input mono"
                            placeholder="/etc/ssl/certs/internal-ca.pem"
                            value={caCertFile}
                            onChange={(event) => {
                              setCaCertFile(event.currentTarget.value);
                            }}
                          />
                        </label>
                        <label className="space-field">
                          <span>Certificat client (TLS mutuel)</span>
                          <input
                            type="text"
                            className="control-input mono"
                            placeholder="/etc/ssl/certs/client.pem"
                            value={clientCertFile}
                            onChange={(event) => {
                              setClientCertFile(event.currentTarget.value);
                            }}
                          />
                        </label>
                        <label className="space-field">
                          <span>Clé privée client (TLS mutuel)</span>
                          <input
                            type="text"
                            className="control-input mono"
                            placeholder="/etc/ssl/private/client.key"
                            value={clientKeyFile}
                            onChange={(event) => {
                              setClientKeyFile(event.currentTarget.value);
                            }}
                          />
                        </label>
                        <label className="space-field">
                          <span>En-têtes HTTP personnalisés (non secrets)</span>
                          <textarea
                            className="control-input mono"
                            rows={2}
                            placeholder={"HTTP-Referer: https://app.example\nX-Title: Unleash"}
                            value={extraHeadersText}
                            onChange={(event) => {
                              setExtraHeadersText(event.currentTarget.value);
                            }}
                          />
                        </label>
                      </>
                    ) : null}
                  </div>
                </details>
              </div>
            ) : null}

            {step === 3 ? (
              <div className="space-stack" data-testid="provider-wizard-step-3">
                {probeFeedback.kind === "success" ? (
                  <div className="ui-wizard-probe-ok" role="status">
                    <CheckCircle2 size={16} strokeWidth={2} aria-hidden="true" />
                    <span>{probeFeedback.message}</span>
                  </div>
                ) : null}
                <ModelCombobox
                  label={`Modèle ${preset.name}`}
                  value={selectedModel}
                  onChange={(nextModel) => {
                    setSelectedModel(nextModel);
                    const presetMatch = preset.models.find((m) => m.id === nextModel);
                    if (presetMatch?.inputUsdPerMillion !== undefined) {
                      setInputPrice(String(presetMatch.inputUsdPerMillion));
                    }
                    if (presetMatch?.outputUsdPerMillion !== undefined) {
                      setOutputPrice(String(presetMatch.outputUsdPerMillion));
                    }
                  }}
                  options={comboboxOptions}
                  description={
                    detectedModels.length > 0
                      ? "Modèles détectés en direct depuis votre serveur, complétés par les choix recommandés."
                      : "Choisissez un modèle recommandé ou ouvrez la saisie personnalisée si besoin."
                  }
                  required
                />

                {placement === "external_cloud" ? (
                  <details className="local-disclosure">
                    <summary>Tarifs indicatifs (pré-remplis, modifiables)</summary>
                    <div className="space-form-grid space-mt-2">
                      <label className="space-field">
                        <span>Tarif d’entrée (USD / 1M jetons)</span>
                        <input
                          className="control-input"
                          inputMode="decimal"
                          value={inputPrice}
                          onChange={(event) => {
                            setInputPrice(event.currentTarget.value);
                          }}
                        />
                      </label>
                      <label className="space-field">
                        <span>Tarif de sortie (USD / 1M jetons)</span>
                        <input
                          className="control-input"
                          inputMode="decimal"
                          value={outputPrice}
                          onChange={(event) => {
                            setOutputPrice(event.currentTarget.value);
                          }}
                        />
                      </label>
                      <label className="space-field">
                        <span>Valables jusqu’au</span>
                        <input
                          type="date"
                          className="control-input"
                          value={validUntil}
                          onChange={(event) => {
                            setValidUntil(event.currentTarget.value);
                          }}
                        />
                      </label>
                    </div>
                  </details>
                ) : null}

                {saveError ? (
                  <div className="space-error-box space-stack" role="alert">
                    <span>{saveError}</span>
                    <AiLogicAssistButton
                      transport={transport}
                      projectId={scope}
                      domain="provider"
                      errorSummary={saveError}
                      currentValue={`${preset.providerKind} @ ${endpoint} (${selectedModel})`}
                      compact
                    />
                  </div>
                ) : null}
              </div>
            ) : null}
          </div>

          <div className="ui-modal-footer">
            {step > 1 ? (
              <Button
                className="control-button"
                data-testid="provider-wizard-back"
                onPress={() => {
                  setStep((prev) => (prev === 3 ? 2 : 1));
                }}
              >
                <ArrowLeft size={14} strokeWidth={1.85} aria-hidden="true" />
                <span>Retour</span>
              </Button>
            ) : (
              <Button className="control-button" onPress={handleDismiss}>
                Annuler
              </Button>
            )}

            {step < 3 ? (
              <Button
                className="control-button control-button-primary"
                data-testid="provider-wizard-next"
                isDisabled={probeFeedback.kind === "probing"}
                onPress={() => {
                  setStep((prev) => (prev === 1 ? 2 : 3));
                }}
              >
                <span>Continuer</span>
                <ArrowRight size={14} strokeWidth={1.85} aria-hidden="true" />
              </Button>
            ) : (
              <Button
                className="control-button control-button-primary"
                data-testid="provider-wizard-save"
                isPending={saving}
                isDisabled={saving || !selectedModel.trim()}
                onPress={() => {
                  void handleSaveFinal();
                }}
              >
                {saving ? "Enregistrement…" : "Enregistrer le profil"}
              </Button>
            )}
          </div>
        </Dialog>
      </Modal>
    </ModalOverlay>
  );
}
