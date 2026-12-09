// SPDX-License-Identifier: Apache-2.0

export function prefersReducedMotion(): boolean {
  if (typeof window === "undefined" || typeof window.matchMedia !== "function") {
    return true;
  }
  return window.matchMedia("(prefers-reduced-motion: reduce)").matches;
}

export const CHART_TOOLTIP_STYLE = {
  backgroundColor: "var(--surface-elevated)",
  border: "1px solid var(--color-control-border)",
  borderRadius: "10px",
  color: "var(--color-text-primary)",
  boxShadow: "var(--shadow-overlay)",
  fontSize: "0.8125rem",
  padding: "8px 12px",
} as const;

export const CHART_TOOLTIP_LABEL_STYLE = {
  color: "var(--color-text-primary)",
  fontWeight: 600,
  marginBottom: "2px",
} as const;

export const CHART_TOOLTIP_ITEM_STYLE = {
  color: "var(--color-text-primary)",
  padding: 0,
} as const;
