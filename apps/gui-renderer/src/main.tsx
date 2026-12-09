// SPDX-License-Identifier: Apache-2.0
import { StrictMode } from "react";
import { I18nProvider } from "react-aria-components";
import { createRoot } from "react-dom/client";
import { App } from "./App";
import { ToastProvider } from "./components/ui/ToastProvider";
import "./styles/tokens.css";
import "./styles/tailwind.css";
import "./styles/app.css";
import "./styles/shell.css";
import "./styles/ui2026.css";

const rootElement = document.getElementById("root");
if (!rootElement) {
  throw new Error("Élément racine #root introuvable dans index.html");
}

createRoot(rootElement).render(
  <StrictMode>
    <I18nProvider locale="fr-FR">
      <ToastProvider>
        <App />
      </ToastProvider>
    </I18nProvider>
  </StrictMode>,
);
