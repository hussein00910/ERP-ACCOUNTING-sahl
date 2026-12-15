import { useEffect, useId, useMemo, useState, type FormEvent } from "react";
import { CheckCircle2, FilePlus2, Plus, Printer, Send, Trash2 } from "lucide-react";
import type { Invoice, InvoiceLineInput, Item, Party, Payment, Quotation, Warehouse } from "../../api/client";
import { errorText } from "../../api/errors";
import { useI18n } from "../../i18n/I18n";
import type { MessageKey } from "../../i18n/ar";
import { formatMoney, normalizeDigits, parseMoney } from "../../lib/money";
import { useActiveSession } from "../../session/Session";
import { isValidDate, today } from "../journal/entry";
import { QuotationPrint } from "./QuotationPrint";
import { TaxInvoice } from "./TaxInvoice";
import { formatRate, halalas, lineAmounts, parseQty, qtyWire, rateBp, showMoney, sumAmounts, type LineAmounts } from "./calc";

export type InvoiceSide = "sale" | "purchase";

interface Row {
  key: number;
  item: string;
  qty: string;
  price: string;
  discount: string;
}

interface RowCheck {
  item: Item | null;
  amounts: LineAmounts | null;
  errors: Partial<Record<"item" | "qty" | "price" | "discount", MessageKey>>;
  blank: boolean;
}

let nextKey = 1;
const emptyRow = (): Row => ({ key: nextKey++, item: "", qty: "", price: "", discount: "" });

/** Money from user input: null when blank, "bad" when not a valid non-negative amount. */
function money(s: string): bigint | null | "bad" {
  if (!s.trim()) return null;
  try {
    const v = parseMoney(s);
    return v < 0n ? "bad" : v;
  } catch {
    return "bad";
  }
}

/** Finds an item by its code or barcode, as typed. */
export function findItem(items: readonly Item[], typed: string): Item | null {
  const s = normalizeDigits(typed.trim());
  if (!s) return null;
  return items.find((i) => i.code === s) ?? items.find((i) => i.barcode === s) ?? null;
}

/** Checks one line the way the server will; a fully blank line is skipped. */
export function checkRow(row: Row, items: readonly Item[], side: InvoiceSide): RowCheck {
  const errors: RowCheck["errors"] = {};
  const blank = !row.item.trim() && !row.qty.trim() && !row.price.trim() && !row.discount.trim();
  if (blank) return { item: null, amounts: null, errors, blank };
  const item = findItem(items, row.item);
  if (!item || !item.active) errors.item = "invoice.err.item";
  const qty = parseQty(row.qty);
  if (qty === null || qty === 0n) errors.qty = "invoice.err.qty";
  let price = money(row.price);
  if (price === "bad") errors.price = "invoice.err.price";
  else if (price === null) {
    if (side === "purchase") errors.price = "invoice.err.priceRequired";
    else price = item ? halalas(item.sale_price) : 0n;
  }
  const discount = money(row.discount);
  if (discount === "bad") errors.discount = "invoice.err.discount";
  let amounts: LineAmounts | null = null;
  if (item && qty && typeof price === "bigint" && discount !== "bad") {
    amounts = lineAmounts(qty, price, discount ?? 0n, rateBp(item.vat_rate));
    if (amounts.net < 0n) errors.discount = "invoice.err.discount";
    else if (amounts.net === 0n && !errors.qty) errors.price = "invoice.err.zero";
  }
  return { item, amounts, errors, blank };
}

/**
 * Sales or purchase invoice. Each line takes an item (by code or barcode), a
 * quantity, a price (a sale defaults to the item's price) and a discount; VAT
 * comes from the item. Cash invoices post to the cash account, credit ones to
 * the customer's or supplier's own account. Posting moves the stock and
 * writes the journal entry in one step on the server.
 */
export function InvoiceScreen({ side, quote = false }: { side: InvoiceSide; quote?: boolean }) {
  const { t, lang } = useI18n();
  const { client, can } = useActiveSession();
  const listId = useId();
  const [items, setItems] = useState<Item[]>([]);
  const [parties, setParties] = useState<Party[]>([]);
  const [warehouses, setWarehouses] = useState<Warehouse[]>([]);
  const [loadError, setLoadError] = useState<string | null>(null);
  const [date, setDate] = useState(today);
  const [payment, setPayment] = useState<Payment>("cash");
  const [partyId, setPartyId] = useState("");
  const [warehouseId, setWarehouseId] = useState("");
  const [partyRef, setPartyRef] = useState("");
  const [memo, setMemo] = useState("");
  const [rows, setRows] = useState<Row[]>(() => [emptyRow(), emptyRow(), emptyRow()]);
  const [tried, setTried] = useState(false);
  const [busy, setBusy] = useState(false);
  const [serverError, setServerError] = useState<string | null>(null);
  const [validUntil, setValidUntil] = useState("");
  const [posted, setPosted] = useState<Invoice | null>(null);
  const [postedQuote, setPostedQuote] = useState<Quotation | null>(null);
  const [printing, setPrinting] = useState(false);
  const sale = side === "sale";
  const canPost = can(sale ? "sales.post" : "purchases.post");

  useEffect(() => {
    let alive = true;
    Promise.all([client.listItems(), client.listParties(sale ? "customer" : "supplier"), client.listWarehouses()]).then(
      ([i, p, w]) => {
        if (!alive) return;
        setItems(i.filter((x) => x.active));
        setParties(p.filter((x) => x.active));
        const active = w.filter((x) => x.active);
        setWarehouses(active);
        setWarehouseId((cur) => cur || String((active.find((x) => x.code === "01") ?? active[0])?.id ?? ""));
      },
      (err) => alive && setLoadError(errorText(err, lang, t)),
    );
    return () => {
      alive = false;
    };
  }, [client, sale, lang, t]);

  const checks = useMemo(() => rows.map((r) => checkRow(r, items, side)), [rows, items, side]);
  const used = checks.filter((c) => !c.blank);
  const totals = sumAmounts(used.flatMap((c) => (c.amounts && Object.keys(c.errors).length === 0 ? [c.amounts] : [])));
  const name = (x: { name_ar: string; name_en: string | null }) => (lang === "en" && x.name_en ? x.name_en : x.name_ar);

  const headerErrors: MessageKey[] = [];
  if (!isValidDate(date)) headerErrors.push("journal.err.date");
  if (quote && validUntil && (!isValidDate(validUntil) || validUntil < date)) headerErrors.push("quote.err.validUntil");
  if (!quote && payment === "credit" && !partyId) headerErrors.push(sale ? "invoice.err.customer" : "invoice.err.supplier");
  if (used.length === 0) headerErrors.push("invoice.err.noLines");
  const valid = headerErrors.length === 0 && used.every((c) => Object.keys(c.errors).length === 0);

  const setRow = (key: number, patch: Partial<Row>) => setRows((rs) => rs.map((r) => (r.key === key ? { ...r, ...patch } : r)));

  function reset() {
    setRows([emptyRow(), emptyRow(), emptyRow()]);
    setPartyRef("");
    setMemo("");
    setValidUntil("");
    setTried(false);
  }

  async function submit(e: FormEvent) {
    e.preventDefault();
    setTried(true);
    setServerError(null);
    if (!valid || busy) return;
    const lines: InvoiceLineInput[] = rows.flatMap((r, i) => {
      const c = checks[i]!;
      if (c.blank) return [];
      const line: InvoiceLineInput = { item_id: c.item!.id, qty: qtyWire(parseQty(r.qty)!) };
      const price = money(r.price);
      const discount = money(r.discount);
      if (typeof price === "bigint") line.price = normalizeDigits(r.price.trim()).replace(/,/g, "");
      if (typeof discount === "bigint" && discount > 0n) line.discount = normalizeDigits(r.discount.trim()).replace(/,/g, "");
      return [line];
    });
    setBusy(true);
    try {
      if (quote) {
        const q = await client.createQuotation({
          date,
          valid_until: validUntil || undefined,
          party_id: partyId ? Number(partyId) : undefined,
          memo: memo.trim() || undefined,
          lines: lines.map((l) => ({ item_id: l.item_id!, qty: l.qty, price: l.price, discount: l.discount })),
        });
        setPostedQuote(q);
        reset();
        return;
      }
      const inv = await client.createInvoice({
        kind: side,
        date,
        payment,
        party_id: partyId ? Number(partyId) : undefined,
        warehouse_id: warehouseId ? Number(warehouseId) : undefined,
        party_ref: !sale && partyRef.trim() ? partyRef.trim() : undefined,
        memo: memo.trim() || undefined,
        lines,
      });
      setPosted(inv);
      reset();
    } catch (err) {
      setServerError(errorText(err, lang, t));
    } finally {
      setBusy(false);
    }
  }

  if (!canPost) return <p className="hint pad">{t(sale ? "invoice.noAccessSale" : "invoice.noAccessPurchase")}</p>;

  return (
    <form className="report invoice" onSubmit={submit} noValidate>
      {loadError && (
        <p className="error pad" role="alert">
          {loadError}
        </p>
      )}
      <div className="invoice-head">
        <label className="field">
          <span>{t("journal.date")}</span>
          <input type="date" value={date} onChange={(e) => setDate(e.target.value)} aria-invalid={tried && !isValidDate(date)} />
        </label>
        {quote ? (
          <label className="field">
            <span>{t("quote.validUntil")}</span>
            <input type="date" value={validUntil} onChange={(e) => setValidUntil(e.target.value)} aria-invalid={tried && headerErrors.includes("quote.err.validUntil")} />
          </label>
        ) : (
        <label className="field">
          <span>{t("invoice.payment")}</span>
          <select value={payment} onChange={(e) => setPayment(e.target.value as Payment)}>
            <option value="cash">{t("invoice.cash")}</option>
            <option value="credit">{t("invoice.credit")}</option>
          </select>
        </label>
        )}
        <label className="field">
          <span>{t(sale ? "invoice.customer" : "invoice.supplier")}</span>
          <select value={partyId} onChange={(e) => setPartyId(e.target.value)} aria-invalid={tried && payment === "credit" && !partyId}>
            <option value="">{t(quote ? "quote.walkIn" : payment === "cash" ? "invoice.cashParty" : "invoice.choose")}</option>
            {parties.map((p) => (
              <option key={p.id} value={p.id}>
                {name(p)}
              </option>
            ))}
          </select>
        </label>
        {!quote && (
        <label className="field">
          <span>{t("invoice.warehouse")}</span>
          <select value={warehouseId} onChange={(e) => setWarehouseId(e.target.value)}>
            {warehouses.map((w) => (
              <option key={w.id} value={w.id}>
                {w.code} — {name(w)}
              </option>
            ))}
          </select>
        </label>
        )}
        {!sale && (
          <label className="field">
            <span>{t("invoice.partyRef")}</span>
            <input value={partyRef} onChange={(e) => setPartyRef(e.target.value)} dir="ltr" maxLength={64} />
          </label>
        )}
        <label className="field wide">
          <span>{t("journal.memo")}</span>
          <input value={memo} onChange={(e) => setMemo(e.target.value)} />
        </label>
      </div>

      <datalist id={listId}>
        {items.map((i) => (
          <option key={i.id} value={i.code}>
            {name(i)}
          </option>
        ))}
      </datalist>

      <div className="journal-grid-wrap">
        <table className="grid invoice-lines">
          <thead>
            <tr>
              <th className="num">#</th>
              <th className="code">{t("invoice.item")}</th>
              <th>{t("masters.name")}</th>
              <th className="qty">{t("invoice.qty")}</th>
              <th className="money">{t("invoice.price")}</th>
              <th className="money">{t("invoice.discount")}</th>
              <th className="money">{t("invoice.net")}</th>
              <th className="rate">{t("invoice.vatRate")}</th>
              <th className="money">{t("invoice.vat")}</th>
              <th className="money">{t("invoice.total")}</th>
              <th aria-label={t("invoice.removeLine")} />
            </tr>
          </thead>
          <tbody>
            {rows.map((r, i) => {
              const c = checks[i]!;
              const show = tried && !c.blank;
              const n = i + 1;
              return (
                <tr key={r.key}>
                  <td className="num">{n}</td>
                  <td className="code">
                    <input
                      value={r.item}
                      list={listId}
                      dir="ltr"
                      aria-label={`${t("invoice.item")} ${n}`}
                      aria-invalid={show && !!c.errors.item}
                      onChange={(e) => setRow(r.key, { item: e.target.value })}
                    />
                  </td>
                  <td>
                    {c.item ? (
                      <>
                        {name(c.item)} <span className="unit">({lang === "en" && c.item.unit_en ? c.item.unit_en : c.item.unit_ar})</span>
                      </>
                    ) : (
                      show && c.errors.item && <span className="error small">{t(c.errors.item)}</span>
                    )}
                  </td>
                  <td className="qty">
                    <input value={r.qty} inputMode="decimal" dir="ltr" aria-label={`${t("invoice.qty")} ${n}`} aria-invalid={show && !!c.errors.qty} onChange={(e) => setRow(r.key, { qty: e.target.value })} />
                  </td>
                  <td className="money">
                    <input
                      value={r.price}
                      inputMode="decimal"
                      dir="ltr"
                      placeholder={sale && c.item ? c.item.sale_price : undefined}
                      aria-label={`${t("invoice.price")} ${n}`}
                      aria-invalid={show && !!c.errors.price}
                      onChange={(e) => setRow(r.key, { price: e.target.value })}
                    />
                  </td>
                  <td className="money">
                    <input value={r.discount} inputMode="decimal" dir="ltr" aria-label={`${t("invoice.discount")} ${n}`} aria-invalid={show && !!c.errors.discount} onChange={(e) => setRow(r.key, { discount: e.target.value })} />
                  </td>
                  <td className="money">{c.amounts && showMoney(c.amounts.net)}</td>
                  <td className="rate">{c.item && formatRate(c.item.vat_rate)}</td>
                  <td className="money">{c.amounts && showMoney(c.amounts.vat)}</td>
                  <td className="money">{c.amounts && showMoney(c.amounts.total)}</td>
                  <td>
                    <button type="button" className="icon-btn" aria-label={`${t("invoice.removeLine")} ${n}`} onClick={() => setRows((rs) => (rs.length > 1 ? rs.filter((x) => x.key !== r.key) : [emptyRow()]))}>
                      <Trash2 size={16} aria-hidden />
                    </button>
                  </td>
                </tr>
              );
            })}
          </tbody>
          <tfoot>
            <tr>
              <td colSpan={6}>
                <button type="button" className="btn" onClick={() => setRows((rs) => [...rs, emptyRow()])}>
                  <Plus size={16} aria-hidden /> {t("invoice.addLine")}
                </button>
              </td>
              <td className="money" data-testid="invoice-net">
                {formatMoney(totals.net)}
              </td>
              <td />
              <td className="money" data-testid="invoice-vat">
                {formatMoney(totals.vat)}
              </td>
              <td className="money strong" data-testid="invoice-total">
                {formatMoney(totals.total)}
              </td>
              <td />
            </tr>
          </tfoot>
        </table>
      </div>

      {tried &&
        (headerErrors.length > 0 || !valid) && (
          <ul className="error pad" role="alert">
            {headerErrors.map((k) => (
              <li key={k}>{t(k)}</li>
            ))}
            {checks.map((c, i) =>
              Object.values(c.errors).map((k) => (
                <li key={`${i}-${k}`}>
                  {t("invoice.line")} {i + 1}: {t(k)}
                </li>
              )),
            )}
          </ul>
        )}
      {serverError && (
        <p className="error pad" role="alert">
          {serverError}
        </p>
      )}
      {posted && (
        <div className="posted" role="status">
          <CheckCircle2 size={18} aria-hidden />
          {t(sale ? "invoice.postedSale" : "invoice.postedPurchase")} {posted.number} — {t("invoice.total")} {formatMoney(halalas(posted.total))}
          {sale && (
            <button type="button" className="btn" onClick={() => setPrinting(true)}>
              <Printer size={16} aria-hidden /> {t("tax.printInvoice")}
            </button>
          )}
        </div>
      )}
      {posted && printing && <TaxInvoice invoice={posted} onClose={() => setPrinting(false)} />}
      {postedQuote && (
        <div className="posted" role="status">
          <CheckCircle2 size={18} aria-hidden />
          {t("quote.saved")} {postedQuote.number} — {t("invoice.total")} {formatMoney(halalas(postedQuote.total))}
          <button type="button" className="btn" onClick={() => setPrinting(true)}>
            <Printer size={16} aria-hidden /> {t("quote.print")}
          </button>
        </div>
      )}
      {postedQuote && printing && <QuotationPrint quotation={postedQuote} onClose={() => setPrinting(false)} />}

      <div className="actions-bar">
        <button type="submit" className="btn primary" disabled={busy}>
          <Send size={16} aria-hidden /> {t(quote ? "quote.save" : "invoice.post")}
        </button>
        <button
          type="button"
          className="btn"
          onClick={() => {
            reset();
            setPosted(null);
            setPostedQuote(null);
            setServerError(null);
          }}
        >
          <FilePlus2 size={16} aria-hidden /> {t("invoice.new")}
        </button>
      </div>
    </form>
  );
}

export const SaleInvoiceScreen = () => <InvoiceScreen side="sale" />;
export const QuotationScreen = () => <InvoiceScreen side="sale" quote />;
export const PurchaseInvoiceScreen = () => <InvoiceScreen side="purchase" />;
