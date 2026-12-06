// SPDX-License-Identifier: Apache-2.0

import { useMemo, useRef, useState } from "react";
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
import { Icon } from "./Icons";
import "./smartField.css";

export interface SmartFieldOption {
  readonly value: string;
  readonly label: string;
  readonly description?: string | undefined;
  readonly keywords?: readonly string[] | undefined;
}

interface SmartFieldProps {
  readonly label: string;
  readonly options: readonly SmartFieldOption[];
  readonly value: string;
  readonly onValueChange: (value: string) => void;
  readonly onInputChange?: (text: string) => void;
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
  readonly allowCustomValue?: boolean;
  readonly emptyMessage?: string;
  readonly emptyAction?: { readonly label: string; readonly onPress: () => void };
}

/**
 * Displays human labels while preserving supplied reference values. A search draft never
 * changes a selected reference. Use allowCustomValue only for fields that accept free text.
 */
export function SmartField({
  label,
  options,
  value,
  onValueChange,
  onInputChange,
  id,
  name,
  className,
  placeholder,
  description,
  hideLabel = false,
  disabled = false,
  loading = false,
  required = false,
  clearable = false,
  allowCustomValue = false,
  emptyMessage = "Aucun choix disponible.",
  emptyAction,
}: SmartFieldProps) {
  const { contains } = useFilter({ sensitivity: "base" });
  const inputRef = useRef<HTMLInputElement>(null);
  const [draft, setDraft] = useState<{ value: string; text: string } | null>(null);
  const editText = draft?.value === value ? draft.text : null;
  const query = editText?.trim() ?? "";
  const selected = options.find((option) => option.value === value);
  const committedText = selected?.label ?? (allowCustomValue ? value : "");
  const inputValue = editText ?? committedText;
  // Restoring the selected label on Escape should not reopen the suggestion list.
  const menuTrigger = editText === null ? "manual" : "input";
  const matches = useMemo(() => {
    if (query === "") return options;
    return options.filter((option) =>
      [option.label, option.description ?? "", ...(option.keywords ?? [])].some((text) =>
        contains(text, query),
      ),
    );
  }, [options, query, contains]);

  function updateText(text: string) {
    onInputChange?.(text);
    if (allowCustomValue && text !== selected?.label) {
      setDraft({ value: text, text });
      onValueChange(text);
    } else {
      setDraft({ value, text });
    }
  }

  return (
    <ComboBox
      {...(id ? { id } : {})}
      className={className ? `smart-field ${className}` : "smart-field"}
      items={matches}
      inputValue={inputValue}
      value={selected?.value ?? null}
      onChange={(selectedValue) => {
        if (typeof selectedValue === "string" && selectedValue !== value) {
          onValueChange(selectedValue);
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
      allowsCustomValue={allowCustomValue}
      allowsEmptyCollection
      menuTrigger={menuTrigger}
      validate={({ value: selection }) =>
        required && !allowCustomValue && selection === null
          ? "Choisissez une valeur dans la liste."
          : null
      }
    >
      <Label className={hideLabel ? "sr-only" : "smart-field-label"}>{label}</Label>
      <Group className="smart-field-control">
        <Input
          ref={inputRef}
          className="smart-field-input"
          placeholder={placeholder ?? "Rechercher…"}
          onChange={(event) => {
            updateText(event.currentTarget.value);
          }}
        />
        {clearable && !required && value !== "" ? (
          <Button
            slot={null}
            className="smart-field-button"
            aria-label={`Effacer ${label}`}
            isDisabled={disabled}
            onPress={() => {
              setDraft(null);
              onValueChange("");
              inputRef.current?.focus();
            }}
          >
            <Icon name="close" />
          </Button>
        ) : null}
        <Button className="smart-field-button" aria-label="Afficher les choix">
          <span className="smart-field-chevron" aria-hidden="true" />
        </Button>
      </Group>
      {description ? (
        <Text slot="description" className="smart-field-description">
          {description}
        </Text>
      ) : null}
      <FieldError className="smart-field-error" />
      {name && !disabled ? (
        <input type="hidden" name={name} value={allowCustomValue || selected ? value : ""} />
      ) : null}
      {emptyAction && !loading && options.length === 0 ? (
        <Button
          slot={null}
          className="smart-field-empty-action"
          isDisabled={disabled}
          onPress={emptyAction.onPress}
        >
          {emptyAction.label}
        </Button>
      ) : null}
      <Popover className="smart-field-popover" placement="bottom start" offset={4}>
        <ListBox
          className="smart-field-options"
          renderEmptyState={() => (
            <span className="smart-field-empty">
              {loading ? "Chargement…" : options.length === 0 ? emptyMessage : "Aucun résultat."}
            </span>
          )}
        >
          {(option: SmartFieldOption) => (
            <ListBoxItem className="smart-field-option" id={option.value} textValue={option.label}>
              <Text slot="label">{option.label}</Text>
              {option.description ? (
                <Text slot="description" className="smart-field-option-description">
                  {option.description}
                </Text>
              ) : null}
            </ListBoxItem>
          )}
        </ListBox>
      </Popover>
    </ComboBox>
  );
}
