import React from "react";
import ReactDOM from "react-dom/client";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { WebsocketProvider } from "@/lib/socket";
import { Router } from "@/router";
import { setAuthUrl, setSupporterUrl, ThemeProvider } from "mogh_ui";
import { themeAdditionalColors } from "@/lib/color";
import { Notifications } from "@mantine/notifications";
import { clearLocalDrafts } from "@/lib/utils";
import { clearStaleViewKeys } from "@/lib/tabs";
import i18n, { initI18n } from "@/lib/i18n";
import { I18nextProvider } from "react-i18next";

import "@mantine/core/styles.css";
// ‼️ import extra package styles after core package styles
import "@mantine/notifications/styles.css";
import "@mantine/spotlight/styles.css";
// Import local css after to avoid mantine default body color flash.
import "./index.scss";
// Import mogh_ui scss
import "mogh_ui/index.scss";

// Monaco is configured for Komodo (`@/monaco`) when the first editor
// mounts (components/monaco-editor.tsx), not here: every session
// downloaded Monaco and the Action editor's declarations.

// Drafts are stored under their user (`useLocalDraft`). The ones stored
// before that don't tell whose they are: drop them rather than show them
// to whoever signs in.
clearLocalDrafts({ unscopedOnly: true });

// Tab views are remembered per page kind now: drop the per entity keys
// earlier versions left (one per container, swarm task, Stack, ...).
try {
  clearStaleViewKeys(localStorage);
} catch {
  // storage unavailable
}

export const KOMODO_BASE_URL =
  import.meta.env.VITE_KOMODO_HOST || location.origin;
const client = new QueryClient({
  defaultOptions: { queries: { retry: false } },
});

setAuthUrl(KOMODO_BASE_URL + "/auth");
setSupporterUrl(KOMODO_BASE_URL + "/supporter");
initI18n();

ReactDOM.createRoot(document.getElementById("root") as HTMLElement).render(
  <React.StrictMode>
    <QueryClientProvider client={client}>
      <WebsocketProvider>
        <I18nextProvider i18n={i18n}>
          <ThemeProvider additionalColors={themeAdditionalColors()}>
            <Router />
            <Notifications />
          </ThemeProvider>
        </I18nextProvider>
      </WebsocketProvider>
    </QueryClientProvider>
  </React.StrictMode>,
);
