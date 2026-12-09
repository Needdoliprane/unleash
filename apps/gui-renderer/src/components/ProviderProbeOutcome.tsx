// SPDX-License-Identifier: Apache-2.0
import type { LatestProbeOutcome } from "../ipc/providerProfileViews";
import {
  probeOutcomeLabel,
  probePhaseLabel,
  probeReasonLabel,
} from "../ipc/providerProbePresentation";
import { HumanTime } from "./ui/HumanTime";
import { TechnicalDetails } from "./ui/TechnicalDetails";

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
      {outcome.observedAt ? <HumanTime value={outcome.observedAt} /> : null}
      {outcome.reason ? (
        <TechnicalDetails
          title="Motif technique"
          entries={[{ label: "Code", value: outcome.reason }]}
        />
      ) : null}
    </div>
  );
}
