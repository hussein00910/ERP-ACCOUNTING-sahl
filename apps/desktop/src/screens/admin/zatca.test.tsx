import { screen, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { describe, expect, it } from "vitest";
import type { Item } from "../../api/client";
import { fakeServer } from "../../test/fakeServer";
import { renderApp } from "../../test/renderApp";

const service: Item = { id: 1, code: "S", barcode: null, name_ar: "خدمة صيانة", name_en: null, unit_ar: "مرة", unit_en: null, kind: "service", sale_price: "100.00", vat_rate: "15.00", min_qty: "0.000", active: true };

async function login(fetch: ReturnType<typeof fakeServer>["fetch"]) {
  const user = userEvent.setup();
  renderApp(fetch);
  await user.type(screen.getByLabelText("اسم المستخدم"), "admin");
  await user.type(screen.getByLabelText("كلمة المرور"), "secret-password");
  await user.click(screen.getByRole("button", { name: /دخول/ }));
  await screen.findByRole("menubar");
  return user;
}

describe("ZATCA e-invoicing", () => {
  it("onboards the device, then sends a posted sale and shows ZATCA's answer", async () => {
    const srv = fakeServer({ permissions: ["sales.post", "settings.manage", "masters.write"] });
    srv.items.push(service);
    Object.assign(srv.company, { name_ar: "شركة سهل", vat_number: "399999999900003" });
    const user = await login(srv.fetch);

    await user.click(screen.getByRole("button", { name: "الإدارة" }));
    await user.click(screen.getByRole("menuitem", { name: "الربط مع الهيئة (فاتورة)" }));
    const panel = await screen.findByRole("tabpanel", { name: "الربط مع الهيئة (فاتورة)" });
    expect(await within(panel).findByRole("note")).toHaveTextContent("لم يُسجَّل هذا الجهاز");

    // The OTP is checked before anything is sent.
    await user.type(within(panel).getByLabelText("رمز التحقق (OTP)"), "12");
    await user.click(within(panel).getByRole("button", { name: /تسجيل الجهاز/ }));
    expect(srv.calls.some((c) => c.path === "/zatca/onboard")).toBe(false);
    await user.clear(within(panel).getByLabelText("رمز التحقق (OTP)"));
    await user.type(within(panel).getByLabelText("رمز التحقق (OTP)"), "123345");
    await user.click(within(panel).getByRole("button", { name: /تسجيل الجهاز/ }));

    const steps = await within(panel).findByRole("region", { name: "خطوات التسجيل" });
    expect(within(steps).getAllByRole("listitem")).toHaveLength(8);
    expect(steps).toHaveTextContent("فحص: فاتورة ضريبية مبسطة");
    expect(steps).toHaveTextContent("PASS · REPORTED");
    expect(await within(panel).findByText(/جاهز: الفواتير تُوقَّع/)).toBeInTheDocument();
    expect(srv.calls.find((c) => c.path === "/zatca/onboard")?.body).toEqual({ environment: "developer-portal", otp: "123345" });

    await user.click(screen.getByRole("button", { name: "المبيعات" }));
    await user.click(screen.getByRole("menuitem", { name: "فاتورة مبيعات" }));
    const sale = await screen.findByRole("tabpanel", { name: "فاتورة مبيعات" });
    await user.type(within(sale).getByLabelText("رمز الصنف 1"), "S");
    await user.type(within(sale).getByLabelText("الكمية 1"), "1");
    await user.click(within(sale).getByRole("button", { name: /ترحيل الفاتورة/ }));
    expect(await within(sale).findByRole("status")).toHaveTextContent("الإجمالي 115.00");

    await user.click(within(sale).getByRole("button", { name: /الفاتورة الضريبية/ }));
    const sheet = await screen.findByRole("dialog", { name: "معاينة الفاتورة الضريبية" });
    expect(within(sheet).getByTestId("zatca-status")).toHaveTextContent("لم تُوقَّع للهيئة");
    await user.click(within(sheet).getByRole("button", { name: /إرسال إلى الهيئة/ }));
    expect(await within(sheet).findByText(/أُبلغت الهيئة/)).toBeInTheDocument();
    expect(within(sheet).queryByRole("button", { name: /إرسال إلى الهيئة/ })).toBeNull();
  });

  it("checks the customer's national address digits", async () => {
    const srv = fakeServer({ permissions: ["masters.write"] });
    srv.posting.set("customers_group", "1300");
    const user = await login(srv.fetch);
    await user.click(screen.getByRole("button", { name: "المبيعات" }));
    await user.click(screen.getByRole("menuitem", { name: "العملاء" }));
    const panel = await screen.findByRole("tabpanel", { name: "العملاء" });
    await user.click(within(panel).getByRole("button", { name: /إضافة عميل/ }));
    const dialog = await screen.findByRole("dialog", { name: "إضافة عميل" });
    await user.type(within(dialog).getByLabelText("الاسم بالعربية"), "شركة المشتري");
    await user.type(within(dialog).getByLabelText("رقم المبنى"), "12");
    await user.type(within(dialog).getByLabelText("الرمز البريدي"), "123");
    await user.click(within(dialog).getByRole("button", { name: /حفظ/ }));
    expect(within(dialog).getByText("رقم المبنى 4 أرقام")).toBeInTheDocument();
    expect(within(dialog).getByText("الرمز البريدي 5 أرقام")).toBeInTheDocument();
    expect(srv.calls.some((c) => c.method === "POST" && c.path === "/parties")).toBe(false);

    await user.clear(within(dialog).getByLabelText("رقم المبنى"));
    await user.type(within(dialog).getByLabelText("رقم المبنى"), "١١١١");
    await user.clear(within(dialog).getByLabelText("الرمز البريدي"));
    await user.type(within(dialog).getByLabelText("الرمز البريدي"), "12222");
    await user.type(within(dialog).getByLabelText("المدينة"), "الرياض");
    await user.click(within(dialog).getByRole("button", { name: /حفظ/ }));
    await within(panel).findByText("شركة المشتري");
    expect(srv.parties[0]).toMatchObject({ building_no: "1111", postal_code: "12222", city: "الرياض" });
  });
});
