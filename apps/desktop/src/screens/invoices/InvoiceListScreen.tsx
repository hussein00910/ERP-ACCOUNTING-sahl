import { useCallback, useEffect, useRef, useState, type FormEvent } from "react";
import { Printer, RefreshCw, Search, X } from "lucide-react";
import type { Invoice, InvoiceKind, InvoiceSummary } from "../../api/client";
import { errorText } from "../../api/errors";
import { useI18n } from "../../i18n/I18n";
import type { MessageKey } from "../../i18n/ar";
import { formatMoney } from "../../lib/money";
import { useActiveSession } from "../../session/Session";
import { startOfYear } from "../reports/common";
import { today } from "../journal/entry";
import { formatQty, formatRate, halalas, parseQty } from "./calc";
import type { InvoiceSide } from "./InvoiceScreen";
import { TaxInvoice } from "./TaxInvoice";

export const KIND_NAME: Record<InvoiceKind, MessageKey> = {
  sale: "kind.sale",
  sale_return: "kind.sale_return",
  purchase: "kind.purchase",
  purchase_return: "kind.purchase_return",
};

/** A return reduces the totals of its side, so it is shown and added as negative. */
const sign = (k: InvoiceKind) => (k.endsWith("_return") ? -1n : 1n);

/** Sales or purchase invoices and returns for a period, with the detail of the one picked. */
export function InvoiceListScreen({ side }: { side: InvoiceSide }) {
  const { t, lang } = useI18n();
  const { client } = useActiveSession();
  const kinds: InvoiceKind[] = side === "sale" ? ["sale", "sale_return"] : ["purchase", "purchase_return"];
  const [kind, setKind] = useState<"" | InvoiceKind>("");
  const [from, setFrom] = useState(startOfYear);
  const [to, setTo] = useState(today);
  const [rows, setRows] = useState<InvoiceSummary[]>([]);
  const [loading, setLoading] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [detail, setDetail] = useState<Invoice | null>(null);
  const [printing, setPrinting] = useState(false);
  const seq = useRef(0);

  const load = useCallback(async () => {
    const mine = ++seq.current;
    setLoading(true);
    setError(null);
    try {
      const lists = await Promise.all((kind ? [kind] : kinds).map((k) => client.listInvoices({ kind: k, from, to })));
      if (mine !== seq.current) return;
      setRows(lists.flat().sort((a, b) => (a.date === b.date ? b.id - a.id : a.date < b.date ? 1 : -1)));
    } catch (err) {
      if (mine === seq.current) setError(errorText(err, lang, t));
    } finally {
      if (mine === seq.current) setLoading(false);
    }
    // `kinds` is derived from `side`.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [client, kind, from, to, side, lang, t]);

  useEffect(() => {
    void load();
    // Reload only on the side; the filters wait for the search button.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [client, side]);

  async function open(id: number) {
    try {
      setDetail(await client.getInvoice(id));
    } catch (err) {
      setError(errorText(err, lang, t));
    }
  }

  const total = rows.reduce((s, r) => s + sign(r.kind) * halalas(r.total), 0n);
  const vat = rows.reduce((s, r) => s + sign(r.kind) * halalas(r.vat), 0n);
  const net = rows.reduce((s, r) => s + sign(r.kind) * halalas(r.net), 0n);
  const signed = (k: InvoiceKind, v: string) => {
    const h = halalas(v);
    return sign(k) < 0n && h !== 0n ? `(${formatMoney(h)})` : formatMoney(h);
  };

  return (
    <div className="report">
      <form
        className="chart-bar"
        onSubmit={(e: FormEvent) => {
          e.preventDefault();
          void load();
        }}
      >
        <label className="inline">
          {t("invoice.kind")}
          <select value={kind} onChange={(e) => setKind(e.target.value as "" | InvoiceKind)}>
            <option value="">{t("invoice.allKinds")}</option>
            {kinds.map((k) => (
              <option key={k} value={k}>
                {t(KIND_NAME[k])}
              </option>
            ))}
          </select>
        </label>
        <label className="inline">
          {t("ledger.from")}
          <input type="date" value={from} onChange={(e) => setFrom(e.target.value)} />
        </label>
        <label className="inline">
          {t("ledger.to")}
          <input type="date" value={to} onChange={(e) => setTo(e.target.value)} />
        </label>
        <button type="submit" className="btn primary" disabled={loading}>
          {loading ? <RefreshCw size={16} className="spin" aria-hidden /> : <Search size={16} aria-hidden />} {t("common.search")}
        </button>
        <span className="count">
          {rows.length} {t("invoice.count")}
        </span>
      </form>

      {error && (
        <p className="error pad" role="alert">
          {error}
        </p>
      )}

      <div className="journal-grid-wrap">
        <table className="grid report-table">
          <thead>
            <tr>
              <th className="num">{t("invoice.number")}</th>
              <th>{t("invoice.kind")}</th>
              <th className="date">{t("journal.date")}</th>
              <th>{t("invoice.payment")}</th>
              <th>{t(side === "sale" ? "invoice.customer" : "invoice.supplier")}</th>
              <th className="num">{t("invoice.original")}</th>
              <th className="money">{t("invoice.net")}</th>
              <th className="money">{t("invoice.vat")}</th>
              <th className="money">{t("invoice.total")}</th>
            </tr>
          </thead>
          <tbody>
            {rows.map((r) => (
              <tr key={r.id} className={detail?.id === r.id ? "selected" : undefined} onClick={() => void open(r.id)} tabIndex={0} onKeyDown={(e) => e.key === "Enter" && void open(r.id)}>
                <td className="num">{r.number}</td>
                <td>{t(KIND_NAME[r.kind])}</td>
                <td className="date">{r.date}</td>
                <td>{t(r.payment === "cash" ? "invoice.cash" : "invoice.credit")}</td>
                <td>{r.party_name ?? t("invoice.cashParty")}</td>
                <td className="num">{r.original_number ?? ""}</td>
                <td className="money">{signed(r.kind, r.net)}</td>
                <td className="money">{signed(r.kind, r.vat)}</td>
                <td className="money">{signed(r.kind, r.total)}</td>
              </tr>
            ))}
            {rows.length === 0 && !loading && (
              <tr>
                <td colSpan={9} className="empty">
                  {t("invoice.none")}
                </td>
              </tr>
            )}
          </tbody>
          {rows.length > 0 && (
            <tfoot>
              <tr>
                <td colSpan={6}>{t("invoice.netOfReturns")}</td>
                <td className="money">{formatMoney(net)}</td>
                <td className="money">{formatMoney(vat)}</td>
                <td className="money strong">{formatMoney(total)}</td>
              </tr>
            </tfoot>
          )}
        </table>
      </div>

      {detail && printing && <TaxInvoice invoice={detail} onClose={() => setPrinting(false)} />}
      {detail && (
        <section className="invoice-detail" aria-label={`${t(KIND_NAME[detail.kind])} ${detail.number}`}>
          <header>
            <h3>
              {t(KIND_NAME[detail.kind])} {detail.number}
            </h3>
            {(detail.kind === "sale" || detail.kind === "sale_return") && (
              <button type="button" className="btn" onClick={() => setPrinting(true)}>
                <Printer size={16} aria-hidden /> {t("tax.printInvoice")}
              </button>
            )}
            <button type="button" className="icon-btn" aria-label={t("common.close")} onClick={() => setDetail(null)}>
              <X size={16} aria-hidden />
            </button>
          </header>
          <dl>
            <dt>{t("journal.date")}</dt>
            <dd>{detail.date}</dd>
            <dt>{t("invoice.payment")}</dt>
            <dd>{t(detail.payment === "cash" ? "invoice.cash" : "invoice.credit")}</dd>
            <dt>{t(side === "sale" ? "invoice.customer" : "invoice.supplier")}</dt>
            <dd>{detail.party_name ?? t("invoice.cashParty")}</dd>
            {detail.party_vat_number && (
              <>
                <dt>{t("masters.vatNumber")}</dt>
                <dd dir="ltr">{detail.party_vat_number}</dd>
              </>
            )}
            {detail.original_number && (
              <>
                <dt>{t("invoice.original")}</dt>
                <dd>{detail.original_number}</dd>
              </>
            )}
            {detail.party_ref && (
              <>
                <dt>{t("invoice.partyRef")}</dt>
                <dd dir="ltr">{detail.party_ref}</dd>
              </>
            )}
            <dt>{t("invoice.entry")}</dt>
            <dd>{detail.entry_id}</dd>
            <dt>{t("invoice.by")}</dt>
            <dd>{detail.created_by}</dd>
            {detail.memo && (
              <>
                <dt>{t("journal.memo")}</dt>
                <dd>{detail.memo}</dd>
              </>
            )}
          </dl>
          <table className="grid report-table">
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
                {!detail.kind.endsWith("_return") && <th className="qty">{t("invoice.returned")}</th>}
              </tr>
            </thead>
            <tbody>
              {detail.lines.map((l) => (
                <tr key={l.line_no}>
                  <td className="num">{l.line_no}</td>
                  <td className="code">
                    <bdi dir="ltr">{l.item_code}</bdi>
                  </td>
                  <td>
                    {lang === "en" && l.item_name_en ? l.item_name_en : l.item_name_ar} <span className="unit">({l.unit_ar})</span>
                  </td>
                  <td className="qty">{formatQty(parseQty(l.qty) ?? 0n)}</td>
                  <td className="money">{formatMoney(halalas(l.price))}</td>
                  <td className="money">{halalas(l.discount) === 0n ? "" : formatMoney(halalas(l.discount))}</td>
                  <td className="money">{formatMoney(halalas(l.net))}</td>
                  <td className="rate">{formatRate(l.vat_rate)}</td>
                  <td className="money">{formatMoney(halalas(l.vat))}</td>
                  <td className="money">{formatMoney(halalas(l.total))}</td>
                  {!detail.kind.endsWith("_return") && <td className="qty">{parseQty(l.returned_qty) ? formatQty(parseQty(l.returned_qty)!) : ""}</td>}
                </tr>
              ))}
            </tbody>
            <tfoot>
              <tr>
                <td colSpan={6}>{t("invoice.total")}</td>
                <td className="money">{formatMoney(halalas(detail.net))}</td>
                <td />
                <td className="money">{formatMoney(halalas(detail.vat))}</td>
                <td className="money strong">{formatMoney(halalas(detail.total))}</td>
                {!detail.kind.endsWith("_return") && <td />}
              </tr>
            </tfoot>
          </table>
        </section>
      )}
    </div>
  );
}

export const SaleInvoicesScreen = () => <InvoiceListScreen side="sale" />;
export const PurchaseInvoicesScreen = () => <InvoiceListScreen side="purchase" />;
