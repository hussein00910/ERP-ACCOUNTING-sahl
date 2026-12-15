import { screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { describe, expect, it } from "vitest";
import { acct, fakeServer, type FakeServerOptions } from "../../test/fakeServer";
import { renderApp } from "../../test/renderApp";

const CHART = [
  acct("1101", "الصندوق", "asset", null, true),
  acct("31", "رأس المال", "equity", null, true),
  acct("41", "المبيعات", "revenue", null, true),
  acct("51", "الإيجار", "expense", null, true),
];

async function open(title: string, opts: FakeServerOptions = { accounts: CHART }) {
  const srv = fakeServer(opts);
  srv.addEntry("2025-12-31", [["1101", "10000.00", "0.00"], ["31", "0.00", "10000.00"]]);
  const year = new Date().getFullYear();
  srv.addEntry(`${year}-01-05`, [["1101", "2500.00", "0.00"], ["41", "0.00", "2500.00"]]);
  srv.addEntry(`${year}-01-06`, [["51", "4000.00", "0.00"], ["1101", "0.00", "4000.00"]]);
  const user = userEvent.setup();
  renderApp(srv.fetch);
  await user.type(screen.getByLabelText("اسم المستخدم"), "admin");
  await user.type(screen.getByLabelText("كلمة المرور"), "secret-password");
  await user.click(screen.getByRole("button", { name: /دخول/ }));
  const menu = await screen.findByRole("button", { name: "التقارير" });
  await user.click(menu);
  await user.click(await screen.findByRole("menuitem", { name: title }));
  return { srv, user };
}

describe("reports", () => {
  it("account statement: opening balance, running balance, closing balance", async () => {
    const { srv, user } = await open("كشف حساب");
    await user.type(screen.getByLabelText("الحساب"), "1101");
    await user.click(screen.getByRole("button", { name: /عرض/ }));
    const table = await screen.findByRole("table");
    expect(within(table).getByText("الرصيد الافتتاحي").closest("tr")).toHaveTextContent("10,000.00");
    expect(within(table).getAllByRole("row")[2]).toHaveTextContent("12,500.00");
    expect(screen.getByTestId("closing")).toHaveTextContent("8,500.00");
    const call = srv.calls.find((c) => c.path === "/reports/account-statement")!;
    expect(call).toBeDefined();
    await user.click(screen.getByRole("button", { name: /تصدير Excel/ }));
    expect(await screen.findByText(/حُفظ الملف/)).toHaveTextContent("account-statement.xlsx");
  });

  it("account statement asks for an account first", async () => {
    const { srv, user } = await open("كشف حساب");
    await user.click(screen.getByRole("button", { name: /عرض/ }));
    expect(screen.getByRole("alert")).toHaveTextContent("اختر الحساب");
    expect(srv.calls.some((c) => c.path === "/reports/account-statement")).toBe(false);
  });

  it("general ledger lists every account with lines, loaded on open", async () => {
    await open("الأستاذ العام");
    const table = await screen.findByRole("table");
    await waitFor(() => expect(within(table).getAllByText(/الصندوق|المبيعات|الإيجار|رأس المال/).length).toBeGreaterThanOrEqual(4));
  });

  it("income statement shows a net loss when expenses exceed revenue", async () => {
    await open("قائمة الأرباح والخسائر");
    expect(await screen.findByTestId("net-income")).toHaveTextContent("1,500.00");
    expect(screen.getByText("صافي الخسارة")).toBeInTheDocument();
    expect(screen.getByText("إجمالي الإيرادات").closest("tr")).toHaveTextContent("2,500.00");
  });

  it("balance sheet balances assets against liabilities, equity and the period result", async () => {
    await open("الميزانية العمومية");
    expect(await screen.findByTestId("total-le")).toHaveTextContent("8,500.00");
    expect(screen.getByText("إجمالي الأصول").closest("tr")).toHaveTextContent("8,500.00");
    expect(screen.getByTestId("bs-state")).toHaveTextContent("الميزانية متوازنة");
  });

  it("refuses without reports.read", async () => {
    await open("الميزانية العمومية", { accounts: CHART, permissions: ["journal.post"] });
    expect(await screen.findByRole("alert")).toHaveTextContent("ليست لديك صلاحية عرض التقارير");
  });
});
