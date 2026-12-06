// SPDX-License-Identifier: Apache-2.0

import { useEffect, useState } from "react";
import {
  readShortcutModePreference,
  readThemePreference,
  readUiScalePreference,
  UI_PREFERENCES_CHANGED_EVENT,
  writeShortcutModePreference,
  writeThemePreference,
  writeUiScalePreference,
  type SpaceShortcutMode,
  type ThemePreference,
  type UiScalePercent,
} from "../../ipc/uiPreferences";

export function DisplaySettings() {
  const [themePref, setThemePref] = useState<ThemePreference>(
    () => readThemePreference() ?? "system",
  );
  const [shortcutMode, setShortcutMode] = useState<SpaceShortcutMode>(() =>
    readShortcutModePreference(),
  );
  const [uiScale, setUiScale] = useState<UiScalePercent>(() => readUiScalePreference());

  useEffect(() => {
    const syncPreferences = (): void => {
      setThemePref(readThemePreference() ?? "system");
      setShortcutMode(readShortcutModePreference());
      setUiScale(readUiScalePreference());
    };
    window.addEventListener(UI_PREFERENCES_CHANGED_EVENT, syncPreferences);
    window.addEventListener("storage", syncPreferences);
    return () => {
      window.removeEventListener(UI_PREFERENCES_CHANGED_EVENT, syncPreferences);
      window.removeEventListener("storage", syncPreferences);
    };
  }, []);

  return (
    <section
      className="panel-card space-panel"
      aria-label="Accessibilité, taille du texte et raccourcis"
    >
      <div className="panel-header">
        <div>
          <h3 className="panel-title">Affichage et raccourcis</h3>
          <p className="space-subtitle">
            Ces préférences s’appliquent immédiatement à cet appareil.
          </p>
        </div>
      </div>

      <div className="space-form-grid">
        <label className="space-field">
          <span>Thème de l&apos;interface</span>
          <select
            aria-label="Thème de l'interface"
            className="control-input"
            value={themePref}
            onChange={(e) => {
              const v = e.currentTarget.value;
              if (v === "light" || v === "dark" || v === "system") {
                setThemePref(v);
                writeThemePreference(v);
              }
            }}
          >
            <option value="system">Système (automatique)</option>
            <option value="light">Clair</option>
            <option value="dark">Sombre</option>
          </select>
        </label>

        <label className="space-field">
          <span>Taille du texte de l&apos;interface</span>
          <select
            aria-label="Taille du texte de l'interface"
            className="control-input"
            value={String(uiScale)}
            onChange={(e) => {
              const parsed = Number(e.currentTarget.value);
              if (parsed === 100 || parsed === 125 || parsed === 150 || parsed === 200) {
                setUiScale(parsed);
                writeUiScalePreference(parsed);
              }
            }}
          >
            <option value="100">100 % (taille par défaut)</option>
            <option value="125">125 %</option>
            <option value="150">150 %</option>
            <option value="200">200 %</option>
          </select>
        </label>

        <label className="space-field">
          <span>Raccourcis clavier des espaces</span>
          <select
            aria-label="Raccourcis clavier des espaces"
            className="control-input"
            value={shortcutMode}
            onChange={(e) => {
              const v = e.currentTarget.value;
              if (v === "single_key" || v === "alt_modifier" || v === "disabled") {
                setShortcutMode(v);
                writeShortcutModePreference(v);
              }
            }}
          >
            <option value="single_key">Touches 1 à 0</option>
            <option value="alt_modifier">Alt + touches 1 à 0</option>
            <option value="disabled">Désactivés</option>
          </select>
        </label>
      </div>
    </section>
  );
}
