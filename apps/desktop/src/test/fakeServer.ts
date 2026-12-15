import type { FetchFn } from "../api/client";
import type { Account, Adjustment, Company, Invoice, InvoiceKind, InvoiceLine, Item, Party, PostingSetting, Quotation, Warehouse, ZatcaStatus } from "../api/client";

export interface FakeServerOptions {
  password?: string;
  permissions?: string[];
  accounts?: Account[];
}

/** An in-memory stand-in for erp-server covering the endpoints the client uses. */
export function fakeServer(opts: FakeServerOptions = {}) {
  const password = opts.password ?? "secret-password";
  const permissions = opts.permissions ?? ["accounts.write", "journal.post", "journal.reverse", "reports.read", "reports.export"];
  const accounts: Account[] = [...(opts.accounts ?? [])];
  let token: string | null = null;
  let nextId = accounts.length + 1;
  type Line = { account: string; debit: bigint; credit: bigint };
  const entries = new Map<number, { date: string; reversed: boolean; reversal: boolean; lines: Line[] }>();
  const halalas = (v: unknown) => {
    if (typeof v !== "string") return 0n;
    const neg = v.startsWith("-");
    const [w, f = ""] = v.replace("-", "").split(".");
    const h = BigInt(w!) * 100n + BigInt(f.padEnd(2, "0"));
    return neg ? -h : h;
  };
  const decimal = (h: bigint) => `${h / 100n}.${(h % 100n).toString().padStart(2, "0")}`;
  const signedDecimal = (h: bigint) => (h < 0n ? "-" + decimal(-h) : decimal(h));
  let nextEntry = 1;
  const voucherNo = { receipt: 0, payment: 0 };
  const calls: { method: string; path: string; body: unknown }[] = [];
  type FakeUser = { id: number; username: string; role: string; active: boolean; created_at: string; password: string };
  const users: FakeUser[] = [{ id: 1, username: "admin", role: "admin", active: true, created_at: "2026-12-01T08:00:00Z", password }];
  const roles = [
    { name: "admin", permissions: ["accounts.write", "audit.read", "journal.post", "users.manage"] },
    { name: "accountant", permissions: ["journal.post", "reports.read"] },
  ];
  const parties: Party[] = [];
  const items: Item[] = [];
  const warehouses: Warehouse[] = [{ id: 1, code: "01", name_ar: "المستودع الرئيسي", name_en: "Main warehouse", branch_id: 1, active: true }];
  const posting = new Map<string, string>();
  const company: Company = { name_ar: "", name_en: null, vat_number: null, cr_number: null, street: null, building_no: null, district: null, city: null, postal_code: null, phone: null };
  const POSTING_KEYS = ["customers_group", "suppliers_group", "cash", "sales", "sales_returns", "vat_output", "vat_input", "inventory", "cogs", "purchases", "stock_adjustment"];
  const invoices: Invoice[] = [];
  const quotations: Quotation[] = [];
  const adjustments: Adjustment[] = [];
  const zatca: ZatcaStatus = { onboarded: false, environment: null, status: null, common_name: null, egs_serial: null, invoice_types: null, onboarded_at: null, counter: 0, pending: 0, cleared: 0, reported: 0, rejected: 0 };
  const invoiceNo: Record<InvoiceKind, number> = { sale: 0, sale_return: 0, purchase: 0, purchase_return: 0 };
  /** Stock per item: quantity in thousandths and value in halalas (one warehouse is enough for the UI tests). */
  const stock = new Map<number, { qty: bigint; value: bigint }>();
  const milli = (v: string) => {
    const [w, f = ""] = v.split(".");
    return BigInt(w!) * 1000n + BigInt(f.padEnd(3, "0"));
  };
  const qtyText = (m: bigint) => `${m / 1000n}.${(m % 1000n).toString().padStart(3, "0")}`;
  const round = (a: bigint, b: bigint, d: bigint) => (a * b + d / 2n) / d;
  const audit: { id: number; at: string; user_id: number | null; action: string; target_type: string; target_id: number | null; details: Record<string, unknown> }[] = [];
  const log = (action: string, target_id: number | null, details: Record<string, unknown> = {}) =>
    audit.push({ id: audit.length + 1, at: "2026-12-11T09:30:00Z", user_id: 1, action, target_type: "user", target_id, details });

  const json = (status: number, body: unknown) =>
    new Response(JSON.stringify(body), { status, headers: { "Content-Type": "application/json" } });
  const err = (status: number, code: string, message_ar: string) => json(status, { code, message_ar });

  const fetch: FetchFn = async (input, init) => {
    const url = new URL(input);
    const method = init?.method ?? "GET";
    const body = init?.body ? JSON.parse(String(init.body)) : undefined;
    calls.push({ method, path: url.pathname, body });
    const auth = (init?.headers as Record<string, string> | undefined)?.Authorization;

    if (url.pathname === "/auth/login" && method === "POST") {
      if (body.password !== password) return err(401, "unauthorized", "غير مصرح. يرجى تسجيل الدخول");
      token = "tok-" + Math.random().toString(36).slice(2);
      return json(200, { token });
    }
    if (!token || auth !== `Bearer ${token}`) return err(401, "unauthorized", "غير مصرح. يرجى تسجيل الدخول");
    if (url.pathname === "/auth/me") return json(200, { id: 1, username: "admin", role: "admin", permissions });
    const forbidden = () => err(403, "forbidden", "ليست لديك صلاحية لتنفيذ هذا الإجراء");
    if (url.pathname === "/users" || url.pathname === "/roles" || url.pathname.startsWith("/users/")) {
      if (!permissions.includes("users.manage")) return forbidden();
      if (url.pathname === "/roles") return json(200, roles);
      if (url.pathname === "/users" && method === "GET") {
        return json(200, users.map((u) => ({ id: u.id, username: u.username, role: u.role, active: u.active, created_at: u.created_at })).sort((a, b) => a.username.localeCompare(b.username)));
      }
      if (url.pathname === "/users" && method === "POST") {
        if (String(body.password).trim().length < 12) return err(422, "weak_password", "كلمة المرور ضعيفة: يجب ألا تقل عن 12 حرفًا");
        if (users.some((u) => u.username === body.username)) return err(409, "duplicate_username", "اسم المستخدم مستخدم من قبل");
        const id = users.length + 1;
        users.push({ id, username: body.username, role: body.role, active: true, created_at: "2026-12-11T09:30:00Z", password: body.password });
        log("user.create", id, { username: body.username, role: body.role });
        return json(201, { id });
      }
      const m = /^\/users\/(\d+)$/.exec(url.pathname);
      const u = m && users.find((x) => x.id === Number(m[1]));
      if (!u) return err(404, "not_found", "العنصر المطلوب غير موجود");
      const next = { ...u, ...(body.role ? { role: body.role } : {}), ...(body.active !== undefined ? { active: body.active } : {}) };
      const adminsLeft = users.map((x) => (x.id === u.id ? next : x)).filter((x) => x.active && x.role === "admin").length;
      if (adminsLeft === 0) return err(422, "last_admin", "لا يمكن تنفيذ هذا التغيير: يجب أن يبقى مستخدم نشط واحد على الأقل يملك صلاحية إدارة المستخدمين");
      Object.assign(u, next, body.password ? { password: body.password } : {});
      log("user.update", u.id, { ...body, password: undefined, ...(body.password ? { password_changed: true } : {}) });
      return json(200, { id: u.id });
    }
    if (url.pathname === "/audit") {
      if (!permissions.includes("audit.read")) return forbidden();
      const action = url.searchParams.get("action");
      const before = Number(url.searchParams.get("before_id") ?? Infinity);
      const limit = 2;
      const rows = audit
        .filter((r) => (!action || r.action === action) && r.id < before)
        .reverse()
        .map((r) => ({ ...r, username: users.find((x) => x.id === r.user_id)?.username ?? null }));
      const page = rows.slice(0, limit);
      return json(200, { rows: page, next_before_id: rows.length > limit ? page[page.length - 1]!.id : null });
    }
    if (url.pathname === "/zatca") return json(200, zatca);
    if (url.pathname === "/zatca/onboard" && method === "POST") {
      if (!permissions.includes("settings.manage")) return forbidden();
      if (!/^\d{6}$/.test(body.otp ?? "")) return err(422, "zatca_invalid_otp", "رمز التحقق (OTP) غير صالح: 6 أرقام من بوابة فاتورة");
      if (!company.vat_number) return err(422, "zatca_incomplete_seller_vat", "أكمل اسم المنشأة ورقمها الضريبي في بيانات المنشأة");
      const steps = ["compliance_csid", "compliance_standard_invoice", "compliance_standard_credit_note", "compliance_standard_debit_note", "compliance_simplified_invoice", "compliance_simplified_credit_note", "compliance_simplified_debit_note", "production_csid"].map((step) => ({
        step, ok: true, http_status: 200, validation_status: step.includes("_csid") ? null : "PASS", outcome: step.includes("_csid") ? null : step.includes("standard") ? "CLEARED" : "REPORTED", messages: [], error: null,
      }));
      Object.assign(zatca, { onboarded: true, environment: body.environment, status: "ready", common_name: `SahlERP-${company.vat_number}`, egs_serial: "1-SahlERP|2-0.1.0|3-x", invoice_types: "1100", onboarded_at: "2026-12-13T09:00:00Z" });
      return json(200, { status: "ready", environment: body.environment, steps });
    }
    if (url.pathname === "/zatca/retry" && method === "POST") return json(200, { sent: 0, still_pending: 0 });
    if (/^\/invoices\/\d+\/zatca$/.test(url.pathname) && method === "POST") {
      if (zatca.status !== "ready") return err(409, "zatca_not_onboarded", "لم يُسجَّل الجهاز لدى الهيئة بعد");
      const inv = invoices.find((x) => x.id === Number(url.pathname.split("/")[2]));
      if (!inv) return err(404, "not_found", "العنصر المطلوب غير موجود");
      if (!inv.zatca) {
        const standard = inv.party_vat_number !== null;
        zatca.counter += 1;
        zatca[standard ? "cleared" : "reported"] += 1;
        inv.zatca = { status: standard ? "cleared" : "reported", profile: standard ? "standard" : "simplified", counter: zatca.counter, uuid: "00000000-0000-4000-8000-000000000000", invoice_hash: "hash", qr: inv.qr ?? "", attempts: 1, last_error: null, messages: [], submitted_at: "2026-12-13T09:01:00Z" };
      }
      return json(200, inv.zatca);
    }
    if (url.pathname === "/settings/company") {
      if (method === "PUT") {
        if (!permissions.includes("settings.manage")) return forbidden();
        const c = body as Company;
        if (!c.name_ar?.trim()) return err(422, "empty_company_name", "اسم المنشأة بالعربية مطلوب");
        if (c.vat_number && !/^3\d{13}3$/.test(c.vat_number)) return err(422, "invalid_vat_number", "الرقم الضريبي غير صالح");
        Object.assign(company, c, { name_ar: c.name_ar.trim() });
      }
      return json(200, company);
    }
    if (url.pathname === "/settings/posting") {
      if (method === "PUT") {
        if (!permissions.includes("settings.manage")) return forbidden();
        for (const [k, code] of Object.entries(body as Record<string, string>)) {
          if (!POSTING_KEYS.includes(k)) return err(422, "unknown_setting", "إعداد الترحيل غير معروف");
          if (!accounts.some((a) => a.code === code)) return err(422, "unknown_account", "الحساب غير موجود");
          posting.set(k, code);
        }
      }
      return json(200, POSTING_KEYS.map((key): PostingSetting => ({ key: key as PostingSetting["key"], account_code: posting.get(key) ?? null })));
    }
    if (url.pathname === "/parties" || url.pathname.startsWith("/parties/")) {
      if (method === "GET") return json(200, parties.filter((p) => !url.searchParams.get("kind") || p.kind === url.searchParams.get("kind")));
      if (!permissions.includes("masters.write")) return forbidden();
      if (method === "POST") {
        if (body.building_no && !/^\d{4}$/.test(body.building_no)) return err(422, "invalid_building_no", "رقم المبنى غير صالح: 4 أرقام");
        if (body.postal_code && !/^\d{5}$/.test(body.postal_code)) return err(422, "invalid_postal_code", "الرمز البريدي غير صالح: 5 أرقام");
        const group = posting.get(body.kind === "customer" ? "customers_group" : "suppliers_group");
        if (!group) return err(422, "group_not_configured", "لم يُحدَّد الحساب الرئيسي للعملاء أو الموردين في إعدادات الترحيل");
        const serial = parties.filter((p) => p.kind === body.kind).length + 1;
        const party: Party = { id: parties.length + 1, kind: body.kind, name_ar: body.name_ar, name_en: body.name_en || null, vat_number: body.vat_number || null, phone: body.phone || null, address: body.address || null, street: body.street || null, building_no: body.building_no || null, district: body.district || null, city: body.city || null, postal_code: body.postal_code || null, account_code: group + String(serial).padStart(4, "0"), active: true };
        parties.push(party);
        return json(201, party);
      }
      const p = parties.find((x) => x.id === Number(url.pathname.split("/")[2]));
      if (!p) return err(404, "not_found", "العنصر المطلوب غير موجود");
      for (const k of ["name_ar", "name_en", "vat_number", "phone", "address", "street", "building_no", "district", "city", "postal_code"] as const) if (body[k] !== undefined) p[k] = body[k] || null!;
      if (body.active !== undefined) p.active = body.active;
      return json(200, p);
    }
    if (url.pathname === "/warehouses") {
      if (method === "GET") return json(200, warehouses);
      if (!permissions.includes("masters.write")) return forbidden();
      if (warehouses.some((w) => w.code === body.code)) return err(409, "duplicate_warehouse", "رمز المستودع مستخدم من قبل");
      const w: Warehouse = { id: warehouses.length + 1, code: body.code, name_ar: body.name_ar, name_en: body.name_en || null, branch_id: 1, active: true };
      warehouses.push(w);
      return json(201, w);
    }
    if (url.pathname === "/items" || url.pathname.startsWith("/items/")) {
      if (method === "GET") return json(200, items);
      if (!permissions.includes("masters.write")) return forbidden();
      const fix = (v: string | undefined, places: number) => (v === undefined ? undefined : Number(v).toFixed(places));
      const fields = (b: Record<string, string>) =>
        Object.fromEntries(
          Object.entries({ ...b, sale_price: fix(b.sale_price, 2), vat_rate: fix(b.vat_rate, 2), min_qty: fix(b.min_qty, 3), barcode: b.barcode === "" ? null : b.barcode, name_en: b.name_en === "" ? null : b.name_en, unit_en: b.unit_en === "" ? null : b.unit_en }).filter(([, v]) => v !== undefined),
        );
      if (method === "POST") {
        if (items.some((i) => i.code === body.code)) return err(409, "duplicate_item", "رمز الصنف أو الباركود مستخدم من قبل");
        const item = { id: items.length + 1, barcode: null, name_en: null, unit_en: null, sale_price: "0.00", vat_rate: "15.00", min_qty: "0.000", active: true, ...fields(body) } as Item;
        items.push(item);
        return json(201, item);
      }
      const i = items.find((x) => x.id === Number(url.pathname.split("/")[2]));
      if (!i) return err(404, "not_found", "العنصر المطلوب غير موجود");
      Object.assign(i, fields(body));
      return json(200, i);
    }
    if (url.pathname === "/invoices" && method === "POST") {
      const kind = body.kind as InvoiceKind;
      const perm = kind.startsWith("sale") ? "sales.post" : "purchases.post";
      if (!permissions.includes(perm)) return forbidden();
      const isReturn = kind.endsWith("_return");
      const original = isReturn ? invoices.find((i) => i.id === body.original_id) : undefined;
      if (isReturn && !original) return err(422, "unknown_invoice", "الفاتورة الأصلية غير موجودة");
      const partyId: number | null = original ? original.party_id : (body.party_id ?? null);
      if (body.payment === "credit" && !partyId) return err(422, "party_required", "الفاتورة الآجلة تحتاج عميلًا أو موردًا");
      const lines: InvoiceLine[] = [];
      for (const [n, l] of (body.lines as Record<string, unknown>[]).entries()) {
        const q = milli(String(l.qty));
        let item: Item | undefined;
        let price: bigint, discount: bigint, net: bigint, vat: bigint, rate: string;
        if (original) {
          const o = original.lines.find((x) => x.line_no === l.original_line);
          if (!o) return err(422, "invalid_line", "سطر غير صالح");
          if (q > milli(o.qty) - milli(o.returned_qty)) return err(422, "return_exceeds", "الكمية المرتجعة أكبر من المتبقي في الفاتورة الأصلية");
          item = items.find((i) => i.id === o.item_id);
          price = halalas(o.price);
          discount = round(halalas(o.discount), q, milli(o.qty));
          net = round(halalas(o.net), q, milli(o.qty));
          vat = round(halalas(o.vat), q, milli(o.qty));
          rate = o.vat_rate;
          o.returned_qty = qtyText(milli(o.returned_qty) + q);
        } else {
          item = items.find((i) => i.id === l.item_id && i.active);
          if (!item) return err(422, "unknown_item", "الصنف غير موجود أو موقوف");
          if (l.price === undefined && kind === "purchase") return err(422, "invalid_amount", "المبلغ غير صالح");
          price = l.price === undefined ? halalas(item.sale_price) : halalas(l.price);
          discount = l.discount === undefined ? 0n : halalas(l.discount);
          net = round(q, price, 1000n) - discount;
          rate = item.vat_rate;
          vat = round(net, halalas(rate), 10000n);
        }
        if (item!.kind === "stock") {
          const b = stock.get(item!.id) ?? { qty: 0n, value: 0n };
          const out = kind === "sale" || kind === "purchase_return";
          if (out && b.qty < q) return err(422, "insufficient_stock", "الكمية غير متوفرة في المستودع");
          const cost = out ? (b.qty === q ? b.value : round(b.value, q, b.qty)) : net;
          stock.set(item!.id, out ? { qty: b.qty - q, value: b.value - cost } : { qty: b.qty + q, value: b.value + cost });
        }
        lines.push({ line_no: n + 1, item_id: item!.id, item_code: item!.code, item_name_ar: item!.name_ar, item_name_en: item!.name_en, unit_ar: item!.unit_ar, qty: qtyText(q), price: decimal(price), discount: decimal(discount), net: decimal(net), vat_rate: rate, vat: decimal(vat), total: decimal(net + vat), returned_qty: "0.000", original_line: (l.original_line as number | undefined) ?? null });
      }
      const sum = (f: "net" | "vat") => lines.reduce((a, l) => a + halalas(l[f]), 0n);
      const party = parties.find((p) => p.id === partyId);
      const inv: Invoice = { id: invoices.length + 1, kind, number: ++invoiceNo[kind], date: body.date, payment: body.payment, party_id: partyId, party_name: party?.name_ar ?? null, party_vat_number: party?.vat_number ?? null, warehouse_id: original?.warehouse_id ?? body.warehouse_id ?? 1, original_id: original?.id ?? null, original_number: original?.number ?? null, party_ref: body.party_ref ?? null, memo: body.memo ?? "", net: decimal(sum("net")), vat: decimal(sum("vat")), total: decimal(sum("net") + sum("vat")), entry_id: nextEntry++, created_by: "admin", created_at: "2026-12-11T09:30:00Z", issued_at: "2026-12-11T09:30:00Z", qr: null, zatca: null, lines };
      if ((kind === "sale" || kind === "sale_return") && company.name_ar && company.vat_number) inv.qr = tlvQr([company.name_ar, company.vat_number, inv.issued_at, inv.total, inv.vat]);
      invoices.push(inv);
      return json(201, inv);
    }
    if (url.pathname === "/invoices" && method === "GET") {
      const p = url.searchParams;
      const list = invoices
        .filter((i) => (!p.get("kind") || i.kind === p.get("kind")) && (!p.get("from") || i.date >= p.get("from")!) && (!p.get("to") || i.date <= p.get("to")!))
        .reverse()
        .map(({ id, kind, number, date, payment, party_name, original_number, net, vat, total }) => ({ id, kind, number, date, payment, party_name, original_number, net, vat, total }));
      return json(200, list);
    }
    const invoiceId = /^\/invoices\/(\d+)$/.exec(url.pathname);
    if (invoiceId) {
      const inv = invoices.find((i) => i.id === Number(invoiceId[1]));
      return inv ? json(200, inv) : err(404, "not_found", "العنصر المطلوب غير موجود");
    }
    if (url.pathname === "/stock") {
      return json(
        200,
        items
          .filter((i) => i.kind === "stock" && i.active)
          .map((i) => {
            const b = stock.get(i.id) ?? { qty: 0n, value: 0n };
            const min = milli(i.min_qty);
            return { item_id: i.id, code: i.code, name_ar: i.name_ar, name_en: i.name_en, unit_ar: i.unit_ar, qty: qtyText(b.qty), value: decimal(b.value), avg_cost: decimal(b.qty > 0n ? round(b.value, 1000n, b.qty) : 0n), min_qty: i.min_qty, short: min > 0n && b.qty <= min };
          }),
      );
    }
    if (url.pathname === "/quotations" && method === "POST") {
      if (!permissions.includes("sales.post")) return forbidden();
      if (body.valid_until && body.valid_until < body.date) return err(422, "invalid_valid_until", "تاريخ انتهاء العرض غير صالح: يجب ألا يسبق تاريخ العرض");
      const lines: Quotation["lines"] = [];
      for (const [n, l] of (body.lines as Record<string, unknown>[]).entries()) {
        const item = items.find((i) => i.id === l.item_id && i.active);
        if (!item) return err(422, "unknown_item", "الصنف غير موجود أو موقوف");
        const q = milli(String(l.qty));
        const price = l.price === undefined ? halalas(item.sale_price) : halalas(l.price);
        const discount = l.discount === undefined ? 0n : halalas(l.discount);
        const net = round(q, price, 1000n) - discount;
        const vat = round(net, halalas(item.vat_rate), 10000n);
        lines.push({ line_no: n + 1, item_id: item.id, item_code: item.code, item_name_ar: item.name_ar, item_name_en: item.name_en, unit_ar: item.unit_ar, unit_en: item.unit_en, qty: qtyText(q), price: decimal(price), discount: decimal(discount), net: decimal(net), vat_rate: item.vat_rate, vat: decimal(vat), total: decimal(net + vat) });
      }
      const sum = (f: "net" | "vat") => lines.reduce((a, l) => a + halalas(l[f]), 0n);
      const party = parties.find((p) => p.id === body.party_id);
      const q: Quotation = { id: quotations.length + 1, number: quotations.length + 1, date: body.date, valid_until: body.valid_until ?? null, expired: false, status: "open", party_id: party?.id ?? null, party_name: party?.name_ar ?? null, party_name_en: party?.name_en ?? null, party_vat_number: party?.vat_number ?? null, memo: body.memo ?? "", net: decimal(sum("net")), vat: decimal(sum("vat")), total: decimal(sum("net") + sum("vat")), invoice_id: null, invoice_number: null, created_by: "admin", created_at: "2026-12-14T09:30:00Z", lines };
      quotations.push(q);
      log("quotation.create", q.id);
      return json(201, q);
    }
    if (url.pathname === "/quotations" && method === "GET") {
      const st = url.searchParams.get("status");
      return json(200, quotations.filter((q) => !st || q.status === st).reverse().map((q) => ({ ...q, lines: [] })));
    }
    const quoteAction = /^\/quotations\/(\d+)(?:\/(cancel|convert))?$/.exec(url.pathname);
    if (quoteAction) {
      const q = quotations.find((x) => x.id === Number(quoteAction[1]));
      if (!q) return err(404, "not_found", "العنصر المطلوب غير موجود");
      if (!quoteAction[2]) return json(200, q);
      if (q.status !== "open") return err(409, "quotation_closed", "عرض السعر محوَّل أو ملغى ولا يمكن تغييره");
      if (quoteAction[2] === "cancel") {
        q.status = "cancelled";
        return json(200, q);
      }
      const res = await fetch(new URL("/invoices", url).toString(), {
        method: "POST",
        headers: init?.headers,
        body: JSON.stringify({ kind: "sale", date: body.date, payment: body.payment, party_id: q.party_id ?? undefined, warehouse_id: body.warehouse_id, memo: `عرض سعر رقم ${q.number}`, lines: q.lines.map((l) => ({ item_id: l.item_id, qty: l.qty, price: l.price, discount: l.discount })) }),
      });
      if (res.status !== 201) return res;
      const inv = (await res.clone().json()) as Invoice;
      Object.assign(q, { status: "converted", invoice_id: inv.id, invoice_number: inv.number });
      return res;
    }
    if (url.pathname === "/stock/adjustments" && method === "POST") {
      if (!permissions.includes("inventory.post")) return forbidden();
      const lines: Adjustment["lines"] = [];
      let total = 0n;
      for (const [n, l] of (body.lines as Record<string, unknown>[]).entries()) {
        const item = items.find((i) => i.id === l.item_id)!;
        const b = stock.get(item.id) ?? { qty: 0n, value: 0n };
        const counted = l.counted === undefined ? null : milli(String(l.counted));
        const raw = String(l.qty ?? "0");
        const change = counted !== null ? counted - b.qty : raw.startsWith("-") ? -milli(raw.slice(1)) : milli(raw);
        if (-change > b.qty) return err(422, "insufficient_stock", "الكمية غير متوفرة في المستودع");
        if (change > 0n && l.unit_cost === undefined && b.qty === 0n) return err(422, "cost_required", "أدخل تكلفة الوحدة");
        const value = change > 0n ? (l.unit_cost !== undefined ? round(change, halalas(l.unit_cost), 1000n) : round(b.value, change, b.qty)) : change < 0n ? -(b.qty === -change ? b.value : round(b.value, -change, b.qty)) : 0n;
        stock.set(item.id, { qty: b.qty + change, value: b.value + value });
        total += value;
        lines.push({ line_no: n + 1, item_id: item.id, item_code: item.code, item_name_ar: item.name_ar, item_name_en: item.name_en, unit_ar: item.unit_ar, book_qty: qtyText(b.qty), counted_qty: counted === null ? null : qtyText(counted), qty: change < 0n ? "-" + qtyText(-change) : qtyText(change), value: signedDecimal(value) });
      }
      const a: Adjustment = { id: adjustments.length + 1, number: adjustments.length + 1, kind: body.kind, date: body.date, warehouse_id: body.warehouse_id, warehouse_code: "01", warehouse_name_ar: "المستودع الرئيسي", warehouse_name_en: "Main warehouse", memo: body.memo ?? "", value: signedDecimal(total), entry_id: total === 0n ? null : nextEntry++, created_by: "admin", created_at: "2026-12-14T09:30:00Z", lines };
      adjustments.push(a);
      return json(201, a);
    }
    if (url.pathname === "/stock/adjustments" && method === "GET") return json(200, [...adjustments].reverse().map((a) => ({ ...a, lines: [] })));
    if (url.pathname === "/stock/transfers" && method === "GET") return json(200, []);
    if (url.pathname === "/reports/vat") {
      if (!permissions.includes("reports.read")) return forbidden();
      const from = url.searchParams.get("from")!;
      const to = url.searchParams.get("to")!;
      const groups = new Map<string, { kind: InvoiceKind; vat_rate: string; net: bigint; vat: bigint }>();
      for (const i of invoices.filter((x) => x.date >= from && x.date <= to))
        for (const l of i.lines) {
          const g = groups.get(i.kind + l.vat_rate) ?? { kind: i.kind, vat_rate: l.vat_rate, net: 0n, vat: 0n };
          g.net += halalas(l.net);
          g.vat += halalas(l.vat);
          groups.set(i.kind + l.vat_rate, g);
        }
      const vatOf = (k: InvoiceKind) => [...groups.values()].filter((g) => g.kind === k).reduce((a, g) => a + g.vat, 0n);
      const output = vatOf("sale") - vatOf("sale_return");
      const input = vatOf("purchase") - vatOf("purchase_return");
      return json(200, { from, to, rows: [...groups.values()].map((g) => ({ ...g, net: decimal(g.net), vat: decimal(g.vat) })), output_vat: signedDecimal(output), input_vat: signedDecimal(input), net_vat: signedDecimal(output - input) });
    }
    if (url.pathname === "/accounts" && method === "GET") {
      return json(200, [...accounts].sort((a, b) => (a.code < b.code ? -1 : a.code > b.code ? 1 : 0)));
    }
    if (url.pathname === "/accounts" && method === "POST") {
      if (!permissions.includes("accounts.write")) return err(403, "forbidden", "ليست لديك صلاحية لتنفيذ هذا الإجراء");
      if (accounts.some((a) => a.code === body.code)) return err(409, "duplicate_code", "رمز الحساب مستخدم من قبل");
      const parent = body.parent_code ? accounts.find((a) => a.code === body.parent_code) : undefined;
      if (body.parent_code && !parent) return err(422, "unknown_parent", "الحساب الأب غير موجود");
      if (parent && parent.postable) return err(422, "parent_not_group", "الحساب الأب ليس حساب مجموعة");
      if (parent && parent.kind !== body.kind) return err(422, "kind_mismatch", "يجب أن يكون نوع الحساب مطابقًا لنوع الحساب الأب");
      const created: Account = {
        id: nextId++,
        code: body.code,
        name_ar: body.name_ar,
        name_en: body.name_en ?? null,
        kind: body.kind,
        parent_code: body.parent_code ?? null,
        postable: body.postable ?? true,
        active: true,
      };
      accounts.push(created);
      return json(201, created);
    }
    if (url.pathname === "/journal" && method === "POST") {
      if (!permissions.includes("journal.post")) return err(403, "forbidden", "ليست لديك صلاحية لتنفيذ هذا الإجراء");
      const id = nextEntry++;
      const lines: Line[] = (body.lines as { account: string; debit?: string; credit?: string }[]).map((l) => ({
        account: l.account,
        debit: halalas(l.debit),
        credit: halalas(l.credit),
      }));
      entries.set(id, { date: body.date, reversed: false, reversal: false, lines });
      return json(201, { id });
    }
    const voucher = /^\/vouchers\/(receipt|payment)$/.exec(url.pathname);
    if (voucher && method === "POST") {
      if (!permissions.includes("journal.post")) return err(403, "forbidden", "ليست لديك صلاحية لتنفيذ هذا الإجراء");
      if (body.cash_account === body.counter_account) return err(422, "same_account", "حساب الصندوق أو البنك والحساب المقابل يجب أن يكونا حسابين مختلفين");
      for (const code of [body.cash_account, body.counter_account]) {
        const a = accounts.find((x) => x.code === code);
        if (!a) return err(422, "unknown_account", "الحساب غير موجود");
        if (!a.postable) return err(422, "not_postable", "حساب المجموعة لا يقبل القيود");
      }
      const amount = halalas(body.amount);
      const receipt = voucher[1] === "receipt";
      const [dr, cr] = receipt ? [body.cash_account, body.counter_account] : [body.counter_account, body.cash_account];
      const id = nextEntry++;
      entries.set(id, { date: body.date, reversed: false, reversal: false, lines: [
        { account: dr, debit: amount, credit: 0n },
        { account: cr, debit: 0n, credit: amount },
      ] });
      const voucher_no = ++voucherNo[voucher[1] as "receipt" | "payment"];
      return json(201, { id, voucher_no });
    }
    const rev = /^\/journal\/(\d+)\/reverse$/.exec(url.pathname);
    if (rev && method === "POST") {
      if (!permissions.includes("journal.reverse")) return err(403, "forbidden", "ليست لديك صلاحية لتنفيذ هذا الإجراء");
      const orig = entries.get(Number(rev[1]));
      if (!orig) return err(404, "not_found", "العنصر المطلوب غير موجود");
      if (orig.reversal) return err(409, "cannot_reverse_reversal", "هذا القيد هو قيد عكسي بنفسه، ولا يمكن عكسه");
      if (orig.reversed) return err(409, "already_reversed", "تم عكس هذا القيد من قبل، ولا يمكن عكسه مرة أخرى");
      if (body.date < orig.date) return err(422, "invalid_reversal_date", "تاريخ القيد العكسي لا يمكن أن يسبق تاريخ القيد الأصلي");
      orig.reversed = true;
      const id = nextEntry++;
      const lines = orig.lines.map((l) => ({ account: l.account, debit: l.credit, credit: l.debit }));
      entries.set(id, { date: body.date, reversed: false, reversal: true, lines });
      return json(201, { id });
    }
    const reportName = /^\/reports\/([a-z-]+)$/.exec(url.pathname)?.[1];
    if (reportName && reportName !== "trial-balance" && method === "GET") {
      if (!permissions.includes("reports.read")) return err(403, "forbidden", "ليست لديك صلاحية لتنفيذ هذا الإجراء");
      const format = url.searchParams.get("format") ?? "json";
      if (format !== "json") {
        if (!permissions.includes("reports.export")) return err(403, "forbidden", "ليست لديك صلاحية لتنفيذ هذا الإجراء");
        return new Response(`${format}:${url.searchParams.get("lang") ?? "ar"}`, {
          status: 200,
          headers: { "Content-Disposition": `attachment; filename="${reportName}.${format}"` },
        });
      }
      const from = url.searchParams.get("from") ?? "0000-00-00";
      const to = url.searchParams.get("to") ?? url.searchParams.get("as_of") ?? "9999-99-99";
      const debitNormal = (a: Account) => a.kind === "asset" || a.kind === "expense";
      const statement = (a: Account) => {
        const sign = (d: bigint, c: bigint) => (debitNormal(a) ? d - c : c - d);
        let opening = 0n;
        let balance = 0n;
        let td = 0n;
        let tc = 0n;
        const rows: unknown[] = [];
        for (const [id, e] of entries) {
          for (const l of e.lines) {
            if (l.account !== a.code) continue;
            if (e.date < from) opening += sign(l.debit, l.credit);
            else if (e.date <= to) rows.push({ id, e, l });
          }
        }
        balance = opening;
        const out = (rows as { id: number; e: { date: string }; l: Line }[]).map(({ id, e, l }) => {
          balance += sign(l.debit, l.credit);
          td += l.debit;
          tc += l.credit;
          return { entry_id: id, date: e.date, memo: "", debit: decimal(l.debit), credit: decimal(l.credit), running_balance: signedDecimal(balance) };
        });
        return {
          account: { id: a.id, code: a.code, name_ar: a.name_ar, kind: a.kind, normal_side: debitNormal(a) ? "debit" : "credit" },
          opening_balance: signedDecimal(opening),
          rows: out,
          total_debit: decimal(td),
          total_credit: decimal(tc),
          closing_balance: signedDecimal(balance),
          active: opening !== 0n || out.length > 0,
        };
      };
      if (reportName === "account-statement") {
        const a = accounts.find((x) => x.code === url.searchParams.get("account"));
        if (!a) return err(404, "not_found", "العنصر المطلوب غير موجود");
        const st: Partial<ReturnType<typeof statement>> = statement(a);
        delete st.active;
        return json(200, { ...st, from, to, branch_id: null });
      }
      if (reportName === "general-ledger") {
        const list = [...accounts]
          .filter((a) => a.postable)
          .sort((x, y) => (x.code < y.code ? -1 : 1))
          .map(statement)
          .filter((x) => x.active)
          .map((st: Partial<ReturnType<typeof statement>>) => {
            delete st.active;
            return st;
          });
        return json(200, { from, to, branch_id: null, account_from: null, account_to: null, accounts: list });
      }
      const section = (kind: Account["kind"]) => {
        let total = 0n;
        const rows = accounts
          .filter((a) => a.kind === kind && a.postable)
          .map((a) => {
            const st = statement(a);
            const amt = BigInt(st.closing_balance.replace(".", ""));
            total += amt;
            return { code: a.code, name_ar: a.name_ar, depth: 0, postable: true, amount: st.closing_balance };
          });
        return { rows, total: signedDecimal(total) };
      };
      const h = (sec: { total: string }) => BigInt(sec.total.replace(".", ""));
      const revenue = section("revenue");
      const expenses = section("expense");
      const net = h(revenue) - h(expenses);
      if (reportName === "income-statement") return json(200, { from, to, branch_id: null, revenue, expenses, net_income: signedDecimal(net) });
      if (reportName === "balance-sheet") {
        const assets = section("asset");
        const liabilities = section("liability");
        const equity = section("equity");
        const tle = h(liabilities) + h(equity) + net;
        return json(200, {
          as_of: url.searchParams.get("as_of"),
          branch_id: null,
          assets,
          liabilities,
          equity,
          net_income: signedDecimal(net),
          total_liabilities_and_equity: signedDecimal(tle),
          balanced: h(assets) === tle,
        });
      }
    }
    if (url.pathname === "/reports/trial-balance" && method === "GET") {
      if (!permissions.includes("reports.read")) return err(403, "forbidden", "ليست لديك صلاحية لتنفيذ هذا الإجراء");
      const asOf = url.searchParams.get("as_of");
      if (asOf !== null && !/^\d{4}-\d{2}-\d{2}$/.test(asOf)) return err(422, "invalid_date", "التاريخ غير صالح");
      const format = url.searchParams.get("format") ?? "json";
      if (format !== "json" && !permissions.includes("reports.export")) return err(403, "forbidden", "ليست لديك صلاحية لتنفيذ هذا الإجراء");
      if (format === "pdf" || format === "xlsx") {
        const name = `trial-balance-${asOf ?? "all"}.${format}`;
        // A string body: jsdom's Blob is not accepted by Node's Response.
        return new Response(`${format}:${url.searchParams.get("lang") ?? "ar"}`, {
          status: 200,
          headers: { "Content-Disposition": `attachment; filename="${name}"` },
        });
      }
      const net = new Map<string, bigint>();
      for (const e of entries.values()) {
        if (asOf && e.date > asOf) continue;
        for (const l of e.lines) net.set(l.account, (net.get(l.account) ?? 0n) + l.debit - l.credit);
      }
      let td = 0n;
      let tc = 0n;
      const rows = [...net.entries()]
        .sort(([a], [b]) => (a < b ? -1 : a > b ? 1 : 0))
        .map(([code, n]) => {
          const a = accounts.find((x) => x.code === code);
          const debit = n > 0n ? n : 0n;
          const credit = n < 0n ? -n : 0n;
          td += debit;
          tc += credit;
          return { account_id: a?.id ?? 0, code, name_ar: a?.name_ar ?? code, debit: decimal(debit), credit: decimal(credit) };
        });
      return json(200, { as_of: asOf, branch_id: null, rows, total_debit: decimal(td), total_credit: decimal(tc), balanced: td === tc });
    }
    return err(404, "not_found", "العنصر المطلوب غير موجود");
  };

  return {
    fetch,
    quotations,
    adjustments,
    users,
    audit,
    calls,
    parties,
    items,
    warehouses,
    posting,
    company,
    accounts,
    invoices,
    /** Posts an entry directly, as if another user had: lines are [account, debit, credit] in decimal strings. */
    addEntry: (date: string, lines: [string, string, string][]) => {
      entries.set(nextEntry++, { date, reversed: false, reversal: false, lines: lines.map(([account, d, c]) => ({ account, debit: halalas(d), credit: halalas(c) })) });
    },
    /** Simulates the server forgetting the session (expiry or restart). */
    expireSession: () => {
      token = null;
    },
  };
}

/** ZATCA TLV (tags 1..5) in Base64, as the server builds it. */
export function tlvQr(values: string[]): string {
  const bytes: number[] = [];
  values.forEach((v, i) => {
    const b = new TextEncoder().encode(v);
    bytes.push(i + 1, b.length, ...b);
  });
  return btoa(String.fromCharCode(...bytes));
}

export function acct(code: string, name_ar: string, kind: Account["kind"], parent_code: string | null, postable: boolean, extra: Partial<Account> = {}): Account {
  return { id: 0, code, name_ar, name_en: null, kind, parent_code, postable, active: true, ...extra };
}
