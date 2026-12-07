import { render } from "@testing-library/react";
import { App } from "../App";
import { I18nProvider } from "../i18n/I18n";
import { SessionProvider } from "../session/Session";
import type { FetchFn } from "../api/client";
import "../screens";

export function renderApp(fetch: FetchFn) {
  localStorage.clear();
  return render(
    <I18nProvider lang="ar">
      <SessionProvider fetch={fetch}>
        <App />
      </SessionProvider>
    </I18nProvider>,
  );
}
