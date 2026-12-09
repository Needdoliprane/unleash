// SPDX-License-Identifier: Apache-2.0

import { Cloud, HardDrive, Server, ShieldCheck } from "lucide-react";
import {
  placementBadgeLabel,
  tlsBadgeLabel,
  type ProviderDataLocality,
  type ProviderPlacementClass,
  type ProviderTlsSummary,
} from "../../ipc/providerProfileViews";

export type SovereigntyTier = "local" | "self_hosted" | "cloud";

export function resolveSovereigntyTier(
  placementClass: ProviderPlacementClass | null,
  dataLocality: ProviderDataLocality | null,
): SovereigntyTier | null {
  if (placementClass === "local_loopback") return "local";
  if (placementClass === "self_hosted_private") return "self_hosted";
  if (placementClass === "external_cloud") return "cloud";
  if (dataLocality === "local_only") return "local";
  if (dataLocality === "approved_remote") return "cloud";
  return null;
}

export function PlacementBadge({
  placementClass,
  dataLocality,
}: {
  readonly placementClass: ProviderPlacementClass | null;
  readonly dataLocality: ProviderDataLocality | null;
}) {
  const label = placementBadgeLabel(placementClass, dataLocality);
  const tier = resolveSovereigntyTier(placementClass, dataLocality);
  if (!label || !tier) return null;

  return (
    <span className="ui-placement-badge" data-tier={tier}>
      {tier === "local" ? (
        <HardDrive size={12} strokeWidth={2} aria-hidden="true" />
      ) : tier === "self_hosted" ? (
        <Server size={12} strokeWidth={2} aria-hidden="true" />
      ) : (
        <Cloud size={12} strokeWidth={2} aria-hidden="true" />
      )}
      <span>{label}</span>
    </span>
  );
}

export function TlsSecurityBadge({ tls }: { readonly tls: ProviderTlsSummary | null }) {
  const label = tlsBadgeLabel(tls);
  if (!label) return null;
  return (
    <span className="ui-tls-badge">
      <ShieldCheck size={12} strokeWidth={2} aria-hidden="true" />
      <span>{label}</span>
    </span>
  );
}
