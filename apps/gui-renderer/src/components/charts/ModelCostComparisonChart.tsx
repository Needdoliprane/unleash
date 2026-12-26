// SPDX-License-Identifier: Apache-2.0

import { Bar, BarChart, CartesianGrid, Tooltip, XAxis, YAxis } from "recharts";
import { placementBadgeLabel, type ProviderProfileRow } from "../../ipc/providerProfileViews";
import { useRuntimeContext } from "../../ipc/runtimeContext";
import { estimateModelUsdPerMillion } from "../ui/modelCatalog";
import { resolveSovereigntyTier } from "../ui/PlacementBadge";
import { ChartFrame } from "./ChartFrame";
import {
  CHART_TOOLTIP_ITEM_STYLE,
  CHART_TOOLTIP_LABEL_STYLE,
  CHART_TOOLTIP_STYLE,
  prefersReducedMotion,
} from "./chartHelpers";

type CostRow = {
  readonly model: string;
  readonly fullName?: string;
  readonly placement?: string;
  readonly inputUsd: number;
  readonly outputUsd: number;
  readonly tier: "local" | "self_hosted" | "cloud";
};

const CLOUD_REFERENCE_BARS: readonly CostRow[] = [
  { model: "Gemini Flash (réf.)", inputUsd: 0.15, outputUsd: 0.6, tier: "cloud" },
  { model: "GPT-6 Luna (réf.)", inputUsd: 0.4, outputUsd: 1.6, tier: "cloud" },
  { model: "Claude Haiku (réf.)", inputUsd: 0.8, outputUsd: 4.0, tier: "cloud" },
];

const REFERENCE_COMPARISON: readonly CostRow[] = [
  { model: "Modèle local", inputUsd: 0, outputUsd: 0, tier: "local" },
  ...CLOUD_REFERENCE_BARS,
];

function compactModelChartLabel(modelId: string): string {
  const lower = modelId.toLowerCase();
  if (lower.includes("nemotron-3.5")) return "Nemotron 3.5";
  if (lower.startsWith("claude-haiku-4-5")) return "Haiku 4.5";
  if (lower.startsWith("claude-haiku")) return "Claude Haiku";
  if (lower.startsWith("qwen2.5-coder")) return "Qwen2.5 Coder";
  if (modelId.length <= 14) return modelId;
  return `${modelId.slice(0, 12)}…`;
}

export function ModelCostComparisonChart({
  profiles = [],
}: {
  readonly profiles?: readonly ProviderProfileRow[];
}) {
  const animate = !prefersReducedMotion();
  const runtime = useRuntimeContext();
  const localOnly = runtime.localOnlyEnforced;

  const activeProfiles = profiles.filter((p) => p.subjectStatus !== "revoked");
  const profileRows: CostRow[] = activeProfiles.map((profile) => {
    const tier = resolveSovereigntyTier(profile.placementClass, profile.dataLocality) ?? "local";
    const est = estimateModelUsdPerMillion(profile.model, tier);
    const shortName = compactModelChartLabel(profile.model);
    return {
      model: shortName,
      fullName: profile.model,
      placement: placementBadgeLabel(profile.placementClass, profile.dataLocality) ?? "Non précisé",
      inputUsd: est.input,
      outputUsd: est.output,
      tier,
    };
  });

  const allLocalZero =
    profileRows.length > 0 && profileRows.every((r) => r.inputUsd === 0 && r.outputUsd === 0);
  const withReferences = allLocalZero && !localOnly;
  const rows: CostRow[] =
    profileRows.length === 0
      ? localOnly
        ? [{ model: "Modèle local", inputUsd: 0, outputUsd: 0, tier: "local" }]
        : [...REFERENCE_COMPARISON]
      : withReferences
        ? [...profileRows.slice(0, 3), ...CLOUD_REFERENCE_BARS]
        : profileRows.slice(0, 6);

  const needsKey = new Set(rows.map((row) => row.model)).size !== rows.length;
  const chartRows = rows.map((row, index) => ({
    ...row,
    tick: needsKey ? "M" + String(index + 1) : row.model,
  }));
  const freeCount = profileRows.filter((r) => r.inputUsd === 0 && r.outputUsd === 0).length;

  return (
    <figure
      className="ui-chart-card ui-chart-card-compact"
      data-testid="model-cost-chart"
      aria-label="Comparatif des coûts indicatifs par million de jetons selon les modèles"
    >
      <div className="ui-chart-header">
        <div>
          <span className="ui-chart-kicker">Comparatif coût / consommation (USD / 1M jetons)</span>
          <div className="ui-chart-metric-row">
            <strong className="ui-chart-metric-value">
              {profileRows.length === 0 || allLocalZero
                ? "0,00 $"
                : `${String(freeCount)} / ${String(profileRows.length)}`}
            </strong>
            <span className="ui-chart-metric-unit">
              {allLocalZero
                ? localOnly
                  ? "sans frais API cloud (mode souverain)"
                  : "en local vs modèles cloud de référence"
                : profileRows.length > 0
                  ? "modèles locaux ou internes sans frais API"
                  : localOnly
                    ? "en local (mode souverain)"
                    : "en local (références cloud affichées)"}
            </span>
          </div>
        </div>
        <span className="ui-chart-pill">Entrée vs Sortie</span>
        {profileRows.length > rows.length - (withReferences ? CLOUD_REFERENCE_BARS.length : 0) ? (
          <span className="ui-chart-caption">
            {withReferences
              ? "Graphique limité aux trois premiers profils."
              : "Graphique limité aux six premiers profils."}
          </span>
        ) : null}
      </div>

      <ChartFrame height={184} defaultWidth={360}>
        {({ width, height }) => (
          <BarChart
            width={width}
            height={height}
            data={chartRows}
            margin={{ top: 10, right: 12, left: 6, bottom: 14 }}
          >
            <CartesianGrid strokeDasharray="3 3" vertical={false} stroke="var(--color-border)" />
            <XAxis
              dataKey="tick"
              interval={0}
              padding={{ left: 8, right: 8 }}
              tickMargin={6}
              tick={{ fill: "var(--color-text-secondary)", fontSize: 10 }}
              axisLine={false}
              tickLine={false}
            />
            <YAxis
              tick={{ fill: "var(--color-text-secondary)", fontSize: 11 }}
              axisLine={false}
              tickLine={false}
              unit="$"
              width={48}
            />
            <Tooltip
              cursor={{ fill: "var(--color-surface-subtle)", opacity: 0.6 }}
              contentStyle={CHART_TOOLTIP_STYLE}
              labelStyle={CHART_TOOLTIP_LABEL_STYLE}
              itemStyle={CHART_TOOLTIP_ITEM_STYLE}
            />
            <Bar
              dataKey="inputUsd"
              name="Entrée (USD/1M)"
              fill="var(--chart-series-indigo)"
              radius={[4, 4, 0, 0]}
              maxBarSize={26}
              isAnimationActive={animate}
            />
            <Bar
              dataKey="outputUsd"
              name="Sortie (USD/1M)"
              fill="var(--chart-series-primary)"
              radius={[4, 4, 0, 0]}
              maxBarSize={26}
              isAnimationActive={animate}
            />
          </BarChart>
        )}
      </ChartFrame>

      {needsKey ? (
        <div style={{ overflowX: "auto" }}>
          <table>
            <caption>Tarifs indicatifs en USD / 1M jetons</caption>
            <thead>
              <tr>
                <th scope="col">Repère</th>
                <th scope="col">Modèle</th>
                <th scope="col">Placement</th>
                <th scope="col">Entrée</th>
                <th scope="col">Sortie</th>
              </tr>
            </thead>
            <tbody>
              {chartRows.map((row) => (
                <tr key={row.tick}>
                  <th scope="row">{row.tick}</th>
                  <td style={{ overflowWrap: "anywhere" }}>{row.fullName ?? row.model}</td>
                  <td>{row.placement ?? "Référence"}</td>
                  <td>{row.inputUsd.toLocaleString("fr-FR", { maximumFractionDigits: 8 })}</td>
                  <td>{row.outputUsd.toLocaleString("fr-FR", { maximumFractionDigits: 8 })}</td>
                </tr>
              ))}
            </tbody>
          </table>
        </div>
      ) : null}
      <figcaption className="ui-chart-legend">
        <span className="ui-chart-legend-item">
          <span className="ui-chart-dot ui-chart-dot-indigo" aria-hidden="true" />
          Jetons d’entrée
        </span>
        <span className="ui-chart-legend-item">
          <span className="ui-chart-dot ui-chart-dot-primary" aria-hidden="true" />
          Jetons de sortie
        </span>
      </figcaption>
    </figure>
  );
}
