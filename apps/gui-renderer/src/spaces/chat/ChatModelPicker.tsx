// SPDX-License-Identifier: Apache-2.0

import { useEffect, useMemo, useRef, useState } from "react";
import {
  Button,
  Dialog,
  DialogTrigger,
  Heading,
  Modal,
  ModalOverlay,
  Popover,
} from "react-aria-components";
import { Icon } from "../../components/Icons";
import { LocalProviderProfileForm } from "../../components/LocalProviderProfileForm";
import { ProviderProbeOutcome } from "../../components/ProviderProbeOutcome";
import { SmartField } from "../../components/SmartField";
import {
  PROVIDER_DEFAULT_PLACEMENTS,
  currentProviderInventory,
  isProfileDetailQualified,
  placementBadgeLabel,
  profileDetail,
  profileDisplayName,
  profilePage,
  providerLabel,
  tlsBadgeLabel,
  transportProbeMandates,
  type ProviderDataLocality,
  type ProviderPlacementClass,
  type ProviderProfileRow,
} from "../../ipc/providerProfileViews";
import { PlacementBadge } from "../../components/ui/PlacementBadge";
import { modelOptionSlug } from "../../components/ui/modelCatalog";
import { record } from "../../ipc/projections";
import type { GuiQueryInput, TransportAdapter } from "../../ipc/types";
import { useIpcRead } from "../../ipc/useIpcRead";
import { newUuid } from "../../ipc/uuid";
import { CommandFeedbackBox, useSpaceCommand } from "../shared";
import type { AssistantRequest, AssistantTurn, ChatReference } from "./chatViews";
import { useChatProfilePreference } from "./useChatProfilePreference";

function chatProviderLabel(provider: string): string {
  const placement = PROVIDER_DEFAULT_PLACEMENTS.get(provider);
  if (placement === "external_cloud") return `${providerLabel(provider)} · API`;
  if (placement === "local_loopback" || placement === "self_hosted_private") {
    return `${providerLabel(provider)} · serveur`;
  }
  return providerLabel(provider);
}

function qualificationLabel(value: string) {
  return value === "qualified" || value === "ready" ? "Prêt" : "À qualifier";
}

function localityLabel(
  value: ProviderDataLocality | null,
  placement?: ProviderPlacementClass | null,
) {
  if (placement === "self_hosted_private") return "Auto-hébergé privé";
  return value === "local_only"
    ? "Local uniquement"
    : value === "approved_remote"
      ? "Distant autorisé (cloud possible)"
      : "Localité inconnue";
}

type ScopedProfile = ProviderProfileRow & { projectId: string | null };

function profilesRequest(projectId: string | null, cursor: string | null): GuiQueryInput {
  return { project_id: projectId, payload: { limit: 50, after_profile_id: cursor } };
}

export function ChatModelPicker({
  transport,
  projectId,
  onConfigureModel,
  onReference,
  writeLocked,
  onSelection,
  conversationProfile,
  newConversation,
  openRequest,
}: {
  transport: TransportAdapter;
  projectId: string | null;
  onConfigureModel: () => void;
  onReference: (reference: ChatReference) => void;
  writeLocked: boolean;
  onSelection: (request: AssistantRequest | null) => void;
  conversationProfile?: AssistantTurn;
  newConversation: boolean;
  openRequest?: number;
}) {
  const [cursor, setCursor] = useState({
    personal: null as string | null,
    project: null as string | null,
  });
  const [chosen, setChosen] = useState<ScopedProfile | null>(null);
  const [quickFilter, setQuickFilter] = useState("");
  const handledOpenReq = useRef<number | undefined>(undefined);
  const preference = useChatProfilePreference(
    transport,
    projectId,
    newConversation && chosen === null,
  );
  const [attempt, setAttempt] = useState(0);
  const [open, setOpen] = useState(false);

  useEffect(() => {
    if (openRequest !== undefined && openRequest > 0 && openRequest !== handledOpenReq.current) {
      handledOpenReq.current = openRequest;
      setOpen(true);
    }
  }, [openRequest]);
  const [configuring, setConfiguring] = useState(false);
  const [probeStatus, setProbeStatus] = useState<string | null>(null);
  const [probeId, setProbeId] = useState<string | null>(null);
  const [checking, setChecking] = useState(false);
  const qualifying = useRef(false);
  const [mandateReference, setMandateReference] = useState("");
  const [outputLimit, setOutputLimit] = useState("512");
  const maxOutputTokens = Number(outputLimit);
  const validOutputLimit =
    Number.isSafeInteger(maxOutputTokens) && maxOutputTokens >= 1 && maxOutputTokens <= 4096;
  const userRequest = useMemo(() => profilesRequest(null, cursor.personal), [cursor.personal]);
  const projectRequest = useMemo(
    () => (projectId === null ? null : profilesRequest(projectId, cursor.project)),
    [cursor.project, projectId],
  );
  const personal = useIpcRead(transport, "ListProviderProfiles", userRequest, profilePage, attempt);
  const forProject = useIpcRead(
    transport,
    "ListProviderProfiles",
    projectRequest,
    profilePage,
    attempt,
  );
  const projectProfiles: ScopedProfile[] =
    forProject.state === "ready"
      ? forProject.data.profiles
          .filter((profile) => profile.subjectStatus !== "revoked")
          .map((profile) => ({ ...profile, projectId }))
      : [];
  const personalProfiles: ScopedProfile[] =
    personal.state === "ready"
      ? personal.data.profiles
          .filter((profile) => profile.subjectStatus !== "revoked")
          .map((profile) => ({ ...profile, projectId: null }))
      : [];
  const profiles = [...projectProfiles, ...personalProfiles];
  const preferred =
    preference.preference === null
      ? null
      : profiles.find(
          (profile) =>
            profile.id === preference.preference?.id &&
            profile.version === preference.preference.version,
        );
  const currentPinnedRow = conversationProfile
    ? profiles.find((profile) => profile.id === conversationProfile.profileId)
    : undefined;
  const pinned: ScopedProfile | null = conversationProfile
    ? (profiles.find(
        (profile) =>
          profile.id === conversationProfile.profileId &&
          profile.version === conversationProfile.profileVersion,
      ) ?? {
        id: conversationProfile.profileId,
        version: conversationProfile.profileVersion,
        reference: `chat-pinned:${conversationProfile.profileId}:${String(conversationProfile.profileVersion)}`,
        model: conversationProfile.model,
        provider: "Profil du fil",
        qualification: "required",
        dataLocality:
          conversationProfile.dataLocality === "local_only"
            ? "local_only"
            : conversationProfile.dataLocality === "approved_remote"
              ? "approved_remote"
              : null,
        placementClass: null,
        tls: null,
        maxInflight: null,
        extraHeaders: {},
        declaredCapabilities: [],
        subjectStatus: null,
        projectId: currentPinnedRow === undefined ? projectId : currentPinnedRow.projectId,
      })
    : null;
  const suggested =
    projectProfiles.length === 1
      ? projectProfiles[0]
      : profiles.length === 1
        ? profiles[0]
        : undefined;
  const selected =
    chosen === null
      ? (pinned ??
        preferred ??
        (preference.loading || preference.error || preference.preference !== null
          ? null
          : (suggested ?? null)))
      : (profiles.find((profile) => profile.reference === chosen.reference) ?? chosen);
  const choices =
    selected !== null && !profiles.some((profile) => profile.reference === selected.reference)
      ? [selected, ...profiles]
      : profiles;
  const selectedId = selected?.id;
  const selectedVersion = selected?.version;
  const profileScope = selected?.projectId ?? null;
  const sources = projectId === null ? [personal] : [personal, forProject];
  const loading = sources.some((source) => source.state === "loading");
  const unavailable = sources.some((source) => source.state === "error");
  const pinnedWaitingScope =
    chosen === null &&
    selected !== null &&
    selected === pinned &&
    currentPinnedRow === undefined &&
    loading;
  const selectionRequest = useMemo<GuiQueryInput | null>(
    () =>
      pinnedWaitingScope || selectedId === undefined || selectedVersion === undefined
        ? null
        : {
            project_id: profileScope,
            payload: { profile_id: selectedId, profile_version: selectedVersion },
          },
    [pinnedWaitingScope, profileScope, selectedId, selectedVersion],
  );
  const scopedDetail = useIpcRead(
    transport,
    "GetProviderProfile",
    selectionRequest,
    profileDetail,
    attempt,
  );
  const readPinnedPersonal =
    selected !== null &&
    selected === pinned &&
    currentPinnedRow === undefined &&
    profileScope !== null &&
    scopedDetail.state === "error" &&
    scopedDetail.code === "NotFoundOrHidden";
  const pinnedPersonalRequest = useMemo<GuiQueryInput | null>(
    () =>
      readPinnedPersonal && selectionRequest ? { ...selectionRequest, project_id: null } : null,
    [readPinnedPersonal, selectionRequest],
  );
  const pinnedPersonalDetail = useIpcRead(
    transport,
    "GetProviderProfile",
    pinnedPersonalRequest,
    profileDetail,
    attempt,
  );
  const detail = readPinnedPersonal ? pinnedPersonalDetail : scopedDetail;
  const selectedScope = readPinnedPersonal ? null : profileScope;
  const exact =
    detail.state === "ready" &&
    detail.data.id === selected?.id &&
    detail.data.version === selected.version &&
    (detail.data.reference === selected.reference ||
      selected.reference.startsWith("chat-pinned:")) &&
    (chosen !== null ||
      preference.preference === null ||
      detail.data.configurationDigest === preference.preference.configurationDigest)
      ? detail.data
      : null;
  const inventory = currentProviderInventory(exact);
  const detectedModels = inventory ? [...new Set(inventory.map((model) => model.name))] : null;
  const exactId = exact?.id;
  const exactVersion = exact?.version;
  useEffect(() => {
    onSelection(
      exactId === undefined || exactVersion === undefined || !validOutputLimit
        ? null
        : {
            profile_id: exactId,
            profile_version: exactVersion,
            model_policy: "allowed_bounded",
            ...(maxOutputTokens === 512 ? {} : { max_output_tokens: maxOutputTokens }),
          },
    );
  }, [exactId, exactVersion, maxOutputTokens, onSelection, validOutputLimit]);
  const policyRequest = useMemo<GuiQueryInput | null>(
    () => (open ? { project_id: selectedScope, payload: {} } : null),
    [open, selectedScope],
  );
  const mandates = useIpcRead(
    transport,
    "ReadPolicySummary",
    policyRequest,
    inventoryMandates,
    attempt,
  );
  const available =
    mandates.state === "ready" && exact
      ? mandates.data.filter(
          (mandate) =>
            mandate.scopeKind === (selectedScope === null ? "global" : "project") &&
            mandate.scopeId === (selectedScope ?? "global") &&
            mandate.profileId === exact.id &&
            mandate.profileVersion === exact.version &&
            mandate.configurationDigest === exact.configurationDigest,
        )
      : [];
  const mandate =
    available.length === 1
      ? available[0]
      : available.find((item) => item.reference === mandateReference);
  const command = useSpaceCommand(transport, () => {
    setAttempt((next) => next + 1);
  });
  const locked =
    writeLocked ||
    checking ||
    command.state.kind === "submitting" ||
    command.state.kind === "outcome_unknown" ||
    command.state.kind === "retryable" ||
    command.state.kind === "stale_lineage";
  const nextPersonal = personal.state === "ready" ? personal.data.next : null;
  const nextProject = forProject.state === "ready" ? forProject.data.next : null;
  const observed =
    probeId !== null &&
    exact?.latestProbeOutcome?.probeId === probeId &&
    exact.latestProbeOutcome.outcome !== "pending";

  useEffect(() => {
    if (!probeId || observed || !open) return;
    const timer = window.setInterval(() => {
      setAttempt((next) => next + 1);
    }, 1000);
    return () => {
      window.clearInterval(timer);
    };
  }, [probeId, observed, open]);

  function refresh() {
    setCursor({ personal: null, project: null });
    setAttempt((next) => next + 1);
  }

  async function qualify() {
    if (locked || qualifying.current || !exact || !mandate) return;
    qualifying.current = true;
    setChecking(true);
    setProbeStatus(null);
    const id = newUuid();
    try {
      const { result } = await transport.executeQuery("ReadPolicySummary", {
        project_id: selectedScope,
        payload: {},
      });
      const current = inventoryMandates(result).find(
        (item) =>
          item.reference === mandate.reference &&
          item.profileId === exact.id &&
          item.profileVersion === exact.version &&
          item.configurationDigest === exact.configurationDigest,
      );
      if (!current) {
        setProbeStatus(
          "L’autorisation de test a changé. Relisez le profil avant de qualifier le modèle.",
        );
        refresh();
        return;
      }
      const receipt = await command.submitReceipt("TestProviderProfile", {
        projectId: selectedScope,
        aggregateId: id,
        expectedRevision: 0,
        payload: {
          profile_id: exact.id,
          profile_version: exact.version,
          phase: "inventory",
          capability_set: [],
          limits: {
            timeout_ms: Math.min(current.timeoutMs, 60000),
            max_calls: 0,
            max_output_tokens: 0,
            max_cost_usd_micros: 0,
          },
          locality: current.locality,
          mandate_ref: current.reference,
        },
      });
      if (receipt) setProbeId(id);
    } catch {
      setProbeStatus("Impossible de relire l’autorisation de test. Réessayez après actualisation.");
    } finally {
      qualifying.current = false;
      setChecking(false);
    }
  }

  return (
    <div className="chat-models">
      <DialogTrigger isOpen={open} onOpenChange={setOpen}>
        <Button
          className="chat-model-pill"
          data-testid="chat-quick-model-trigger"
          isDisabled={writeLocked}
          aria-label={selected ? `Choisir un modèle, ${selected.model}` : "Choisir un modèle"}
        >
          <Icon name={selected?.dataLocality === "local_only" ? "local" : "cloud"} />
          <span className="chat-model-pill-name">
            {selected?.model ?? (loading ? "Lecture des modèles…" : "Modèle")}
          </span>
          {selected ? (
            <span className="chat-model-readiness">
              {isProfileDetailQualified(exact)
                ? "Prêt"
                : qualificationLabel(exact?.qualification ?? selected.qualification)}
            </span>
          ) : null}
          <Icon name="chevron-down" />
        </Button>
        <Popover
          className="chat-model-popover"
          placement="top start"
          offset={8}
          containerPadding={72}
        >
          <Dialog className="chat-model-dialog" aria-label="Choisir un modèle">
            <Heading slot="title">Votre modèle</Heading>
            {preference.error ? (
              <p className="chat-muted" role="status">
                Préférence de modèle indisponible. Choisissez un profil explicitement.
              </p>
            ) : null}
            {!preference.loading &&
            preference.preference !== null &&
            preferred == null &&
            chosen === null ? (
              <p className="chat-muted" role="status">
                La version du modèle par défaut n’est plus disponible. Choisissez un profil.
              </p>
            ) : null}
            {choices.length > 0 ? (
              <div className="chat-quick-switch-block">
                <label className="sr-only" htmlFor="chat-quick-model-filter">
                  Filtrer un modèle
                </label>
                <input
                  id="chat-quick-model-filter"
                  type="search"
                  className="control-input"
                  placeholder="Filtrer un modèle configuré…"
                  value={quickFilter}
                  onChange={(event) => {
                    setQuickFilter(event.currentTarget.value);
                  }}
                />
                <ul className="chat-quick-model-list" aria-label="Changer de modèle en un clic">
                  {choices
                    .filter((profile) => {
                      const needle = quickFilter.trim().toLowerCase();
                      if (!needle) return true;
                      return (
                        profile.model.toLowerCase().includes(needle) ||
                        profileDisplayName(profile).toLowerCase().includes(needle) ||
                        providerLabel(profile.provider).toLowerCase().includes(needle)
                      );
                    })
                    .slice(0, 8)
                    .map((profile) => {
                      const isCurrent = selected?.reference === profile.reference;
                      const label = profileDisplayName(profile);
                      return (
                        <li key={profile.reference}>
                          <button
                            type="button"
                            className={
                              isCurrent
                                ? "chat-quick-model-item chat-quick-model-item-active"
                                : "chat-quick-model-item"
                            }
                            data-testid={`model-combobox-option-${modelOptionSlug(profile.model)}`}
                            aria-pressed={isCurrent}
                            onClick={() => {
                              setChosen(profile);
                              setProbeId(null);
                              setMandateReference("");
                              setQuickFilter("");
                              setOpen(false);
                            }}
                          >
                            <span className="chat-quick-model-title">
                              <strong>{label}</strong>
                              <small>{chatProviderLabel(profile.provider)}</small>
                            </span>
                            <PlacementBadge
                              placementClass={profile.placementClass}
                              dataLocality={profile.dataLocality}
                            />
                          </button>
                        </li>
                      );
                    })}
                </ul>
                <SmartField
                  label="Profil de modèle"
                  options={choices.map((profile) => {
                    const placement = placementBadgeLabel(
                      profile.placementClass,
                      profile.dataLocality,
                    );
                    const tls = tlsBadgeLabel(profile.tls);
                    const extras = [placement, tls].filter((item): item is string => item !== null);
                    const extraSuffix = extras.length > 0 ? ` · ${extras.join(" · ")}` : "";
                    return {
                      value: profile.reference,
                      label: profile.model,
                      description: `${chatProviderLabel(profile.provider)} · ${(profile === selected ? selectedScope : profile.projectId) === null ? "Personnel" : "Projet"} · ${localityLabel(profile.dataLocality, profile.placementClass)}${extraSuffix}`,
                    };
                  })}
                  value={selected?.reference ?? ""}
                  onValueChange={(reference) => {
                    const profile = choices.find((item) => item.reference === reference);
                    if (profile) {
                      setChosen(profile);
                      setProbeId(null);
                      setMandateReference("");
                    }
                  }}
                  placeholder="Choisir un profil…"
                />
              </div>
            ) : (
              <p className="chat-muted">
                {loading
                  ? "Lecture des profils…"
                  : unavailable
                    ? "Lecture des profils indisponible."
                    : "Aucun modèle configuré."}
              </p>
            )}
            {selected && exact ? (
              <>
                <p className="chat-model-full-name">{selected.model}</p>
                <p className="chat-muted">
                  {chatProviderLabel(selected.provider)} ·{" "}
                  {localityLabel(
                    exact.dataLocality,
                    exact.placementClass ?? selected.placementClass,
                  )}{" "}
                  ·{" "}
                  {isProfileDetailQualified(exact)
                    ? "Prêt"
                    : qualificationLabel(exact.qualification)}
                </p>
                {placementBadgeLabel(
                  exact.placementClass ?? selected.placementClass,
                  exact.dataLocality,
                ) || tlsBadgeLabel(exact.tls ?? selected.tls) ? (
                  <p className="provider-badges">
                    {placementBadgeLabel(
                      exact.placementClass ?? selected.placementClass,
                      exact.dataLocality,
                    ) ? (
                      <span className="badge">
                        {placementBadgeLabel(
                          exact.placementClass ?? selected.placementClass,
                          exact.dataLocality,
                        )}
                      </span>
                    ) : null}
                    {tlsBadgeLabel(exact.tls ?? selected.tls) ? (
                      <span className="badge">{tlsBadgeLabel(exact.tls ?? selected.tls)}</span>
                    ) : null}
                  </p>
                ) : null}
                {available.length > 1 ? (
                  <label className="chat-probe-mandate">
                    Autorisation de test
                    <select
                      className="control-input"
                      value={mandateReference}
                      onChange={(event) => {
                        setMandateReference(event.currentTarget.value);
                      }}
                    >
                      <option value="">Choisir une autorisation</option>
                      {available.map((item) => (
                        <option key={item.reference} value={item.reference}>
                          {item.principal}
                        </option>
                      ))}
                    </select>
                  </label>
                ) : null}
                <Button
                  className="control-button control-button-primary"
                  isDisabled={locked || !mandate}
                  onPress={() => void qualify()}
                >
                  {checking ? "Qualification en cours…" : "Qualifier ce modèle"}
                </Button>
                {mandates.state === "ready" && available.length === 0 ? (
                  <p className="chat-muted">
                    Autorisez le test de cette version dans les paramètres de sécurité.
                  </p>
                ) : null}
                {probeId && !observed ? (
                  <p role="status" className="chat-muted">
                    Test demandé. En attente du résultat du service local.
                  </p>
                ) : null}
                <ProviderProbeOutcome outcome={exact.latestProbeOutcome} />
                {detectedModels?.length ? (
                  <details className="chat-technical">
                    <summary>
                      {detectedModels.length}{" "}
                      {detectedModels.length === 1 ? "modèle détecté" : "modèles détectés"}
                    </summary>
                    <ul aria-label="Modèles détectés">
                      {detectedModels.map((name) => (
                        <li key={name}>{name}</li>
                      ))}
                    </ul>
                  </details>
                ) : detectedModels !== null ? (
                  <p className="chat-muted">Aucun modèle détecté</p>
                ) : null}
                {exact.configurationDigest === null ? null : (
                  <Button
                    className="chat-text-button"
                    isDisabled={writeLocked}
                    onPress={() => {
                      if (!exact.configurationDigest) return;
                      onReference({
                        label: selected.model,
                        description: "Profil de modèle",
                        attachment: {
                          kind: "provider_profile",
                          id: exact.reference,
                          digest: exact.configurationDigest,
                        },
                      });
                      setOpen(false);
                    }}
                  >
                    Citer ce profil
                  </Button>
                )}
                <details className="chat-technical">
                  <summary>Détails du profil</summary>
                  <dl>
                    <dt>Version</dt>
                    <dd>{exact.version}</dd>
                    <dt>Référence</dt>
                    <dd>{exact.reference}</dd>
                    <dt>Empreinte</dt>
                    <dd>{exact.configurationDigest ?? "Indisponible"}</dd>
                    <dt>Politique de localité</dt>
                    <dd>
                      {localityLabel(
                        exact.dataLocality,
                        exact.placementClass ?? selected.placementClass,
                      )}
                    </dd>
                  </dl>
                </details>
              </>
            ) : selected ? (
              <p className="chat-muted" role="status">
                {detail.state === "loading"
                  ? "Lecture du profil…"
                  : "Détails du profil indisponibles."}
              </p>
            ) : null}
            {probeStatus ? (
              <p role="alert" className="chat-muted">
                {probeStatus}
              </p>
            ) : null}
            <CommandFeedbackBox
              state={command.state}
              testId="chat-probe-feedback"
              onInspectReceipt={() => void command.inspectReceipt()}
              onRetryPreserved={() => void command.retryPreserved()}
            />
            <details className="chat-technical">
              <summary>Options de réponse</summary>
              <label className="chat-probe-mandate">
                Longueur maximale de réponse (jetons)
                <input
                  type="number"
                  className="control-input"
                  min={1}
                  max={4096}
                  step={1}
                  value={outputLimit}
                  disabled={writeLocked}
                  onChange={(event) => {
                    setOutputLimit(event.currentTarget.value);
                  }}
                />
              </label>
              <p>Entre 1 et 4 096 jetons. Le service local applique aussi les limites du profil.</p>
              {!validOutputLimit ? (
                <p role="alert">Choisissez une valeur entière entre 1 et 4 096.</p>
              ) : null}
            </details>
            <div className="chat-inline">
              <Button
                className="chat-text-button"
                isDisabled={writeLocked}
                onPress={() => {
                  setOpen(false);
                  setConfiguring(true);
                }}
              >
                Configurer un modèle
              </Button>
              <Button
                className="chat-text-button"
                onPress={() => {
                  setOpen(false);
                  onConfigureModel();
                }}
              >
                Ouvrir les paramètres
              </Button>
              {unavailable || cursor.personal || cursor.project ? (
                <Button className="chat-text-button" onPress={refresh}>
                  Relire les profils
                </Button>
              ) : null}
              {nextProject ? (
                <Button
                  className="chat-text-button"
                  onPress={() => {
                    setCursor({ ...cursor, project: nextProject });
                  }}
                >
                  Autres profils du projet
                </Button>
              ) : null}
              {nextPersonal ? (
                <Button
                  className="chat-text-button"
                  onPress={() => {
                    setCursor({ ...cursor, personal: nextPersonal });
                  }}
                >
                  Autres profils personnels
                </Button>
              ) : null}
            </div>
          </Dialog>
        </Popover>
      </DialogTrigger>
      {choices.length === 0 && !loading ? (
        <Button
          className="chat-text-button"
          isDisabled={writeLocked}
          onPress={() => {
            setConfiguring(true);
          }}
        >
          Configurer un modèle
        </Button>
      ) : null}
      {configuring ? (
        <ModalOverlay className="chat-overlay" isOpen isDismissable onOpenChange={setConfiguring}>
          <Modal className="chat-dialog-shell">
            <Dialog className="chat-dialog">
              <Heading slot="title">Configurer un modèle</Heading>
              <LocalProviderProfileForm
                transport={transport}
                scope={projectId}
                onSaved={() => {
                  refresh();
                  setConfiguring(false);
                }}
              />
              <div className="chat-inline">
                <Button className="control-button" onPress={onConfigureModel}>
                  Ouvrir les paramètres
                </Button>
                <Button
                  className="chat-text-button"
                  onPress={() => {
                    setConfiguring(false);
                  }}
                >
                  Fermer
                </Button>
              </div>
            </Dialog>
          </Modal>
        </ModalOverlay>
      ) : null}
    </div>
  );
}

function inventoryMandates(value: unknown) {
  const fields = record(value);
  return transportProbeMandates(
    { ...fields, provider_probe_mandates: fields.provider_probe_mandates ?? [] },
    "inventory",
  );
}
