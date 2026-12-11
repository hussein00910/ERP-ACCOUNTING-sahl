import { screen, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { describe, expect, it, vi } from "vitest";
import type { Item } from "../../api/client";
import { fakeServer, tlvQr } from "../../test/fakeServer";
import { renderApp } from "../../test/renderApp";
import { documentTitle, qrSvg, riyadhTime } from "./TaxInvoice";

const service: Item = { id: 1, code: "S", barcode: null, name_ar: "خدمة توصيل", name_en: "Delivery", unit_ar: "مرة", unit_en: null, kind: "service", sale_price: "100.00", vat_rate: "15.00", min_qty: "0.000", active: true };

describe("tax invoice helpers", () => {
  it("picks the document title from the kind and the buyer's VAT number", () => {
    expect(documentTitle({ kind: "sale", party_vat_number: null })[0]).toBe("فاتورة ضريبية مبسطة");
    expect(documentTitle({ kind: "sale", party_vat_number: "310122393500003" })[0]).toBe("فاتورة ضريبية");
    expect(documentTitle({ kind: "sale_return", party_vat_number: null })[0]).toBe("إشعار دائن مبسط");
    expect(documentTitle({ kind: "sale_return", party_vat_number: "310122393500003" })[0]).toBe("إشعار دائن");
  });

  it("shows the UTC issue time in Riyadh time", () => {
    expect(riyadhTime("2026-12-11T09:30:00Z")).toBe("2026-12-11 12:30:00");
    expect(riyadhTime("2026-12-31T22:15:05Z")).toBe("2027-01-01 01:15:05");
  });

  it("encodes the ZATCA example payload like the guideline and draws it as SVG", () => {
    const payload = tlvQr(["Bobs Records", "310122393500003", "2022-04-25T15:30:00Z", "1000.00", "150.00"]);
    expect(payload).toBe("AQxCb2JzIFJlY29yZHMCDzMxMDEyMjM5MzUwMDAwMwMUMjAyMi0wNC0yNVQxNTozMDowMFoEBzEwMDAuMDAFBjE1MC4wMA==");
    expect(qrSvg(payload)).toMatch(/^<svg[^>]*>.*<\/svg>$/s);
  });
});

describe("company profile and printed tax invoice", () => {
  it("saves the company, then prints a simplified tax invoice with its QR code", async () => {
    const srv = fakeServer({ permissions: ["sales.post", "settings.manage", "masters.write"] });
    srv.items.push(service);
    const user = userEvent.setup();
    renderApp(srv.fetch);
    await user.type(screen.getByLabelText("اسم المستخدم"), "admin");
    await user.type(screen.getByLabelText("كلمة المرور"), "secret-password");
    await user.click(screen.getByRole("button", { name: /دخول/ }));
    await screen.findByRole("menubar");

    await user.click(screen.getByRole("button", { name: "الإدارة" }));
    await user.click(screen.getByRole("menuitem", { name: "بيانات المنشأة" }));
    const panel = await screen.findByRole("tabpanel", { name: "بيانات المنشأة" });
    expect(await within(panel).findByRole("note")).toHaveTextContent("لن يظهر رمز QR");
    await user.type(within(panel).getByLabelText("اسم المنشأة بالعربية"), "مؤسسة سهل");
    await user.type(within(panel).getByLabelText("الرقم الضريبي"), "12345");
    await user.click(within(panel).getByRole("button", { name: /حفظ/ }));
    expect(within(panel).getByText("الرقم الضريبي 15 رقمًا يبدأ وينتهي بالرقم 3")).toBeInTheDocument();
    expect(srv.calls.some((c) => c.method === "PUT" && c.path === "/settings/company")).toBe(false);
    await user.clear(within(panel).getByLabelText("الرقم الضريبي"));
    await user.type(within(panel).getByLabelText("الرقم الضريبي"), "310122393500003");
    await user.type(within(panel).getByLabelText("المدينة"), "الرياض");
    await user.click(within(panel).getByRole("button", { name: /حفظ/ }));
    expect(await within(panel).findByRole("status")).toHaveTextContent("حُفظت بيانات المنشأة");
    expect(srv.company).toMatchObject({ name_ar: "مؤسسة سهل", vat_number: "310122393500003", city: "الرياض", street: null });

    await user.click(screen.getByRole("button", { name: "المبيعات" }));
    await user.click(screen.getByRole("menuitem", { name: "فاتورة مبيعات" }));
    const sale = await screen.findByRole("tabpanel", { name: "فاتورة مبيعات" });
    await user.type(within(sale).getByLabelText("رمز الصنف 1"), "S");
    await user.type(within(sale).getByLabelText("الكمية 1"), "2");
    await user.click(within(sale).getByRole("button", { name: /ترحيل الفاتورة/ }));
    expect(await within(sale).findByRole("status")).toHaveTextContent("الإجمالي 230.00");

    const print = vi.spyOn(window, "print").mockImplementation(() => {});
    await user.click(within(sale).getByRole("button", { name: /الفاتورة الضريبية/ }));
    const sheet = await screen.findByRole("dialog", { name: "معاينة الفاتورة الضريبية" });
    expect(within(sheet).getByRole("heading", { level: 1 })).toHaveTextContent("فاتورة ضريبية مبسطة");
    expect(await within(sheet).findByRole("heading", { level: 2 })).toHaveTextContent("مؤسسة سهل");
    expect(sheet).toHaveTextContent("310122393500003");
    expect(sheet).toHaveTextContent("2026-12-11 12:30:00");
    expect(sheet).toHaveTextContent(/تاريخ الفاتورة.*\d{4}-\d{2}-\d{2}/);
    expect(within(sheet).getByTestId("tax-total")).toHaveTextContent("230.00");
    expect(within(sheet).getByTestId("tax-qr").querySelector("svg")).not.toBeNull();
    expect(within(sheet).queryByRole("alert")).toBeNull();
    expect(document.body).toHaveClass("printing-invoice");
    await user.click(within(sheet).getByRole("button", { name: /طباعة/ }));
    expect(print).toHaveBeenCalledOnce();
    await user.click(within(sheet).getByRole("button", { name: /إغلاق/ }));
    expect(screen.queryByRole("dialog", { name: "معاينة الفاتورة الضريبية" })).toBeNull();
    expect(document.body).not.toHaveClass("printing-invoice");
    print.mockRestore();
  });
});
