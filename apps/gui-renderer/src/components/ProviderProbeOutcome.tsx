// SPDX-License-Identifier: Apache-2.0
import type { LatestProbeOutcome } from "../ipc/providerProfileViews";
import {
  probeOutcomeLabel,
  probePhaseLabel,
  probeReasonLabel,
} from "../ipc/providerProbePresentation";

export function ProviderProbeOutcome({ outcome }: { outcome: LatestProbeOutcome | null }) {
  if (!outcome) return <p className="space-muted provider-outcome">Aucune sonde enregistrée.</p>;
  const reason = probeReasonLabel(outcome.reason);
  return (
    <div className="provider-outcome" data-outcome={outcome.outcome}>
      <p>
        <strong>{probeOutcomeLabel(outcome)}</strong>
        <span> · {probePhaseLabel(outcome.phase)}</span>
      </p>
      {reason ? <p>{reason}</p> : null}
      {outcome.observedAt ? (
        <time dateTime={outcome.observedAt}>
          {new Intl.DateTimeFormat("fr-FR", { dateStyle: "medium", timeStyle: "short" }).format(
            new Date(outcome.observedAt),
          )}
        </time>
      ) : null}
      {outcome.reason ? (
        <details>
          <summary>Motif technique</summary>
          <code>{outcome.reason}</code>
        </details>
      ) : null}
    </div>
  );
}
