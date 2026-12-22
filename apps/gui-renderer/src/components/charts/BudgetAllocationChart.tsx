// SPDX-License-Identifier: Apache-2.0

import { Bar, BarChart, CartesianGrid, Tooltip, XAxis, YAxis } from "recharts";
import { ChartFrame } from "./ChartFrame";
import {
  CHART_TOOLTIP_ITEM_STYLE,
  CHART_TOOLTIP_LABEL_STYLE,
  CHART_TOOLTIP_STYLE,
  prefersReducedMotion,
} from "./chartHelpers";

function formatUsd(amount: number): string {
  return new Intl.NumberFormat("fr-FR", {
    style: "currency",
    currency: "USD",
    minimumFractionDigits: 2,
    maximumFractionDigits: 2,
  }).format(amount);
}

type CategoryTickProps = {
  readonly x?: string | number;
  readonly y?: string | number;
  readonly payload?: { readonly value?: string | number };
};

function SingleLineYAxisTick({ x = 0, y = 0, payload }: CategoryTickProps) {
  return (
    <g transform={`translate(${String(x)},${String(y)})`}>
      <text x={-6} y={0} dy={4} textAnchor="end" fill="var(--color-text-secondary)" fontSize={12}>
        {payload?.value ?? ""}
      </text>
    </g>
  );
}

export function BudgetAllocationChart({
  previewLimitUsd,
  modelPolicyCount,
}: {
  readonly previewLimitUsd: number | null;
  readonly modelPolicyCount: number;
}) {
  const animate = !prefersReducedMotion();
  const baseLimit = previewLimitUsd !== null && previewLimitUsd >= 0 ? previewLimitUsd : 10;
  const isPreview = previewLimitUsd !== null && previewLimitUsd >= 0;

  const data = [
    {
      label: "Alerte (70 %)",
      usd: Number((baseLimit * 0.7).toFixed(2)),
      fill: "var(--color-success)",
    },
    {
      label: "Critique (90 %)",
      usd: Number((baseLimit * 0.9).toFixed(2)),
      fill: "var(--color-attention)",
    },
    {
      label: "Plafond",
      usd: Number(baseLimit.toFixed(2)),
      fill: "var(--chart-series-primary)",
    },
  ];

  return (
    <figure
      className="ui-chart-card ui-chart-card-compact"
      data-testid="budget-allocation-chart"
      aria-label={`Paliers budgétaires sur la base de ${formatUsd(baseLimit)}`}
    >
      <div className="ui-chart-header">
        <div>
          <span className="ui-chart-kicker">
            {isPreview
              ? "Aperçu des paliers du plafond saisi"
              : "Modèle de paliers budgétaires (réf. 10 $)"}
          </span>
          <div className="ui-chart-metric-row">
            <strong className="ui-chart-metric-value">{formatUsd(baseLimit)}</strong>
            <span className="ui-chart-metric-unit">plafond global USD</span>
          </div>
        </div>
        <span className="ui-chart-pill">
          {modelPolicyCount} politique{modelPolicyCount > 1 ? "s" : ""} active
          {modelPolicyCount > 1 ? "s" : ""}
        </span>
      </div>

      <ChartFrame height={148} defaultWidth={320}>
        {({ width, height }) => (
          <BarChart
            width={width}
            height={height}
            data={data}
            layout="vertical"
            margin={{ top: 4, right: 16, left: 0, bottom: 0 }}
          >
            <CartesianGrid strokeDasharray="3 3" horizontal={false} stroke="var(--color-border)" />
            <XAxis
              type="number"
              tickFormatter={(v: number) => `$${String(v)}`}
              tick={{ fill: "var(--color-text-secondary)", fontSize: 11 }}
              axisLine={false}
              tickLine={false}
            />
            <YAxis
              type="category"
              dataKey="label"
              width={120}
              interval={0}
              tick={<SingleLineYAxisTick />}
              axisLine={false}
              tickLine={false}
            />
            <Tooltip
              cursor={{ fill: "var(--color-surface-subtle)", opacity: 0.6 }}
              formatter={(val) => [formatUsd(Number(val ?? 0)), "Montant"]}
              contentStyle={CHART_TOOLTIP_STYLE}
              labelStyle={CHART_TOOLTIP_LABEL_STYLE}
              itemStyle={CHART_TOOLTIP_ITEM_STYLE}
            />
            <Bar dataKey="usd" radius={[0, 6, 6, 0]} barSize={18} isAnimationActive={animate} />
          </BarChart>
        )}
      </ChartFrame>
    </figure>
  );
}
