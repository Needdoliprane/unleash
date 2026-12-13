// SPDX-License-Identifier: Apache-2.0
import { useCallback, useMemo, useState } from "react";
import { Button, Dialog, Modal, ModalOverlay } from "react-aria-components";
import {
  ArrowRight,
  Cpu,
  GitCompare,
  PlusCircle,
  Search,
  ShieldCheck,
  Sparkles,
} from "lucide-react";
import { type Destination, destinations, destinationLabel } from "./ShellNavigation";
import { ShellIcon } from "./ShellIcon";
import { TechnicalDetails } from "./ui/TechnicalDetails";
import { getSpaceDefinition, PARITY_GROUPS } from "../spaces/registry";
import type { ThemeMode } from "../ipc/types";

export function CommandPalette({
  theme,
  readOnly = false,
  selectSpace,
  closePalette,
  onCreate,
  onSwitchModel,
  onAddProvider,
  onCreateWorkflow,
  onOpenSecurityGuard,
  onOpenDiffTerminal,
}: {
  theme: ThemeMode;
  readOnly?: boolean;
  selectSpace: (id: Destination) => void;
  closePalette: () => void;
  onCreate: () => void;
  onSwitchModel?: () => void;
  onAddProvider?: () => void;
  onCreateWorkflow?: () => void;
  onOpenSecurityGuard?: () => void;
  onOpenDiffTerminal?: () => void;
}) {
  const focusSearch = useCallback((input: HTMLInputElement | null) => {
    input?.focus();
  }, []);
  const [paletteQuery, setPaletteQuery] = useState("");
  const [selectedIndex, setSelectedIndex] = useState(0);

  const filteredPaletteGroups = useMemo(() => {
    const needle = paletteQuery.trim().toLowerCase().replace(/[éèê]/g, "e");
    if (!needle) {
      return [];
    }
    return PARITY_GROUPS.filter((group) => {
      const normalizedTitle = group.title.toLowerCase().replace(/[éèê]/g, "e");
      return (
        group.id.toLowerCase().includes(needle) ||
        normalizedTitle.includes(needle) ||
        group.spaceId.toLowerCase().includes(needle) ||
        group.operations.some((op) => op.operation.toLowerCase().includes(needle)) ||
        (group.id === "PAR-OVERVIEW-01" &&
          (needle.includes("creer projet") || needle.includes("nouveau projet")))
      );
    }).slice(0, 12);
  }, [paletteQuery]);

  const visibleDestinations = useMemo(
    () =>
      destinations.filter((id) => {
        if (id === "chat" || id === "automations" || id === "connectors")
          return destinationLabel(id).toLowerCase().includes(paletteQuery.trim().toLowerCase());
        const s = getSpaceDefinition(id);
        const q = paletteQuery.trim().toLowerCase();
        return (
          !q ||
          destinationLabel(id).toLowerCase().includes(q) ||
          s.description.toLowerCase().includes(q) ||
          s.parityGroupIds.some((pid) => pid.toLowerCase().includes(q))
        );
      }),
    [paletteQuery],
  );

  const clampedIndex =
    visibleDestinations.length > 0 ? Math.min(selectedIndex, visibleDestinations.length - 1) : 0;

  return (
    <ModalOverlay
      className="palette-backdrop"
      data-theme={theme}
      isOpen
      onOpenChange={(open) => {
        if (!open) {
          closePalette();
        }
      }}
      isDismissable
    >
      <Modal className="palette-modal" data-theme={theme}>
        <Dialog aria-label="Palette de commandes OVPT Unleash">
          <div
            data-theme={theme}
            className="palette-dialog panel-card ui-palette-2026"
            data-testid="command-palette-dialog"
          >
            <div className="ui-palette-search-bar">
              <Search
                size={18}
                strokeWidth={1.85}
                className="ui-palette-search-icon"
                aria-hidden="true"
              />
              <label className="sr-only" htmlFor="palette-search-input">
                Filtrer un espace ou une action
              </label>
              <input
                id="palette-search-input"
                ref={focusSearch}
                type="search"
                className="ui-palette-input"
                placeholder="Aller à un espace ou lancer une action…"
                value={paletteQuery}
                onKeyDown={(event) => {
                  if (event.nativeEvent.isComposing) return;
                  if (event.key === "ArrowDown" && visibleDestinations.length > 0) {
                    event.preventDefault();
                    setSelectedIndex((prev) => (prev + 1) % visibleDestinations.length);
                  } else if (event.key === "ArrowUp" && visibleDestinations.length > 0) {
                    event.preventDefault();
                    setSelectedIndex(
                      (prev) =>
                        (prev - 1 + visibleDestinations.length) % visibleDestinations.length,
                    );
                  } else if (event.key === "Enter") {
                    const target = visibleDestinations[clampedIndex] ?? visibleDestinations[0];
                    if (target) {
                      event.preventDefault();
                      selectSpace(target);
                      closePalette();
                    }
                  }
                }}
                onChange={(e) => {
                  setPaletteQuery(e.currentTarget.value);
                  setSelectedIndex(0);
                }}
              />
              <Button className="ui-palette-esc" onPress={closePalette}>
                <span>Fermer</span>
                <kbd>Échap</kbd>
              </Button>
            </div>

            <div className="ui-palette-body">
              <h2 className="sr-only">Palette de commandes et espaces</h2>
              <div className="palette-section">
                <h3 className="ui-palette-section-title">Actions rapides</h3>
                <div className="space-shortcuts">
                  {!readOnly ? (
                    <Button
                      className="control-button ui-palette-dest"
                      data-testid="command-palette-model-switch"
                      onPress={() => {
                        if (onSwitchModel) {
                          onSwitchModel();
                        } else {
                          selectSpace("chat");
                        }
                        closePalette();
                      }}
                    >
                      <Cpu size={15} strokeWidth={1.85} aria-hidden="true" />
                      <span>Changer de modèle…</span>
                    </Button>
                  ) : null}
                  {!readOnly && onAddProvider ? (
                    <Button
                      className="control-button ui-palette-dest"
                      onPress={() => {
                        onAddProvider();
                        closePalette();
                      }}
                    >
                      <PlusCircle size={15} strokeWidth={1.85} aria-hidden="true" />
                      <span>Ajouter un fournisseur IA</span>
                    </Button>
                  ) : null}
                  {!readOnly && onCreateWorkflow ? (
                    <Button
                      className="control-button ui-palette-dest"
                      onPress={() => {
                        onCreateWorkflow();
                        closePalette();
                      }}
                    >
                      <Sparkles size={15} strokeWidth={1.85} aria-hidden="true" />
                      <span>Nouveau workflow guidé</span>
                    </Button>
                  ) : null}
                  {onOpenDiffTerminal ? (
                    <Button
                      className="control-button ui-palette-dest"
                      onPress={() => {
                        onOpenDiffTerminal();
                        closePalette();
                      }}
                    >
                      <GitCompare size={15} strokeWidth={1.85} aria-hidden="true" />
                      <span>Ouvrir Diff &amp; Terminal</span>
                    </Button>
                  ) : null}
                  {onOpenSecurityGuard ? (
                    <Button
                      className="control-button ui-palette-dest"
                      onPress={() => {
                        onOpenSecurityGuard();
                        closePalette();
                      }}
                    >
                      <ShieldCheck size={15} strokeWidth={1.85} aria-hidden="true" />
                      <span>Sécurité &amp; approbations</span>
                    </Button>
                  ) : null}
                </div>
              </div>
              <div className="palette-section">
                {visibleDestinations.length > 0 && (
                  <h3 className="ui-palette-section-title">Destinations</h3>
                )}
                <div className="space-shortcuts">
                  {visibleDestinations.map((id, idx) => (
                    <Button
                      key={id}
                      className={
                        idx === clampedIndex
                          ? "control-button ui-palette-dest ui-palette-dest-active"
                          : "control-button ui-palette-dest"
                      }
                      onPress={() => {
                        selectSpace(id);
                        closePalette();
                      }}
                    >
                      <ShellIcon name={id} />
                      <span>{destinationLabel(id)}</span>
                    </Button>
                  ))}
                </div>
              </div>

              <div className="palette-section">
                {filteredPaletteGroups.length > 0 && (
                  <h3 className="ui-palette-section-title">Actions et commandes disponibles</h3>
                )}
                {!filteredPaletteGroups.length && !visibleDestinations.length && (
                  <p role="status" className="ui-palette-empty">
                    Aucune commande correspondante.
                  </p>
                )}
                {filteredPaletteGroups.length > 0 ? (
                  <ul className="space-list">
                    {filteredPaletteGroups.map((group) => (
                      <li key={group.id} className="space-list-row ui-palette-command-row">
                        <div className="ui-palette-command-info">
                          <strong>{group.title}</strong>
                          <TechnicalDetails
                            title="Détails techniques"
                            entries={[
                              { label: "Groupe", value: group.id, copyable: true },
                              {
                                label: "Opérations",
                                value: group.operations.map((op) => op.operation).join(", "),
                              },
                            ]}
                          />
                        </div>
                        <Button
                          className="control-button"
                          onPress={() => {
                            selectSpace(group.spaceId);
                            if (!readOnly && group.id === "PAR-OVERVIEW-01") {
                              onCreate();
                            }
                            closePalette();
                          }}
                        >
                          <span>Aller à {getSpaceDefinition(group.spaceId).label}</span>
                          <ArrowRight size={14} strokeWidth={1.85} aria-hidden="true" />
                        </Button>
                      </li>
                    ))}
                  </ul>
                ) : null}
              </div>
            </div>

            <footer className="ui-palette-footer" aria-hidden="true">
              <span>
                <kbd>↑</kbd> <kbd>↓</kbd> naviguer
              </span>
              <span>
                <kbd>↵</kbd> ouvrir
              </span>
              <span>
                <kbd>Échap</kbd> fermer
              </span>
            </footer>
          </div>
        </Dialog>
      </Modal>
    </ModalOverlay>
  );
}
