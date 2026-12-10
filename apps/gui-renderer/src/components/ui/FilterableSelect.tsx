// SPDX-License-Identifier: Apache-2.0

import { useMemo, useRef, useState, type ReactNode } from "react";
import {
  Button,
  ComboBox,
  FieldError,
  Group,
  Input,
  Label,
  ListBox,
  ListBoxItem,
  Popover,
  Text,
  useFilter,
} from "react-aria-components";
import { Check, ChevronDown, Search, X } from "lucide-react";

export type FilterableSelectOption = {
  readonly value: string;
  readonly label: string;
  readonly description?: string | undefined;
  readonly badge?: string | undefined;
  readonly badgeTone?: "default" | "local" | "self_hosted" | "cloud" | "success" | "attention";
  readonly keywords?: readonly string[] | undefined;
  readonly disabled?: boolean | undefined;
  readonly leadingIcon?: ReactNode;
};

export type FilterableSelectProps = {
  readonly label: string;
  readonly options: readonly FilterableSelectOption[];
  readonly value: string;
  readonly onChange: (value: string) => void;
  readonly id?: string;
  readonly name?: string;
  readonly className?: string;
  readonly placeholder?: string;
  readonly description?: string;
  readonly hideLabel?: boolean;
  readonly disabled?: boolean;
  readonly loading?: boolean;
  readonly required?: boolean;
  readonly clearable?: boolean;
  readonly emptyMessage?: string;
  readonly testIdPrefix?: string;
  readonly renderOptionExtras?: (option: FilterableSelectOption) => ReactNode;
};

export function FilterableSelect({
  label,
  options,
  value,
  onChange,
  id,
  name,
  className,
  placeholder = "Rechercher ou choisir…",
  description,
  hideLabel = false,
  disabled = false,
  loading = false,
  required = false,
  clearable = false,
  emptyMessage = "Aucun choix disponible.",
  testIdPrefix,
  renderOptionExtras,
}: FilterableSelectProps) {
  const { contains } = useFilter({ sensitivity: "base" });
  const inputRef = useRef<HTMLInputElement>(null);
  const [draft, setDraft] = useState<{ value: string; text: string } | null>(null);
  const editText = draft?.value === value ? draft.text : null;
  const query = editText?.trim() ?? "";
  const selected = options.find((opt) => opt.value === value);
  const committedText = selected?.label ?? "";
  const inputValue = editText ?? committedText;

  const matches = useMemo(() => {
    if (query === "") return options;
    return options.filter((opt) =>
      [opt.label, opt.description ?? "", opt.badge ?? "", ...(opt.keywords ?? [])].some((part) =>
        contains(part, query),
      ),
    );
  }, [options, query, contains]);

  const disabledKeys = useMemo(
    () => options.filter((opt) => opt.disabled).map((opt) => opt.value),
    [options],
  );

  return (
    <ComboBox
      {...(id ? { id } : {})}
      className={className ? `ui-fselect ${className}` : "ui-fselect"}
      items={matches}
      inputValue={inputValue}
      value={selected?.value ?? null}
      disabledKeys={disabledKeys}
      onChange={(key) => {
        if (typeof key === "string" && key !== value) {
          onChange(key);
        }
        setDraft(null);
      }}
      onOpenChange={(isOpen) => {
        if (!isOpen) setDraft(null);
      }}
      onBlur={() => {
        setDraft(null);
      }}
      isDisabled={disabled}
      isRequired={required}
      allowsEmptyCollection
      menuTrigger="focus"
      {...(testIdPrefix ? { "data-testid": `${testIdPrefix}-root` } : {})}
    >
      <Label className={hideLabel ? "sr-only" : "ui-fselect-label"}>{label}</Label>
      <Group
        className="ui-fselect-control"
        {...(testIdPrefix ? { "data-testid": `${testIdPrefix}-trigger` } : {})}
      >
        <Search
          size={14}
          strokeWidth={1.85}
          className="ui-fselect-search-icon"
          aria-hidden="true"
        />
        <Input
          ref={inputRef}
          className="ui-fselect-input"
          placeholder={placeholder}
          autoCorrect="off"
          autoCapitalize="none"
          spellCheck={false}
          {...(testIdPrefix ? { "data-testid": `${testIdPrefix}-search` } : {})}
          onChange={(event) => {
            setDraft({ value, text: event.currentTarget.value });
          }}
        />
        {clearable && !required && value !== "" ? (
          <Button
            slot={null}
            className="ui-fselect-btn"
            aria-label={`Effacer ${label}`}
            isDisabled={disabled}
            onPress={() => {
              setDraft(null);
              onChange("");
              inputRef.current?.focus();
            }}
          >
            <X size={14} strokeWidth={2} aria-hidden="true" />
          </Button>
        ) : null}
        <Button className="ui-fselect-btn" aria-label={`Afficher les options pour ${label}`}>
          <ChevronDown size={15} strokeWidth={1.85} aria-hidden="true" />
        </Button>
      </Group>
      {description ? (
        <Text slot="description" className="ui-fselect-desc">
          {description}
        </Text>
      ) : null}
      <FieldError className="ui-fselect-error" />
      {name && !disabled ? <input type="hidden" name={name} value={selected ? value : ""} /> : null}
      <Popover className="ui-fselect-popover" placement="bottom start" offset={6}>
        <ListBox
          className="ui-fselect-listbox"
          {...(testIdPrefix ? { "data-testid": `${testIdPrefix}-listbox` } : {})}
          renderEmptyState={() => (
            <span className="ui-fselect-empty">
              {loading
                ? "Chargement des choix…"
                : options.length === 0
                  ? emptyMessage
                  : "Aucun résultat pour cette recherche."}
            </span>
          )}
        >
          {(option: FilterableSelectOption) => (
            <ListBoxItem
              id={option.value}
              textValue={option.label}
              className="ui-fselect-option"
              isDisabled={option.disabled === true}
              {...(testIdPrefix
                ? {
                    "data-testid": `${testIdPrefix}-option-${option.value
                      .toLowerCase()
                      .replace(/[^a-z0-9._:-]+/g, "-")}`,
                  }
                : {})}
            >
              {({ isSelected }) => (
                <div className="ui-fselect-option-inner">
                  <div className="ui-fselect-option-main">
                    <div className="ui-fselect-option-head">
                      {option.leadingIcon ? (
                        <span className="ui-fselect-leading" aria-hidden="true">
                          {option.leadingIcon}
                        </span>
                      ) : null}
                      <Text slot="label" className="ui-fselect-option-label">
                        {option.label}
                      </Text>
                      {option.badge ? (
                        <span
                          className="ui-fselect-badge"
                          data-tone={option.badgeTone ?? "default"}
                        >
                          {option.badge}
                        </span>
                      ) : null}
                    </div>
                    {option.description ? (
                      <Text slot="description" className="ui-fselect-option-desc">
                        {option.description}
                      </Text>
                    ) : null}
                    {renderOptionExtras ? renderOptionExtras(option) : null}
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
          )}
        </ListBox>
      </Popover>
    </ComboBox>
  );
}
