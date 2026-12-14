// HTTP client for erp-server. The session token is held in memory only: it is
// never written to localStorage, so closing the app ends the session.

export type FetchFn = (input: string, init?: RequestInit) => Promise<Response>;

/** A failed request. `status` is 0 when the server could not be reached. */
export class ApiError extends Error {
  constructor(
    public readonly status: number,
    public readonly code: string,
    /** The server's Arabic message, when it sent one. */
    public readonly messageAr: string | null,
  ) {
    super(`${status} ${code}`);
    this.name = "ApiError";
  }
}

export interface ClientOptions {
  baseUrl: string;
  fetch?: FetchFn;
  /** Called on any 401 except from the login request itself. */
  onUnauthorized?: () => void;
}

export interface Account {
  id: number;
  code: string;
  name_ar: string;
  name_en: string | null;
  kind: AccountKind;
  parent_code: string | null;
  postable: boolean;
  active: boolean;
}

// ---- Master data (customers, suppliers, items, warehouses, posting settings)

export type PartyKind = "customer" | "supplier";

/** A customer or supplier; `account_code` is its own sub-account, made by the server. */
export interface Party {
  id: number;
  kind: PartyKind;
  name_ar: string;
  name_en: string | null;
  vat_number: string | null;
  phone: string | null;
  address: string | null;
  /** National address (needed on standard B2B tax invoices). */
  street: string | null;
  building_no: string | null;
  district: string | null;
  city: string | null;
  postal_code: string | null;
  account_code: string;
  active: boolean;
}

export interface NewParty {
  kind: PartyKind;
  name_ar: string;
  name_en?: string;
  vat_number?: string;
  phone?: string;
  address?: string;
  street?: string;
  building_no?: string;
  district?: string;
  city?: string;
  postal_code?: string;
}

/** Only the fields sent change; an empty string clears an optional field. */
export interface PartyChange {
  name_ar?: string;
  name_en?: string;
  vat_number?: string;
  phone?: string;
  address?: string;
  street?: string;
  building_no?: string;
  district?: string;
  city?: string;
  postal_code?: string;
  active?: boolean;
}

export interface Warehouse {
  id: number;
  code: string;
  name_ar: string;
  name_en: string | null;
  branch_id: number;
  active: boolean;
}

export type ItemKind = "stock" | "service";

/** Prices are decimal strings ("12.50"), the VAT rate a percent ("15.00"), quantities have 3 decimals ("5.000"). */
export interface Item {
  id: number;
  code: string;
  barcode: string | null;
  name_ar: string;
  name_en: string | null;
  unit_ar: string;
  unit_en: string | null;
  kind: ItemKind;
  sale_price: string;
  vat_rate: string;
  min_qty: string;
  active: boolean;
}

/** For create, `code`, `name_ar`, `unit_ar` and `kind` are required; for update only the fields sent change. */
export interface ItemInput {
  code?: string;
  barcode?: string;
  name_ar?: string;
  name_en?: string;
  unit_ar?: string;
  unit_en?: string;
  kind?: ItemKind;
  sale_price?: string;
  vat_rate?: string;
  min_qty?: string;
  active?: boolean;
}

export const POSTING_KEYS = ["customers_group", "suppliers_group", "cash", "sales", "sales_returns", "vat_output", "vat_input", "inventory", "cogs", "purchases", "stock_adjustment"] as const;
export type PostingKey = (typeof POSTING_KEYS)[number];

/** Sales and purchase documents. A return points to the invoice it returns. */
export type InvoiceKind = "sale" | "sale_return" | "purchase" | "purchase_return";
export type Payment = "cash" | "credit";

/** One line sent to the server. Amounts and quantities are decimal strings. */
export interface InvoiceLineInput {
  item_id?: number;
  qty: string;
  price?: string;
  discount?: string;
  /** On returns: the line number on the original invoice. */
  original_line?: number;
}

export interface NewInvoice {
  kind: InvoiceKind;
  date: string;
  payment: Payment;
  party_id?: number;
  warehouse_id?: number;
  original_id?: number;
  party_ref?: string;
  memo?: string;
  lines: InvoiceLineInput[];
}

export interface InvoiceLine {
  line_no: number;
  item_id: number;
  item_code: string;
  item_name_ar: string;
  item_name_en: string | null;
  unit_ar: string;
  qty: string;
  price: string;
  discount: string;
  net: string;
  vat_rate: string;
  vat: string;
  total: string;
  /** Quantity returned so far against this line. */
  returned_qty: string;
  original_line: number | null;
}

export interface Invoice {
  id: number;
  kind: InvoiceKind;
  number: number;
  date: string;
  payment: Payment;
  party_id: number | null;
  party_name: string | null;
  party_vat_number: string | null;
  warehouse_id: number;
  original_id: number | null;
  original_number: number | null;
  party_ref: string | null;
  memo: string;
  net: string;
  vat: string;
  total: string;
  entry_id: number;
  created_by: string;
  created_at: string;
  /** Issue time for the tax invoice, UTC (ZATCA QR tag 3). */
  issued_at: string;
  /** ZATCA phase-1 QR payload (Base64 TLV); null on purchases or before the company profile has a VAT number. */
  qr: string | null;
  /** The signed ZATCA (phase 2) document, once this server is onboarded and the sale was signed. */
  zatca: ZatcaDocument | null;
  lines: InvoiceLine[];
}

export type ZatcaEnvironment = "developer-portal" | "simulation" | "core";
export type ZatcaDocStatus = "pending" | "cleared" | "reported" | "rejected";

/** What ZATCA said about one signed invoice. */
export interface ZatcaDocument {
  status: ZatcaDocStatus;
  /** `standard` (B2B, cleared before sharing) or `simplified` (B2C, reported within 24 hours). */
  profile: "standard" | "simplified";
  counter: number;
  uuid: string;
  invoice_hash: string;
  qr: string;
  attempts: number;
  last_error: string | null;
  /** ZATCA's validation messages ("code: message"), errors then warnings. */
  messages: string[];
  submitted_at: string | null;
}

/** This server's e-invoicing device (EGS) as registered with ZATCA. */
export interface ZatcaStatus {
  onboarded: boolean;
  environment: ZatcaEnvironment | null;
  /** `compliance` (checks not all passed) or `ready`. */
  status: "compliance" | "ready" | null;
  common_name: string | null;
  egs_serial: string | null;
  invoice_types: string | null;
  onboarded_at: string | null;
  counter: number;
  pending: number;
  cleared: number;
  reported: number;
  rejected: number;
}

export interface ZatcaOnboard {
  environment: ZatcaEnvironment;
  otp: string;
  branch_name?: string;
  industry?: string;
}

/** One onboarding step with ZATCA's answer. */
export interface ZatcaStep {
  step: string;
  ok: boolean;
  http_status: number | null;
  validation_status: string | null;
  outcome: string | null;
  messages: string[];
  error: string | null;
}

export interface ZatcaOnboardResult {
  status: "compliance" | "ready";
  environment: ZatcaEnvironment;
  steps: ZatcaStep[];
}

/** The business that issues the invoices (the seller on tax invoices). */
export interface Company {
  name_ar: string;
  name_en: string | null;
  vat_number: string | null;
  cr_number: string | null;
  street: string | null;
  building_no: string | null;
  district: string | null;
  city: string | null;
  postal_code: string | null;
  phone: string | null;
}

export interface InvoiceSummary {
  id: number;
  kind: InvoiceKind;
  number: number;
  date: string;
  payment: Payment;
  party_name: string | null;
  original_number: number | null;
  net: string;
  vat: string;
  total: string;
}

export interface InvoiceFilter {
  kind?: InvoiceKind;
  from?: string;
  to?: string;
  party_id?: string;
}

export interface StockRow {
  item_id: number;
  code: string;
  name_ar: string;
  name_en: string | null;
  unit_ar: string;
  qty: string;
  value: string;
  avg_cost: string;
  min_qty: string;
  /** At or below the shortage limit (only when a limit is set). */
  short: boolean;
}

export interface VatReport {
  from: string;
  to: string;
  rows: { kind: InvoiceKind; vat_rate: string; net: string; vat: string }[];
  output_vat: string;
  input_vat: string;
  net_vat: string;
}

// ---- Quotations and stock documents

export type QuotationStatus = "open" | "converted" | "cancelled";

export interface QuotationLineInput {
  item_id: number;
  qty: string;
  price?: string;
  discount?: string;
}

export interface NewQuotation {
  date: string;
  /** Last day the offer holds; none means no limit. */
  valid_until?: string;
  /** Without a customer the quotation can only become a cash invoice. */
  party_id?: number;
  memo?: string;
  lines: QuotationLineInput[];
}

export interface QuotationLine {
  line_no: number;
  item_id: number;
  item_code: string;
  item_name_ar: string;
  item_name_en: string | null;
  unit_ar: string;
  unit_en: string | null;
  qty: string;
  price: string;
  discount: string;
  net: string;
  vat_rate: string;
  vat: string;
  total: string;
}

export interface Quotation {
  id: number;
  number: number;
  date: string;
  valid_until: string | null;
  /** Open but past its last valid day. */
  expired: boolean;
  status: QuotationStatus;
  party_id: number | null;
  party_name: string | null;
  party_name_en: string | null;
  party_vat_number: string | null;
  memo: string;
  net: string;
  vat: string;
  total: string;
  invoice_id: number | null;
  invoice_number: number | null;
  created_by: string;
  created_at: string;
  /** Empty in lists. */
  lines: QuotationLine[];
}

export interface QuotationFilter {
  status?: QuotationStatus;
  from?: string;
  to?: string;
}

export interface ConvertQuotation {
  date: string;
  payment: Payment;
  warehouse_id?: number;
  memo?: string;
}

/** `adjust`: signed quantity changes. `count`: counted quantities from a stocktake. */
export type AdjustmentKind = "adjust" | "count";

export interface AdjustmentLineInput {
  item_id: number;
  /** Signed change (adjust). */
  qty?: string;
  /** Counted quantity (count). */
  counted?: string;
  /** Cost of each unit added; defaults to the average cost. */
  unit_cost?: string;
}

export interface NewAdjustment {
  kind: AdjustmentKind;
  date: string;
  warehouse_id: number;
  memo?: string;
  lines: AdjustmentLineInput[];
}

export interface AdjustmentLine {
  line_no: number;
  item_id: number;
  item_code: string;
  item_name_ar: string;
  item_name_en: string | null;
  unit_ar: string;
  book_qty: string;
  counted_qty: string | null;
  qty: string;
  value: string;
}

export interface Adjustment {
  id: number;
  number: number;
  kind: AdjustmentKind;
  date: string;
  warehouse_id: number;
  warehouse_code: string;
  warehouse_name_ar: string;
  warehouse_name_en: string | null;
  memo: string;
  /** Signed value posted (increase positive). */
  value: string;
  /** Null when the net value is zero. */
  entry_id: number | null;
  created_by: string;
  created_at: string;
  lines: AdjustmentLine[];
}

export interface NewTransfer {
  date: string;
  from_warehouse_id: number;
  to_warehouse_id: number;
  memo?: string;
  lines: { item_id: number; qty: string }[];
}

export interface TransferLine {
  line_no: number;
  item_id: number;
  item_code: string;
  item_name_ar: string;
  item_name_en: string | null;
  unit_ar: string;
  qty: string;
  value: string;
}

export interface Transfer {
  id: number;
  number: number;
  date: string;
  from_warehouse_id: number;
  from_warehouse_code: string;
  from_warehouse_name_ar: string;
  to_warehouse_id: number;
  to_warehouse_code: string;
  to_warehouse_name_ar: string;
  memo: string;
  value: string;
  created_by: string;
  created_at: string;
  lines: TransferLine[];
}

export type MovementDocType = "sale" | "sale_return" | "purchase" | "purchase_return" | "adjust" | "count" | "transfer_in" | "transfer_out";

export interface MovementRow {
  date: string;
  doc_type: MovementDocType;
  doc_id: number;
  doc_number: number;
  warehouse_code: string;
  party_name: string | null;
  qty_in: string;
  qty_out: string;
  value: string;
  balance_qty: string;
  balance_value: string;
}

export interface ItemMovement {
  item_id: number;
  item_code: string;
  item_name_ar: string;
  item_name_en: string | null;
  unit_ar: string;
  unit_en: string | null;
  warehouse_id: number | null;
  from: string;
  to: string;
  opening_qty: string;
  opening_value: string;
  total_in: string;
  total_out: string;
  closing_qty: string;
  closing_value: string;
  rows: MovementRow[];
  truncated: boolean;
}

export interface PostingSetting {
  key: PostingKey;
  account_code: string | null;
}

export type AccountKind = "asset" | "liability" | "equity" | "revenue" | "expense";
export const ACCOUNT_KINDS: readonly AccountKind[] = ["asset", "liability", "equity", "revenue", "expense"];

export interface NewAccount {
  code: string;
  name_ar: string;
  name_en?: string | null;
  kind: AccountKind;
  parent_code?: string | null;
  postable?: boolean;
}

export interface JournalLineIn {
  account: string;
  debit?: string;
  credit?: string;
  memo?: string;
}

export interface NewJournal {
  date: string;
  memo?: string;
  branch_id?: number;
  lines: JournalLineIn[];
}

export type VoucherKind = "receipt" | "payment";

export interface NewVoucher {
  date: string;
  branch_id?: number;
  /** The cash or bank account the money moves through. */
  cash_account: string;
  /** The other side: customer, supplier, income or expense account. */
  counter_account: string;
  /** Positive decimal string, e.g. "500.00". */
  amount: string;
  memo?: string;
}

export interface Me {
  id: number;
  /** Sent by servers from the user-management release on. */
  username?: string;
  role?: string;
  permissions: string[];
}

export interface UserRow {
  id: number;
  username: string;
  role: string;
  active: boolean;
  /** UTC, e.g. "2026-12-11T09:30:00Z". */
  created_at: string;
}

export interface Role {
  name: string;
  permissions: string[];
}

export interface NewUser {
  username: string;
  password: string;
  role: string;
}

export interface UserChange {
  role?: string;
  active?: boolean;
  password?: string;
}

export interface AuditRow {
  id: number;
  /** UTC, e.g. "2026-12-11T09:30:00Z". */
  at: string;
  user_id: number | null;
  username: string | null;
  action: string;
  target_type: string;
  target_id: number | null;
  details: Record<string, unknown>;
}

export interface AuditPage {
  rows: AuditRow[];
  /** Pass as `before_id` for the next (older) page; null on the last page. */
  next_before_id: number | null;
}

export interface AuditFilter {
  from?: string;
  to?: string;
  user_id?: string;
  /** Exact action, or a prefix ending in "." such as "user.". */
  action?: string;
  before_id?: string;
}

/** Trims a trailing slash and checks the scheme. Returns null when invalid. */
export interface TrialBalanceRow {
  account_id: number;
  code: string;
  name_ar: string;
  /** Decimal strings, e.g. "1150.50". */
  debit: string;
  credit: string;
}

export interface TrialBalance {
  as_of: string | null;
  branch_id: number | null;
  rows: TrialBalanceRow[];
  total_debit: string;
  total_credit: string;
  balanced: boolean;
}

export type ExportFormat = "pdf" | "xlsx";

/** Report endpoints under /reports/ that the screens read and export. */
export type ReportPath = "trial-balance" | "account-statement" | "general-ledger" | "income-statement" | "balance-sheet";

export type ReportParams = Record<string, string | undefined>;

export interface ReportAccount {
  id: number;
  code: string;
  name_ar: string;
  kind: AccountKind;
  normal_side: "debit" | "credit";
}

export interface StatementRow {
  entry_id: number;
  date: string;
  memo: string;
  debit: string;
  credit: string;
  /** On the account's normal side; negative means the abnormal side. */
  running_balance: string;
}

export interface AccountStatement {
  account: ReportAccount;
  from: string;
  to: string;
  branch_id: number | null;
  opening_balance: string;
  rows: StatementRow[];
  total_debit: string;
  total_credit: string;
  closing_balance: string;
}

export interface GeneralLedger {
  from: string;
  to: string;
  branch_id: number | null;
  account_from: string | null;
  account_to: string | null;
  accounts: Omit<AccountStatement, "from" | "to" | "branch_id">[];
}

export interface RolledRow {
  code: string;
  name_ar: string;
  /** 0 for a root account. */
  depth: number;
  postable: boolean;
  /** A group's amount includes its descendants. */
  amount: string;
}

export interface Section {
  rows: RolledRow[];
  total: string;
}

export interface IncomeStatement {
  from: string;
  to: string;
  branch_id: number | null;
  revenue: Section;
  expenses: Section;
  net_income: string;
}

export interface BalanceSheet {
  as_of: string | null;
  branch_id: number | null;
  assets: Section;
  liabilities: Section;
  equity: Section;
  net_income: string;
  total_liabilities_and_equity: string;
  balanced: boolean;
}

function query(params: Record<string, string | undefined>): string {
  const q = new URLSearchParams();
  for (const [k, v] of Object.entries(params)) if (v) q.set(k, v);
  const s = q.toString();
  return s ? `?${s}` : "";
}

export function normalizeBaseUrl(raw: string): string | null {
  const s = raw.trim().replace(/\/+$/, "");
  if (!/^https?:\/\/[^\s/]+/i.test(s)) return null;
  try {
    new URL(s);
  } catch {
    return null;
  }
  return s;
}

export class ApiClient {
  private token: string | null = null;
  private readonly fetchFn: FetchFn;

  constructor(private readonly opts: ClientOptions) {
    this.fetchFn = opts.fetch ?? ((input, init) => globalThis.fetch(input, init));
  }

  get baseUrl(): string {
    return this.opts.baseUrl;
  }

  setToken(token: string | null): void {
    this.token = token;
  }

  hasToken(): boolean {
    return this.token !== null;
  }

  private async send(method: string, path: string, body?: unknown, isLogin = false): Promise<Response> {
    const headers: Record<string, string> = { Accept: "application/json" };
    if (body !== undefined) headers["Content-Type"] = "application/json";
    if (this.token && !isLogin) headers.Authorization = `Bearer ${this.token}`;
    let res: Response;
    try {
      res = await this.fetchFn(this.opts.baseUrl + path, {
        method,
        headers,
        body: body === undefined ? undefined : JSON.stringify(body),
      });
    } catch {
      throw new ApiError(0, "network", null);
    }
    if (!res.ok) {
      let code = `http_${res.status}`;
      let messageAr: string | null = null;
      try {
        const data = (await res.json()) as { code?: unknown; message_ar?: unknown };
        if (typeof data.code === "string") code = data.code;
        if (typeof data.message_ar === "string") messageAr = data.message_ar;
      } catch {
        // Body was not JSON; keep the generic code.
      }
      if (res.status === 401 && !isLogin) {
        this.token = null;
        this.opts.onUnauthorized?.();
      }
      throw new ApiError(res.status, code, messageAr);
    }
    return res;
  }

  async request<T>(method: string, path: string, body?: unknown): Promise<T> {
    const res = await this.send(method, path, body);
    if (res.status === 204) return undefined as T;
    return (await res.json()) as T;
  }

  /** For file downloads (PDF / Excel exports). Returns the blob and the server's file name. */
  async requestBlob(path: string): Promise<{ blob: Blob; filename: string | null }> {
    const res = await this.send("GET", path);
    const disposition = res.headers.get("Content-Disposition") ?? "";
    const m = /filename="([^"]+)"/.exec(disposition);
    return { blob: await res.blob(), filename: m ? m[1]! : null };
  }

  async login(username: string, password: string): Promise<string> {
    const res = await this.send("POST", "/auth/login", { username, password }, true);
    const { token } = (await res.json()) as { token: string };
    this.token = token;
    return token;
  }

  me(): Promise<Me> {
    return this.request<Me>("GET", "/auth/me");
  }

  listUsers(): Promise<UserRow[]> {
    return this.request<UserRow[]>("GET", "/users");
  }

  listRoles(): Promise<Role[]> {
    return this.request<Role[]>("GET", "/roles");
  }

  createUser(input: NewUser): Promise<{ id: number }> {
    return this.request<{ id: number }>("POST", "/users", input);
  }

  updateUser(id: number, change: UserChange): Promise<{ id: number }> {
    return this.request<{ id: number }>("PATCH", `/users/${id}`, change);
  }

  /** One page of the audit log, newest first. Dates are local days of this computer. */
  auditLog(filter: AuditFilter = {}): Promise<AuditPage> {
    const tz_offset = String(-new Date().getTimezoneOffset());
    return this.request<AuditPage>("GET", "/audit" + query({ ...filter, tz_offset }));
  }

  listParties(kind?: PartyKind): Promise<Party[]> {
    return this.request<Party[]>("GET", "/parties" + query({ kind }));
  }

  createParty(input: NewParty): Promise<Party> {
    return this.request<Party>("POST", "/parties", input);
  }

  updateParty(id: number, change: PartyChange): Promise<Party> {
    return this.request<Party>("PATCH", `/parties/${id}`, change);
  }

  listWarehouses(): Promise<Warehouse[]> {
    return this.request<Warehouse[]>("GET", "/warehouses");
  }

  createWarehouse(input: { code: string; name_ar: string; name_en?: string }): Promise<Warehouse> {
    return this.request<Warehouse>("POST", "/warehouses", input);
  }

  listItems(): Promise<Item[]> {
    return this.request<Item[]>("GET", "/items");
  }

  createItem(input: ItemInput): Promise<Item> {
    return this.request<Item>("POST", "/items", input);
  }

  updateItem(id: number, change: ItemInput): Promise<Item> {
    return this.request<Item>("PATCH", `/items/${id}`, change);
  }

  postingSettings(): Promise<PostingSetting[]> {
    return this.request<PostingSetting[]>("GET", "/settings/posting");
  }

  /** Sets the keys sent to the accounts with these codes (needs `settings.manage`). */
  savePostingSettings(change: Partial<Record<PostingKey, string>>): Promise<PostingSetting[]> {
    return this.request<PostingSetting[]>("PUT", "/settings/posting", change);
  }

  company(): Promise<Company> {
    return this.request<Company>("GET", "/settings/company");
  }

  /** Replaces the company profile (needs `settings.manage`). */
  saveCompany(company: Company): Promise<Company> {
    return this.request<Company>("PUT", "/settings/company", company);
  }

  zatcaStatus(): Promise<ZatcaStatus> {
    return this.request<ZatcaStatus>("GET", "/zatca");
  }

  /** Registers this server with ZATCA: CSR, compliance CSID, the six checks, production CSID (needs `settings.manage`). */
  zatcaOnboard(input: ZatcaOnboard): Promise<ZatcaOnboardResult> {
    return this.request<ZatcaOnboardResult>("POST", "/zatca/onboard", input);
  }

  /** Signs (if needed) and sends one sale or return to ZATCA (needs `sales.post`). */
  sendToZatca(invoiceId: number): Promise<ZatcaDocument> {
    return this.request<ZatcaDocument>("POST", `/invoices/${invoiceId}/zatca`);
  }

  /** Resends every pending document. */
  zatcaRetry(): Promise<{ sent: number; still_pending: number }> {
    return this.request<{ sent: number; still_pending: number }>("POST", "/zatca/retry");
  }

  /** Posts an invoice or a return; the server prices it, moves stock and posts its journal entry. */
  createInvoice(input: NewInvoice): Promise<Invoice> {
    return this.request<Invoice>("POST", "/invoices", input);
  }

  /** Newest first, at most 1000. */
  listInvoices(filter: InvoiceFilter = {}): Promise<InvoiceSummary[]> {
    return this.request<InvoiceSummary[]>("GET", "/invoices" + query({ ...filter }));
  }

  getInvoice(id: number): Promise<Invoice> {
    return this.request<Invoice>("GET", `/invoices/${id}`);
  }

  /** Stock items with quantity, value and average cost, in one warehouse or all. */
  stock(warehouseId?: number): Promise<StockRow[]> {
    return this.request<StockRow[]>("GET", "/stock" + query({ warehouse_id: warehouseId ? String(warehouseId) : undefined }));
  }

  createQuotation(input: NewQuotation): Promise<Quotation> {
    return this.request<Quotation>("POST", "/quotations", input);
  }

  /** Newest first, without lines. */
  listQuotations(filter: QuotationFilter = {}): Promise<Quotation[]> {
    return this.request<Quotation[]>("GET", "/quotations" + query({ ...filter }));
  }

  getQuotation(id: number): Promise<Quotation> {
    return this.request<Quotation>("GET", `/quotations/${id}`);
  }

  cancelQuotation(id: number): Promise<Quotation> {
    return this.request<Quotation>("POST", `/quotations/${id}/cancel`);
  }

  /** Posts a sales invoice from an open quotation. */
  convertQuotation(id: number, input: ConvertQuotation): Promise<Invoice> {
    return this.request<Invoice>("POST", `/quotations/${id}/convert`, input);
  }

  /** Posts a stock adjustment or stocktake and its journal entry (needs `inventory.post`). */
  createAdjustment(input: NewAdjustment): Promise<Adjustment> {
    return this.request<Adjustment>("POST", "/stock/adjustments", input);
  }

  listAdjustments(): Promise<Adjustment[]> {
    return this.request<Adjustment[]>("GET", "/stock/adjustments");
  }

  getAdjustment(id: number): Promise<Adjustment> {
    return this.request<Adjustment>("GET", `/stock/adjustments/${id}`);
  }

  /** Moves stock between warehouses at average cost (needs `inventory.post`). */
  createTransfer(input: NewTransfer): Promise<Transfer> {
    return this.request<Transfer>("POST", "/stock/transfers", input);
  }

  listTransfers(): Promise<Transfer[]> {
    return this.request<Transfer[]>("GET", "/stock/transfers");
  }

  getTransfer(id: number): Promise<Transfer> {
    return this.request<Transfer>("GET", `/stock/transfers/${id}`);
  }

  /** Every move of one item in a period with running balance (needs `reports.read`). */
  itemMovement(itemId: number, from: string, to: string, warehouseId?: number): Promise<ItemMovement> {
    return this.request<ItemMovement>("GET", "/reports/item-movement" + query({ item_id: String(itemId), from, to, warehouse_id: warehouseId ? String(warehouseId) : undefined }));
  }

  /** Net amounts and VAT by kind and rate for a period, and the VAT due (needs `reports.read`). */
  vatReport(from: string, to: string): Promise<VatReport> {
    return this.request<VatReport>("GET", "/reports/vat" + query({ from, to }));
  }

  listAccounts(): Promise<Account[]> {
    return this.request<Account[]>("GET", "/accounts");
  }

  createAccount(input: NewAccount): Promise<Account> {
    return this.request<Account>("POST", "/accounts", input);
  }

  postJournal(input: NewJournal): Promise<{ id: number }> {
    return this.request<{ id: number }>("POST", "/journal", input);
  }

  reverseJournal(id: number, date: string, memo?: string): Promise<{ id: number }> {
    return this.request<{ id: number }>("POST", `/journal/${id}/reverse`, memo ? { date, memo } : { date });
  }

  /** Receipt: debits the cash account, credits the counter account. Payment: the opposite. */
  postVoucher(kind: VoucherKind, input: NewVoucher): Promise<{ id: number; voucher_no: number }> {
    return this.request<{ id: number; voucher_no: number }>("POST", `/vouchers/${kind}`, input);
  }

  /** Any report as JSON. Empty parameters are left out. */
  report<T>(path: ReportPath, params: ReportParams = {}): Promise<T> {
    return this.request<T>("GET", `/reports/${path}` + query(params));
  }

  /** Any report as a PDF or Excel file built by the server (needs `reports.export`). */
  reportFile(path: ReportPath, format: ExportFormat, lang: "ar" | "en", params: ReportParams = {}): Promise<{ blob: Blob; filename: string | null }> {
    return this.requestBlob(`/reports/${path}` + query({ ...params, format, lang }));
  }

  /** Net balance of every account with journal lines; `asOf` (YYYY-MM-DD) limits it to entries on or before that day. */
  trialBalance(asOf?: string): Promise<TrialBalance> {
    return this.request<TrialBalance>("GET", "/reports/trial-balance" + query({ as_of: asOf }));
  }

  /** The same report as a PDF or Excel file, built by the server (needs `reports.export`). */
  trialBalanceFile(format: ExportFormat, lang: "ar" | "en", asOf?: string): Promise<{ blob: Blob; filename: string | null }> {
    return this.requestBlob("/reports/trial-balance" + query({ as_of: asOf, format, lang }));
  }
}
