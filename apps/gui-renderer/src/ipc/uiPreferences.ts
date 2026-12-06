// SPDX-License-Identifier: Apache-2.0

import type { ThemeMode } from "./types";

export type SpaceShortcutMode = "single_key" | "alt_modifier" | "disabled";
export type UiScalePercent = 100 | 125 | 150 | 200;
export type ThemePreference = ThemeMode | "system";

const SHORTCUT_MODE_KEY = "unleash.gui.shortcutMode";
const UI_SCALE_KEY = "unleash.gui.uiScale";
export const THEME_PREFERENCE_KEY = "unleash.gui.theme";
export const UI_PREFERENCES_CHANGED_EVENT = "unleash:preferences-changed";

export function readSystemDarkPreference(): boolean {
  if (typeof window === "undefined" || typeof window.matchMedia !== "function") {
    return false;
  }
  try {
    return window.matchMedia("(prefers-color-scheme: dark)").matches;
  } catch {
    return false;
  }
}

export function readThemePreference(): ThemePreference | null {
  if (typeof window === "undefined") {
    return null;
  }
  try {
    const raw = window.localStorage.getItem(THEME_PREFERENCE_KEY);
    if (raw === "light" || raw === "dark" || raw === "system") {
      return raw;
    }
  } catch {
    return null;
  }
  return null;
}

export function writeThemePreference(theme: ThemePreference): void {
  if (typeof window === "undefined") {
    return;
  }
  try {
    window.localStorage.setItem(THEME_PREFERENCE_KEY, theme);
    window.dispatchEvent(new CustomEvent(UI_PREFERENCES_CHANGED_EVENT));
  } catch {
    // Stockage local indisponible
  }
}

export function resolveThemePreference(
  preference: ThemePreference | null,
  systemDark = readSystemDarkPreference(),
): ThemeMode {
  if (preference === "light" || preference === "dark") {
    return preference;
  }
  return systemDark ? "dark" : "light";
}

export function readShortcutModePreference(): SpaceShortcutMode {
  if (typeof window === "undefined") {
    return "single_key";
  }
  try {
    const raw = window.localStorage.getItem(SHORTCUT_MODE_KEY);
    if (raw === "alt_modifier" || raw === "disabled" || raw === "single_key") {
      return raw;
    }
  } catch {
    return "single_key";
  }
  return "single_key";
}

export function writeShortcutModePreference(mode: SpaceShortcutMode): void {
  if (typeof window === "undefined") {
    return;
  }
  try {
    window.localStorage.setItem(SHORTCUT_MODE_KEY, mode);
    window.dispatchEvent(new CustomEvent(UI_PREFERENCES_CHANGED_EVENT));
  } catch {
    // Stockage local indisponible
  }
}

export function readUiScalePreference(): UiScalePercent {
  if (typeof window === "undefined") {
    return 100;
  }
  try {
    const raw = window.localStorage.getItem(UI_SCALE_KEY);
    if (raw === "125") return 125;
    if (raw === "150") return 150;
    if (raw === "200") return 200;
  } catch {
    return 100;
  }
  return 100;
}

export function writeUiScalePreference(scale: UiScalePercent): void {
  if (typeof window === "undefined") {
    return;
  }
  try {
    window.localStorage.setItem(UI_SCALE_KEY, String(scale));
    window.dispatchEvent(new CustomEvent(UI_PREFERENCES_CHANGED_EVENT));
  } catch {
    // Stockage local indisponible
  }
}
