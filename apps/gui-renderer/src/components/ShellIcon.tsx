// SPDX-License-Identifier: Apache-2.0
// Pictogrammes de navigation unifiés (lucide-react, 16px, trait 1.75).

import {
  BarChart3,
  BookOpen,
  FolderGit2,
  GitBranch,
  Layers,
  LayoutDashboard,
  Menu,
  MessageSquare,
  MessagesSquare,
  Moon,
  Network,
  Plug,
  Plus,
  Search,
  SlidersHorizontal,
  Sun,
  TerminalSquare,
  Zap,
} from "lucide-react";

export type ShellIconName =
  | "chat"
  | "overview"
  | "workflows"
  | "automations"
  | "agents"
  | "conversations"
  | "activity"
  | "knowledge"
  | "reports"
  | "skills"
  | "connectors"
  | "workspaces"
  | "settings"
  | "menu"
  | "palette"
  | "sun"
  | "moon"
  | "plus";

const SHARED_PROPS = {
  size: 16,
  strokeWidth: 1.75,
  "aria-hidden": true as const,
  focusable: "false" as const,
};

export function ShellIcon({ name, className }: { name: ShellIconName; className?: string }) {
  switch (name) {
    case "chat":
      return <MessageSquare {...SHARED_PROPS} className={className} />;
    case "overview":
      return <LayoutDashboard {...SHARED_PROPS} className={className} />;
    case "workflows":
      return <GitBranch {...SHARED_PROPS} className={className} />;
    case "automations":
      return <Zap {...SHARED_PROPS} className={className} />;
    case "agents":
      return <Network {...SHARED_PROPS} className={className} />;
    case "conversations":
      return <MessagesSquare {...SHARED_PROPS} className={className} />;
    case "activity":
      return <TerminalSquare {...SHARED_PROPS} className={className} />;
    case "knowledge":
      return <BookOpen {...SHARED_PROPS} className={className} />;
    case "reports":
      return <BarChart3 {...SHARED_PROPS} className={className} />;
    case "skills":
      return <Layers {...SHARED_PROPS} className={className} />;
    case "connectors":
      return <Plug {...SHARED_PROPS} className={className} />;
    case "workspaces":
      return <FolderGit2 {...SHARED_PROPS} className={className} />;
    case "settings":
      return <SlidersHorizontal {...SHARED_PROPS} className={className} />;
    case "menu":
      return <Menu {...SHARED_PROPS} className={className} />;
    case "palette":
      return <Search {...SHARED_PROPS} className={className} />;
    case "sun":
      return <Sun {...SHARED_PROPS} className={className} />;
    case "moon":
      return <Moon {...SHARED_PROPS} className={className} />;
    case "plus":
      return <Plus {...SHARED_PROPS} className={className} />;
  }
}
