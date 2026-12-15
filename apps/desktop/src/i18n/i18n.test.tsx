import { act, render, screen } from "@testing-library/react";
import { describe, expect, it } from "vitest";
import { ar } from "./ar";
import { en } from "./en";
import { I18nProvider, translate, useI18n } from "./I18n";

describe("dictionaries", () => {
  it("have the same keys and no empty values", () => {
    expect(Object.keys(en).sort()).toEqual(Object.keys(ar).sort());
    for (const v of [...Object.values(ar), ...Object.values(en)]) expect(v.trim()).not.toBe("");
  });

  it("translate by language", () => {
    expect(translate("ar", "login.submit")).toBe("دخول");
    expect(translate("en", "login.submit")).toBe("Sign in");
  });
});

function Probe() {
  const { t, toggleLang, dir } = useI18n();
  return (
    <button onClick={toggleLang} data-dir={dir}>
      {t("login.submit")}
    </button>
  );
}

describe("I18nProvider", () => {
  it("starts in Arabic RTL and toggles to English LTR on the document", () => {
    localStorage.clear();
    render(
      <I18nProvider>
        <Probe />
      </I18nProvider>,
    );
    expect(document.documentElement.dir).toBe("rtl");
    expect(document.documentElement.lang).toBe("ar");
    act(() => screen.getByRole("button").click());
    expect(screen.getByRole("button")).toHaveTextContent("Sign in");
    expect(document.documentElement.dir).toBe("ltr");
    expect(localStorage.getItem("erp.lang")).toBe("en");
  });
});
