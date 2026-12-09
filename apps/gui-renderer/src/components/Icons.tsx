// SPDX-License-Identifier: Apache-2.0

import {
  AlertTriangle,
  ArrowUp,
  ArrowUpRight,
  Check,
  ChevronDown,
  Cloud,
  Command,
  CornerDownRight,
  Diamond,
  HardDrive,
  Menu,
  Plus,
  RefreshCw,
  Terminal,
  X,
} from "lucide-react";

export type IconName =
  | "menu"
  | "plus"
  | "arrow-up"
  | "arrow-up-right"
  | "chevron-down"
  | "close"
  | "dot"
  | "local"
  | "cloud"
  | "diamond"
  | "command"
  | "terminal"
  | "corner-down-right"
  | "check"
  | "alert"
  | "refresh";

const ICON_PROPS = {
  size: 16,
  strokeWidth: 1.75,
  "aria-hidden": true as const,
  focusable: "false" as const,
};

export function Icon({ name, className }: { name: IconName; className?: string }) {
  switch (name) {
    case "menu":
      return <Menu {...ICON_PROPS} className={className} />;
    case "plus":
      return <Plus {...ICON_PROPS} className={className} />;
    case "arrow-up":
      return <ArrowUp {...ICON_PROPS} className={className} />;
    case "arrow-up-right":
      return <ArrowUpRight {...ICON_PROPS} className={className} />;
    case "chevron-down":
      return <ChevronDown {...ICON_PROPS} className={className} />;
    case "close":
      return <X {...ICON_PROPS} className={className} />;
    case "local":
      return <HardDrive {...ICON_PROPS} className={className} />;
    case "cloud":
      return <Cloud {...ICON_PROPS} className={className} />;
    case "diamond":
      return <Diamond {...ICON_PROPS} className={className} />;
    case "command":
      return <Command {...ICON_PROPS} className={className} />;
    case "terminal":
      return <Terminal {...ICON_PROPS} className={className} />;
    case "corner-down-right":
      return <CornerDownRight {...ICON_PROPS} className={className} />;
    case "check":
      return <Check {...ICON_PROPS} className={className} />;
    case "alert":
      return <AlertTriangle {...ICON_PROPS} className={className} />;
    case "refresh":
      return <RefreshCw {...ICON_PROPS} className={className} />;
    case "dot":
      return (
        <svg
          aria-hidden="true"
          focusable="false"
          viewBox="0 0 16 16"
          width={12}
          height={12}
          className={className}
        >
          <circle cx="8" cy="8" r="4" fill="currentColor" />
        </svg>
      );
  }
}
