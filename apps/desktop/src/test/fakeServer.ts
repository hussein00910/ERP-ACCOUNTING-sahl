import type { FetchFn } from "../api/client";
import type { Account } from "../api/client";

export interface FakeServerOptions {
  password?: string;
  permissions?: string[];
  accounts?: Account[];
}

/** An in-memory stand-in for erp-server covering the endpoints the client uses. */
export function fakeServer(opts: FakeServerOptions = {}) {
  const password = opts.password ?? "secret-password";
  const permissions = opts.permissions ?? ["accounts.write", "journal.post", "journal.reverse", "reports.read"];
  const accounts: Account[] = [...(opts.accounts ?? [])];
  let token: string | null = null;
  let nextId = accounts.length + 1;
  const entries = new Map<number, { date: string; reversed: boolean; reversal: boolean }>();
  let nextEntry = 1;
  const calls: { method: string; path: string; body: unknown }[] = [];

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
    if (url.pathname === "/auth/me") return json(200, { id: 1, permissions });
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
      entries.set(id, { date: body.date, reversed: false, reversal: false });
      return json(201, { id });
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
      entries.set(id, { date: body.date, reversed: false, reversal: true });
      return json(201, { id });
    }
    return err(404, "not_found", "العنصر المطلوب غير موجود");
  };

  return {
    fetch,
    calls,
    accounts,
    /** Simulates the server forgetting the session (expiry or restart). */
    expireSession: () => {
      token = null;
    },
  };
}

export function acct(code: string, name_ar: string, kind: Account["kind"], parent_code: string | null, postable: boolean, extra: Partial<Account> = {}): Account {
  return { id: 0, code, name_ar, name_en: null, kind, parent_code, postable, active: true, ...extra };
}
