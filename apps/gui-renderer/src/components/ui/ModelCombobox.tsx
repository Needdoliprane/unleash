// SPDX-License-Identifier: Apache-2.0

import { useMemo, useRef, useState } from "react";
import {
  Button,
  ComboBox,
  Group,
  Input,
  Label,
  ListBox,
  ListBoxItem,
  Popover,
  Text,
  useFilter,
} from "react-aria-components";
import {
  Brain,
  Check,
  ChevronDown,
  Cloud,
  Eye,
  HardDrive,
  PencilLine,
  Search,
  Server,
  Sparkles,
  Wrench,
} from "lucide-react";
import type { SovereigntyTier } from "./PlacementBadge";
import {
  CAPABILITY_LABELS,
  SOVEREIGNTY_LABELS,
  inferModelCapabilities,
  modelOptionSlug,
  type ModelCapability,
} from "./modelCatalog";

export type ModelComboboxOption = {
  readonly id: string;
  readonly label?: string | undefined;
  readonly providerLabel?: string | undefined;
  readonly tier: SovereigntyTier;
  readonly capabilities?: readonly ModelCapability[] | undefined;
  readonly detectedLive?: boolean | undefined;
  readonly quantization?: string | null | undefined;
  readonly format?: string | null | undefined;
  readonly statusLabel?: string | undefined;
};

export type ModelComboboxProps = {
  readonly label?: string;
  readonly value: string;
  readonly onChange: (modelId: string) => void;
  readonly options: readonly ModelComboboxOption[];
  readonly placeholder?: string;
  readonly description?: string;
  readonly disabled?: boolean;
  readonly loading?: boolean;
  readonly required?: boolean;
  readonly allowCustomId?: boolean;
  readonly className?: string;
};

function SovereigntyChip({ tier }: { readonly tier: SovereigntyTier }) {
  return (
    <span className="ui-placement-badge ui-mc-tier" data-tier={tier}>
      {tier === "local" ? (
        <HardDrive size={11} strokeWidth={2} aria-hidden="true" />
      ) : tier === "self_hosted" ? (
        <Server size={11} strokeWidth={2} aria-hidden="true" />
      ) : (
        <Cloud size={11} strokeWidth={2} aria-hidden="true" />
      )}
      <span>{SOVEREIGNTY_LABELS[tier]}</span>
    </span>
  );
}

function CapabilityChip({ capability }: { readonly capability: ModelCapability }) {
  return (
    <span className="ui-mc-cap" data-cap={capability}>
      {capability === "tools" ? (
        <Wrench size={10} strokeWidth={2} aria-hidden="true" />
      ) : capability === "vision" ? (
        <Eye size={10} strokeWidth={2} aria-hidden="true" />
      ) : (
        <Brain size={10} strokeWidth={2} aria-hidden="true" />
      )}
      <span>{CAPABILITY_LABELS[capability]}</span>
    </span>
  );
}

export function ModelCombobox({
  label = "Modèle IA",
  value,
  onChange,
  options,
  placeholder = "Rechercher un modèle détecté ou suggéré…",
  description,
  disabled = false,
  loading = false,
  required = false,
  allowCustomId = true,
  className,
}: ModelComboboxProps) {
  const { contains } = useFilter({ sensitivity: "base" });
  const customInputRef = useRef<HTMLInputElement>(null);
  const [searchDraft, setSearchDraft] = useState<{ committed: string; text: string } | null>(null);
  const [customOpen, setCustomOpen] = useState(false);

  const normalizedOptions = useMemo(() => {
    const byId = new Map<string, ModelComboboxOption>();
    for (const option of options) {
      const existing = byId.get(option.id);
      if (!existing || (option.detectedLive && !existing.detectedLive)) {
        byId.set(option.id, option);
      }
    }
    return [...byId.values()].sort((a, b) => {
      if (Boolean(a.detectedLive) !== Boolean(b.detectedLive)) {
        return a.detectedLive ? -1 : 1;
      }
      return a.id.localeCompare(b.id);
    });
  }, [options]);

  const selected = normalizedOptions.find((item) => item.id === value) ?? null;
  const editText = searchDraft?.committed === value ? searchDraft.text : null;
  const query = editText?.trim() ?? "";
  const inputValue = editText ?? selected?.label ?? selected?.id ?? value;

  const filtered = useMemo(() => {
    if (query === "") return normalizedOptions;
    return normalizedOptions.filter((opt) => {
      const caps = opt.capabilities ?? inferModelCapabilities(opt.id);
      const tokens = [
        opt.id,
        opt.label ?? "",
        opt.providerLabel ?? "",
        SOVEREIGNTY_LABELS[opt.tier],
        opt.detectedLive ? "détecté en direct inventaire" : "",
        ...caps.map((c) => CAPABILITY_LABELS[c]),
      ];
      return tokens.some((token) => contains(token, query));
    });
  }, [normalizedOptions, query, contains]);

  const liveCount = useMemo(
    () => normalizedOptions.filter((opt) => opt.detectedLive).length,
    [normalizedOptions],
  );

  return (
    <div className={className ? `ui-model-combobox ${className}` : "ui-model-combobox"}>
      <ComboBox
        className="ui-fselect"
        items={filtered}
        inputValue={inputValue}
        value={selected?.id ?? null}
        onChange={(key) => {
          if (typeof key === "string" && key.trim() !== "") {
            onChange(key);
            setCustomOpen(false);
          }
          setSearchDraft(null);
        }}
        onOpenChange={(isOpen) => {
          if (!isOpen) setSearchDraft(null);
        }}
        onBlur={() => {
          setSearchDraft(null);
        }}
        isDisabled={disabled}
        isRequired={required && !customOpen}
        allowsEmptyCollection
        menuTrigger="focus"
      >
        <div className="ui-mc-label-row">
          <Label className="ui-fselect-label">{label}</Label>
          {liveCount > 0 ? (
            <span className="ui-mc-live-summary">
              <Sparkles size={12} strokeWidth={2} aria-hidden="true" />
              {liveCount} {liveCount > 1 ? "modèles détectés" : "modèle détecté"}
            </span>
          ) : null}
        </div>
        <Group className="ui-fselect-control" data-testid="model-combobox-trigger">
          <Search
            size={14}
            strokeWidth={1.85}
            className="ui-fselect-search-icon"
            aria-hidden="true"
          />
          <Input
            className="ui-fselect-input"
            data-testid="model-combobox-search"
            placeholder={placeholder}
            autoCorrect="off"
            autoCapitalize="none"
            spellCheck={false}
            onChange={(event) => {
              setSearchDraft({ committed: value, text: event.currentTarget.value });
            }}
          />
          <Button className="ui-fselect-btn" aria-label="Afficher la liste des modèles disponibles">
            <ChevronDown size={15} strokeWidth={1.85} aria-hidden="true" />
          </Button>
        </Group>
        {description ? (
          <Text slot="description" className="ui-fselect-desc">
            {description}
          </Text>
        ) : null}
        <Popover className="ui-fselect-popover ui-mc-popover" placement="bottom start" offset={6}>
          <ListBox
            className="ui-fselect-listbox"
            data-testid="model-combobox-listbox"
            renderEmptyState={() => (
              <span className="ui-fselect-empty">
                {loading
                  ? "Détection des modèles en cours…"
                  : "Aucun modèle correspondant dans la liste."}
              </span>
            )}
          >
            {(option: ModelComboboxOption) => {
              const caps = option.capabilities ?? inferModelCapabilities(option.id);
              const metaParts = [
                option.providerLabel,
                option.format ? `Format ${option.format}` : null,
                option.quantization ? `Quantification ${option.quantization}` : null,
                option.statusLabel,
              ].filter((part): part is string => Boolean(part));
              return (
                <ListBoxItem
                  id={option.id}
                  textValue={option.label ?? option.id}
                  className="ui-fselect-option ui-mc-option"
                  data-testid={`model-combobox-option-${modelOptionSlug(option.id)}`}
                >
                  {({ isSelected }) => (
                    <div className="ui-fselect-option-inner">
                      <div className="ui-fselect-option-main">
                        <div className="ui-fselect-option-head">
                          <Text slot="label" className="ui-fselect-option-label">
                            {option.label ?? option.id}
                          </Text>
                          {option.detectedLive ? (
                            <span className="ui-mc-live-pill">Détecté</span>
                          ) : null}
                        </div>
                        {metaParts.length > 0 ? (
                          <Text slot="description" className="ui-fselect-option-desc">
                            {metaParts.join(" · ")}
                          </Text>
                        ) : null}
                        <div className="ui-mc-badges">
                          <SovereigntyChip tier={option.tier} />
                          {caps.map((cap) => (
                            <CapabilityChip key={cap} capability={cap} />
                          ))}
                        </div>
                      </div>
                      {isSelected ? (
                        <Check
                          size={15}
                          strokeWidth={2.2}
                          className="ui-fselect-check"
                          aria-hidden="true"
                        />
                      ) : null}
                    </div>
                  )}
                </ListBoxItem>
              );
            }}
          </ListBox>
        </Popover>
      </ComboBox>

      {allowCustomId ? (
        <div className="ui-mc-custom-wrap">
          <button
            type="button"
            className="ui-mc-custom-toggle"
            data-testid="model-combobox-custom-toggle"
            aria-expanded={customOpen}
            disabled={disabled}
            onClick={() => {
              setCustomOpen((prev) => {
                const next = !prev;
                if (next) {
                  window.setTimeout(() => {
                    customInputRef.current?.focus();
                  }, 20);
                }
                return next;
              });
            }}
          >
            <PencilLine size={12} strokeWidth={1.85} aria-hidden="true" />
            <span>
              {customOpen ? "Masquer la saisie personnalisée" : "Saisir un ID personnalisé"}
            </span>
          </button>
          {customOpen ? (
            <div className="ui-mc-custom-field">
              <label className="space-field">
                <span>Identifiant personnalisé du modèle</span>
                <input
                  ref={customInputRef}
                  type="text"
                  className="control-input mono"
                  data-testid="model-combobox-custom-input"
                  autoComplete="off"
                  autoCorrect="off"
                  autoCapitalize="none"
                  spellCheck={false}
                  placeholder="Ex. mon-modele-lora:latest"
                  value={value}
                  disabled={disabled}
                  onChange={(event) => {
                    onChange(event.currentTarget.value);
                  }}
                />
              </label>
            </div>
          ) : null}
        </div>
      ) : null}
    </div>
  );
}
