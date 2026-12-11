import { useState, type FormEvent } from "react";
import { RefreshCw, Search } from "lucide-react";
import type { InvoiceKind, VatReport } from "../../api/client";
import { errorText } from "../../api/errors";
import { useI18n } from "../../i18n/I18n";
import { formatMoney } from "../../lib/money";
import { useActiveSession } from "../../session/Session";
import { isValidDate, today } from "../journal/entry";
import { formatRate, halalas } from "./calc";
import { KIND_NAME } from "./InvoiceListScreen";

/** First day of the current calendar quarter, as YYYY-MM-DD. */
export function startOfQuarter(now = new Date()): string {
  const m = Math.floor(now.getMonth() / 3) * 3 + 1;
  return `${now.getFullYear()}-${String(m).padStart(2, "0")}-01`;
}

const ORDER: InvoiceKind[] = ["sale", "sale_return", "purchase", "purchase_return"];

/**
 * VAT for a period from posted invoices: net amounts and tax by kind of
 * document and rate, output VAT (sales less returns), input VAT (purchases
 * less returns) and the difference due to, or refundable from, the authority.
 */
export function VatReportScreen() {
  const { t, lang } = useI18n();
  const { client } = useActiveSession();
  const [from, setFrom] = useState(startOfQuarter);
  const [to, setTo] = useState(today);
  const [data, setData] = useState<VatReport | null>(null);
  const [loading, setLoading] = useState(false);
  const [error, setError] = useState<string | null>(null);

  async function load(e?: FormEvent) {
    e?.preventDefault();
    setError(null);
    if (!isValidDate(from) || !isValidDate(to) || from > to) {
      setError(t("vat.err.range"));
      return;
    }
    setLoading(true);
    try {
      setData(await client.vatReport(from, to));
    } catch (err) {
      setError(errorText(err, lang, t));
    } finally {
      setLoading(false);
    }
  }

  // By kind of document, then the higher rate first.
  const rows = data
    ? [...data.rows].sort((a, b) => {
        const byKind = ORDER.indexOf(a.kind) - ORDER.indexOf(b.kind);
        if (byKind !== 0) return byKind;
        const ra = halalas(a.vat_rate);
        const rb = halalas(b.vat_rate);
        return ra === rb ? 0 : ra > rb ? -1 : 1;
      })
    : [];
  const net = data ? halalas(data.net_vat) : 0n;

  return (
    <div className="report">
      <form className="chart-bar" onSubmit={(e) => void load(e)}>
        <label className="inline">
          {t("ledger.from")}
          <input type="date" value={from} onChange={(e) => setFrom(e.target.value)} />
        </label>
        <label className="inline">
          {t("ledger.to")}
          <input type="date" value={to} onChange={(e) => setTo(e.target.value)} />
        </label>
        <button type="submit" className="btn primary" disabled={loading}>
          {loading ? <RefreshCw size={16} className="spin" aria-hidden /> : <Search size={16} aria-hidden />} {t("vat.show")}
        </button>
      </form>

      {error && (
        <p className="error pad" role="alert">
          {error}
        </p>
      )}

      {data && (
        <>
          <h3 className="report-title">
            {t("screen.vatReport")} — {data.from} / {data.to}
          </h3>
          <div className="journal-grid-wrap">
            <table className="grid report-table">
              <thead>
                <tr>
                  <th>{t("invoice.kind")}</th>
                  <th className="rate">{t("invoice.vatRate")}</th>
                  <th className="money">{t("vat.taxable")}</th>
                  <th className="money">{t("invoice.vat")}</th>
                </tr>
              </thead>
              <tbody>
                {rows.map((r) => (
                  <tr key={`${r.kind}-${r.vat_rate}`}>
                    <td>{t(KIND_NAME[r.kind])}</td>
                    <td className="rate">{formatRate(r.vat_rate)}</td>
                    <td className="money">{formatMoney(halalas(r.net))}</td>
                    <td className="money">{formatMoney(halalas(r.vat))}</td>
                  </tr>
                ))}
                {rows.length === 0 && (
                  <tr>
                    <td colSpan={4} className="empty">
                      {t("vat.empty")}
                    </td>
                  </tr>
                )}
              </tbody>
              <tfoot>
                <tr className="subtotal">
                  <td colSpan={3}>{t("vat.output")}</td>
                  <td className="money" data-testid="vat-output">
                    {formatMoney(halalas(data.output_vat))}
                  </td>
                </tr>
                <tr className="subtotal">
                  <td colSpan={3}>{t("vat.input")}</td>
                  <td className="money" data-testid="vat-input">
                    {formatMoney(halalas(data.input_vat))}
                  </td>
                </tr>
                <tr className={net > 0n ? "loss" : "profit"}>
                  <td colSpan={3}>{t(net >= 0n ? "vat.due" : "vat.refundable")}</td>
                  <td className="money strong" data-testid="vat-net">
                    {formatMoney(net < 0n ? -net : net)}
                  </td>
                </tr>
              </tfoot>
            </table>
          </div>
          <p className="hint pad">{t("vat.note")}</p>
        </>
      )}
    </div>
  );
}
