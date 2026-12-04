// SPDX-License-Identifier: Apache-2.0
import { useEffect, useLayoutEffect, useMemo, useRef, type ReactNode } from "react";
import type { ThemeMode } from "../ipc/types";
import type { WorkspaceChoice } from "../ipc/projectContext";
import type { ProjectSummaryItem } from "../spaces/shared";
import { SmartField } from "./SmartField";
import { ShellIcon } from "./ShellIcon";

type Props = {
  projects: readonly ProjectSummaryItem[];
  workspaces: readonly WorkspaceChoice[];
  projectId: string | null;
  workspace: WorkspaceChoice | null;
  onSelect: (projectId: string, workspace: WorkspaceChoice | null) => void;
  onCreate: () => void;
  onMenu: () => void;
  navExpanded: boolean;
  onPalette: () => void;
  theme: ThemeMode;
  onTheme: () => void;
  status: string;
  statusClass: string;
  diagnostics: ReactNode;
  projectsError: boolean;
  workspacesError: boolean;
  liveStatus: string;
};

export function TopBar(props: Props) {
  const { projects, workspaces, projectId, workspace } = props;
  const bar = useRef<HTMLElement>(null);
  const connection = useRef<HTMLDetailsElement>(null);
  useEffect(() => {
    const details = connection.current;
    function closeOnEscape(event: KeyboardEvent) {
      if (event.key === "Escape" && details?.open) {
        details.open = false;
        details.querySelector("summary")?.focus();
      }
    }
    details?.addEventListener("keydown", closeOnEscape);
    return () => details?.removeEventListener("keydown", closeOnEscape);
  }, []);
  useLayoutEffect(() => {
    const element = bar.current;
    if (!element || typeof ResizeObserver === "undefined") return;
    const observer = new ResizeObserver(() => {
      element.parentElement?.style.setProperty(
        "--shell-header-height",
        String(element.offsetHeight) + "px",
      );
    });
    observer.observe(element);
    return () => {
      observer.disconnect();
    };
  }, []);
  const options = useMemo(
    () =>
      projects.flatMap((project) => [
        {
          value: "project/" + project.id,
          label: project.name,
          description: "Projet",
          keywords: [project.id],
        },
        ...workspaces
          .filter((ws) => ws.projectId === project.id)
          .map((ws) => ({
            value: "workspace/" + ws.id,
            label: ws.rootPath.split(/[\\/]/).filter(Boolean).at(-1) ?? ws.rootPath,
            description: [
              project.name,
              ws.rootPath,
              ws.status === "retired" ? "Retiré" : ws.status === "stale" ? "À actualiser" : null,
            ]
              .filter(Boolean)
              .join(" · "),
            keywords: [ws.id, project.name, ws.rootPath],
          })),
      ]),
    [projects, workspaces],
  );

  return (
    <header ref={bar} className="top-header project-topbar">
      <div className="shell-identity">
        <button
          type="button"
          className="shell-icon-button"
          aria-label="Menu de navigation"
          aria-expanded={props.navExpanded}
          aria-controls={props.navExpanded ? "shell-navigation" : undefined}
          onClick={props.onMenu}
        >
          <ShellIcon name="menu" />
        </button>
        <h1 className="brand-title">
          <span>OVPT</span> Unleash
        </h1>
      </div>
      <div className="shell-context">
        <span className="shell-context-kind" aria-hidden="true">
          {workspace ? "Espace" : "Projet"}
        </span>
        <SmartField
          label="Projet ou espace de travail"
          hideLabel
          placeholder="Choisir un projet"
          options={options}
          value={workspace ? "workspace/" + workspace.id : projectId ? "project/" + projectId : ""}
          onValueChange={(value) => {
            const selected = workspaces.find((ws) => "workspace/" + ws.id === value);
            if (selected) props.onSelect(selected.projectId, selected);
            else {
              const project = projects.find((p) => "project/" + p.id === value);
              if (project) props.onSelect(project.id, null);
            }
          }}
          emptyMessage={
            props.projectsError ? "Liste des projets indisponible" : "Aucun projet correspondant"
          }
        />
        <button
          type="button"
          className="shell-icon-button"
          aria-label="Nouveau projet"
          title="Nouveau projet"
          onClick={props.onCreate}
        >
          <ShellIcon name="plus" />
        </button>
      </div>
      <div className="shell-tools">
        <button
          type="button"
          aria-label="Palette de commandes (Ctrl+K)"
          title="Palette de commandes (Ctrl+K)"
          className="shell-icon-button"
          onClick={props.onPalette}
        >
          <ShellIcon name="palette" />
        </button>
        <details ref={connection} className="connection-popover">
          <summary
            aria-label={"État du daemon · " + props.status}
            title={"Connexion locale · " + props.status}
          >
            <span
              className={props.statusClass}
              aria-live="polite"
              data-testid="connection-status-badge"
            >
              Connexion locale · {props.status}
            </span>
          </summary>
          <section className="connection-detail" aria-label="Détails de connexion">
            <strong>Daemon local</strong>
            <span>État · {props.status}</span>
            <code>unleash.ipc.v2</code>
            {props.diagnostics}
            {props.workspacesError && (
              <span>
                Catalogue des espaces indisponible ou incomplet. Le dernier choix est conservé.
              </span>
            )}
          </section>
        </details>
        <button
          type="button"
          className="shell-icon-button"
          data-testid="theme-toggle"
          aria-label={
            props.theme === "light" ? "Activer le thème sombre" : "Activer le thème clair"
          }
          onClick={props.onTheme}
        >
          <ShellIcon name={props.theme === "light" ? "moon" : "sun"} />
        </button>
      </div>
      <span className="sr-only" role="status" aria-live="polite" data-testid="app-live-status">
        {props.liveStatus}
      </span>
    </header>
  );
}
