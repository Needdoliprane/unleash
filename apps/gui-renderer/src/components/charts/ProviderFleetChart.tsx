// SPDX-License-Identifier: Apache-2.0

import { Bar, BarChart, CartesianGrid, Tooltip, XAxis, YAxis } from "recharts";
import type { ProviderProfileRow } from "../../ipc/providerProfileViews";
import { resolveSovereigntyTier } from "../ui/PlacementBadge";
import { ChartFrame } from "./ChartFrame";
import {
  CHART_TOOLTIP_ITEM_STYLE,
  CHART_TOOLTIP_LABEL_STYLE,
  CHART_TOOLTIP_STYLE,
  prefersReducedMotion,
} from "./chartHelpers";

export function ProviderFleetChart({
  profiles,
  qualifiedReferences,
}: {
  readonly profiles: readonly ProviderProfileRow[];
  readonly qualifiedReferences?: ReadonlySet<string>;
}) {
  const animate = !prefersReducedMotion();
  let localReady = 0;
  let localPending = 0;
  let selfHostedReady = 0;
  let selfHostedPending = 0;
  let cloudReady = 0;
  let cloudPending = 0;

  for (const profile of profiles) {
    const tier = resolveSovereigntyTier(profile.placementClass, profile.dataLocality) ?? "local";
    const isReady =
      profile.qualification === "qualified" ||
      profile.qualification === "ready" ||
      (qualifiedReferences?.has(profile.reference) ?? false);
    if (tier === "local") {
      if (isReady) localReady += 1;
      else localPending += 1;
    } else if (tier === "self_hosted") {
      if (isReady) selfHostedReady += 1;
      else selfHostedPending += 1;
    } else {
      if (isReady) cloudReady += 1;
      else cloudPending += 1;
    }
  }

  const totalReady = localReady + selfHostedReady + cloudReady;
  const totalSovereign = localReady + localPending + selfHostedReady + selfHostedPending;
  const sovereignPct =
    profiles.length > 0 ? Math.round((totalSovereign / profiles.length) * 100) : 0;

  const data = [
    { tier: "Locaux", ready: localReady, pending: localPending },
    { tier: "Auto-hébergés", ready: selfHostedReady, pending: selfHostedPending },
    { tier: "Cloud", ready: cloudReady, pending: cloudPending },
  ];

  return (
    <figure
      className="ui-chart-card ui-chart-card-compact"
      data-testid="provider-fleet-chart"
      aria-label={`Flotte de ${String(profiles.length)} profils IA : ${String(totalReady)} prêts, ${String(sovereignPct)} pour cent souverains`}
    >
      <div className="ui-chart-header">
        <div>
          <span className="ui-chart-kicker">Souveraineté &amp; qualification de la flotte IA</span>
          <div className="ui-chart-metric-row">
            <strong className="ui-chart-metric-value">
              {totalReady} / {profiles.length}
            </strong>
            <span className="ui-chart-metric-unit">profils qualifiés</span>
          </div>
        </div>
        <span className="ui-chart-pill">{sovereignPct}% local / auto-hébergé</span>
      </div>

      <ChartFrame height={152} defaultWidth={340}>
        {({ width, height }) => (
          <BarChart
            width={width}
            height={height}
            data={data}
            margin={{ top: 8, right: 8, left: -20, bottom: 0 }}
          >
            <CartesianGrid strokeDasharray="3 3" vertical={false} stroke="var(--color-border)" />
            <XAxis
              dataKey="tier"
              tick={{ fill: "var(--color-text-secondary)", fontSize: 12 }}
              axisLine={false}
              tickLine={false}
            />
            <YAxis
              allowDecimals={false}
              tick={{ fill: "var(--color-text-secondary)", fontSize: 11 }}
              axisLine={false}
              tickLine={false}
              width={36}
            />
            <Tooltip
              cursor={{ fill: "var(--color-surface-subtle)", opacity: 0.6 }}
              contentStyle={CHART_TOOLTIP_STYLE}
              labelStyle={CHART_TOOLTIP_LABEL_STYLE}
              itemStyle={CHART_TOOLTIP_ITEM_STYLE}
            />
            <Bar
              dataKey="ready"
              name="Prêts"
              stackId="fleet"
              fill="var(--color-success)"
              radius={[0, 0, 0, 0]}
              maxBarSize={44}
              isAnimationActive={animate}
            />
            <Bar
              dataKey="pending"
              name="À qualifier"
              stackId="fleet"
              fill="var(--chart-series-amber)"
              radius={[6, 6, 0, 0]}
              maxBarSize={44}
              isAnimationActive={animate}
            />
          </BarChart>
        )}
      </ChartFrame>

      <figcaption className="ui-chart-legend">
        <span className="ui-chart-legend-item">
          <span className="ui-chart-dot ui-chart-dot-success" aria-hidden="true" />
          Prêts : {totalReady}
        </span>
        <span className="ui-chart-legend-item">
          <span className="ui-chart-dot ui-chart-dot-amber" aria-hidden="true" />À qualifier :{" "}
          {profiles.length - totalReady}
        </span>
      </figcaption>
    </figure>
  );
}
