import { screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { describe, expect, it } from "vitest";
import { acct, fakeServer, type FakeServerOptions } from "../../test/fakeServer";
import { renderApp } from "../../test/renderApp";

const CHART = [
  acct("1", "الأصول", "asset", null, false),
  acct("1101", "الصندوق", "asset", "1", true),
  acct("41", "المبيعات", "revenue", null, true),
];

async function openJournal(opts: FakeServerOptions = { accounts: CHART }) {
  const srv = fakeServer(opts);
  const user = userEvent.setup();
  renderApp(srv.fetch);
  await user.type(screen.getByLabelText("اسم المستخدم"), "admin");
  await user.type(screen.getByLabelText("كلمة المرور"), "secret-password");
  await user.click(screen.getByRole("button", { name: /دخول/ }));
  await user.click(await screen.findByRole("button", { name: "قيد يومية" }));
  // Wait until the chart has loaded: account names appear next to typed codes.
  await waitFor(() => expect(srv.calls.some((c) => c.path === "/accounts")).toBe(true));
  return { srv, user };
}

async function fillSale(user: ReturnType<typeof userEvent.setup>, credit = "1150.50") {
  await user.type(screen.getByLabelText("الحساب 1"), "1101");
  await user.type(screen.getByLabelText("مدين 1"), "1,150.50");
  await user.type(screen.getByLabelText("الحساب 2"), "41");
  await user.type(screen.getByLabelText("دائن 2"), credit);
}

describe("journal entry", () => {
  it("shows account names, live totals and balance, then posts", async () => {
    const { srv, user } = await openJournal();
    await user.type(screen.getByLabelText("البيان"), "بيع نقدي");
    await fillSale(user, "1150");
    await waitFor(() => expect(document.querySelector(".acct-name")).toHaveTextContent("الصندوق"));
    expect(screen.getByTestId("total-debit")).toHaveTextContent("1,150.50");
    expect(screen.getByText(/الفرق/)).toHaveTextContent("0.50");
    await user.type(screen.getByLabelText("دائن 2"), ".50");
    expect(screen.getByText("متوازن")).toBeInTheDocument();
    await user.click(screen.getByRole("button", { name: /ترحيل القيد/ }));
    expect(await screen.findByRole("status")).toHaveTextContent("رُحِّل القيد رقم 1");
    const post = srv.calls.find((c) => c.path === "/journal")!;
    expect(post.body).toMatchObject({
      memo: "بيع نقدي",
      lines: [
        { account: "1101", debit: "1150.50" },
        { account: "41", credit: "1150.50" },
      ],
    });
    expect((post.body as { date: string }).date).toMatch(/^\d{4}-\d{2}-\d{2}$/);
    // Posted entries are locked until "new entry".
    expect(screen.getByLabelText("الحساب 1")).toBeDisabled();
    await user.click(screen.getByRole("button", { name: /قيد جديد/ }));
    expect(screen.getByLabelText("الحساب 1")).toHaveValue("");
  });

  it("adds a new empty line when the last one is used", async () => {
    const { user } = await openJournal();
    expect(screen.getAllByRole("row")).toHaveLength(6); // header + 4 lines + footer
    await user.type(screen.getByLabelText("الحساب 4"), "4");
    expect(screen.getByLabelText("الحساب 5")).toBeInTheDocument();
  });

  it("blocks posting with line and balance errors shown", async () => {
    const { srv, user } = await openJournal();
    await user.type(screen.getByLabelText("الحساب 1"), "1");
    await user.type(screen.getByLabelText("مدين 1"), "10");
    await user.type(screen.getByLabelText("الحساب 2"), "41");
    await user.type(screen.getByLabelText("دائن 2"), "5");
    await user.click(screen.getByRole("button", { name: /ترحيل القيد/ }));
    expect(screen.getByText("حساب مجموعة لا يقبل قيودًا")).toBeInTheDocument();
    await user.clear(screen.getByLabelText("الحساب 1"));
    await user.type(screen.getByLabelText("الحساب 1"), "1101");
    expect(screen.getByRole("alert")).toHaveTextContent("مجموع المدين لا يساوي مجموع الدائن");
    expect(srv.calls.some((c) => c.path === "/journal")).toBe(false);
  });

  it("reverses the entry just posted", async () => {
    const { srv, user } = await openJournal();
    await fillSale(user);
    await user.click(screen.getByRole("button", { name: /ترحيل القيد/ }));
    await user.click(await screen.findByRole("button", { name: /عكس هذا القيد/ }));
    const dialog = screen.getByRole("dialog", { name: "ترحيل قيد عكسي" });
    expect(within(dialog).getByLabelText("رقم القيد")).toHaveValue("1");
    await user.type(within(dialog).getByLabelText("البيان"), "خطأ في الإدخال");
    await user.click(within(dialog).getByRole("button", { name: "عكس قيد" }));
    expect(await within(dialog).findByText("رُحِّل القيد العكسي رقم 2")).toBeInTheDocument();
    // Enter after success does not send the reversal again.
    within(dialog).getByLabelText("البيان").focus();
    await user.keyboard("{Enter}");
    expect(srv.calls.filter((c) => c.path === "/journal/1/reverse")).toHaveLength(1);
    expect(within(dialog).queryByRole("alert")).not.toBeInTheDocument();
    // Enter on the focused close button closes the dialog.
    within(dialog).getByRole("button", { name: "إغلاق" }).focus();
    await user.keyboard("{Enter}");
    expect(screen.queryByRole("dialog")).not.toBeInTheDocument();
    expect(screen.getAllByRole("status")[0]).toHaveTextContent("رُحِّل القيد العكسي رقم 2");
    expect(srv.calls.find((c) => c.path === "/journal/1/reverse")!.body).toMatchObject({ memo: "خطأ في الإدخال" });
  });

  it("shows server errors from reversal", async () => {
    const { user } = await openJournal();
    await user.click(screen.getByRole("button", { name: /^عكس قيد$/ }));
    const dialog = screen.getByRole("dialog");
    await user.click(within(dialog).getByRole("button", { name: "عكس قيد" }));
    expect(within(dialog).getByRole("alert")).toHaveTextContent("أدخل رقم قيد صحيحًا");
    await user.type(within(dialog).getByLabelText("رقم القيد"), "99");
    await user.click(within(dialog).getByRole("button", { name: "عكس قيد" }));
    expect(await within(dialog).findByRole("alert")).toHaveTextContent("العنصر المطلوب غير موجود");
  });

  it("disables posting without journal.post", async () => {
    await openJournal({ accounts: CHART, permissions: ["reports.read"] });
    expect(screen.getByRole("button", { name: /ترحيل القيد/ })).toBeDisabled();
    expect(screen.getByRole("button", { name: /^عكس قيد$/ })).toBeDisabled();
  });
});
