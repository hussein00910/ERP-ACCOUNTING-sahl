import { screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { acct, fakeServer, type FakeServerOptions } from "../../test/fakeServer";
import { renderApp } from "../../test/renderApp";

const CHART = [
  acct("1", "الأصول", "asset", null, false),
  acct("1101", "الصندوق", "asset", "1", true, { name_en: "Cash" }),
  acct("1102", "البنك", "asset", "1", true),
  acct("41", "المبيعات", "revenue", null, true, { name_en: "Sales" }),
];

let clicked: HTMLAnchorElement[] = [];

beforeEach(() => {
  clicked = [];
  URL.createObjectURL = vi.fn(() => "blob:test");
  URL.revokeObjectURL = vi.fn();
  vi.spyOn(HTMLAnchorElement.prototype, "click").mockImplementation(function (this: HTMLAnchorElement) {
    clicked.push(this);
  });
});
afterEach(() => vi.restoreAllMocks());

async function login(opts: FakeServerOptions) {
  const srv = fakeServer(opts);
  const user = userEvent.setup();
  renderApp(srv.fetch);
  await user.type(screen.getByLabelText("اسم المستخدم"), "admin");
  await user.type(screen.getByLabelText("كلمة المرور"), "secret-password");
  await user.click(screen.getByRole("button", { name: /دخول/ }));
  await screen.findByRole("button", { name: "ميزان المراجعة" });
  return { srv, user };
}

async function openTrial(user: ReturnType<typeof userEvent.setup>) {
  await user.click(screen.getByRole("button", { name: "ميزان المراجعة" }));
  return screen.findByRole("table");
}

describe("trial balance", () => {
  it("shows balances, totals and the balanced state, and filters by date", async () => {
    const { srv, user } = await login({ accounts: CHART });
    // Post an entry through the journal screen, as a user would.
    await user.click(screen.getByRole("button", { name: "قيد يومية" }));
    await user.type(await screen.findByLabelText("الحساب 1"), "1101");
    await user.type(screen.getByLabelText("مدين 1"), "1150.50");
    await user.type(screen.getByLabelText("الحساب 2"), "41");
    await user.type(screen.getByLabelText("دائن 2"), "1150.50");
    await user.clear(screen.getByLabelText("التاريخ"));
    await user.type(screen.getByLabelText("التاريخ"), "2026-03-01");
    await user.click(screen.getByRole("button", { name: /ترحيل القيد/ }));
    await screen.findByText(/رُحِّل القيد رقم/);

    const table = await openTrial(user);
    await waitFor(() => expect(within(table).getByText("الصندوق")).toBeInTheDocument());
    const cash = within(table).getByText("الصندوق").closest("tr")!;
    expect(cash).toHaveTextContent("1,150.50");
    expect(screen.getByTestId("tb-total-debit")).toHaveTextContent("1,150.50");
    expect(screen.getByTestId("tb-total-credit")).toHaveTextContent("1,150.50");
    expect(screen.getByTestId("tb-state")).toHaveTextContent("الميزان متوازن");

    // Before the entry's date there is nothing to show.
    await user.type(screen.getByLabelText("حتى تاريخ"), "2026-02-28");
    await user.click(screen.getByRole("button", { name: /^عرض$/ }));
    expect(await screen.findByText("لا توجد قيود مرحّلة حتى هذا التاريخ")).toBeInTheDocument();
    expect(srv.calls.at(-1)!.path).toBe("/reports/trial-balance");
    expect(screen.getByText(/2026-02-28/)).toBeInTheDocument();
    expect(screen.getByTestId("tb-total-debit")).toHaveTextContent("0.00");
  });

  it("hides accounts whose balance nets to zero on request", async () => {
    const { user } = await login({ accounts: CHART });
    await user.click(screen.getByRole("button", { name: "قيد يومية" }));
    await user.type(await screen.findByLabelText("الحساب 1"), "1101");
    await user.type(screen.getByLabelText("مدين 1"), "100");
    await user.type(screen.getByLabelText("الحساب 2"), "41");
    await user.type(screen.getByLabelText("دائن 2"), "100");
    await user.click(screen.getByRole("button", { name: /ترحيل القيد/ }));
    await user.click(await screen.findByRole("button", { name: /عكس هذا القيد/ }));
    const dialog = await screen.findByRole("dialog");
    await user.click(within(dialog).getByRole("button", { name: /عكس قيد/ }));
    await within(dialog).findByText(/رُحِّل القيد العكسي رقم/);
    await user.click(within(dialog).getByRole("button", { name: /إغلاق/ }));

    const table = await openTrial(user);
    await waitFor(() => expect(within(table).getByText("الصندوق").closest("tr")).toHaveClass("zero"));
    expect(screen.getByTestId("tb-state")).toHaveTextContent("الميزان متوازن");
    await user.click(screen.getByLabelText("إخفاء الحسابات الصفرية"));
    expect(within(table).queryByText("الصندوق")).not.toBeInTheDocument();
    expect(within(table).getByText("لا توجد قيود مرحّلة حتى هذا التاريخ")).toBeInTheDocument();
  });

  it("exports PDF and Excel with the server's file name and the shown date", async () => {
    const { srv, user } = await login({ accounts: CHART });
    await openTrial(user);
    await user.click(screen.getByRole("button", { name: /تصدير PDF/ }));
    expect(await screen.findByRole("status")).toHaveTextContent("trial-balance-all.pdf");
    expect(clicked).toHaveLength(1);
    expect(clicked[0]!.download).toBe("trial-balance-all.pdf");
    expect(URL.createObjectURL).toHaveBeenCalledOnce();

    // Typing a date without pressing "show" does not change what gets exported.
    await user.type(screen.getByLabelText("حتى تاريخ"), "2026-05-31");
    await user.click(screen.getByRole("button", { name: /تصدير Excel/ }));
    await waitFor(() => expect(clicked).toHaveLength(2));
    expect(clicked[1]!.download).toBe("trial-balance-all.xlsx");
    expect(srv.calls.filter((c) => c.path === "/reports/trial-balance")).toHaveLength(3);
  });

  it("reports a save failure even when the error is a plain string", async () => {
    const { user } = await login({ accounts: CHART });
    await openTrial(user);
    // Tauri plugin rejections are plain strings, not Error objects.
    vi.mocked(HTMLAnchorElement.prototype.click).mockImplementationOnce(() => {
      throw "disk full";
    });
    await user.click(screen.getByRole("button", { name: /تصدير PDF/ }));
    expect(await screen.findByRole("alert")).toHaveTextContent("تعذّر حفظ الملف: disk full");
  });

  it("asks the server for the report in the interface language", async () => {
    const calls: string[] = [];
    const srv = fakeServer({ accounts: CHART });
    const spy: typeof srv.fetch = (input, init) => {
      calls.push(input);
      return srv.fetch(input, init);
    };
    const user = userEvent.setup();
    renderApp(spy);
    await user.type(screen.getByLabelText("اسم المستخدم"), "admin");
    await user.type(screen.getByLabelText("كلمة المرور"), "secret-password");
    await user.click(screen.getByRole("button", { name: /دخول/ }));
    await user.click(await screen.findByRole("button", { name: "ميزان المراجعة" }));
    await screen.findByRole("table");
    await user.type(screen.getByLabelText("حتى تاريخ"), "2026-05-31");
    await user.click(screen.getByRole("button", { name: /^عرض$/ }));
    await screen.findByText(/2026-05-31/);
    await user.click(screen.getByRole("button", { name: /تصدير PDF/ }));
    await waitFor(() => expect(clicked).toHaveLength(1));
    expect(calls.at(-1)).toMatch(/\/reports\/trial-balance\?as_of=2026-05-31&format=pdf&lang=ar$/);
    expect(clicked[0]!.download).toBe("trial-balance-2026-05-31.pdf");
  });

  it("disables export without reports.export", async () => {
    const { user } = await login({ accounts: CHART, permissions: ["reports.read"] });
    await openTrial(user);
    expect(screen.getByRole("button", { name: /تصدير PDF/ })).toBeDisabled();
    expect(screen.getAllByText("ليست لديك صلاحية تصدير التقارير").length).toBeGreaterThan(0);
  });

  it("shows a permission message when reports cannot be read", async () => {
    const { srv, user } = await login({ accounts: CHART, permissions: ["journal.post"] });
    await user.click(screen.getByRole("button", { name: "ميزان المراجعة" }));
    expect(await screen.findByText("ليست لديك صلاحية عرض التقارير")).toBeInTheDocument();
    expect(srv.calls.some((c) => c.path === "/reports/trial-balance")).toBe(false);
  });
});
