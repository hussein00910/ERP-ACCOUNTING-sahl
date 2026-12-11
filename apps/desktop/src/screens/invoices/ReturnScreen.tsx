import { useEffect, useMemo, useState, type FormEvent } from "react";
import { CheckCircle2, Send } from "lucide-react";
import type { Invoice, InvoiceSummary, Payment } from "../../api/client";
import { errorText } from "../../api/errors";
import { useI18n } from "../../i18n/I18n";
import type { MessageKey } from "../../i18n/ar";
import { formatMoney } from "../../lib/money";
import { useActiveSession } from "../../session/Session";
import { isValidDate, today } from "../journal/entry";
import { formatQty, formatRate, halalas, mulDivRound, parseQty, qtyWire, showMoney } from "./calc";
import type { InvoiceSide } from "./InvoiceScreen";

/**
 * Sales or purchase return, always against an earlier invoice: the customer
 * or supplier, warehouse, prices and discounts come from it, in proportion to
 * the quantity returned, and no line can return more than is left on it.
 */
export function ReturnScreen({ side }: { side: InvoiceSide }) {
  const { t, lang } = useI18n();
  const { client, can } = useActiveSession();
  const sale = side === "sale";
  const [originals, setOriginals] = useState<InvoiceSummary[]>([]);
  const [originalId, setOriginalId] = useState("");
  const [original, setOriginal] = useState<Invoice | null>(null);
  const [qty, setQty] = useState<Record<number, string>>({});
  const [date, setDate] = useState(today);
  const [payment, setPayment] = useState<Payment>("cash");
  const [memo, setMemo] = useState("");
  const [tried, setTried] = useState(false);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [posted, setPosted] = useState<Invoice | null>(null);
  const canPost = can(sale ? "sales.post" : "purchases.post");

  useEffect(() => {
    let alive = true;
    client.listInvoices({ kind: side }).then(
      (list) => alive && setOriginals(list),
      (err) => alive && setError(errorText(err, lang, t)),
    );
    return () => {
      alive = false;
    };
  }, [client, side, lang, t, posted]);

  useEffect(() => {
    setOriginal(null);
    setQty({});
    setTried(false);
    if (!originalId) return;
    let alive = true;
    client.getInvoice(Number(originalId)).then(
      (inv) => {
        if (!alive) return;
        setOriginal(inv);
        setPayment(inv.payment);
      },
      (err) => alive && setError(errorText(err, lang, t)),
    );
    return () => {
      alive = false;
    };
  }, [client, originalId, lang, t, posted]);

  const lines = useMemo(
    () =>
      (original?.lines ?? []).map((l) => {
        const sold = parseQty(l.qty) ?? 0n;
        const left = sold - (parseQty(l.returned_qty) ?? 0n);
        const raw = qty[l.line_no] ?? "";
        const q = raw.trim() ? parseQty(raw) : 0n;
        let err: MessageKey | null = null;
        if (q === null) err = "invoice.err.qty";
        else if (q > left) err = "invoice.err.exceeds";
        // The same proportional share the server takes; the final figure is the server's.
        const net = q && !err && sold > 0n ? mulDivRound(halalas(l.net), q, sold) : 0n;
        const vat = q && !err && sold > 0n ? mulDivRound(halalas(l.vat), q, sold) : 0n;
        return { line: l, left, q: q ?? 0n, err, net, vat };
      }),
    [original, qty],
  );
  const chosen = lines.filter((l) => l.q > 0n && !l.err);
  const net = chosen.reduce((s, l) => s + l.net, 0n);
  const vat = chosen.reduce((s, l) => s + l.vat, 0n);
  const errors: MessageKey[] = [];
  if (!original) errors.push("return.err.original");
  if (!isValidDate(date)) errors.push("journal.err.date");
  if (original && payment === "credit" && !original.party_id) errors.push("return.err.creditNoParty");
  if (lines.some((l) => l.err)) errors.push("return.err.lines");
  else if (original && chosen.length === 0) errors.push("return.err.nothing");

  async function submit(e: FormEvent) {
    e.preventDefault();
    setTried(true);
    setError(null);
    if (errors.length > 0 || busy || !original) return;
    setBusy(true);
    try {
      const inv = await client.createInvoice({
        kind: sale ? "sale_return" : "purchase_return",
        date,
        payment,
        original_id: original.id,
        memo: memo.trim() || undefined,
        lines: chosen.map((l) => ({ original_line: l.line.line_no, qty: qtyWire(l.q) })),
      });
      setPosted(inv);
      setQty({});
      setMemo("");
      setTried(false);
    } catch (err) {
      setError(errorText(err, lang, t));
    } finally {
      setBusy(false);
    }
  }

  if (!canPost) return <p className="hint pad">{t(sale ? "invoice.noAccessSale" : "invoice.noAccessPurchase")}</p>;
  const name = (ar: string, en: string | null) => (lang === "en" && en ? en : ar);

  return (
    <form className="report invoice" onSubmit={submit} noValidate>
      <div className="invoice-head">
        <label className="field wide">
          <span>{t(sale ? "return.originalSale" : "return.originalPurchase")}</span>
          <select value={originalId} onChange={(e) => setOriginalId(e.target.value)} aria-invalid={tried && !original}>
            <option value="">{t("invoice.choose")}</option>
            {originals.map((o) => (
              <option key={o.id} value={o.id}>
                {o.number} — {o.date} — {o.party_name ?? t("invoice.cashParty")} — {formatMoney(halalas(o.total))}
              </option>
            ))}
          </select>
        </label>
        <label className="field">
          <span>{t("journal.date")}</span>
          <input type="date" value={date} onChange={(e) => setDate(e.target.value)} aria-invalid={tried && !isValidDate(date)} />
        </label>
        <label className="field">
          <span>{t("return.refund")}</span>
          <select value={payment} onChange={(e) => setPayment(e.target.value as Payment)}>
            <option value="cash">{t("return.refundCash")}</option>
            <option value="credit">{t(sale ? "return.refundCustomer" : "return.refundSupplier")}</option>
          </select>
        </label>
        <label className="field wide">
          <span>{t("journal.memo")}</span>
          <input value={memo} onChange={(e) => setMemo(e.target.value)} />
        </label>
      </div>

      {original && (
        <p className="hint pad">
          {t(sale ? "invoice.customer" : "invoice.supplier")}: {original.party_name ?? t("invoice.cashParty")} — {t("invoice.total")} {formatMoney(halalas(original.total))}
        </p>
      )}

      <div className="journal-grid-wrap">
        <table className="grid invoice-lines">
          <thead>
            <tr>
              <th className="num">#</th>
              <th className="code">{t("invoice.item")}</th>
              <th>{t("masters.name")}</th>
              <th className="qty">{t("return.sold")}</th>
              <th className="qty">{t("return.left")}</th>
              <th className="qty">{t("return.qty")}</th>
              <th className="money">{t("invoice.price")}</th>
              <th className="rate">{t("invoice.vatRate")}</th>
              <th className="money">{t("invoice.net")}</th>
              <th className="money">{t("invoice.vat")}</th>
            </tr>
          </thead>
          <tbody>
            {lines.map(({ line, left, err, net: n, vat: v }) => (
              <tr key={line.line_no} className={left === 0n ? "zero" : undefined}>
                <td className="num">{line.line_no}</td>
                <td className="code">
                  <bdi dir="ltr">{line.item_code}</bdi>
                </td>
                <td>
                  {name(line.item_name_ar, line.item_name_en)}
                  {tried && err && <span className="error small"> {t(err)}</span>}
                </td>
                <td className="qty">{formatQty(parseQty(line.qty) ?? 0n)}</td>
                <td className="qty">{formatQty(left)}</td>
                <td className="qty">
                  <input
                    value={qty[line.line_no] ?? ""}
                    inputMode="decimal"
                    dir="ltr"
                    disabled={left === 0n}
                    aria-label={`${t("return.qty")} ${line.line_no}`}
                    aria-invalid={tried && !!err}
                    onChange={(e) => setQty((q) => ({ ...q, [line.line_no]: e.target.value }))}
                  />
                </td>
                <td className="money">{formatMoney(halalas(line.price))}</td>
                <td className="rate">{formatRate(line.vat_rate)}</td>
                <td className="money">{showMoney(n)}</td>
                <td className="money">{showMoney(v)}</td>
              </tr>
            ))}
            {!original && (
              <tr>
                <td colSpan={10} className="empty">
                  {t("return.pick")}
                </td>
              </tr>
            )}
          </tbody>
          {original && (
            <tfoot>
              <tr>
                <td colSpan={8}>{t("invoice.total")}</td>
                <td className="money">{formatMoney(net)}</td>
                <td className="money">{formatMoney(vat)}</td>
              </tr>
              <tr>
                <td colSpan={8}>{t("return.totalWithVat")}</td>
                <td colSpan={2} className="money strong" data-testid="return-total">
                  {formatMoney(net + vat)}
                </td>
              </tr>
            </tfoot>
          )}
        </table>
      </div>

      {tried && errors.length > 0 && (
        <ul className="error pad" role="alert">
          {errors.map((k) => (
            <li key={k}>{t(k)}</li>
          ))}
        </ul>
      )}
      {error && (
        <p className="error pad" role="alert">
          {error}
        </p>
      )}
      {posted && (
        <div className="posted" role="status">
          <CheckCircle2 size={18} aria-hidden />
          {t(sale ? "return.postedSale" : "return.postedPurchase")} {posted.number} — {t("invoice.total")} {formatMoney(halalas(posted.total))}
        </div>
      )}
      <div className="actions-bar">
        <button type="submit" className="btn primary" disabled={busy}>
          <Send size={16} aria-hidden /> {t("return.post")}
        </button>
      </div>
    </form>
  );
}

export const SaleReturnScreen = () => <ReturnScreen side="sale" />;
export const PurchaseReturnScreen = () => <ReturnScreen side="purchase" />;
