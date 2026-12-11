import { screen, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { describe, expect, it } from "vitest";
import { acct, fakeServer, type FakeServerOptions } from "../../test/fakeServer";
import { renderApp } from "../../test/renderApp";

const ADMIN = ["accounts.write", "journal.post", "reports.read", "users.manage", "masters.write", "settings.manage"];
const CHART = [
  acct("1000", "الأصول", "asset", null, false),
  acct("1100", "الصندوق", "asset", "1000", true),
  acct("1300", "العملاء", "asset", "1000", false),
  acct("2000", "الخصوم", "liability", null, false),
  acct("2200", "الموردون", "liability", "2000", false),
  acct("4000", "الإيرادات", "revenue", null, false),
  acct("4100", "المبيعات", "revenue", "4000", true),
];

async function login(opts: FakeServerOptions = { permissions: ADMIN, accounts: CHART }) {
  const srv = fakeServer(opts);
  const user = userEvent.setup();
  renderApp(srv.fetch);
  await user.type(screen.getByLabelText("اسم المستخدم"), "admin");
  await user.type(screen.getByLabelText("كلمة المرور"), "secret-password");
  await user.click(screen.getByRole("button", { name: /دخول/ }));
  await screen.findByRole("menubar");
  return { srv, user };
}

async function open(user: ReturnType<typeof userEvent.setup>, menu: string, item: string) {
  await user.click(screen.getByRole("button", { name: menu }));
  await user.click(screen.getByRole("menuitem", { name: item }));
  return screen.findByRole("tabpanel", { name: item });
}

describe("master data", () => {
  it("offers only fitting accounts in the posting settings and saves the changed ones", async () => {
    const { srv, user } = await login();
    const panel = await open(user, "الإدارة", "إعدادات الترحيل");
    const group = await within(panel).findByLabelText("الحساب الرئيسي للعملاء");
    // A group setting lists group accounts of the right kind only.
    const options = within(group).getAllByRole("option").map((o) => o.getAttribute("value"));
    expect(options).toEqual(["", "1000", "1300"]);
    const sales = within(panel).getByLabelText("المبيعات");
    expect(within(sales).getAllByRole("option").map((o) => o.getAttribute("value"))).toEqual(["", "4100"]);

    await user.selectOptions(group, "1300");
    await user.selectOptions(sales, "4100");
    await user.click(within(panel).getByRole("button", { name: /حفظ/ }));
    expect(await within(panel).findByRole("status")).toHaveTextContent("حُفظت إعدادات الترحيل");
    const put = srv.calls.find((c) => c.method === "PUT");
    expect(put?.body).toEqual({ customers_group: "1300", sales: "4100" });
  });

  it("adds a customer with its own account and edits it", async () => {
    const { srv, user } = await login();
    srv.posting.set("customers_group", "1300");
    const panel = await open(user, "المبيعات", "العملاء");
    await within(panel).findByText("لا يوجد عملاء بعد");

    await user.click(within(panel).getByRole("button", { name: /إضافة عميل/ }));
    const dialog = screen.getByRole("dialog");
    await user.type(within(dialog).getByLabelText("الاسم بالعربية"), "مؤسسة النور");
    await user.type(within(dialog).getByLabelText("الرقم الضريبي"), "123");
    await user.click(within(dialog).getByRole("button", { name: "حفظ" }));
    expect(within(dialog).getByText("الرقم الضريبي 15 رقمًا يبدأ وينتهي بالرقم 3")).toBeInTheDocument();
    expect(srv.calls.some((c) => c.path === "/parties" && c.method === "POST")).toBe(false);

    await user.clear(within(dialog).getByLabelText("الرقم الضريبي"));
    await user.type(within(dialog).getByLabelText("الرقم الضريبي"), "٣٠٠٠٠٠٠٠٠٠٠٠٠٠٣");
    await user.click(within(dialog).getByRole("button", { name: "حفظ" }));
    expect(await within(panel).findByRole("status")).toHaveTextContent("أُضيف العميل: مؤسسة النور (الحساب 13000001)");
    expect(srv.parties[0]).toMatchObject({ vat_number: "300000000000003", account_code: "13000001" });

    await user.click(await within(panel).findByRole("button", { name: "تعديل: مؤسسة النور" }));
    const edit = screen.getByRole("dialog");
    await user.clear(within(edit).getByLabelText("الهاتف"));
    await user.type(within(edit).getByLabelText("الهاتف"), "0500000000");
    await user.click(within(edit).getByRole("button", { name: "حفظ" }));
    expect(await within(panel).findByText("0500000000")).toBeInTheDocument();
  });

  it("explains when the customers group is not chosen yet", async () => {
    const { user } = await login();
    const panel = await open(user, "المبيعات", "العملاء");
    await user.click(await within(panel).findByRole("button", { name: /إضافة عميل/ }));
    const dialog = screen.getByRole("dialog");
    await user.type(within(dialog).getByLabelText("الاسم بالعربية"), "عميل");
    await user.click(within(dialog).getByRole("button", { name: "حفظ" }));
    expect(await within(dialog).findByRole("alert")).toHaveTextContent("لم يُحدَّد الحساب الرئيسي للعملاء");
  });

  it("adds an item with Arabic digits sent as plain numbers", async () => {
    const { srv, user } = await login();
    const panel = await open(user, "المخزون", "الأصناف");
    await user.click(await within(panel).findByRole("button", { name: /إضافة صنف/ }));
    const dialog = screen.getByRole("dialog");
    await user.type(within(dialog).getByLabelText("رمز الصنف"), "A-1");
    await user.type(within(dialog).getByLabelText("الاسم بالعربية"), "أرز");
    await user.type(within(dialog).getByLabelText("الوحدة بالعربية"), "كيس");
    await user.type(within(dialog).getByLabelText("سعر البيع"), "٤٥٫٥");
    await user.type(within(dialog).getByLabelText("حد النواقص"), "2.5");
    await user.click(within(dialog).getByRole("button", { name: "حفظ" }));
    expect(await within(panel).findByRole("status")).toHaveTextContent("أُضيف الصنف: أرز");
    const post = srv.calls.find((c) => c.path === "/items" && c.method === "POST");
    expect(post?.body).toMatchObject({ code: "A-1", sale_price: "45.5", vat_rate: "15", min_qty: "2.5", kind: "stock" });
    expect(within(panel).getByText("45.50")).toBeInTheDocument();
  });

  it("is read-only without the master-data permission", async () => {
    const { user } = await login({ permissions: ["journal.post", "reports.read"], accounts: CHART });
    const panel = await open(user, "المخزون", "المستودعات");
    expect(await within(panel).findByText("المستودع الرئيسي")).toBeInTheDocument();
    expect(within(panel).queryByRole("button", { name: /إضافة مستودع/ })).not.toBeInTheDocument();
    expect(screen.queryByRole("button", { name: "الإدارة" })).not.toBeInTheDocument();
  });
});
