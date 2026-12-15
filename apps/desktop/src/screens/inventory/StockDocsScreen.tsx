import { useCallback, useEffect, useState } from "react";
import { RefreshCw, X } from "lucide-react";
import type { Adjustment, Transfer } from "../../api/client";
import { errorText } from "../../api/errors";
import { useI18n } from "../../i18n/I18n";
import { formatMoney } from "../../lib/money";
import { useActiveSession } from "../../session/Session";
import { formatQty, halalas, parseQty } from "../invoices/calc";

type Tab = "adjustments" | "transfers";

/** A signed quantity from the server ("-2.500") with thousands separators. */
const qty = (s: string | null) => {
  if (s === null) return "";
  const neg = s.startsWith("-");
  const v = parseQty(neg ? s.slice(1) : s) ?? 0n;
  return formatQty(neg ? -v : v);
};
const signedMoney = (s: string) => {
  const v = halalas(s);
  return v < 0n ? `(${formatMoney(-v)})` : formatMoney(v);
};

/** The posted stock adjustments, stocktakes and warehouse transfers, with the lines of the one picked. */
export function StockDocsScreen() {
  const { t, lang } = useI18n();
  const { client } = useActiveSession();
  const [tab, setTab] = useState<Tab>("adjustments");
  const [adjustments, setAdjustments] = useState<Adjustment[]>([]);
  const [transfers, setTransfers] = useState<Transfer[]>([]);
  const [adj, setAdj] = useState<Adjustment | null>(null);
  const [tr, setTr] = useState<Transfer | null>(null);
  const [loading, setLoading] = useState(false);
  const [error, setError] = useState<string | null>(null);

  const load = useCallback(async () => {
    setLoading(true);
    setError(null);
    try {
      const [a, b] = await Promise.all([client.listAdjustments(), client.listTransfers()]);
      setAdjustments(a);
      setTransfers(b);
    } catch (err) {
      setError(errorText(err, lang, t));
    } finally {
      setLoading(false);
    }
  }, [client, lang, t]);

  useEffect(() => {
    void load();
  }, [load]);

  const pick = async (run: () => Promise<void>) => {
    try {
      await run();
    } catch (err) {
      setError(errorText(err, lang, t));
    }
  };
  const itemName = (l: { item_name_ar: string; item_name_en: string | null }) => (lang === "en" && l.item_name_en ? l.item_name_en : l.item_name_ar);

  return (
    <div className="report">
      <div className="chart-bar">
        <div className="segmented" role="tablist">
          {(["adjustments", "transfers"] as Tab[]).map((x) => (
            <button key={x} type="button" role="tab" aria-selected={tab === x} className={`btn ${tab === x ? "primary" : ""}`} onClick={() => setTab(x)}>
              {t(x === "adjustments" ? "stockDocs.adjustments" : "stockDocs.transfers")}
            </button>
          ))}
        </div>
        <button type="button" className="btn" onClick={() => void load()} disabled={loading}>
          <RefreshCw size={16} className={loading ? "spin" : undefined} aria-hidden /> {t("common.refresh")}
        </button>
      </div>
      {error && (
        <p className="error pad" role="alert">
          {error}
        </p>
      )}

      {tab === "adjustments" ? (
        <div className="journal-grid-wrap">
          <table className="grid report-table">
            <thead>
              <tr>
                <th className="num">{t("invoice.number")}</th>
                <th>{t("invoice.kind")}</th>
                <th className="date">{t("journal.date")}</th>
                <th>{t("invoice.warehouse")}</th>
                <th>{t("journal.memo")}</th>
                <th className="num">{t("invoice.entry")}</th>
                <th className="money">{t("adjust.value")}</th>
              </tr>
            </thead>
            <tbody>
              {adjustments.map((r) => (
                <tr key={r.id} className={adj?.id === r.id ? "selected" : undefined} tabIndex={0} onClick={() => void pick(async () => setAdj(await client.getAdjustment(r.id)))}>
                  <td className="num">{r.number}</td>
                  <td>{t(r.kind === "count" ? "stockDocs.count" : "stockDocs.adjust")}</td>
                  <td className="date">{r.date}</td>
                  <td>
                    <bdi dir="ltr">{r.warehouse_code}</bdi> — {lang === "en" && r.warehouse_name_en ? r.warehouse_name_en : r.warehouse_name_ar}
                  </td>
                  <td>{r.memo}</td>
                  <td className="num">{r.entry_id ?? ""}</td>
                  <td className="money">{signedMoney(r.value)}</td>
                </tr>
              ))}
              {adjustments.length === 0 && !loading && (
                <tr>
                  <td colSpan={7} className="empty">
                    {t("stockDocs.none")}
                  </td>
                </tr>
              )}
            </tbody>
          </table>
        </div>
      ) : (
        <div className="journal-grid-wrap">
          <table className="grid report-table">
            <thead>
              <tr>
                <th className="num">{t("invoice.number")}</th>
                <th className="date">{t("journal.date")}</th>
                <th>{t("transfer.from")}</th>
                <th>{t("transfer.to")}</th>
                <th>{t("journal.memo")}</th>
                <th className="money">{t("adjust.value")}</th>
              </tr>
            </thead>
            <tbody>
              {transfers.map((r) => (
                <tr key={r.id} className={tr?.id === r.id ? "selected" : undefined} tabIndex={0} onClick={() => void pick(async () => setTr(await client.getTransfer(r.id)))}>
                  <td className="num">{r.number}</td>
                  <td className="date">{r.date}</td>
                  <td>
                    <bdi dir="ltr">{r.from_warehouse_code}</bdi> — {r.from_warehouse_name_ar}
                  </td>
                  <td>
                    <bdi dir="ltr">{r.to_warehouse_code}</bdi> — {r.to_warehouse_name_ar}
                  </td>
                  <td>{r.memo}</td>
                  <td className="money">{formatMoney(halalas(r.value))}</td>
                </tr>
              ))}
              {transfers.length === 0 && !loading && (
                <tr>
                  <td colSpan={6} className="empty">
                    {t("stockDocs.none")}
                  </td>
                </tr>
              )}
            </tbody>
          </table>
        </div>
      )}

      {tab === "adjustments" && adj && (
        <section className="invoice-detail" aria-label={`${t(adj.kind === "count" ? "stockDocs.count" : "stockDocs.adjust")} ${adj.number}`}>
          <header>
            <h3>
              {t(adj.kind === "count" ? "stockDocs.count" : "stockDocs.adjust")} {adj.number} — {adj.date}
            </h3>
            <button type="button" className="icon-btn" aria-label={t("common.close")} onClick={() => setAdj(null)}>
              <X size={16} aria-hidden />
            </button>
          </header>
          <table className="grid report-table">
            <thead>
              <tr>
                <th className="num">#</th>
                <th className="code">{t("invoice.item")}</th>
                <th>{t("masters.name")}</th>
                <th className="qty">{t("adjust.book")}</th>
                {adj.kind === "count" && <th className="qty">{t("adjust.counted")}</th>}
                <th className="qty">{t("adjust.change")}</th>
                <th className="money">{t("adjust.value")}</th>
              </tr>
            </thead>
            <tbody>
              {adj.lines.map((l) => (
                <tr key={l.line_no}>
                  <td className="num">{l.line_no}</td>
                  <td className="code">
                    <bdi dir="ltr">{l.item_code}</bdi>
                  </td>
                  <td>
                    {itemName(l)} <span className="unit">({l.unit_ar})</span>
                  </td>
                  <td className="qty">{qty(l.book_qty)}</td>
                  {adj.kind === "count" && <td className="qty">{qty(l.counted_qty)}</td>}
                  <td className={`qty ${l.qty.startsWith("-") ? "minus" : halalas(l.value) !== 0n ? "plus" : ""}`}>{qty(l.qty)}</td>
                  <td className="money">{signedMoney(l.value)}</td>
                </tr>
              ))}
            </tbody>
            <tfoot>
              <tr>
                <td colSpan={adj.kind === "count" ? 6 : 5}>
                  {t("adjust.netValue")} — {t("invoice.by")} {adj.created_by}
                </td>
                <td className="money strong">{signedMoney(adj.value)}</td>
              </tr>
            </tfoot>
          </table>
        </section>
      )}
      {tab === "transfers" && tr && (
        <section className="invoice-detail" aria-label={`${t("stockDocs.transfer")} ${tr.number}`}>
          <header>
            <h3>
              {t("stockDocs.transfer")} {tr.number} — {tr.date}
            </h3>
            <button type="button" className="icon-btn" aria-label={t("common.close")} onClick={() => setTr(null)}>
              <X size={16} aria-hidden />
            </button>
          </header>
          <table className="grid report-table">
            <thead>
              <tr>
                <th className="num">#</th>
                <th className="code">{t("invoice.item")}</th>
                <th>{t("masters.name")}</th>
                <th className="qty">{t("invoice.qty")}</th>
                <th className="money">{t("adjust.value")}</th>
              </tr>
            </thead>
            <tbody>
              {tr.lines.map((l) => (
                <tr key={l.line_no}>
                  <td className="num">{l.line_no}</td>
                  <td className="code">
                    <bdi dir="ltr">{l.item_code}</bdi>
                  </td>
                  <td>
                    {itemName(l)} <span className="unit">({l.unit_ar})</span>
                  </td>
                  <td className="qty">{qty(l.qty)}</td>
                  <td className="money">{formatMoney(halalas(l.value))}</td>
                </tr>
              ))}
            </tbody>
          </table>
        </section>
      )}
    </div>
  );
}
