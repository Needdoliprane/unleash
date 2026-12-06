// SPDX-License-Identifier: Apache-2.0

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

const ICON_PATHS: Readonly<Record<Exclude<IconName, "dot" | "local">, string>> = {
  menu: "M4 6h16 M4 12h16 M4 18h16",
  plus: "M12 5v14 M5 12h14",
  "arrow-up": "M12 19V5 M6 11l6-6 6 6",
  "arrow-up-right": "M7 17 17 7 M8 7h9v9",
  "chevron-down": "M6 9l6 6 6-6",
  close: "M18 6 6 18 M6 6l12 12",
  cloud: "M7 17h10a4 4 0 0 0 .6-7.95A5.5 5.5 0 0 0 7 9.5 3.75 3.75 0 0 0 7 17z",
  diamond: "M12 3 21 12 12 21 3 12z",
  command: "M15 6v12a3 3 0 1 0 3-3H6a3 3 0 1 0 3 3V6a3 3 0 1 0-3 3h12a3 3 0 1 0-3-3z",
  terminal: "M4 17l6-5-6-5 M12 19h8",
  "corner-down-right": "M15 10l5 5-5 5 M4 4v7a4 4 0 0 0 4 4h12",
  check: "M5 13l4 4L19 7",
  alert:
    "M12 9v4 M12 17h.01 M10.29 3.86 1.82 18a2 2 0 0 0 1.71 3h16.94a2 2 0 0 0 1.71-3L13.71 3.86a2 2 0 0 0-3.42 0z",
  refresh: "M21 12a9 9 0 1 1-2.64-6.36 M21 3v6h-6",
};

export function Icon({ name, className }: { name: IconName; className?: string }) {
  return (
    <svg
      aria-hidden="true"
      focusable="false"
      viewBox="0 0 24 24"
      width={16}
      height={16}
      fill="none"
      stroke="currentColor"
      strokeWidth={1.75}
      strokeLinecap="round"
      strokeLinejoin="round"
      className={className}
    >
      {name === "dot" ? (
        <circle cx="12" cy="12" r="4" fill="currentColor" stroke="none" />
      ) : name === "local" ? (
        <>
          <circle cx="12" cy="12" r="8" />
          <circle cx="12" cy="12" r="3" fill="currentColor" stroke="none" />
        </>
      ) : (
        <path d={ICON_PATHS[name]} />
      )}
    </svg>
  );
}
