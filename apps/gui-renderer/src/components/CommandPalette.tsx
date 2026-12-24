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

  const quickActions = useMemo(() => {
    const items: Array<{
      id: string;
      label: string;
      testId?: string;
      icon: "cpu" | "plus" | "sparkles" | "diff" | "shield";
      run: () => void;
    }> = [];
    if (!readOnly) {
      items.push({
        id: "switch-model",
        label: "Changer de modèle…",
        testId: "command-palette-model-switch",
        icon: "cpu",
        run: () => {
          if (onSwitchModel) {
            onSwitchModel();
          } else {
            selectSpace("chat");
          }
          closePalette();
        },
      });
    }
    if (!readOnly && onAddProvider) {
      items.push({
        id: "add-provider",
        label: "Ajouter un fournisseur IA",
        icon: "plus",
        run: () => {
          onAddProvider();
          closePalette();
        },
      });
    }
    if (!readOnly && onCreateWorkflow) {
      items.push({
        id: "create-workflow",
        label: "Nouveau workflow guidé",
        icon: "sparkles",
        run: () => {
          onCreateWorkflow();
          closePalette();
        },
      });
    }
    if (onOpenDiffTerminal) {
      items.push({
        id: "open-diff-terminal",
        label: "Ouvrir Diff & Terminal",
        icon: "diff",
        run: () => {
          onOpenDiffTerminal();
          closePalette();
        },
      });
    }
    if (onOpenSecurityGuard) {
      items.push({
        id: "open-security-guard",
        label: "Sécurité & approbations",
        icon: "shield",
        run: () => {
          onOpenSecurityGuard();
          closePalette();
        },
      });
    }
    return items;
  }, [
    closePalette,
    onAddProvider,
    onCreateWorkflow,
    onOpenDiffTerminal,
    onOpenSecurityGuard,
    onSwitchModel,
    readOnly,
    selectSpace,
  ]);

  // AUD-P5-UNLEASH-026 : les actions rapides sont déclaratives et incluses en tête de navigation
  // clavier même lorsque la recherche est vide (plus aucune mutation DOM impérative).
  const visibleQuickActions = useMemo(() => {
    const normalize = (value: string) =>
      value
        .normalize("NFD")
        .replace(/\p{Diacritic}/gu, "")
        .trim()
        .toLowerCase();
    const query = normalize(paletteQuery);
    if (!query) return quickActions;
    return quickActions.filter((action) => normalize(action.label).includes(query));
  }, [paletteQuery, quickActions]);

  const destStart = visibleQuickActions.length;
  const groupStart = destStart + visibleDestinations.length;
  const resultCount = groupStart + filteredPaletteGroups.length;
  const clampedIndex = resultCount > 0 ? Math.min(selectedIndex, resultCount - 1) : 0;

  function openGroup(group: (typeof filteredPaletteGroups)[number]) {
    selectSpace(group.spaceId);
    if (!readOnly && group.id === "PAR-OVERVIEW-01") onCreate();
    closePalette();
  }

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
                  if (resultCount === 0) return;
                  if (event.key === "ArrowDown" || event.key === "ArrowUp") {
                    event.preventDefault();
                    const delta = event.key === "ArrowDown" ? 1 : -1;
                    setSelectedIndex((clampedIndex + delta + resultCount) % resultCount);
                  } else if (event.key === "Enter") {
                    event.preventDefault();
                    if (event.repeat) return;
                    const quickAction = visibleQuickActions[clampedIndex];
                    const destination = visibleDestinations[clampedIndex - destStart];
                    const group = filteredPaletteGroups[clampedIndex - groupStart];
                    if (quickAction) {
                      quickAction.run();
                    } else if (destination) {
                      selectSpace(destination);
                      closePalette();
                    } else if (group) {
                      openGroup(group);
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
              {visibleQuickActions.length > 0 ? (
                <div className="palette-section">
                  <h3 className="ui-palette-section-title">Actions rapides</h3>
                  <div className="space-shortcuts quick-actions">
                    {visibleQuickActions.map((action, idx) => (
                      <Button
                        key={action.id}
                        className={
                          idx === clampedIndex
                            ? "control-button ui-palette-dest ui-palette-dest-active"
                            : "control-button ui-palette-dest"
                        }
                        {...(action.testId ? { "data-testid": action.testId } : {})}
                        onPress={action.run}
                      >
                        {action.icon === "cpu" ? (
                          <Cpu size={15} strokeWidth={1.85} aria-hidden="true" />
                        ) : action.icon === "plus" ? (
                          <PlusCircle size={15} strokeWidth={1.85} aria-hidden="true" />
                        ) : action.icon === "sparkles" ? (
                          <Sparkles size={15} strokeWidth={1.85} aria-hidden="true" />
                        ) : action.icon === "diff" ? (
                          <GitCompare size={15} strokeWidth={1.85} aria-hidden="true" />
                        ) : (
                          <ShieldCheck size={15} strokeWidth={1.85} aria-hidden="true" />
                        )}
                        <span>{action.label}</span>
                      </Button>
                    ))}
                  </div>
                </div>
              ) : null}
              <div className="palette-section">
                {visibleDestinations.length > 0 && (
                  <h3 className="ui-palette-section-title">Destinations</h3>
                )}
                <div className="space-shortcuts">
                  {visibleDestinations.map((id, idx) => (
                    <Button
                      key={id}
                      className={
                        idx + destStart === clampedIndex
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
                {resultCount === 0 && (
                  <p role="status" className="ui-palette-empty">
                    Aucune commande correspondante.
                  </p>
                )}
                {filteredPaletteGroups.length > 0 ? (
                  <ul className="space-list">
                    {filteredPaletteGroups.map((group, index) => (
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
                          className={
                            index + groupStart === clampedIndex
                              ? "control-button ui-palette-dest-active"
                              : "control-button"
                          }
                          onPress={() => {
                            openGroup(group);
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
