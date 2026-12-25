// SPDX-License-Identifier: Apache-2.0
import { useCallback, useContext, useEffect, useMemo, useRef, useState } from "react";
import { NavigationTargetContext } from "../ipc/navigationTarget";
import { useRuntimeContext } from "../ipc/runtimeContext";
import { Button } from "react-aria-components";
import {
  PROFILE_LABEL_HEADER,
  currentProviderInventory,
  profileDetail,
  profileDisplayName,
  profilePage,
  providerLabel,
  sanitizeProfileLabelHeader,
  tlsBadgeLabel,
  transportProbeMandates,
  type InventoryModel,
  type ProviderDataLocality,
  type ProviderPlacementClass,
  type ProviderProfileRow,
  type TransportProbePhase,
} from "../ipc/providerProfileViews";
import type { GuiCommandInput, GuiQueryInput, TransportAdapter } from "../ipc/types";
import { type Reading, useIpcRead } from "../ipc/useIpcRead";
import { newUuid } from "../ipc/uuid";
import {
  asOptionalRecord,
  asRecord,
  readOptionalNumber,
  readOptionalString,
  useProjectDirectory,
  useSpaceCommand,
  CommandFeedbackBox,
} from "../spaces/shared";
import { isOrchestrationCommandLocked } from "../spaces/useOrchestrationCommand";
import { decodeDaemonMeta } from "../spaces/settings/settingsReads";
import { CloudProviderProfileForm } from "./CloudProviderProfileForm";
import { LocalProviderProfileForm } from "./LocalProviderProfileForm";
import { SmartField } from "./SmartField";
import { ProviderProbeOutcome } from "./ProviderProbeOutcome";
import { ModelCostComparisonChart } from "./charts/ModelCostComparisonChart";
import { ProviderFleetChart } from "./charts/ProviderFleetChart";
import { ActionOverflowMenu, type ActionOverflowMenuItem } from "./ui/ActionOverflowMenu";
import { EmptyState } from "./ui/EmptyState";
import { HumanTime } from "./ui/HumanTime";
import { PlacementBadge, TlsSecurityBadge } from "./ui/PlacementBadge";
import { StructuredDetailModal } from "./ui/StructuredDetailModal";
import { TechnicalDetails } from "./ui/TechnicalDetails";
import { ProviderSetupWizard } from "./wizards/ProviderSetupWizard";
import { DEFAULT_PROVIDER_LIMITS } from "./profileCreation";
import { findPresetByIdOrKind } from "./ui/modelCatalog";
import {
  Cloud,
  CopyPlus,
  Cpu,
  FileText,
  HardDrive,
  Info,
  PlusCircle,
  RefreshCw,
  Trash2,
} from "lucide-react";
import "./providerProfilesV2.css";

const PHASE_LABELS = new Map([
  ["validate_config", "Configuration"],
  ["connect", "Connexion"],
  ["inventory", "Inventaire"],
  ["generation_probe", "Génération"],
]);

function qualificationLabel(value: string) {
  if (value === "required") return "Qualification requise";
  if (value === "qualified" || value === "ready") return "Prêt";
  return "Qualification non renseignée";
}

function providerCaption(
  provider: string,
  locality: ProviderDataLocality | null,
  placement?: ProviderPlacementClass | null,
) {
  const name = providerLabel(provider);
  if (placement === "self_hosted_private") return name + " · Auto-hébergé privé";
  if (locality === "local_only") return name + " · Local uniquement";
  if (locality === "approved_remote") return name + " · Distant autorisé (cloud possible)";
  return name + " · Localité non renseignée";
}

const OUTCOME_LABELS = new Map([
  ["complete", "Génération terminée"],
  ["refusal", "Génération refusée"],
  ["truncated", "Génération tronquée"],
  ["invalid_contract", "Sortie incompatible avec le contrat"],
  ["connected", "Connexion observée"],
  ["inventory_observed", "Inventaire observé"],
  ["validated", "Configuration validée"],
  ["generation_observed", "Génération observée"],
  ["succeeded", "Réussie"],
  ["refused", "Refusée"],
  ["pending", "En attente"],
  ["unknown", "Inconnue"],
  ["failed", "Échouée"],
]);

function observationLabel(phase: string, status: string) {
  return (
    OUTCOME_LABELS.get(status) ?? (PHASE_LABELS.get(phase) ?? "Sonde") + " · Résultat enregistré"
  );
}

const MODELS_PER_PAGE = 25;

function InventoryModels({ models }: { models: InventoryModel[] }) {
  const [page, setPage] = useState(0);
  if (models.length === 0) {
    return <p className="provider-inventory">Aucun modèle dans cet inventaire.</p>;
  }

  const start = page * MODELS_PER_PAGE;
  const pageCount = Math.ceil(models.length / MODELS_PER_PAGE);
  return (
    <div className="provider-inventory">
      {pageCount > 1 ? (
        <div className="provider-inventory-pages">
          <Button
            className="control-button"
            isDisabled={page === 0}
            onPress={() => {
              setPage(page - 1);
            }}
          >
            Modèles précédents
          </Button>
          <Button
            className="control-button"
            isDisabled={page + 1 === pageCount}
            onPress={() => {
              setPage(page + 1);
            }}
          >
            Modèles suivants
          </Button>
          <span role="status">
            Page {page + 1} sur {pageCount}
          </span>
        </div>
      ) : null}
      <ul aria-label="Modèles observés">
        {models
          .slice(start, start + MODELS_PER_PAGE)
          .map(({ name, format, quantization }, index) => (
            <li key={start + index}>
              <span>{name.trim() === "" ? "Nom non renseigné" : name}</span>
              {format !== null || quantization !== null ? (
                <small className="provider-model-details">
                  {format === null ? null : <span>Format {format}</span>}
                  {quantization === null ? null : <span>Quantification {quantization}</span>}
                </small>
              ) : null}
            </li>
          ))}
      </ul>
    </div>
  );
}

type ProfileDetail = ReturnType<typeof profileDetail>;
type ProbePhase = "validate_config" | TransportProbePhase;
const OBSERVED_STATUS: Record<ProbePhase, string> = {
  validate_config: "validated",
  connect: "connected",
  inventory: "inventory_observed",
  generation_probe: "generation_observed",
};
type ProbeState =
  | { state: "submitting" | "refused" }
  | { state: "retryable"; command: GuiCommandInput }
  | { state: "observing"; probeId: string; resultRef: string | null };

function useProfileProbe(
  transport: TransportAdapter,
  phase: ProbePhase,
  read: Reading<ProfileDetail>,
  refresh: () => void,
) {
  const [probe, setProbe] = useState<ProbeState | null>(null);
  const submitting = useRef(false);
  const observed =
    probe?.state === "observing" &&
    read.state === "ready" &&
    read.data.observations.some(
      (item) =>
        item.id === probe.probeId &&
        item.phase === phase &&
        item.status === OBSERVED_STATUS[phase] &&
        (probe.resultRef === null || item.resultRef === probe.resultRef),
    );
  const needsRead = probe?.state === "observing" && !observed;
  const checking = probe?.state === "submitting" || (needsRead && read.state === "loading");

  function observe(probeId: string, resultRef: string | null) {
    setProbe({ state: "observing", probeId, resultRef });
    refresh();
  }

  async function run(create: (profile: ProfileDetail) => GuiCommandInput | null) {
    if (checking || submitting.current) return;
    if (needsRead) {
      refresh();
      return;
    }
    if (read.state !== "ready") return;
    const command = probe?.state === "retryable" ? probe.command : create(read.data);
    if (command === null) return;

    submitting.current = true;
    setProbe({ state: "submitting" });
    try {
      const receipt = await transport.submitCommand("TestProviderProfile", command);
      const matches =
        receipt.command_id === command.command_id && receipt.aggregate_id === command.aggregate_id;
      if (matches && (receipt.state === "blocked" || receipt.state === "rejected")) {
        setProbe({ state: "refused" });
      } else {
        observe(
          command.aggregate_id,
          matches && (phase !== "validate_config" || receipt.state === "completed")
            ? (receipt.result_ref ?? null)
            : null,
        );
      }
    } catch (error) {
      const retryClass =
        typeof error === "object" && error !== null && "retry_class" in error
          ? error.retry_class
          : null;
      if (retryClass === "after_backoff") {
        setProbe({ state: "retryable", command });
      } else if (retryClass === "never") {
        setProbe({ state: "refused" });
      } else {
        observe(command.aggregate_id, null);
      }
    } finally {
      submitting.current = false;
    }
  }
  return { state: probe?.state, needsRead, checking, observed, run };
}

function profileProbeCommand(
  scope: string | null,
  profile: ProfileDetail,
  options: {
    phase: ProbePhase;
    mandateRef: string;
    timeoutMs: number;
    locality: "local_only" | "approved_remote";
    maxCalls?: number;
    maxOutputTokens?: number;
    maxCostUsdMicros?: number;
  },
): GuiCommandInput {
  const isGeneration = options.phase === "generation_probe";
  return {
    project_id: scope,
    aggregate_id: newUuid(),
    command_id: newUuid(),
    expected_revision: 0,
    payload: {
      profile_id: profile.id,
      profile_version: profile.version,
      phase: options.phase,
      capability_set: [],
      limits: {
        timeout_ms: options.timeoutMs,
        max_calls: isGeneration ? Math.min(Math.max(options.maxCalls ?? 1, 1), 3) : 0,
        max_output_tokens: isGeneration
          ? Math.min(Math.max(options.maxOutputTokens ?? 64, 1), 512)
          : 0,
        max_cost_usd_micros: isGeneration
          ? Math.min(Math.max(options.maxCostUsdMicros ?? 0, 0), 100_000)
          : 0,
      },
      locality: options.locality,
      mandate_ref: options.mandateRef,
    },
  };
}

const TRANSPORT_PROBE_LABELS: Record<
  TransportProbePhase,
  {
    mandate: string;
    start: string;
    resume: string;
    readResult: string;
    pending: string;
    unconfirmed: string;
    refused: string;
    missing: string;
    observed: string;
  }
> = {
  connect: {
    mandate: "de connexion",
    start: "Tester la connexion",
    resume: "Reprendre le test de connexion",
    readResult: "Relire le résultat du test de connexion",
    pending: "Test de connexion en cours…",
    unconfirmed: "Demande de connexion non confirmée.",
    refused: "Connexion refusée.",
    missing: "Résultat de ce test de connexion indisponible.",
    observed: "Connexion enregistrée.",
  },
  inventory: {
    mandate: "d’inventaire",
    start: "Lancer l’inventaire",
    resume: "Reprendre l’inventaire",
    readResult: "Relire le résultat de l’inventaire",
    pending: "Demande d’inventaire en cours…",
    unconfirmed: "Demande d’inventaire non confirmée.",
    refused: "Inventaire refusé.",
    missing: "Résultat de cet inventaire indisponible.",
    observed: "Inventaire enregistré.",
  },
  generation_probe: {
    mandate: "de génération",
    start: "Lancer la sonde de génération",
    resume: "Reprendre la sonde de génération",
    readResult: "Relire le résultat de la sonde de génération",
    pending: "Sonde de génération en cours…",
    unconfirmed: "Demande de sonde de génération non confirmée.",
    refused: "Sonde de génération refusée.",
    missing: "Résultat de cette sonde de génération indisponible.",
    observed: "Génération observée et enregistrée.",
  },
};

function TransportProbeControls({
  phase,
  scope,
  transport,
  read,
  refresh,
}: {
  phase: TransportProbePhase;
  scope: string | null;
  transport: TransportAdapter;
  read: Reading<ProfileDetail>;
  refresh: () => void;
}) {
  const [attempt, setAttempt] = useState(0);
  const [reference, setReference] = useState("");
  const labels = TRANSPORT_PROBE_LABELS[phase];
  const opened = attempt > 0;
  const request = useMemo<GuiQueryInput>(() => ({ project_id: scope, payload: {} }), [scope]);
  const decodeMandates = useCallback(
    (value: unknown) => transportProbeMandates(value, phase),
    [phase],
  );
  const mandates = useIpcRead(
    transport,
    "ReadPolicySummary",
    opened ? request : null,
    decodeMandates,
    attempt,
  );
  const probe = useProfileProbe(transport, phase, read, refresh);
  const profile = read.state === "ready" ? read.data : null;
  const available =
    mandates.state === "ready" && profile !== null
      ? mandates.data.filter(
          (mandate) =>
            mandate.scopeKind === (scope === null ? "global" : "project") &&
            mandate.scopeId === (scope ?? "global") &&
            mandate.profileId === profile.id &&
            mandate.profileVersion === profile.version &&
            mandate.configurationDigest === profile.configurationDigest,
        )
      : [];
  const selected = available.find((mandate) => mandate.reference === reference);
  const canRetry = probe.state === "retryable";

  return (
    <div className="provider-validation">
      <Button
        className="control-button"
        isDisabled={
          profile?.configurationDigest == null || probe.checking || probe.needsRead || canRetry
        }
        isPending={opened && mandates.state === "loading"}
        onPress={() => {
          setReference("");
          setAttempt((value) => value + 1);
        }}
      >
        {opened ? "Actualiser les mandats" : "Choisir un mandat"} {labels.mandate}
      </Button>
      {opened && mandates.state === "loading" ? <p role="status">Lecture des mandats…</p> : null}
      {opened && mandates.state === "error" ? (
        <p role="alert">Impossible de lire les mandats {labels.mandate}.</p>
      ) : null}
      {mandates.state === "ready" && profile && available.length === 0 ? (
        <p className="space-muted">
          Aucun mandat {labels.mandate} disponible pour cette version. Accordez un mandat pour cette
          version dans « Sécurité &amp; Garde » avant de lancer le test.
        </p>
      ) : null}
      {opened && mandates.state === "ready" ? (
        <SmartField
          className="provider-mandate-choice"
          label={`Mandat ${labels.mandate}`}
          value={selected?.reference ?? ""}
          options={available.map((mandate) => ({
            value: mandate.reference,
            label: mandate.principal,
            description:
              mandate.locality === "local_only"
                ? "Connexion locale"
                : "Connexion distante autorisée",
            keywords: [mandate.reference],
          }))}
          disabled={available.length === 0 || probe.checking || probe.needsRead || canRetry}
          onValueChange={setReference}
        />
      ) : null}
      {opened ? (
        <Button
          className="control-button"
          isDisabled={!probe.needsRead && !canRetry && selected === undefined && !probe.checking}
          isPending={probe.checking}
          onPress={() => {
            void probe.run((detail) =>
              selected === undefined
                ? null
                : profileProbeCommand(scope, detail, {
                    phase,
                    mandateRef: selected.reference,
                    timeoutMs: Math.min(selected.timeoutMs, 60_000),
                    locality: selected.locality,
                    maxCalls: selected.maxCalls,
                    maxOutputTokens: selected.maxOutputTokens,
                    maxCostUsdMicros: selected.maxCostUsdMicros,
                  }),
            );
          }}
        >
          {probe.needsRead ? labels.readResult : canRetry ? labels.resume : labels.start}
        </Button>
      ) : null}
      {probe.state === "submitting" ? <p role="status">{labels.pending}</p> : null}
      {canRetry ? <p role="alert">{labels.unconfirmed}</p> : null}
      {probe.state === "refused" ? <p role="alert">{labels.refused}</p> : null}
      {probe.needsRead && !probe.checking ? <p role="alert">{labels.missing}</p> : null}
      {probe.observed ? <p role="status">{labels.observed}</p> : null}
    </div>
  );
}

function SelectedProfile({
  profile,
  scope,
  transport,
}: {
  profile: ProviderProfileRow;
  scope: string | null;
  transport: TransportAdapter;
}) {
  const [attempt, setAttempt] = useState(0);
  const request = useMemo<GuiQueryInput>(
    () => ({
      project_id: scope,
      payload: { profile_id: profile.id, profile_version: profile.version },
    }),
    [profile.id, profile.version, scope],
  );
  const detail = useIpcRead(transport, "GetProviderProfile", request, profileDetail, attempt);
  const read: Reading<ProfileDetail> =
    detail.state === "ready" &&
    (detail.data.id !== profile.id ||
      detail.data.version !== profile.version ||
      detail.data.reference !== profile.reference)
      ? { state: "error" }
      : detail;
  const refresh = () => {
    setAttempt((value) => value + 1);
  };
  const verification = useProfileProbe(transport, "validate_config", read, refresh);
  const { needsRead, checking, observed } = verification;

  const actionLabel = needsRead
    ? "Relire le résultat"
    : verification.state === "retryable"
      ? "Reprendre la vérification"
      : "Vérifier la configuration";

  return (
    <section className="provider-detail" aria-labelledby="provider-detail-title">
      <h3 id="provider-detail-title">{profile.model}</h3>
      {read.state === "loading" ? <p role="status">Lecture du détail…</p> : null}
      {read.state === "error" && !needsRead ? (
        <p role="alert">Impossible de lire cette version.</p>
      ) : null}
      {read.state === "ready" ? (
        <div className="provider-readiness">
          <span>
            {providerCaption(
              profile.provider,
              read.data.dataLocality,
              read.data.placementClass ?? profile.placementClass,
            )}
          </span>
          <span className="provider-badges">
            <PlacementBadge
              placementClass={read.data.placementClass ?? profile.placementClass}
              dataLocality={read.data.dataLocality}
            />
            <TlsSecurityBadge tls={read.data.tls ?? profile.tls} />
            <span
              className="provider-qualification"
              data-qualified={
                read.data.qualification === "qualified" || read.data.qualification === "ready"
              }
            >
              {qualificationLabel(read.data.qualification)}
            </span>
          </span>
        </div>
      ) : null}
      <div className="provider-validation">
        <Button
          className="control-button"
          isDisabled={!needsRead && read.state !== "ready"}
          isPending={checking}
          onPress={() => {
            void verification.run((detail) =>
              profileProbeCommand(scope, detail, {
                phase: "validate_config",
                mandateRef: detail.configurationReceiptId,
                timeoutMs: 1000,
                locality: "local_only",
              }),
            );
          }}
        >
          {actionLabel}
        </Button>
        {verification.state === "submitting" ? <p role="status">Vérification en cours…</p> : null}
        {verification.state === "retryable" ? (
          <p role="alert">Vérification non confirmée.</p>
        ) : null}
        {verification.state === "refused" ? <p role="alert">Vérification refusée.</p> : null}
        {needsRead && !checking ? (
          <p role="alert">Résultat de cette vérification indisponible.</p>
        ) : null}
        {observed ? <p role="status">Vérification enregistrée.</p> : null}
      </div>
      <TransportProbeControls
        phase="connect"
        scope={scope}
        transport={transport}
        read={read}
        refresh={refresh}
      />
      <TransportProbeControls
        phase="inventory"
        scope={scope}
        transport={transport}
        read={read}
        refresh={refresh}
      />
      <TransportProbeControls
        phase="generation_probe"
        scope={scope}
        transport={transport}
        read={read}
        refresh={refresh}
      />
      {read.state === "ready" ? <ProfileObservations profile={read.data} /> : null}
    </section>
  );
}

function ProfileObservations({ profile }: { profile: ProfileDetail }) {
  const currentInventory = currentProviderInventory(profile);
  const observations = [...profile.observations].sort((a, b) =>
    b.observedAt.localeCompare(a.observedAt),
  );
  return (
    <>
      <section aria-label="Dernière sonde">
        <h4>Dernière sonde</h4>
        <ProviderProbeOutcome outcome={profile.latestProbeOutcome} />
        {currentInventory === null ? null : (
          <InventoryModels key={profile.latestProbeOutcome?.probeId} models={currentInventory} />
        )}
      </section>
      <h4>Observations enregistrées</h4>
      {observations.length === 0 ? (
        <p>Aucune observation enregistrée pour cette version.</p>
      ) : (
        <ul className="provider-observations">
          {observations.map(
            ({ id, phase, status, observedAt, models, generationOutcome }, index) => (
              <li key={id}>
                <span>{observationLabel(phase, generationOutcome ?? status)}</span>
                <HumanTime value={observedAt} />
                {index === 0 && !profile.latestProbeOutcome ? (
                  <small>Dernière observation</small>
                ) : null}
                {models === null || models === currentInventory ? null : (
                  <InventoryModels models={models} />
                )}
              </li>
            ),
          )}
        </ul>
      )}
      <TechnicalDetails
        title="Détails du profil"
        entries={[
          { label: "Version configurée", value: profile.version, mono: false },
          { label: "Référence de version", value: profile.reference, copyable: true },
          { label: "Classe de placement", value: profile.placementClass },
          { label: "Sécurité TLS / mTLS", value: tlsBadgeLabel(profile.tls), mono: false },
          { label: "Exécutions simultanées", value: profile.maxInflight },
          {
            label: "Capacités déclarées",
            value:
              profile.declaredCapabilities.length > 0
                ? profile.declaredCapabilities.join(", ")
                : null,
            mono: false,
          },
          {
            label: "En-têtes non-secrets",
            value:
              Object.keys(profile.extraHeaders).length > 0
                ? Object.keys(profile.extraHeaders).join(", ")
                : null,
          },
          {
            label: "Empreinte de configuration",
            value: profile.configurationDigest,
            copyable: true,
          },
        ]}
      />
    </>
  );
}

const USER_SCOPE = "personal";
type ProfileKind = "local" | "cloud";

function ProfileRow({
  profile,
  scope,
  transport,
  selected,
  onSelect,
  isDefault,
  canSetDefault,
  onSetDefault,
  onDuplicate,
  onDelete,
  mutating,
  eagerDetail = true,
  onObservedQualification,
}: {
  profile: ProviderProfileRow;
  scope: string | null;
  transport: TransportAdapter;
  selected: boolean;
  onSelect: () => void;
  isDefault: boolean;
  canSetDefault: boolean;
  onSetDefault: () => void;
  onDuplicate: () => void;
  onDelete: () => void;
  mutating: boolean;
  eagerDetail?: boolean;
  onObservedQualification?: (reference: string, qualified: boolean) => void;
}) {
  const [attempt, setAttempt] = useState(0);
  const [loadingMandate, setLoadingMandate] = useState(false);
  const [inspectOpen, setInspectOpen] = useState(false);
  const [detailRequested, setDetailRequested] = useState(false);
  const [notice, setNotice] = useState<string | null>(null);
  const pending = useRef(false);
  // AUD-P5-UNLEASH-023 : évite la tempête N+1 de GetProviderProfile sur les listes fournies (> 3 profils).
  // Le détail n'est chargé que pour le profil sélectionné, inspecté ou explicitement sondé.
  const shouldFetchDetail = eagerDetail || selected || inspectOpen || detailRequested;
  const request = useMemo(
    () =>
      shouldFetchDetail
        ? {
            project_id: scope,
            payload: { profile_id: profile.id, profile_version: profile.version },
          }
        : null,
    [shouldFetchDetail, scope, profile.id, profile.version],
  );
  const detail = useIpcRead(transport, "GetProviderProfile", request, profileDetail, attempt);
  const read: Reading<ProfileDetail> =
    detail.state === "ready" &&
    (detail.data.id !== profile.id ||
      detail.data.version !== profile.version ||
      detail.data.reference !== profile.reference)
      ? { state: "error" }
      : detail;
  const phase = profile.provider === "ollama" ? "inventory" : "connect";
  const probe = useProfileProbe(transport, phase, read, () => {
    setAttempt((value) => value + 1);
  });
  async function test() {
    if (pending.current || read.state !== "ready") return;
    if (probe.needsRead || probe.state === "retryable") {
      await probe.run(() => null);
      return;
    }
    pending.current = true;
    setLoadingMandate(true);
    setNotice(null);
    try {
      const response = await transport.executeQuery("ReadPolicySummary", {
        project_id: scope,
        payload: {},
      });
      const available = transportProbeMandates(response.result, phase).filter(
        (mandate) =>
          mandate.scopeKind === (scope === null ? "global" : "project") &&
          mandate.scopeId === (scope ?? "global") &&
          mandate.profileId === profile.id &&
          mandate.profileVersion === profile.version &&
          mandate.configurationDigest === read.data.configurationDigest,
      );
      const mandate = available.length === 1 ? available[0] : undefined;
      if (!mandate) {
        setNotice(
          available.length === 0
            ? "Accordez une autorisation de test dans Sécurité & Garde pour cette version."
            : "Plusieurs autorisations sont disponibles. Choisissez-en une dans Détails.",
        );
        onSelect();
        return;
      }
      await probe.run((current) =>
        profileProbeCommand(scope, current, {
          phase,
          mandateRef: mandate.reference,
          timeoutMs: Math.min(mandate.timeoutMs, 60_000),
          locality: mandate.locality,
        }),
      );
    } catch {
      setNotice("Impossible de lire l’autorisation de test. Réessayez.");
    } finally {
      pending.current = false;
      setLoadingMandate(false);
    }
  }
  const effectivePlacement =
    (read.state === "ready" ? read.data.placementClass : null) ?? profile.placementClass;
  const effectiveLocality =
    (read.state === "ready" ? read.data.dataLocality : null) ?? profile.dataLocality;
  const effectiveTls = (read.state === "ready" ? read.data.tls : null) ?? profile.tls;
  const hasGenerationObserved =
    read.state === "ready" &&
    (read.data.observations.some(
      (obs) =>
        obs.status === "generation_observed" &&
        obs.generationOutcome !== "refusal" &&
        obs.generationOutcome !== "invalid_contract",
    ) ||
      (read.data.latestProbeOutcome?.phase === "generation_probe" &&
        read.data.latestProbeOutcome.state === "ended" &&
        read.data.latestProbeOutcome.outcome === "succeeded"));
  useEffect(() => {
    onObservedQualification?.(profile.reference, hasGenerationObserved);
  }, [onObservedQualification, profile.reference, hasGenerationObserved]);
  const isQualified =
    profile.qualification === "qualified" ||
    profile.qualification === "ready" ||
    hasGenerationObserved;
  const effectiveQualification =
    isQualified && profile.qualification === "required" ? "qualified" : profile.qualification;
  const displayName = profileDisplayName(profile);
  return (
    <li className="provider-profile-item">
      <Button className="provider-row" aria-pressed={selected} onPress={onSelect}>
        <span className="provider-row-name">
          <strong>{displayName}</strong>
          <span>
            {displayName !== profile.model ? `${profile.model} · ` : ""}
            {providerCaption(profile.provider, effectiveLocality, effectivePlacement)}
          </span>
        </span>
        <span className="provider-badges">
          <PlacementBadge placementClass={effectivePlacement} dataLocality={effectiveLocality} />
          <TlsSecurityBadge tls={effectiveTls} />
          <span className="provider-qualification" data-qualified={isQualified}>
            {qualificationLabel(effectiveQualification)}
          </span>
        </span>
      </Button>
      {isDefault ? <span className="badge">Par défaut pour cette portée</span> : null}
      {read.state === "ready" ? (
        <ProviderProbeOutcome outcome={read.data.latestProbeOutcome} />
      ) : !shouldFetchDetail ? (
        <p className="space-muted">Sélectionnez le profil pour consulter sa dernière sonde.</p>
      ) : (
        <p className="space-muted">
          {read.state === "loading"
            ? "Lecture de la dernière sonde…"
            : "Dernière sonde indisponible."}
        </p>
      )}
      <div className="provider-row-actions">
        <Button
          className="control-button"
          aria-label={`${probe.needsRead ? "Relire le résultat du test de" : probe.state === "retryable" ? "Reprendre le test de" : "Tester"} ${displayName}`}
          isDisabled={
            (shouldFetchDetail && read.state !== "ready") || probe.checking || loadingMandate
          }
          onPress={() => {
            if (!shouldFetchDetail) {
              setDetailRequested(true);
              onSelect();
              return;
            }
            void test();
          }}
        >
          {loadingMandate || probe.checking
            ? "Test en cours…"
            : probe.needsRead
              ? "Relire le résultat"
              : probe.state === "retryable"
                ? "Reprendre le test"
                : "Tester"}
        </Button>
        {!isDefault ? (
          <Button
            className="control-button"
            aria-label={`Définir ${displayName} par défaut`}
            isDisabled={!canSetDefault}
            onPress={onSetDefault}
          >
            Définir par défaut
          </Button>
        ) : null}
        <ActionOverflowMenu
          label={`Actions pour ${displayName}`}
          testId={`provider-profile-actions-${profile.id}`}
          items={[
            {
              id: "details",
              label: "Détails",
              icon: <Info size={14} strokeWidth={1.85} />,
              onAction: onSelect,
            },
            {
              id: "structured-detail",
              label: "Fiche complète",
              icon: <FileText size={14} strokeWidth={1.85} />,
              testId: `structured-detail-open-provider-${profile.id}`,
              onAction: () => {
                setInspectOpen(true);
              },
            },
            {
              id: "duplicate",
              label: "Dupliquer",
              icon: <CopyPlus size={14} strokeWidth={1.85} />,
              testId: `provider-profile-duplicate-${profile.id}`,
              disabled: mutating,
              onAction: onDuplicate,
            },
            {
              id: "delete",
              label: "Retirer",
              icon: <Trash2 size={14} strokeWidth={1.85} />,
              testId: `provider-profile-delete-${profile.id}`,
              disabled: mutating,
              destructive: true,
              separatorBefore: true,
              onAction: onDelete,
            },
          ]}
        />
      </div>
      {notice ? <p role="status">{notice}</p> : null}
      {probe.state === "refused" ? (
        <p role="alert">Test refusé. Consultez le résultat de la sonde.</p>
      ) : null}
      {probe.observed ? <p role="status">Test observé et enregistré.</p> : null}
      {probe.needsRead && !probe.checking ? (
        <p role="status">Résultat du test en attente de confirmation.</p>
      ) : null}
      <StructuredDetailModal
        isOpen={inspectOpen}
        onClose={() => {
          setInspectOpen(false);
        }}
        title={displayName}
        subtitle={`${providerCaption(profile.provider, effectiveLocality, effectivePlacement)} · Modèle ${profile.model}`}
        badges={[
          {
            label: qualificationLabel(effectiveQualification),
            tone: isQualified ? "success" : "attention",
          },
          ...(tlsBadgeLabel(effectiveTls) ? [{ label: tlsBadgeLabel(effectiveTls) ?? "" }] : []),
        ]}
        fields={[
          { label: "Modèle", value: profile.model },
          { label: "Fournisseur", value: providerLabel(profile.provider) },
          { label: "Version", value: profile.version },
          { label: "Exécutions simultanées", value: profile.maxInflight ?? 1 },
          {
            label: "Liaison serveur",
            value:
              read.state === "ready"
                ? (read.data.endpoint ?? "Protégée (gérée côté daemon)")
                : "Chargement…",
            mono: read.state === "ready" && read.data.endpoint !== null,
          },
          ...(read.state === "ready" && read.data.configurationDigest
            ? [
                {
                  label: "Empreinte config",
                  value: read.data.configurationDigest,
                  mono: true,
                },
              ]
            : []),
        ]}
        timeline={
          read.state === "ready"
            ? read.data.observations.slice(0, 6).map((obs) => ({
                id: obs.id,
                title: observationLabel(obs.phase, obs.generationOutcome ?? obs.status),
                detail: obs.models
                  ? `${String(obs.models.length)} modèle(s) détecté(s)`
                  : (PHASE_LABELS.get(obs.phase) ?? obs.phase),
                timestamp: obs.observedAt,
                tone:
                  obs.status === "inventory_observed" ||
                  obs.status === "connected" ||
                  obs.status === "validated" ||
                  obs.status === "generation_observed"
                    ? "success"
                    : "default",
              }))
            : undefined
        }
        rawData={read.state === "ready" ? read.data : profile}
      />
    </li>
  );
}

export function ProviderProfilesPanel({
  transport,
  openWizardRequest,
}: {
  transport: TransportAdapter;
  openWizardRequest?: number;
}) {
  const target = useContext(NavigationTargetContext);
  const [scopeOverride, setScopeOverride] = useState<{
    project: boolean;
    nonce: number | null;
  } | null>(null);
  const projectScope =
    scopeOverride?.nonce === (target?.nonce ?? null)
      ? scopeOverride.project
      : target?.kind === "model" && target.projectId !== null;
  function setProjectScope(project: boolean) {
    setScopeOverride({ project, nonce: target?.nonce ?? null });
  }
  const [projectAttempt, setProjectAttempt] = useState(0);
  const projects = useProjectDirectory(transport, null, projectAttempt);
  const scope = projectScope ? projects.selectedProjectId : null;

  return (
    <section className="provider-settings" aria-labelledby="provider-settings-title">
      <div className="provider-settings-header">
        <h2 id="provider-settings-title">Profils de modèles</h2>
        <SmartField
          className="provider-scope"
          label="Portée"
          description={
            scope === null
              ? "Profils rattachés à votre compte."
              : `Projet ${projects.selectedProject?.name ?? scope}`
          }
          value={scope ?? USER_SCOPE}
          options={[
            { value: USER_SCOPE, label: "Utilisateur" },
            ...projects.projects.map(({ id, name, description }) => ({
              value: id,
              label: name,
              description: description || undefined,
              keywords: [id],
            })),
            ...(scope !== null && projects.selectedProject === null
              ? [{ value: scope, label: "Projet sélectionné" }]
              : []),
          ]}
          loading={projects.projectsRead.state === "loading"}
          onValueChange={(value) => {
            if (value === USER_SCOPE) {
              setProjectScope(false);
            } else {
              projects.setSelectedProjectId(value);
              setProjectScope(true);
            }
          }}
        />
      </div>
      {projects.projectsRead.state === "error" ? (
        <p role="alert">Impossible de lire les projets.</p>
      ) : null}
      <ScopedProfiles
        key={scope ?? USER_SCOPE}
        transport={transport}
        scope={scope}
        {...(openWizardRequest !== undefined ? { openWizardRequest } : {})}
        refreshProjects={() => {
          setProjectAttempt((value) => value + 1);
        }}
      />
    </section>
  );
}

const DEFAULT_DAEMON_REQUEST = { project_id: null, payload: {} };

function defaultProfileSettings(value: unknown) {
  const record = asRecord(value);
  const revision = readOptionalNumber(record, "revision");
  if (revision === null || !Object.hasOwn(record, "chat_default_profile"))
    throw new Error("Préférence modèle indisponible");
  const profile =
    record.chat_default_profile === null ? null : asRecord(record.chat_default_profile);
  return {
    revision,
    profileId: profile ? readOptionalString(profile, "profile_id") : null,
    profileVersion: profile ? readOptionalNumber(profile, "profile_version") : null,
  };
}

function ScopedProfiles({
  transport,
  scope,
  openWizardRequest,
  refreshProjects,
}: {
  transport: TransportAdapter;
  scope: string | null;
  openWizardRequest?: number;
  refreshProjects: () => void;
}) {
  const target = useContext(NavigationTargetContext);
  const runtime = useRuntimeContext();
  const readOnlySession = runtime.remoteSession?.read_only === true;
  const managedModelsOnly = !runtime.allowLocalApiKeys || readOnlySession;
  const [targetNonce, setTargetNonce] = useState<number | null>(null);
  const [cursor, setCursor] = useState<string | null>(null);
  const [selected, setSelected] = useState<ProviderProfileRow | null>(null);
  const [attempt, setAttempt] = useState(0);
  const [creating, setCreating] = useState<ProfileKind | null>(null);
  const [wizardOpen, setWizardOpen] = useState(false);
  const [mutatingRow, setMutatingRow] = useState(false);
  const [rowActionMessage, setRowActionMessage] = useState<string | null>(null);
  const [optimisticRevokedIds, setOptimisticRevokedIds] = useState<Set<string>>(() => new Set());
  const [observedQualifiedRefs, setObservedQualifiedRefs] = useState<Set<string>>(() => new Set());
  const handleObservedQualification = useCallback((reference: string, qualified: boolean) => {
    setObservedQualifiedRefs((current) => {
      const has = current.has(reference);
      if (has === qualified) return current;
      const next = new Set(current);
      if (qualified) next.add(reference);
      else next.delete(reference);
      return next;
    });
  }, []);
  const handledWizardReqRef = useRef<number | undefined>(undefined);

  useEffect(() => {
    if (
      !managedModelsOnly &&
      openWizardRequest !== undefined &&
      openWizardRequest > 0 &&
      openWizardRequest !== handledWizardReqRef.current
    ) {
      handledWizardReqRef.current = openWizardRequest;
      setWizardOpen(true);
    }
  }, [managedModelsOnly, openWizardRequest]);
  const listRequest = useMemo(
    () => ({ project_id: scope, payload: { limit: 50, after_profile_id: cursor } }),
    [scope, cursor],
  );
  const profiles = useIpcRead(transport, "ListProviderProfiles", listRequest, profilePage, attempt);
  const knownProfiles =
    profiles.state === "ready" ? profiles.data.profiles : profiles.previousData?.profiles;
  const defaultRequest = useMemo(
    () => ({
      project_id: scope,
      payload: { scope_kind: scope === null ? "user" : "project", scope_id: scope ?? "default" },
    }),
    [scope],
  );
  const defaultRead = useIpcRead(
    transport,
    "ReadSettings",
    knownProfiles?.length ? defaultRequest : null,
    defaultProfileSettings,
    attempt,
  );
  const generation = useIpcRead(
    transport,
    "GetDaemonStatus",
    scope === null && defaultRead.state === "ready" ? DEFAULT_DAEMON_REQUEST : null,
    decodeDaemonMeta,
    attempt,
  );
  const defaultCommand = useSpaceCommand(transport, () => {
    setAttempt((value) => value + 1);
  });
  const settings = defaultRead.state === "ready" ? defaultRead.data : null;
  const aggregate =
    scope ?? (generation.state === "ready" ? generation.data.authorityGeneration : null);
  const canSetDefault = Boolean(
    !readOnlySession &&
    settings &&
    aggregate &&
    !isOrchestrationCommandLocked(defaultCommand.state),
  );
  function setDefault(profile: ProviderProfileRow) {
    if (!settings || !aggregate || !canSetDefault) return;
    void defaultCommand.submit("SetSettings", {
      projectId: scope,
      aggregateId: aggregate,
      expectedRevision: settings.revision,
      payload: {
        scope_kind: scope === null ? "user" : "project",
        scope_id: scope ?? "default",
        patch: {
          chat_default_profile: {
            operation: "set",
            profile_id: profile.id,
            profile_version: profile.version,
          },
        },
      },
    });
  }
  const selectedProfile =
    target?.kind === "model" && target.projectId === scope && target.nonce !== targetNonce
      ? (knownProfiles?.find((profile) => profile.id === target.id) ?? selected)
      : selected;
  function selectProfile(profile: ProviderProfileRow) {
    setSelected(profile);
    setTargetNonce(target?.nonce ?? null);
  }

  function moveToPage(after: string | null) {
    setCursor(after);
    setSelected(null);
  }

  function reload() {
    moveToPage(null);
    refreshProjects();
    setAttempt((value) => value + 1);
  }

  const allProfiles = useMemo(
    () => (profiles.state === "ready" ? profiles.data.profiles : (knownProfiles ?? [])),
    [profiles, knownProfiles],
  );
  const activeProfiles = useMemo(
    () =>
      allProfiles.filter(
        (profile) => profile.subjectStatus !== "revoked" && !optimisticRevokedIds.has(profile.id),
      ),
    [allProfiles, optimisticRevokedIds],
  );
  const revokedProfiles = useMemo(
    () =>
      allProfiles.filter(
        (profile) => profile.subjectStatus === "revoked" || optimisticRevokedIds.has(profile.id),
      ),
    [allProfiles, optimisticRevokedIds],
  );

  async function duplicateProfile(profile: ProviderProfileRow) {
    if (mutatingRow || readOnlySession) return;
    setMutatingRow(true);
    setRowActionMessage(null);
    try {
      const detailRes = await transport.executeQuery("GetProviderProfile", {
        project_id: scope,
        payload: { profile_id: profile.id, profile_version: profile.version },
      });
      const detail = profileDetail(detailRes.result);
      const effectivePlacement =
        detail.placementClass ??
        profile.placementClass ??
        ((detail.dataLocality ?? profile.dataLocality) === "local_only"
          ? "local_loopback"
          : "self_hosted_private");
      if (runtime.localOnlyEnforced && effectivePlacement === "external_cloud") {
        setRowActionMessage(
          "Mode Airgap actif : impossible de dupliquer un fournisseur Cloud externe.",
        );
        return;
      }
      const rawDetail = asRecord(detailRes.result);
      const rawAuth = asOptionalRecord(rawDetail.auth);
      const rawTls = asOptionalRecord(rawDetail.tls);
      const rawPricing = asOptionalRecord(rawDetail.pricing);
      const requiresSecretAuth =
        effectivePlacement === "external_cloud" || (rawAuth !== null && rawAuth.kind !== "none");
      if (requiresSecretAuth) {
        // AUD-P5-UNLEASH-010 : ne jamais dépouiller silencieusement `auth` (secret_ref) ni `pricing`
        // d'un profil Cloud/authentifié : guider l'opérateur vers l'assistant pour lier sa clé dédiée.
        setRowActionMessage(
          "Les profils authentifiés par clé API exigent leur propre secret : ouvrez « Ajouter un fournisseur IA » pour créer un doublon sécurisé.",
        );
        return;
      }
      const preset = findPresetByIdOrKind(profile.provider);
      const fallbackEndpoint =
        effectivePlacement === "local_loopback"
          ? "http://127.0.0.1:11434"
          : runtime.localOnlyEnforced
            ? null
            : (preset?.defaultEndpoint ?? null);
      const endpoint = detail.endpoint ?? fallbackEndpoint;
      if (!endpoint) {
        setRowActionMessage("Adresse du fournisseur manquante : duplication annulée.");
        return;
      }
      const baseName = profileDisplayName(profile);
      const copyLabel = sanitizeProfileLabelHeader(`${baseName} (copie)`);
      const nextHeaders: Record<string, string> = { ...detail.extraHeaders };
      if (copyLabel.length > 0) {
        nextHeaders[PROFILE_LABEL_HEADER] = copyLabel;
      }
      const isLocal =
        effectivePlacement === "local_loopback" ||
        (detail.dataLocality ?? profile.dataLocality) === "local_only";
      const payload: Record<string, unknown> = {
        provider_kind: profile.provider,
        dialect: {
          kind:
            preset?.dialect ??
            (profile.provider === "ollama" ? "ollama_chat" : "openai_chat_completions"),
          version: 1,
        },
        endpoint,
        model: profile.model,
        locality: isLocal ? "local_only" : "approved_remote",
        placement_class: effectivePlacement,
        server_management: "user_managed",
        auth: { kind: "none" },
        limits: {
          ...DEFAULT_PROVIDER_LIMITS,
          max_inflight: detail.maxInflight ?? profile.maxInflight ?? 2,
        },
        declared_capabilities: [...detail.declaredCapabilities],
        pricing: rawPricing ?? { kind: "none_local" },
      };
      // AUD-P5-UNLEASH-010 : préserver intégralement la configuration TLS / mTLS (CA privée, cert/clé client).
      if (rawTls && Object.keys(rawTls).length > 0) {
        payload.tls = rawTls;
      } else if (detail.tls && Object.keys(detail.tls).length > 0) {
        payload.tls = detail.tls;
      }
      if (Object.keys(nextHeaders).length > 0) {
        payload.extra_headers = nextHeaders;
      }
      const receipt = await transport.submitCommand("SetProviderProfile", {
        project_id: scope,
        aggregate_id: newUuid(),
        command_id: newUuid(),
        expected_revision: 0,
        payload,
      });
      if (receipt.state === "blocked" || receipt.state === "rejected") {
        setRowActionMessage("Impossible de dupliquer automatiquement ce profil.");
        return;
      }
      setRowActionMessage(`Profil « ${copyLabel || profile.model} » dupliqué.`);
      reload();
    } catch {
      setRowActionMessage("Échec de la duplication du profil.");
    } finally {
      setMutatingRow(false);
    }
  }

  async function deleteProfile(profile: ProviderProfileRow) {
    if (mutatingRow) return;
    setMutatingRow(true);
    setRowActionMessage(null);
    try {
      const receipt = await transport.submitCommand("RevokeSubject", {
        project_id: scope,
        aggregate_id: profile.id,
        command_id: newUuid(),
        expected_revision: 0,
        payload: {
          subject_kind: "provider_profile",
          subject_id: profile.id,
          scope_kind: scope ? "project" : "global",
          scope_id: scope ?? "global",
          reason: "Profil retiré par l’opérateur",
        },
      });
      if (receipt.state === "blocked" || receipt.state === "rejected") {
        setRowActionMessage("Le retrait du profil a été refusé par la politique active.");
        return;
      }
      setOptimisticRevokedIds((prev) => new Set(prev).add(profile.id));
      if (selected?.id === profile.id) {
        setSelected(null);
      }
      setRowActionMessage(`Profil « ${profileDisplayName(profile)} » retiré.`);
      reload();
    } catch {
      setRowActionMessage("Impossible de retirer ce profil pour le moment.");
    } finally {
      setMutatingRow(false);
    }
  }

  return (
    <>
      {managedModelsOnly ? (
        <div
          className="ui-wizard-info-box space-mb-2"
          role="note"
          data-testid="managed-models-aifm-notice"
        >
          <Cpu size={16} strokeWidth={1.85} aria-hidden="true" />
          <span>
            <strong>Modèles gérés par votre organisation via AIFM</strong> — les clés API locales
            sont désactivées dans ce workspace persistant confiné ; sélectionnez directement un
            profil souverain provisionné via le relais IA AIFM.
          </span>
        </div>
      ) : null}
      <div className="provider-settings-actions">
        {!managedModelsOnly ? (
          <>
            <Button
              className="control-button control-button-primary"
              data-testid="provider-wizard-open"
              onPress={() => {
                setWizardOpen(true);
              }}
            >
              <PlusCircle size={15} strokeWidth={1.85} aria-hidden="true" />
              <span>Ajouter un fournisseur IA</span>
            </Button>
            {creating !== null ? (
              <Button
                className="control-button"
                onPress={() => {
                  setCreating(null);
                }}
              >
                {creating === "cloud" ? "Fermer l’ajout cloud" : "Fermer l’ajout"}
              </Button>
            ) : null}
            <ActionOverflowMenu
              label="Plus d’actions profils"
              triggerLabel="Plus"
              testId="provider-settings-overflow"
              items={((): ActionOverflowMenuItem[] => {
                const items: ActionOverflowMenuItem[] = [
                  {
                    id: "manual-local",
                    label:
                      creating === "local" ? "Fermer l’ajout local" : "Ajouter un profil local",
                    icon: <HardDrive size={14} strokeWidth={1.85} />,
                    onAction: () => {
                      setCreating(creating === "local" ? null : "local");
                    },
                  },
                ];
                if (!runtime.localOnlyEnforced) {
                  items.push({
                    id: "manual-cloud",
                    label:
                      creating === "cloud" ? "Fermer l’ajout cloud" : "Ajouter un profil cloud",
                    icon: <Cloud size={14} strokeWidth={1.85} />,
                    onAction: () => {
                      setCreating(creating === "cloud" ? null : "cloud");
                    },
                  });
                }
                items.push({
                  id: "refresh-profiles",
                  label: "Actualiser les profils",
                  icon: <RefreshCw size={14} strokeWidth={1.85} />,
                  separatorBefore: true,
                  onAction: reload,
                });
                return items;
              })()}
            />
          </>
        ) : (
          <Button className="control-button" onPress={reload}>
            Actualiser les profils
          </Button>
        )}
      </div>
      {rowActionMessage ? (
        <p className="space-muted" role="status">
          {rowActionMessage}
        </p>
      ) : null}
      {!managedModelsOnly ? (
        <>
          <ProviderSetupWizard
            isOpen={wizardOpen}
            onClose={() => {
              setWizardOpen(false);
            }}
            transport={transport}
            scope={scope}
            onSaved={reload}
            existingProfiles={activeProfiles}
          />
          {creating === "local" ? (
            <LocalProviderProfileForm
              transport={transport}
              scope={scope}
              onSaved={reload}
              profiles={activeProfiles}
            />
          ) : null}
          {creating === "cloud" ? (
            <CloudProviderProfileForm
              transport={transport}
              scope={scope}
              onSaved={reload}
              suggestedModels={activeProfiles}
            />
          ) : null}
        </>
      ) : null}

      <div className="ui-analytics-grid">
        {activeProfiles.length > 0 ? (
          <ProviderFleetChart
            profiles={activeProfiles}
            qualifiedReferences={observedQualifiedRefs}
          />
        ) : null}
        <ModelCostComparisonChart profiles={activeProfiles} />
      </div>

      <div className="provider-layout">
        <div className="provider-list-region">
          {profiles.state === "loading" ? <p role="status">Lecture des profils…</p> : null}
          {profiles.state === "error" ? <p role="alert">Impossible de lire les profils.</p> : null}
          {profiles.state === "ready" ? (
            activeProfiles.length === 0 ? (
              <div className="provider-empty">
                <EmptyState
                  icon={<Cpu size={20} strokeWidth={1.75} />}
                  title="Aucun profil dans cette portée."
                  description={
                    runtime.localOnlyEnforced
                      ? "Ajoutez un modèle local (Ollama, LM Studio, llama.cpp, MLX) ou auto-hébergé privé (vLLM, LiteLLM, Nemotron)."
                      : "Ajoutez un modèle local (Ollama, LM Studio, llama.cpp, MLX), auto-hébergé privé (vLLM, LiteLLM) ou cloud chiffré (Google Gemini, OpenAI, Anthropic, Mistral)."
                  }
                />
              </div>
            ) : (
              <ul className="provider-list" aria-label="Profils configurés">
                {activeProfiles.map((profile) => (
                  <ProfileRow
                    key={profile.reference}
                    profile={profile}
                    scope={scope}
                    transport={transport}
                    eagerDetail={activeProfiles.length <= 3}
                    selected={selectedProfile?.reference === profile.reference}
                    isDefault={
                      settings?.profileId === profile.id &&
                      settings.profileVersion === profile.version
                    }
                    canSetDefault={canSetDefault}
                    mutating={mutatingRow}
                    onSetDefault={() => {
                      setDefault(profile);
                    }}
                    onSelect={() => {
                      selectProfile(profile);
                    }}
                    onDuplicate={() => {
                      void duplicateProfile(profile);
                    }}
                    onDelete={() => {
                      void deleteProfile(profile);
                    }}
                    onObservedQualification={handleObservedQualification}
                  />
                ))}
              </ul>
            )
          ) : null}
          {revokedProfiles.length > 0 ? (
            <details className="local-disclosure space-mt-2">
              <summary>Profils retirés ({String(revokedProfiles.length)})</summary>
              <ul className="space-list space-mt-1">
                {revokedProfiles.map((p) => (
                  <li key={p.reference} className="space-list-row">
                    <span>
                      {profileDisplayName(p)} · {providerLabel(p.provider)}
                    </span>
                    <span className="badge">Retiré</span>
                  </li>
                ))}
              </ul>
            </details>
          ) : null}
          <div className="provider-pagination">
            {cursor !== null ? (
              <Button
                className="control-button"
                onPress={() => {
                  moveToPage(null);
                }}
              >
                Première page
              </Button>
            ) : null}
            {profiles.state === "ready" && profiles.data.next !== null ? (
              <Button
                className="control-button"
                onPress={() => {
                  moveToPage(profiles.data.next);
                }}
              >
                Profils suivants
              </Button>
            ) : null}
          </div>
        </div>
        {selectedProfile ? (
          <SelectedProfile
            key={selectedProfile.reference}
            profile={selectedProfile}
            scope={scope}
            transport={transport}
          />
        ) : null}
      </div>
      {defaultRead.state === "error" ? (
        <p className="space-muted">
          Préférence de modèle indisponible. Actualisez les profils pour réessayer.
        </p>
      ) : null}
      <CommandFeedbackBox
        state={defaultCommand.state}
        testId="provider-default-feedback"
        onRetryPreserved={() => {
          void defaultCommand.retryPreserved();
        }}
        onInspectReceipt={() => {
          void defaultCommand.inspectReceipt();
        }}
      />
    </>
  );
}
