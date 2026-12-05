// SPDX-License-Identifier: Apache-2.0
import { useEffect, useLayoutEffect, useMemo, useRef, type ReactNode } from "react";
import type { ThemeMode } from "../ipc/types";
import type { WorkspaceChoice } from "../ipc/projectContext";
import type { ProjectSummaryItem } from "../spaces/shared";
import { SmartField } from "./SmartField";
import { ShellIcon } from "./ShellIcon";
import "./dashboard.css";

type Props = {
  projects: readonly ProjectSummaryItem[];
  workspaces: readonly WorkspaceChoice[];
  projectId: string | null;
  workspace: WorkspaceChoice | null;
  onSelect: (projectId: string, workspace: WorkspaceChoice | null) => void;
  onCreate: () => void;
  onCreateWorkspace?: () => void;
  gitState?: "clean" | "dirty" | "unknown";
  gitBranch?: string | null;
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
  const projectOptions = useMemo(
    () =>
      projects.map((project) => ({
        value: project.id,
        label: project.name,
        keywords: [project.id],
      })),
    [projects],
  );
  const workspaceOptions = useMemo(
    () => [
      { value: "project-root", label: "Racine du projet", description: "Sans espace sélectionné" },
      ...workspaces
        .filter((item) => item.projectId === projectId)
        .map((item) => ({
          value: item.id,
          label: item.rootPath.split(/[\\/]/).filter(Boolean).at(-1) ?? item.rootPath,
          description:
            item.rootPath +
            (item.status === "retired"
              ? " · Retiré"
              : item.status === "stale"
                ? " · À actualiser"
                : ""),
          keywords: [item.id, item.rootPath],
        })),
    ],
    [projectId, workspaces],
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
      <div className="shell-context shell-context-v2">
        <div className="shell-context-choice">
          <SmartField
            label="Projet actif"
            placeholder="Choisir un projet"
            options={projectOptions}
            value={projectId ?? ""}
            onValueChange={(value) => {
              if (projects.some((item) => item.id === value)) props.onSelect(value, null);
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
        <div className="shell-context-choice">
          <SmartField
            label="Espace de travail"
            options={workspaceOptions}
            value={workspace?.id ?? "project-root"}
            disabled={!projectId}
            onValueChange={(value) => {
              if (!projectId) return;
              if (value === "project-root") props.onSelect(projectId, null);
              else {
                const next = workspaces.find(
                  (item) => item.id === value && item.projectId === projectId,
                );
                if (next) props.onSelect(projectId, next);
              }
            }}
            emptyMessage={
              props.workspacesError
                ? "Catalogue des espaces indisponible"
                : "Aucun espace correspondant"
            }
          />
          {props.onCreateWorkspace && (
            <button
              type="button"
              className="shell-icon-button"
              aria-label="Ajouter un espace de travail"
              title="Ajouter un espace de travail"
              disabled={!projectId}
              onClick={props.onCreateWorkspace}
            >
              <ShellIcon name="plus" />
            </button>
          )}
        </div>
        {(workspace || projectId) && (
          <span
            className="shell-git-status"
            data-state={props.gitState ?? "unknown"}
            title={props.gitBranch ?? undefined}
          >
            <span aria-hidden="true">●</span>
            {props.gitState === "clean"
              ? "Git propre"
              : props.gitState === "dirty"
                ? "Git modifié"
                : "État Git inconnu"}
          </span>
        )}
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
