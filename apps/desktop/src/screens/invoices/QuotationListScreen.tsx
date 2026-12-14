import { useCallback, useEffect, useRef, useState, type FormEvent } from "react";
import { Ban, CheckCircle2, FileOutput, Printer, RefreshCw, Search, X } from "lucide-react";
import type { Invoice, Payment, Quotation, QuotationStatus, Warehouse } from "../../api/client";
import { errorText } from "../../api/errors";
import { useI18n } from "../../i18n/I18n";
import type { MessageKey } from "../../i18n/ar";
import { formatMoney } from "../../lib/money";
import { useActiveSession } from "../../session/Session";
import { isValidDate, today } from "../journal/entry";
import { startOfYear } from "../reports/common";
import { formatQty, formatRate, halalas, parseQty } from "./calc";
import { QuotationPrint } from "./QuotationPrint";
import { TaxInvoice } from "./TaxInvoice";

const STATUS_NAME: Record<QuotationStatus, MessageKey> = {
  open: "quote.status.open",
  converted: "quote.status.converted",
  cancelled: "quote.status.cancelled",
};

/** Status shown to the user: an open quotation past its last day reads "expired". */
export function quoteState(q: Pick<Quotation, "status" | "expired">): MessageKey {
  return q.status === "open" && q.expired ? "quote.status.expired" : STATUS_NAME[q.status];
}

/**
 * Quotations for a period. The one picked shows its lines and, while open,
 * can be printed, cancelled, or converted once into a sales invoice.
 */
export function QuotationListScreen() {
  const { t, lang } = useI18n();
  const { client, can } = useActiveSession();
  const [status, setStatus] = useState<"" | QuotationStatus>("");
  const [from, setFrom] = useState(startOfYear);
  const [to, setTo] = useState(today);
  const [rows, setRows] = useState<Quotation[]>([]);
  const [loading, setLoading] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [detail, setDetail] = useState<Quotation | null>(null);
  const [printing, setPrinting] = useState<"quote" | "invoice" | null>(null);
  const [warehouses, setWarehouses] = useState<Warehouse[]>([]);
  const [convDate, setConvDate] = useState(today);
  const [convPayment, setConvPayment] = useState<Payment>("cash");
  const [convWarehouse, setConvWarehouse] = useState("");
  const [busy, setBusy] = useState(false);
  const [actionError, setActionError] = useState<string | null>(null);
  const [invoice, setInvoice] = useState<Invoice | null>(null);
  const seq = useRef(0);
  const canPost = can("sales.post");

  const load = useCallback(async () => {
    const mine = ++seq.current;
    setLoading(true);
    setError(null);
    try {
      const list = await client.listQuotations({ status: status || undefined, from, to });
      if (mine === seq.current) setRows(list);
    } catch (err) {
      if (mine === seq.current) setError(errorText(err, lang, t));
    } finally {
      if (mine === seq.current) setLoading(false);
    }
  }, [client, status, from, to, lang, t]);

  useEffect(() => {
    void load();
    client.listWarehouses().then((w) => {
      const active = w.filter((x) => x.active);
      setWarehouses(active);
      setConvWarehouse((cur) => cur || String((active.find((x) => x.code === "01") ?? active[0])?.id ?? ""));
    }, () => undefined);
    // The filters wait for the search button.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [client]);

  async function open(id: number) {
    setActionError(null);
    setInvoice(null);
    try {
      const q = await client.getQuotation(id);
      setDetail(q);
      setConvPayment(q.party_id ? "credit" : "cash");
    } catch (err) {
      setError(errorText(err, lang, t));
    }
  }

  async function act(run: () => Promise<void>) {
    setBusy(true);
    setActionError(null);
    try {
      await run();
      void load();
    } catch (err) {
      setActionError(errorText(err, lang, t));
    } finally {
      setBusy(false);
    }
  }

  const cancel = (q: Quotation) =>
    act(async () => {
      if (!window.confirm(t("quote.confirmCancel"))) return;
      setDetail(await client.cancelQuotation(q.id));
    });

  const convert = (q: Quotation) =>
    act(async () => {
      if (!isValidDate(convDate)) throw new Error(t("journal.err.date"));
      const inv = await client.convertQuotation(q.id, { date: convDate, payment: convPayment, warehouse_id: convWarehouse ? Number(convWarehouse) : undefined });
      setInvoice(inv);
      setDetail(await client.getQuotation(q.id));
    });

  const name = (x: { name_ar: string; name_en: string | null }) => (lang === "en" && x.name_en ? x.name_en : x.name_ar);
  const partyName = (q: Quotation) => (lang === "en" && q.party_name_en ? q.party_name_en : q.party_name) ?? t("quote.walkIn");
  const openNow = detail?.status === "open";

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
          {t("quote.status")}
          <select value={status} onChange={(e) => setStatus(e.target.value as "" | QuotationStatus)}>
            <option value="">{t("quote.allStatuses")}</option>
            {(Object.keys(STATUS_NAME) as QuotationStatus[]).map((s) => (
              <option key={s} value={s}>
                {t(STATUS_NAME[s])}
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
          {rows.length} {t("quote.count")}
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
              <th className="num">{t("quote.number")}</th>
              <th className="date">{t("journal.date")}</th>
              <th className="date">{t("quote.validUntil")}</th>
              <th>{t("invoice.customer")}</th>
              <th>{t("quote.status")}</th>
              <th className="num">{t("quote.invoice")}</th>
              <th className="money">{t("invoice.net")}</th>
              <th className="money">{t("invoice.vat")}</th>
              <th className="money">{t("invoice.total")}</th>
            </tr>
          </thead>
          <tbody>
            {rows.map((r) => (
              <tr key={r.id} className={detail?.id === r.id ? "selected" : undefined} onClick={() => void open(r.id)} tabIndex={0} onKeyDown={(e) => e.key === "Enter" && void open(r.id)}>
                <td className="num">{r.number}</td>
                <td className="date">{r.date}</td>
                <td className="date">{r.valid_until ?? ""}</td>
                <td>{partyName(r)}</td>
                <td>
                  <span className={`badge ${r.status === "open" && r.expired ? "expired" : r.status}`}>{t(quoteState(r))}</span>
                </td>
                <td className="num">{r.invoice_number ?? ""}</td>
                <td className="money">{formatMoney(halalas(r.net))}</td>
                <td className="money">{formatMoney(halalas(r.vat))}</td>
                <td className="money">{formatMoney(halalas(r.total))}</td>
              </tr>
            ))}
            {rows.length === 0 && !loading && (
              <tr>
                <td colSpan={9} className="empty">
                  {t("quote.none")}
                </td>
              </tr>
            )}
          </tbody>
        </table>
      </div>

      {detail && printing === "quote" && <QuotationPrint quotation={detail} onClose={() => setPrinting(null)} />}
      {invoice && printing === "invoice" && <TaxInvoice invoice={invoice} onClose={() => setPrinting(null)} />}
      {detail && (
        <section className="invoice-detail" aria-label={`${t("quote.one")} ${detail.number}`}>
          <header>
            <h3>
              {t("quote.one")} {detail.number} — {t(quoteState(detail))}
            </h3>
            <button type="button" className="btn" onClick={() => setPrinting("quote")}>
              <Printer size={16} aria-hidden /> {t("quote.print")}
            </button>
            {openNow && canPost && (
              <button type="button" className="btn danger" disabled={busy} onClick={() => void cancel(detail)}>
                <Ban size={16} aria-hidden /> {t("quote.cancel")}
              </button>
            )}
            <button type="button" className="icon-btn" aria-label={t("common.close")} onClick={() => setDetail(null)}>
              <X size={16} aria-hidden />
            </button>
          </header>
          <dl>
            <dt>{t("journal.date")}</dt>
            <dd>{detail.date}</dd>
            <dt>{t("quote.validUntil")}</dt>
            <dd>{detail.valid_until ?? t("quote.noLimit")}</dd>
            <dt>{t("invoice.customer")}</dt>
            <dd>{partyName(detail)}</dd>
            {detail.invoice_number && (
              <>
                <dt>{t("quote.invoice")}</dt>
                <dd>{detail.invoice_number}</dd>
              </>
            )}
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
                    {lang === "en" && l.item_name_en ? l.item_name_en : l.item_name_ar} <span className="unit">({lang === "en" && l.unit_en ? l.unit_en : l.unit_ar})</span>
                  </td>
                  <td className="qty">{formatQty(parseQty(l.qty) ?? 0n)}</td>
                  <td className="money">{formatMoney(halalas(l.price))}</td>
                  <td className="money">{halalas(l.discount) === 0n ? "" : formatMoney(halalas(l.discount))}</td>
                  <td className="money">{formatMoney(halalas(l.net))}</td>
                  <td className="rate">{formatRate(l.vat_rate)}</td>
                  <td className="money">{formatMoney(halalas(l.vat))}</td>
                  <td className="money">{formatMoney(halalas(l.total))}</td>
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
              </tr>
            </tfoot>
          </table>

          {openNow && canPost && (
            <form
              className="invoice-head convert"
              aria-label={t("quote.convert")}
              onSubmit={(e) => {
                e.preventDefault();
                void convert(detail);
              }}
            >
              <label className="field">
                <span>{t("quote.invoiceDate")}</span>
                <input type="date" value={convDate} onChange={(e) => setConvDate(e.target.value)} />
              </label>
              <label className="field">
                <span>{t("invoice.payment")}</span>
                <select value={convPayment} onChange={(e) => setConvPayment(e.target.value as Payment)}>
                  <option value="cash">{t("invoice.cash")}</option>
                  {detail.party_id && <option value="credit">{t("invoice.credit")}</option>}
                </select>
              </label>
              <label className="field">
                <span>{t("invoice.warehouse")}</span>
                <select value={convWarehouse} onChange={(e) => setConvWarehouse(e.target.value)}>
                  {warehouses.map((w) => (
                    <option key={w.id} value={w.id}>
                      {w.code} — {name(w)}
                    </option>
                  ))}
                </select>
              </label>
              <button type="submit" className="btn primary" disabled={busy || detail.expired}>
                <FileOutput size={16} aria-hidden /> {t("quote.convert")}
              </button>
              {detail.expired && <span className="warn">{t("quote.expiredHint")}</span>}
            </form>
          )}
          {actionError && (
            <p className="error pad" role="alert">
              {actionError}
            </p>
          )}
          {invoice && (
            <div className="posted" role="status">
              <CheckCircle2 size={18} aria-hidden />
              {t("invoice.postedSale")} {invoice.number} — {t("invoice.total")} {formatMoney(halalas(invoice.total))}
              <button type="button" className="btn" onClick={() => setPrinting("invoice")}>
                <Printer size={16} aria-hidden /> {t("tax.printInvoice")}
              </button>
            </div>
          )}
        </section>
      )}
    </div>
  );
}
