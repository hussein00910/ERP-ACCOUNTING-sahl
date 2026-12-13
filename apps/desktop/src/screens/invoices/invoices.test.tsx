import { screen, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { describe, expect, it } from "vitest";
import type { Item, Party } from "../../api/client";
import { fakeServer } from "../../test/fakeServer";
import { renderApp } from "../../test/renderApp";

const ALL = ["reports.read", "masters.write", "sales.post", "purchases.post"];

const item = (id: number, code: string, name_ar: string, extra: Partial<Item> = {}): Item => ({
  id,
  code,
  barcode: null,
  name_ar,
  name_en: null,
  unit_ar: "حبة",
  unit_en: null,
  kind: "stock",
  sale_price: "20.00",
  vat_rate: "15.00",
  min_qty: "0.000",
  active: true,
  ...extra,
});

const party = (id: number, kind: Party["kind"], name_ar: string, account_code: string): Party => ({
  id,
  kind,
  name_ar,
  name_en: null,
  vat_number: null,
  phone: null,
  address: null,
  street: null,
  building_no: null,
  district: null,
  city: null,
  postal_code: null,
  account_code,
  active: true,
});

async function login(permissions = ALL) {
  const srv = fakeServer({ permissions });
  srv.items.push(item(1, "R", "أرز", { min_qty: "8.000" }), item(2, "S", "خدمة توصيل", { kind: "service", sale_price: "10.00" }));
  srv.parties.push(party(1, "customer", "شركة الأمل", "13000001"), party(2, "supplier", "مورد النخيل", "22000001"));
  const user = userEvent.setup();
  renderApp(srv.fetch);
  await user.type(screen.getByLabelText("اسم المستخدم"), "admin");
  await user.type(screen.getByLabelText("كلمة المرور"), "secret-password");
  await user.click(screen.getByRole("button", { name: /دخول/ }));
  await screen.findByRole("menubar");
  return { srv, user };
}

type User = ReturnType<typeof userEvent.setup>;

async function open(user: User, menu: string, entry: string) {
  await user.click(screen.getByRole("button", { name: menu }));
  await user.click(screen.getByRole("menuitem", { name: entry }));
  return screen.findByRole("tabpanel", { name: entry });
}

async function fillLine(user: User, panel: HTMLElement, n: number, fields: { item?: string; qty?: string; price?: string; discount?: string }) {
  if (fields.item) await user.type(within(panel).getByLabelText(`رمز الصنف ${n}`), fields.item);
  if (fields.qty) await user.type(within(panel).getByLabelText(`الكمية ${n}`), fields.qty);
  if (fields.price) await user.type(within(panel).getByLabelText(`السعر ${n}`), fields.price);
  if (fields.discount) await user.type(within(panel).getByLabelText(`الخصم ${n}`), fields.discount);
}

async function buyTen(user: User) {
  const panel = await open(user, "المشتريات", "فاتورة مشتريات");
  await within(panel).findByRole("option", { name: "مورد النخيل" });
  await user.selectOptions(within(panel).getByLabelText("طريقة الدفع"), "credit");
  await user.selectOptions(within(panel).getByLabelText("المورد"), "2");
  await user.type(within(panel).getByLabelText("رقم فاتورة المورد"), "INV-77");
  await fillLine(user, panel, 1, { item: "R", qty: "10", price: "12" });
  await user.click(within(panel).getByRole("button", { name: /ترحيل الفاتورة/ }));
  expect(await within(panel).findByRole("status")).toHaveTextContent("رُحّلت فاتورة المشتريات رقم 1 — الإجمالي 138.00");
  return panel;
}

describe("invoices, returns and stock", () => {
  it("posts a credit purchase and shows it in stock at its cost", async () => {
    const { srv, user } = await login();
    await buyTen(user);
    const post = srv.calls.find((c) => c.method === "POST" && c.path === "/invoices");
    expect(post?.body).toEqual({ kind: "purchase", date: expect.any(String), payment: "credit", party_id: 2, warehouse_id: 1, party_ref: "INV-77", lines: [{ item_id: 1, qty: "10", price: "12" }] });

    const stock = await open(user, "المخزون", "أرصدة المخزون");
    const row = (await within(stock).findByText("أرز")).closest("tr")!;
    expect(row).toHaveTextContent("10");
    expect(row).toHaveTextContent("12.00");
    expect(row).toHaveTextContent("120.00");
    expect(within(stock).getByTestId("stock-value")).toHaveTextContent("120.00");
    // 10 on hand is above the limit of 8: no shortage yet.
    expect(within(stock).queryByRole("status")).toBeNull();
  });

  it("prices a sale like the server, defaults the price and flags a shortage after it", async () => {
    const { srv, user } = await login();
    await buyTen(user);
    const panel = await open(user, "المبيعات", "فاتورة مبيعات");
    await within(panel).findByRole("option", { name: "شركة الأمل" });
    // 3 × 20.00 (the item's price) − 5.00 = 55.00; VAT 8.25; service 1 × 10.00 + 1.50.
    await fillLine(user, panel, 1, { item: "R", qty: "3", discount: "5" });
    await fillLine(user, panel, 2, { item: "S", qty: "1" });
    expect(within(panel).getAllByRole("row")[1]).toHaveTextContent("أرز (حبة)");
    expect(within(panel).getByTestId("invoice-net")).toHaveTextContent("65.00");
    expect(within(panel).getByTestId("invoice-vat")).toHaveTextContent("9.75");
    expect(within(panel).getByTestId("invoice-total")).toHaveTextContent("74.75");
    await user.click(within(panel).getByRole("button", { name: /ترحيل الفاتورة/ }));
    expect(await within(panel).findByRole("status")).toHaveTextContent("رُحّلت فاتورة المبيعات رقم 1 — الإجمالي 74.75");
    const body = srv.calls.filter((c) => c.method === "POST" && c.path === "/invoices")[1]!.body as { lines: unknown[]; payment: string };
    expect(body.payment).toBe("cash");
    expect(body.lines).toEqual([
      { item_id: 1, qty: "3", discount: "5" },
      { item_id: 2, qty: "1" },
    ]);
    // The form is cleared for the next invoice.
    expect(within(panel).getByLabelText("رمز الصنف 1")).toHaveValue("");

    const stock = await open(user, "المخزون", "أرصدة المخزون");
    expect(await within(stock).findByRole("status")).toHaveTextContent("أصناف وصلت حد النواقص: 1");
    await user.click(within(stock).getByLabelText("النواقص فقط"));
    const rows = within(stock).getAllByRole("row");
    // Header, the short item and the total.
    expect(rows).toHaveLength(3);
    expect(rows[1]).toHaveClass("short");
    expect(rows[1]).toHaveTextContent("7");
  });

  it("checks the form before sending and shows the server's refusal", async () => {
    const { srv, user } = await login();
    const panel = await open(user, "المبيعات", "فاتورة مبيعات");
    await within(panel).findByRole("option", { name: "شركة الأمل" });
    await user.selectOptions(within(panel).getByLabelText("طريقة الدفع"), "credit");
    await fillLine(user, panel, 1, { item: "X9", qty: "1.2345" });
    await user.click(within(panel).getByRole("button", { name: /ترحيل الفاتورة/ }));
    const alert = within(panel).getByRole("alert");
    expect(alert).toHaveTextContent("الفاتورة الآجلة تحتاج عميلًا");
    expect(alert).toHaveTextContent("السطر 1: الصنف غير موجود أو موقوف");
    expect(alert).toHaveTextContent("السطر 1: الكمية رقم أكبر من صفر");
    expect(srv.calls.some((c) => c.path === "/invoices" && c.method === "POST")).toBe(false);

    // Valid on screen, but nothing is in stock: the server says so.
    await user.selectOptions(within(panel).getByLabelText("طريقة الدفع"), "cash");
    await user.clear(within(panel).getByLabelText("رمز الصنف 1"));
    await user.type(within(panel).getByLabelText("رمز الصنف 1"), "R");
    await user.clear(within(panel).getByLabelText("الكمية 1"));
    await user.type(within(panel).getByLabelText("الكمية 1"), "1");
    await user.click(within(panel).getByRole("button", { name: /ترحيل الفاتورة/ }));
    expect(await within(panel).findByText("الكمية غير متوفرة في المستودع")).toBeInTheDocument();
  });

  it("returns part of a purchase, refuses more than is left and lists it as negative", async () => {
    const { srv, user } = await login();
    await buyTen(user);
    const panel = await open(user, "المشتريات", "مرتجع مشتريات");
    const select = within(panel).getByLabelText("فاتورة المشتريات الأصلية");
    await within(panel).findByRole("option", { name: /^1 — / });
    await user.selectOptions(select, "1");
    const qty = await within(panel).findByLabelText("الكمية المرتجعة 1");
    // Credit, like the original.
    expect(within(panel).getByLabelText("طريقة الرد")).toHaveValue("credit");
    await user.type(qty, "11");
    await user.click(within(panel).getByRole("button", { name: /ترحيل المرتجع/ }));
    expect(within(panel).getByRole("alert")).toHaveTextContent("صحّح الكميات المرتجعة");
    await user.clear(qty);
    await user.type(qty, "4");
    expect(within(panel).getByTestId("return-total")).toHaveTextContent("55.20");
    await user.click(within(panel).getByRole("button", { name: /ترحيل المرتجع/ }));
    expect(await within(panel).findByRole("status")).toHaveTextContent("رُحّل مرتجع المشتريات رقم 1 — الإجمالي 55.20");
    const post = srv.calls.filter((c) => c.method === "POST" && c.path === "/invoices")[1]!;
    expect(post.body).toEqual({ kind: "purchase_return", date: expect.any(String), payment: "credit", original_id: 1, lines: [{ original_line: 1, qty: "4" }] });
    // The original now has 6 left.
    expect((await within(panel).findAllByText("6"))[0]).toBeInTheDocument();

    const list = await open(user, "المشتريات", "سجل فواتير المشتريات");
    await within(list).findByText("82.80");
    const [, ret, orig] = within(list).getAllByRole("row");
    expect(ret).toHaveTextContent("مرتجع مشتريات");
    expect(ret).toHaveTextContent("(55.20)");
    // 138.00 − 55.20
    expect(within(list).getByText("82.80")).toBeInTheDocument();
    await user.click(orig!);
    const detail = await within(list).findByRole("region", { name: "فاتورة مشتريات 1" });
    expect(detail).toHaveTextContent("INV-77");
    expect(detail).toHaveTextContent("مورد النخيل");
    expect(within(detail).getAllByRole("row")[1]).toHaveTextContent("4");
  });

  it("reports output and input VAT and the net due", async () => {
    const { user } = await login();
    await buyTen(user);
    const sale = await open(user, "المبيعات", "فاتورة مبيعات");
    await within(sale).findByRole("option", { name: "شركة الأمل" });
    await fillLine(user, sale, 1, { item: "R", qty: "5" });
    await user.click(within(sale).getByRole("button", { name: /ترحيل الفاتورة/ }));
    await within(sale).findByRole("status");

    const panel = await open(user, "التقارير", "تقرير ضريبة القيمة المضافة");
    await user.click(within(panel).getByRole("button", { name: /عرض التقرير/ }));
    // Output 15.00 (100.00 × 15%), input 18.00 (120.00 × 15%): 3.00 refundable.
    expect(await within(panel).findByTestId("vat-output")).toHaveTextContent("15.00");
    expect(within(panel).getByTestId("vat-input")).toHaveTextContent("18.00");
    expect(within(panel).getByTestId("vat-net")).toHaveTextContent("3.00");
    expect(within(panel).getByText("صافي الضريبة القابلة للاسترداد")).toBeInTheDocument();
  });

  it("hides invoice entry from a user without the permission", async () => {
    await login(["reports.read"]);
    await userEvent.setup().click(screen.getByRole("button", { name: "المبيعات" }));
    expect(screen.queryByRole("menuitem", { name: "فاتورة مبيعات" })).toBeNull();
    expect(screen.getByRole("menuitem", { name: "سجل فواتير المبيعات" })).toBeInTheDocument();
  });
});
