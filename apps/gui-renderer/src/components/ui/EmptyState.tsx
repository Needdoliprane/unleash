// SPDX-License-Identifier: Apache-2.0

import type { ReactNode } from "react";

export function EmptyState({
  icon,
  title,
  description,
  action,
  compact = false,
}: {
  readonly icon?: ReactNode;
  readonly title: string;
  readonly description?: string;
  readonly action?: ReactNode;
  readonly compact?: boolean;
}) {
  return (
    <div className={compact ? "ui-empty-state ui-empty-state-compact" : "ui-empty-state"}>
      {icon ? (
        <span className="ui-empty-state-icon" aria-hidden="true">
          {icon}
        </span>
      ) : null}
      <div className="ui-empty-state-copy">
        <strong className="ui-empty-state-title">{title}</strong>
        {description ? <p className="ui-empty-state-desc">{description}</p> : null}
      </div>
      {action ? <div className="ui-empty-state-action">{action}</div> : null}
    </div>
  );
}
