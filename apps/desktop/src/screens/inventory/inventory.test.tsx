import { screen, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { describe, expect, it, vi } from "vitest";
import type { Item, Party } from "../../api/client";
import { fakeServer } from "../../test/fakeServer";
import { renderApp } from "../../test/renderApp";
import { parseSignedQty, valueOf } from "./common";

const ALL = ["reports.read", "masters.write", "sales.post", "purchases.post", "inventory.post"];

const rice: Item = { id: 1, code: "R", barcode: null, name_ar: "أرز", name_en: "Rice", unit_ar: "حبة", unit_en: null, kind: "stock", sale_price: "20.00", vat_rate: "15.00", min_qty: "0.000", active: true };
const customer: Party = { id: 1, kind: "customer", name_ar: "شركة الأمل", name_en: null, vat_number: null, phone: null, address: null, street: null, building_no: null, district: null, city: null, postal_code: null, account_code: "13000001", active: true };

type User = ReturnType<typeof userEvent.setup>;

async function login(permissions = ALL) {
  const srv = fakeServer({ permissions });
  srv.items.push({ ...rice });
  srv.parties.push({ ...customer });
  const user = userEvent.setup();
  renderApp(srv.fetch);
  await user.type(screen.getByLabelText("اسم المستخدم"), "admin");
  await user.type(screen.getByLabelText("كلمة المرور"), "secret-password");
  await user.click(screen.getByRole("button", { name: /دخول/ }));
  await screen.findByRole("menubar");
  return { srv, user };
}

async function open(user: User, menu: string, entry: string) {
  await user.click(screen.getByRole("button", { name: menu }));
  await user.click(screen.getByRole("menuitem", { name: entry }));
  return screen.findByRole("tabpanel", { name: entry });
}

/** Buys 10 rice at 12.00 so there is stock with an average cost. */
async function buyTen(user: User) {
  const panel = await open(user, "المشتريات", "فاتورة مشتريات");
  await within(panel).findByRole("option", { name: /المستودع الرئيسي/ });
  await user.type(within(panel).getByLabelText("رمز الصنف 1"), "R");
  await user.type(within(panel).getByLabelText("الكمية 1"), "10");
  await user.type(within(panel).getByLabelText("السعر 1"), "12");
  await user.click(within(panel).getByRole("button", { name: /ترحيل الفاتورة/ }));
  await within(panel).findByRole("status");
}

describe("stock helpers", () => {
  it("parses signed quantities and values them half away from zero", () => {
    expect(parseSignedQty("-2.5")).toBe(-2500n);
    expect(parseSignedQty("+3")).toBe(3000n);
    expect(parseSignedQty("٤")).toBe(4000n);
    expect(parseSignedQty("--1")).toBeNull();
    expect(valueOf(1500n, 333n)).toBe(500n); // 4.995 → 5.00
    expect(valueOf(-1500n, 333n)).toBe(-500n);
  });
});

describe("quotations", () => {
  it("saves a quotation, lists it and converts it once into a sales invoice", async () => {
    const { srv, user } = await login();
    await buyTen(user);
    const form = await open(user, "المبيعات", "عرض سعر جديد");
    await within(form).findByRole("option", { name: "شركة الأمل" });
    // No payment method or warehouse on a quotation.
    expect(within(form).queryByLabelText("طريقة الدفع")).toBeNull();
    await user.selectOptions(within(form).getByLabelText("العميل"), "1");
    await user.type(within(form).getByLabelText("رمز الصنف 1"), "R");
    await user.type(within(form).getByLabelText("الكمية 1"), "2");
    await user.click(within(form).getByRole("button", { name: /حفظ العرض/ }));
    expect(await within(form).findByRole("status")).toHaveTextContent("حُفظ عرض السعر رقم 1 — الإجمالي 46.00");
    expect(srv.calls.find((c) => c.path === "/quotations" && c.method === "POST")?.body).toEqual({ date: expect.any(String), party_id: 1, lines: [{ item_id: 1, qty: "2" }] });

    const list = await open(user, "المبيعات", "عروض الأسعار");
    const row = (await within(list).findByText("شركة الأمل")).closest("tr")!;
    expect(row).toHaveTextContent("مفتوح");
    await user.click(row);
    const detail = await within(list).findByRole("region", { name: "عرض سعر 1" });
    await user.click(within(detail).getByRole("button", { name: /تحويل إلى فاتورة مبيعات/ }));
    expect(await within(detail).findByRole("status")).toHaveTextContent("رُحّلت فاتورة المبيعات رقم 1 — الإجمالي 46.00");
    expect(srv.quotations[0]!.status).toBe("converted");
    // A converted quotation offers neither convert nor cancel.
    expect(within(detail).queryByRole("button", { name: /تحويل إلى فاتورة مبيعات/ })).toBeNull();
    expect(within(detail).queryByRole("button", { name: /إلغاء العرض/ })).toBeNull();
    expect(srv.calls.find((c) => c.path === "/quotations/1/convert")?.body).toEqual({ date: expect.any(String), payment: "credit", warehouse_id: 1 });
  });

  it("refuses a valid-until date before the quotation date", async () => {
    const { srv, user } = await login();
    const form = await open(user, "المبيعات", "عرض سعر جديد");
    await within(form).findByRole("option", { name: "شركة الأمل" });
    await user.type(within(form).getByLabelText("رمز الصنف 1"), "R");
    await user.type(within(form).getByLabelText("الكمية 1"), "1");
    const until = within(form).getByLabelText("صالح حتى");
    await user.type(until, "2000-01-01");
    await user.click(within(form).getByRole("button", { name: /حفظ العرض/ }));
    expect(within(form).getByRole("alert")).toHaveTextContent("تاريخ انتهاء العرض غير صالح");
    expect(srv.calls.some((c) => c.path === "/quotations" && c.method === "POST")).toBe(false);
  });

  it("cancels an open quotation after confirming", async () => {
    const { srv, user } = await login();
    const form = await open(user, "المبيعات", "عرض سعر جديد");
    await within(form).findByRole("option", { name: "شركة الأمل" });
    await user.type(within(form).getByLabelText("رمز الصنف 1"), "R");
    await user.type(within(form).getByLabelText("الكمية 1"), "1");
    await user.click(within(form).getByRole("button", { name: /حفظ العرض/ }));
    await within(form).findByRole("status");
    const list = await open(user, "المبيعات", "عروض الأسعار");
    await user.click((await within(list).findByText("عميل نقدي (بلا اسم)")).closest("tr")!);
    const detail = await within(list).findByRole("region", { name: "عرض سعر 1" });
    const confirm = vi.spyOn(window, "confirm").mockReturnValue(true);
    await user.click(within(detail).getByRole("button", { name: /إلغاء العرض/ }));
    expect(confirm).toHaveBeenCalled();
    confirm.mockRestore();
    expect(await within(detail).findByRole("heading")).toHaveTextContent("ملغى");
    expect(srv.quotations[0]!.status).toBe("cancelled");
  });
});

describe("stock adjustments and stocktake", () => {
  it("posts a stocktake of the counted items only, valued at average cost", async () => {
    const { srv, user } = await login();
    await buyTen(user);
    const panel = await open(user, "المخزون", "جرد المخزون");
    const counted = await within(panel).findByLabelText("الكمية المجرودة 1");
    await user.type(counted, "8");
    // 2 short at 12.00 each.
    expect(within(panel).getByTestId("adjust-net")).toHaveTextContent("(24.00)");
    await user.click(within(panel).getByRole("button", { name: /ترحيل الجرد/ }));
    expect(await within(panel).findByRole("status")).toHaveTextContent("رُحّل الجرد رقم 1 — القيمة (24.00)");
    expect(srv.calls.find((c) => c.path === "/stock/adjustments" && c.method === "POST")?.body).toEqual({ kind: "count", date: expect.any(String), warehouse_id: 1, lines: [{ item_id: 1, counted: "8" }] });
  });

  it("checks an adjustment before sending: more than on hand, and a cost for a first receipt", async () => {
    const { srv, user } = await login();
    const panel = await open(user, "المخزون", "تسوية مخزون");
    await within(panel).findByRole("option", { name: /المستودع الرئيسي/ });
    await user.type(within(panel).getByLabelText("رمز الصنف 1"), "R");
    await user.type(within(panel).getByLabelText("التغيير 1"), "-1");
    await user.click(within(panel).getByRole("button", { name: /ترحيل التسوية/ }));
    expect(within(panel).getByRole("alert")).toHaveTextContent("الكمية أكبر من الرصيد في المستودع");
    await user.clear(within(panel).getByLabelText("التغيير 1"));
    await user.type(within(panel).getByLabelText("التغيير 1"), "5");
    expect(within(panel).getByRole("alert")).toHaveTextContent("أدخل تكلفة الوحدة");
    await user.type(within(panel).getByLabelText("تكلفة الوحدة 1"), "3");
    await user.click(within(panel).getByRole("button", { name: /ترحيل التسوية/ }));
    expect(await within(panel).findByRole("status")).toHaveTextContent("رُحّلت تسوية المخزون رقم 1 — القيمة 15.00");
    expect(srv.calls.find((c) => c.path === "/stock/adjustments" && c.method === "POST")?.body).toEqual({ kind: "adjust", date: expect.any(String), warehouse_id: 1, lines: [{ item_id: 1, qty: "5", unit_cost: "3" }] });
  });

  it("hides the stock screens from users without the permission", async () => {
    await login(["reports.read", "sales.post"]);
    await userEvent.setup().click(screen.getByRole("button", { name: "المخزون" }));
    expect(screen.queryByRole("menuitem", { name: "جرد المخزون" })).toBeNull();
    expect(screen.getByRole("menuitem", { name: "حركة صنف" })).toBeInTheDocument();
  });
});
