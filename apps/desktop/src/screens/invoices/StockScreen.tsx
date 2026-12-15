import { useCallback, useEffect, useRef, useState } from "react";
import { AlertTriangle, RefreshCw } from "lucide-react";
import type { StockRow, Warehouse } from "../../api/client";
import { errorText } from "../../api/errors";
import { useI18n } from "../../i18n/I18n";
import { formatMoney } from "../../lib/money";
import { useActiveSession } from "../../session/Session";
import { matches } from "../masters/common";
import { formatQty, halalas, parseQty } from "./calc";

/**
 * Quantity, average cost and value of every stock item, in one warehouse or
 * all of them. Items at or below their shortage limit are marked, and can be
 * shown alone to build a reorder list.
 */
export function StockScreen() {
  const { t, lang } = useI18n();
  const { client } = useActiveSession();
  const [warehouses, setWarehouses] = useState<Warehouse[]>([]);
  const [warehouseId, setWarehouseId] = useState("");
  const [rows, setRows] = useState<StockRow[]>([]);
  const [search, setSearch] = useState("");
  const [shortOnly, setShortOnly] = useState(false);
  const [loading, setLoading] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const seq = useRef(0);

  useEffect(() => {
    client.listWarehouses().then(setWarehouses, () => undefined);
  }, [client]);

  const load = useCallback(async () => {
    const mine = ++seq.current;
    setLoading(true);
    setError(null);
    try {
      const list = await client.stock(warehouseId ? Number(warehouseId) : undefined);
      if (mine === seq.current) setRows(list);
    } catch (err) {
      if (mine === seq.current) setError(errorText(err, lang, t));
    } finally {
      if (mine === seq.current) setLoading(false);
    }
  }, [client, warehouseId, lang, t]);

  useEffect(() => {
    void load();
  }, [load]);

  const name = (r: { name_ar: string; name_en: string | null }) => (lang === "en" && r.name_en ? r.name_en : r.name_ar);
  const shown = rows.filter((r) => (!shortOnly || r.short) && matches(search, r.code, r.name_ar, r.name_en));
  const shortCount = rows.filter((r) => r.short).length;
  const value = shown.reduce((s, r) => s + halalas(r.value), 0n);
  const qty = (s: string) => formatQty(parseQty(s) ?? 0n);

  return (
    <div className="report">
      <div className="chart-bar">
        <label className="inline">
          {t("invoice.warehouse")}
          <select value={warehouseId} onChange={(e) => setWarehouseId(e.target.value)}>
            <option value="">{t("stock.allWarehouses")}</option>
            {warehouses.map((w) => (
              <option key={w.id} value={w.id}>
                {w.code} — {name(w)}
              </option>
            ))}
          </select>
        </label>
        <input type="search" value={search} onChange={(e) => setSearch(e.target.value)} placeholder={t("items.search")} aria-label={t("items.search")} />
        <label className="inline check">
          <input type="checkbox" checked={shortOnly} onChange={(e) => setShortOnly(e.target.checked)} /> {t("stock.shortOnly")}
        </label>
        <button type="button" className="btn" onClick={() => void load()} disabled={loading}>
          <RefreshCw size={16} className={loading ? "spin" : undefined} aria-hidden /> {t("common.refresh")}
        </button>
        {shortCount > 0 && (
          <span className="warn" role="status">
            <AlertTriangle size={16} aria-hidden /> {t("stock.shortCount")}: {shortCount}
          </span>
        )}
      </div>

      {error && (
        <p className="error pad" role="alert">
          {error}
        </p>
      )}

      <div className="journal-grid-wrap">
        <table className="grid report-table">
          <thead>
            <tr>
              <th className="code">{t("items.code")}</th>
              <th>{t("masters.name")}</th>
              <th>{t("items.unit")}</th>
              <th className="qty">{t("stock.qty")}</th>
              <th className="qty">{t("items.minQty")}</th>
              <th className="money">{t("stock.avgCost")}</th>
              <th className="money">{t("stock.value")}</th>
            </tr>
          </thead>
          <tbody>
            {shown.map((r) => (
              <tr key={r.item_id} className={r.short ? "short" : parseQty(r.qty) === 0n ? "zero" : undefined}>
                <td className="code">
                  <bdi dir="ltr">{r.code}</bdi>
                </td>
                <td>
                  {r.short && <AlertTriangle size={14} className="warn-icon" aria-label={t("stock.short")} />} {name(r)}
                </td>
                <td>{r.unit_ar}</td>
                <td className="qty">{qty(r.qty)}</td>
                <td className="qty">{parseQty(r.min_qty) ? qty(r.min_qty) : ""}</td>
                <td className="money">{formatMoney(halalas(r.avg_cost))}</td>
                <td className="money">{formatMoney(halalas(r.value))}</td>
              </tr>
            ))}
            {shown.length === 0 && !loading && (
              <tr>
                <td colSpan={7} className="empty">
                  {t(shortOnly ? "stock.noShort" : "stock.empty")}
                </td>
              </tr>
            )}
          </tbody>
          {shown.length > 0 && (
            <tfoot>
              <tr>
                <td colSpan={6}>{t("stock.totalValue")}</td>
                <td className="money strong" data-testid="stock-value">
                  {formatMoney(value)}
                </td>
              </tr>
            </tfoot>
          )}
        </table>
      </div>
    </div>
  );
}
