// SPDX-License-Identifier: Apache-2.0
import { useCallback, useMemo, useState } from "react";
import { Button, Dialog, Modal, ModalOverlay } from "react-aria-components";
import { type Destination, destinations, destinationLabel } from "./ShellNavigation";
import { ShellIcon } from "./ShellIcon";
import { getSpaceDefinition, PARITY_GROUPS } from "../spaces/registry";
import type { ThemeMode } from "../ipc/types";

export function CommandPalette({
  theme,
  selectSpace,
  closePalette,
  onCreate,
}: {
  theme: ThemeMode;
  selectSpace: (id: Destination) => void;
  closePalette: () => void;
  onCreate: () => void;
}) {
  const focusSearch = useCallback((input: HTMLInputElement | null) => {
    input?.focus();
  }, []);
  const [paletteQuery, setPaletteQuery] = useState("");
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
    }).slice(0, 15);
  }, [paletteQuery]);
  const visibleDestinations = destinations.filter((id) => {
    if (id === "chat" || id === "automations" || id === "connectors")
      return destinationLabel(id).toLowerCase().includes(paletteQuery.trim().toLowerCase());
    const s = getSpaceDefinition(id);
    const q = paletteQuery.trim().toLowerCase();
    return (
      !q ||
      destinationLabel(id).toLowerCase().includes(q) ||
      s.description.toLowerCase().includes(q) ||
      s.parityGroupIds.some((id) => id.toLowerCase().includes(q))
    );
  });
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
          <div data-theme={theme} className="palette-dialog panel-card">
            <div className="panel-header">
              <h2 className="panel-title">Palette de commandes et espaces</h2>
              <Button className="control-button" onPress={closePalette}>
                Fermer (Échap)
              </Button>
            </div>
            <label className="space-field">
              <span>Filtrer un espace ou une action</span>
              <input
                ref={focusSearch}
                type="search"
                className="control-input"
                placeholder="Rechercher une destination ou une commande…"
                value={paletteQuery}
                onKeyDown={(event) => {
                  if (
                    event.key === "Enter" &&
                    !event.nativeEvent.isComposing &&
                    visibleDestinations[0]
                  ) {
                    event.preventDefault();
                    selectSpace(visibleDestinations[0]);
                    closePalette();
                  }
                }}
                onChange={(e) => {
                  setPaletteQuery(e.currentTarget.value);
                }}
              />
            </label>
            <div className="palette-section">
              {visibleDestinations.length > 0 && <h3>Destinations</h3>}
              <div className="space-shortcuts">
                {visibleDestinations.map((id) => (
                  <Button
                    key={id}
                    className="control-button"
                    onPress={() => {
                      selectSpace(id);
                      closePalette();
                    }}
                  >
                    <ShellIcon name={id} />
                    {destinationLabel(id)}
                  </Button>
                ))}
              </div>
            </div>
            <div className="palette-section">
              {filteredPaletteGroups.length > 0 && <h3>Actions et commandes disponibles</h3>}
              {!filteredPaletteGroups.length && !visibleDestinations.length && (
                <p role="status">Aucune commande correspondante.</p>
              )}
              <ul className="space-list">
                {filteredPaletteGroups.map((group) => (
                  <li key={group.id} className="space-list-row">
                    <div>
                      <span>{group.title}</span>
                      <details className="space-muted">
                        <summary>Détails techniques</summary>
                        <span className="mono">
                          {group.id} · {group.operations.map((op) => op.operation).join(", ")}
                        </span>
                      </details>
                    </div>
                    <Button
                      className="control-button"
                      onPress={() => {
                        selectSpace(group.spaceId);
                        if (group.id === "PAR-OVERVIEW-01") {
                          onCreate();
                        }
                        closePalette();
                      }}
                    >
                      Aller à {getSpaceDefinition(group.spaceId).label}
                    </Button>
                  </li>
                ))}
              </ul>
            </div>
          </div>
        </Dialog>
      </Modal>
    </ModalOverlay>
  );
}
