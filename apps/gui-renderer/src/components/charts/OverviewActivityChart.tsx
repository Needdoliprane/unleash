// SPDX-License-Identifier: Apache-2.0

import { Bar, BarChart, CartesianGrid, Tooltip, XAxis, YAxis } from "recharts";
import { ChartFrame } from "./ChartFrame";
import {
  CHART_TOOLTIP_ITEM_STYLE,
  CHART_TOOLTIP_LABEL_STYLE,
  CHART_TOOLTIP_STYLE,
  prefersReducedMotion,
} from "./chartHelpers";

export type OverviewChartDatum = {
  readonly label: string;
  readonly count: number;
  readonly tone: "primary" | "success" | "indigo" | "amber";
};

const TONE_FILL: Record<OverviewChartDatum["tone"], string> = {
  primary: "var(--chart-series-primary)",
  success: "var(--color-success)",
  indigo: "var(--chart-series-indigo)",
  amber: "var(--chart-series-amber)",
};

export function OverviewActivityChart({
  data,
  qualifiedModels,
  totalModels,
}: {
  readonly data: readonly OverviewChartDatum[];
  readonly qualifiedModels: number;
  readonly totalModels: number;
}) {
  const animate = !prefersReducedMotion();
  const totalEntities = data.reduce((sum, item) => sum + item.count, 0);
  const chartData = data.map((entry) => ({
    label: entry.label,
    count: entry.count,
    fill: TONE_FILL[entry.tone],
  }));

  return (
    <figure
      className="ui-chart-card"
      data-testid="overview-activity-chart"
      aria-label={`Répartition de l’activité : ${data.map((d) => `${d.label} ${String(d.count)}`).join(", ")}`}
    >
      <div className="ui-chart-header">
        <div>
          <span className="ui-chart-kicker">Activité de l’espace</span>
          <div className="ui-chart-metric-row">
            <strong className="ui-chart-metric-value">{totalEntities}</strong>
            <span className="ui-chart-metric-unit">éléments suivis</span>
          </div>
        </div>
        <span className="ui-chart-pill">
          {qualifiedModels}/{totalModels} modèles prêts
        </span>
      </div>

      <ChartFrame height={176} defaultWidth={340}>
        {({ width, height }) => (
          <BarChart
            width={width}
            height={height}
            data={chartData}
            margin={{ top: 8, right: 8, left: -18, bottom: 0 }}
          >
            <CartesianGrid strokeDasharray="3 3" vertical={false} stroke="var(--color-border)" />
            <XAxis
              dataKey="label"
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
              formatter={(val) => [String(val ?? 0), "Total"]}
              contentStyle={CHART_TOOLTIP_STYLE}
              labelStyle={CHART_TOOLTIP_LABEL_STYLE}
              itemStyle={CHART_TOOLTIP_ITEM_STYLE}
            />
            <Bar
              dataKey="count"
              radius={[6, 6, 0, 0]}
              maxBarSize={42}
              isAnimationActive={animate}
            />
          </BarChart>
        )}
      </ChartFrame>

      <figcaption className="ui-chart-legend">
        {data.map((entry) => (
          <span key={entry.label} className="ui-chart-legend-item">
            <span className={`ui-chart-dot ui-chart-dot-${entry.tone}`} aria-hidden="true" />
            {entry.label} : {entry.count}
          </span>
        ))}
      </figcaption>
    </figure>
  );
}
