import { StrictMode } from "react";
import { createRoot } from "react-dom/client";
import { App } from "./App";
import { I18nProvider } from "./i18n/I18n";
import { SessionProvider } from "./session/Session";
import { desktopFetch } from "./lib/download";
import "./styles.css";
// Screens register themselves on import.
import "./screens";

// Inside the desktop app every request goes through Tauri's HTTP plugin; in a browser this is undefined.
const fetch = await desktopFetch();

createRoot(document.getElementById("root")!).render(
  <StrictMode>
    <I18nProvider>
      <SessionProvider fetch={fetch}>
        <App />
      </SessionProvider>
    </I18nProvider>
  </StrictMode>,
);
