// SPDX-License-Identifier: Apache-2.0

import { useEffect, useRef, useState } from "react";
import { Check, Copy } from "lucide-react";
import { useToast } from "./ToastProvider";

export function CopyIdButton({
  value,
  label = "Copier l’ID",
  ariaLabel,
  compact = false,
}: {
  readonly value: string;
  readonly label?: string;
  readonly ariaLabel?: string;
  readonly compact?: boolean;
}) {
  const [copied, setCopied] = useState(false);
  const timerRef = useRef<number | null>(null);
  const { notify } = useToast();

  useEffect(
    () => () => {
      if (timerRef.current !== null) {
        window.clearTimeout(timerRef.current);
      }
    },
    [],
  );

  const handleCopy = async (): Promise<void> => {
    try {
      const clipboard =
        typeof navigator !== "undefined"
          ? (navigator as { clipboard?: { writeText?: (text: string) => Promise<void> } }).clipboard
          : undefined;
      if (clipboard?.writeText) {
        await clipboard.writeText(value);
      } else {
        throw new Error("clipboard_unavailable");
      }
      setCopied(true);
      notify({ title: "Identifiant copié", tone: "success", durationMs: 2200 });
      if (timerRef.current !== null) {
        window.clearTimeout(timerRef.current);
      }
      timerRef.current = window.setTimeout(() => {
        setCopied(false);
      }, 1800);
    } catch {
      notify({
        title: "Copie indisponible",
        description: "Le presse-papiers requiert une connexion sécurisée (HTTPS ou localhost).",
        tone: "attention",
      });
    }
  };

  return (
    <button
      type="button"
      className={compact ? "ui-copy-btn ui-copy-btn-compact" : "ui-copy-btn"}
      aria-label={ariaLabel ?? label}
      onClick={() => {
        void handleCopy();
      }}
    >
      {copied ? (
        <Check size={13} strokeWidth={2} aria-hidden="true" />
      ) : (
        <Copy size={13} strokeWidth={1.85} aria-hidden="true" />
      )}
      <span>{copied ? "Copié" : label}</span>
    </button>
  );
}
