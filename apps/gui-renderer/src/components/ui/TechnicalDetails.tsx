// SPDX-License-Identifier: Apache-2.0

import type { ReactNode } from "react";
import { ChevronRight, Terminal } from "lucide-react";
import { CopyIdButton } from "./CopyIdButton";

export type TechnicalDetailEntry = {
  readonly label: string;
  readonly value: string | number | null | undefined;
  readonly copyable?: boolean;
  readonly mono?: boolean;
};

export function TechnicalDetails({
  title = "Détails techniques",
  entries = [],
  children,
  className,
  testId,
}: {
  readonly title?: string;
  readonly entries?: readonly TechnicalDetailEntry[];
  readonly children?: ReactNode;
  readonly className?: string;
  readonly testId?: string;
}) {
  const visibleEntries = entries.filter(
    (entry) =>
      entry.value !== null && entry.value !== undefined && String(entry.value).trim() !== "",
  );
  if (visibleEntries.length === 0 && !children) {
    return null;
  }

  return (
    <details
      className={className ? `ui-tech-details ${className}` : "ui-tech-details"}
      data-testid={testId}
    >
      <summary className="ui-tech-details-summary">
        <ChevronRight size={14} strokeWidth={2} className="ui-tech-chevron" aria-hidden="true" />
        <Terminal size={13} strokeWidth={1.85} aria-hidden="true" />
        {title}
      </summary>
      <div className="ui-tech-details-body">
        {visibleEntries.length > 0 ? (
          <ul className="ui-tech-kv">
            {visibleEntries.map((entry) => {
              const stringValue = String(entry.value);
              return (
                <li key={`${entry.label}:${stringValue}`} className="ui-tech-kv-row">
                  <span className="ui-tech-kv-label">{entry.label}</span>
                  <div className="ui-tech-kv-val">
                    {entry.mono !== false ? (
                      <code className="mono ui-tech-value">{stringValue}</code>
                    ) : (
                      <span className="ui-tech-value">{stringValue}</span>
                    )}
                    {entry.copyable ? (
                      <CopyIdButton
                        value={stringValue}
                        label="Copier l’ID"
                        ariaLabel={`Copier ${entry.label}`}
                        compact
                      />
                    ) : null}
                  </div>
                </li>
              );
            })}
          </ul>
        ) : null}
        {children}
      </div>
    </details>
  );
}
