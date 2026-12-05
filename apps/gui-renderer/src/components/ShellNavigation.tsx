// SPDX-License-Identifier: Apache-2.0
import { useRef, type KeyboardEvent } from "react";
import { Dialog, Modal, ModalOverlay } from "react-aria-components";
import { getSpaceDefinition } from "../spaces/registry";
import type { SpaceId } from "../ipc/types";
import { ShellIcon } from "./ShellIcon";

export type Destination = SpaceId | "chat" | "automations" | "connectors";
const sections: ReadonlyArray<{ title: string; items: readonly Destination[] }> = [
  { title: "Commencer", items: ["chat", "overview"] },
  { title: "Orchestrer", items: ["workflows", "automations", "conversations", "agents"] },
  { title: "Explorer", items: ["knowledge", "activity", "reports"] },
  { title: "Configurer", items: ["skills", "connectors", "workspaces", "settings"] },
];
export const destinations = sections.flatMap((section) => section.items);
export function destinationLabel(id: Destination): string {
  if (id === "chat") return "Poser une question";
  if (id === "activity") return "Activité et terminaux";
  if (id === "automations") return "Automatisations";
  if (id === "connectors") return "Connecteurs";
  return getSpaceDefinition(id).label;
}
export function ShellNavigation({
  active,
  narrow,
  expanded,
  onSelect,
  onClose,
}: {
  active: Destination;
  narrow: boolean;
  expanded: boolean;
  onSelect: (id: Destination) => void;
  onClose: () => void;
}) {
  const tabs = useRef<Partial<Record<Destination, HTMLButtonElement | null>>>({});
  function onKey(event: KeyboardEvent, id: Destination) {
    const index = destinations.indexOf(id);
    const offsets: Record<string, number> = {
      ArrowDown: 1,
      ArrowRight: 1,
      ArrowUp: -1,
      ArrowLeft: -1,
    };
    const delta = offsets[event.key];
    const next =
      event.key === "Home"
        ? 0
        : event.key === "End"
          ? destinations.length - 1
          : delta !== undefined
            ? (index + delta + destinations.length) % destinations.length
            : -1;
    const target = destinations[next];
    if (!target) return;
    event.preventDefault();
    onSelect(target);
    tabs.current[target]?.focus();
  }
  const nav = (
    <nav id="shell-navigation" className="sidebar-nav" aria-label="Espaces principaux OVPT Unleash">
      {narrow && (
        <button className="drawer-close" type="button" onClick={onClose}>
          Fermer le menu
        </button>
      )}
      <div role="tablist" aria-label="Navigation" aria-orientation="vertical" className="nav-list">
        {sections.map((section) => (
          <div key={section.title} className="nav-section" role="presentation">
            <p className="nav-group-title" aria-hidden="true">
              {section.title}
            </p>
            {section.items.map((id) => (
              <button
                key={id}
                id={"space-tab-" + id}
                ref={(el) => {
                  tabs.current[id] = el;
                }}
                role="tab"
                type="button"
                className="nav-button"
                aria-label={destinationLabel(id)}
                title={destinationLabel(id)}
                data-selected={id === active}
                aria-selected={id === active}
                aria-controls={"space-panel-" + id}
                tabIndex={active === id ? 0 : -1}
                onKeyDown={(event) => {
                  onKey(event, id);
                }}
                onClick={() => {
                  onSelect(id);
                  if (narrow) onClose();
                }}
              >
                <ShellIcon name={id} />
                <span>{destinationLabel(id)}</span>
              </button>
            ))}
          </div>
        ))}
      </div>
    </nav>
  );
  if (!narrow) return nav;
  return (
    <ModalOverlay
      className="navigation-backdrop"
      isDismissable
      isOpen={expanded}
      onOpenChange={(open) => {
        if (!open) onClose();
      }}
    >
      <Modal className="navigation-modal">
        <Dialog aria-label="Menu de navigation">{nav}</Dialog>
      </Modal>
    </ModalOverlay>
  );
}
