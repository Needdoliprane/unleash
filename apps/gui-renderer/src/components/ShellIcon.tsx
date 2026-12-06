// SPDX-License-Identifier: Apache-2.0
// Pictogrammes de navigation tracés pour Unleash sur une grille de 24 unités.
const paths = {
  chat: "M20 14a3 3 0 0 1-3 3H9l-5 4v-4a3 3 0 0 1-2-3V6a3 3 0 0 1 3-3h12a3 3 0 0 1 3 3z M6 8h10 M6 12h6",
  overview: "M3 3h7v8H3z M14 3h7v5h-7z M3 15h7v6H3z M14 12h7v9h-7z",
  workflows: "M2 9h6v6H2z M16 2h6v6h-6z M16 16h6v6h-6z M8 12h4V5h4 M12 12v7h4",
  automations: "M13 2 4 14h7l-1 8 10-13h-7z",
  agents: "M9 2h6v5H9z M2 17h6v5H2z M16 17h6v5h-6z M12 7v5H5v5 M12 12h7v5",
  conversations: "M3 5h7l2 2h9v13H3z M7 11h10 M7 15h7",
  activity: "M2 4h20v16H2z M6 9l3 3-3 3 M12 15h5",
  knowledge: "M2 4q6-2 10 2 4-4 10-2v14q-6-2-10 2-4-4-10-2z M12 6v14",
  reports: "M4 3h16v18H4z M8 17v-3 M12 17v-6 M16 17V7",
  skills: "m12 2 9 5-9 5-9-5z M3 12l9 5 9-5 M3 17l9 5 9-5",
  connectors: "M7 2v5 M13 2v5 M4 7h12v3a6 6 0 0 1-12 0z M10 16v2a3 3 0 0 0 6 0v-3h4",
  workspaces: "M2 5h8l2 3h10v12H2z",
  settings: "M3 6h7 M14 6h7 M3 17h11 M18 17h3 M10 3v6h4V3z M14 14v6h4v-6z",
  menu: "M3 5h18 M3 12h18 M3 19h18",
  palette: "M16 10a6 6 0 1 1-12 0 6 6 0 0 1 12 0z M15 15l6 6",
  sun: "M16 12a4 4 0 1 1-8 0 4 4 0 0 1 8 0z M12 1v3 M12 20v3 M1 12h3 M20 12h3 M4 4l2 2 M18 18l2 2 M4 20l2-2 M18 6l2-2",
  moon: "M20 15A9 9 0 0 1 9 3a9 9 0 1 0 11 12z",
  plus: "M12 5v14 M5 12h14",
};
export function ShellIcon({ name }: { name: keyof typeof paths }) {
  return (
    <svg
      aria-hidden="true"
      focusable="false"
      viewBox="0 0 24 24"
      width="16"
      height="16"
      fill="none"
      stroke="currentColor"
      strokeWidth="1.75"
      strokeLinecap="round"
      strokeLinejoin="round"
    >
      <path d={paths[name]} />
    </svg>
  );
}
