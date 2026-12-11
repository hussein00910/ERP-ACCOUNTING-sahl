import { screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { describe, expect, it } from "vitest";
import { acct, fakeServer, type FakeServerOptions } from "../../test/fakeServer";
import { renderApp } from "../../test/renderApp";

const CHART = [
  acct("1", "الأصول", "asset", null, false),
  acct("11", "الأصول المتداولة", "asset", "1", false),
  acct("1101", "الصندوق", "asset", "11", true),
  acct("1102", "البنك", "asset", "11", true, { active: false }),
  acct("4", "الإيرادات", "revenue", null, false),
  acct("41", "المبيعات", "revenue", "4", true),
];

async function openChart(opts: FakeServerOptions = { accounts: CHART }) {
  const srv = fakeServer(opts);
  const user = userEvent.setup();
  renderApp(srv.fetch);
  await user.type(screen.getByLabelText("اسم المستخدم"), "admin");
  await user.type(screen.getByLabelText("كلمة المرور"), "secret-password");
  await user.click(screen.getByRole("button", { name: /دخول/ }));
  await user.click(await screen.findByRole("button", { name: "شجرة الحسابات" }));
  return { srv, user };
}

const codes = () => screen.queryAllByRole("treeitem").map((li) => li.getAttribute("data-code"));

describe("chart of accounts", () => {
  it("loads the tree with the top level open", async () => {
    await openChart();
    await waitFor(() => expect(codes()).toEqual(["1", "11", "4", "41"]));
    expect(screen.getByText("عدد الحسابات: 6", { exact: false })).toBeInTheDocument();
  });

  it("expands, collapses and shows details of the selected account", async () => {
    const { user } = await openChart();
    await waitFor(() => expect(codes()).toContain("11"));
    await user.click(screen.getByRole("button", { name: /توسيع الكل/ }));
    expect(codes()).toEqual(["1", "11", "1101", "1102", "4", "41"]);
    await user.click(screen.getByText("البنك"));
    const details = screen.getByRole("complementary", { name: "تفاصيل الحساب" });
    expect(within(details).getByText("غير نشط")).toBeInTheDocument();
    expect(within(details).getByText("11 — الأصول المتداولة")).toBeInTheDocument();
    expect(within(details).getByText("حساب حركة")).toBeInTheDocument();
    await user.click(screen.getByRole("button", { name: /طي الكل/ }));
    expect(codes()).toEqual(["1", "4"]);
  });

  it("filters by name or code and reveals ancestors", async () => {
    const { user } = await openChart();
    await waitFor(() => expect(codes().length).toBeGreaterThan(0));
    await user.type(screen.getByRole("searchbox"), "صندوق");
    expect(codes()).toEqual(["1", "11", "1101"]);
    await user.clear(screen.getByRole("searchbox"));
    await user.type(screen.getByRole("searchbox"), "zzz");
    expect(screen.getByText("لا توجد حسابات مطابقة للبحث")).toBeInTheDocument();
  });

  it("keeps search results unfolded and moves back to the parent while searching", async () => {
    const { user } = await openChart();
    await waitFor(() => expect(codes().length).toBeGreaterThan(0));
    await user.type(screen.getByRole("searchbox"), "صندوق");
    await user.click(screen.getByText("الأصول المتداولة"));
    screen.getByRole("tree").focus();
    await user.keyboard("{ArrowRight}"); // back in RTL: goes to the parent instead of folding
    expect(screen.getByRole("treeitem", { selected: true })).toHaveAttribute("data-code", "1");
    await user.keyboard("{Enter}");
    expect(codes()).toEqual(["1", "11", "1101"]);
    await user.clear(screen.getByRole("searchbox"));
    // The layout from before the search is back unchanged.
    expect(codes()).toEqual(["1", "11", "4", "41"]);
  });

  it("navigates with the keyboard using RTL arrow directions", async () => {
    const { user } = await openChart();
    await waitFor(() => expect(codes().length).toBeGreaterThan(0));
    screen.getByRole("tree").focus();
    await user.keyboard("{ArrowDown}");
    // First press selects the first row's successor from an empty selection: row 0 → row 1.
    expect(screen.getByRole("treeitem", { selected: true })).toHaveAttribute("data-code", "11");
    await user.keyboard("{ArrowLeft}"); // forward in RTL: expand 11
    expect(codes()).toContain("1101");
    await user.keyboard("{ArrowLeft}"); // forward again: into first child
    expect(screen.getByRole("treeitem", { selected: true })).toHaveAttribute("data-code", "1101");
    await user.keyboard("{ArrowRight}"); // back: to parent
    expect(screen.getByRole("treeitem", { selected: true })).toHaveAttribute("data-code", "11");
    await user.keyboard("{ArrowRight}"); // back on an open group: collapse
    expect(codes()).not.toContain("1101");
  });

  it("creates a sub-account with a suggested code and selects it", async () => {
    const { user, srv } = await openChart();
    await waitFor(() => expect(codes().length).toBeGreaterThan(0));
    await user.click(screen.getByText("الأصول المتداولة"));
    await user.click(screen.getByRole("button", { name: /حساب فرعي/ }));
    const dialog = screen.getByRole("dialog", { name: "إنشاء حساب" });
    expect(within(dialog).getByLabelText("الرمز")).toHaveValue("1103");
    expect(within(dialog).getByLabelText("النوع")).toBeDisabled();
    expect(within(dialog).getByRole("checkbox")).not.toBeChecked();
    await user.type(within(dialog).getByLabelText("الاسم بالعربية"), "العهد");
    await user.click(within(dialog).getByRole("button", { name: "حفظ" }));
    await waitFor(() => expect(screen.queryByRole("dialog")).not.toBeInTheDocument());
    expect(srv.calls.find((c) => c.method === "POST" && c.path === "/accounts")!.body).toEqual({
      code: "1103",
      name_ar: "العهد",
      name_en: null,
      kind: "asset",
      parent_code: "11",
      postable: true,
    });
    expect(screen.getByRole("treeitem", { selected: true })).toHaveAttribute("data-code", "1103");
    expect(screen.getByRole("status")).toHaveTextContent("أُنشئ الحساب: 1103 — العهد");
  });

  it("only offers a sub-account under a group", async () => {
    const { user } = await openChart();
    await waitFor(() => expect(codes().length).toBeGreaterThan(0));
    expect(screen.getByRole("button", { name: /حساب فرعي/ })).toBeDisabled();
    await user.click(screen.getByText("المبيعات", { selector: ".name" }));
    expect(screen.getByRole("button", { name: /حساب فرعي/ })).toBeDisabled();
  });

  it("shows the server error for a duplicate code and keeps the dialog open", async () => {
    const { user } = await openChart();
    await waitFor(() => expect(codes().length).toBeGreaterThan(0));
    await user.click(screen.getByRole("button", { name: /حساب جديد/ }));
    const dialog = screen.getByRole("dialog");
    await user.clear(within(dialog).getByLabelText("الرمز"));
    await user.type(within(dialog).getByLabelText("الرمز"), "4");
    await user.type(within(dialog).getByLabelText("الاسم بالعربية"), "مكرر");
    await user.click(within(dialog).getByRole("button", { name: "حفظ" }));
    expect(await within(dialog).findByRole("alert")).toHaveTextContent("رمز الحساب مستخدم من قبل");
    expect(within(dialog).getByRole("button", { name: "حفظ" })).toBeEnabled();
  });

  it("validates required fields locally and cancels with Escape", async () => {
    const { user, srv } = await openChart();
    await waitFor(() => expect(codes().length).toBeGreaterThan(0));
    await user.click(screen.getByRole("button", { name: /حساب جديد/ }));
    const dialog = screen.getByRole("dialog");
    expect(within(dialog).getByLabelText("الرمز")).toHaveValue("5");
    expect(within(dialog).getByRole("checkbox")).toBeChecked();
    await user.click(within(dialog).getByRole("button", { name: "حفظ" }));
    expect(within(dialog).getByRole("alert")).toHaveTextContent("الاسم بالعربية مطلوب");
    expect(srv.calls.some((c) => c.method === "POST" && c.path === "/accounts")).toBe(false);
    await user.keyboard("{Escape}");
    expect(screen.queryByRole("dialog")).not.toBeInTheDocument();
  });

  it("disables creation without accounts.write", async () => {
    await openChart({ accounts: CHART, permissions: ["journal.post", "reports.read"] });
    await waitFor(() => expect(codes().length).toBeGreaterThan(0));
    expect(screen.getByRole("button", { name: /حساب جديد/ })).toBeDisabled();
  });

  it("shows an empty state on a new database", async () => {
    await openChart({ accounts: [] });
    expect(await screen.findByText(/لا توجد حسابات بعد/)).toBeInTheDocument();
  });
});
