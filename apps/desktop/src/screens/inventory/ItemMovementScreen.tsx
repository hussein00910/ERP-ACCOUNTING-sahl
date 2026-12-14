import { useEffect, useId, useRef, useState, type FormEvent } from "react";
import { RefreshCw, Search } from "lucide-react";
import type { Item, ItemMovement, MovementDocType, Warehouse } from "../../api/client";
import { errorText } from "../../api/errors";
import { useI18n } from "../../i18n/I18n";
import type { MessageKey } from "../../i18n/ar";
import { formatMoney } from "../../lib/money";
import { useActiveSession } from "../../session/Session";
import { isValidDate, today } from "../journal/entry";
import { startOfYear } from "../reports/common";
import { findItem } from "../invoices/InvoiceScreen";
import { formatQty, halalas, parseQty } from "../invoices/calc";

export const DOC_NAME: Record<MovementDocType, MessageKey> = {
  sale: "kind.sale",
  sale_return: "kind.sale_return",
  purchase: "kind.purchase",
  purchase_return: "kind.purchase_return",
  adjust: "stockDocs.adjust",
  count: "stockDocs.count",
  transfer_in: "movement.transferIn",
  transfer_out: "movement.transferOut",
};

const qty = (s: string) => {
  const neg = s.startsWith("-");
  const v = parseQty(neg ? s.slice(1) : s) ?? 0n;
  return v === 0n ? "" : formatQty(neg ? -v : v);
};
const money = (s: string) => {
  const v = halalas(s);
  return v < 0n ? `(${formatMoney(-v)})` : formatMoney(v);
};

/**
 * Every receipt and issue of one item in a period, in one warehouse or all,
 * with the running quantity and value after each move, starting from the
 * opening balance on the first day.
 */
export function ItemMovementScreen() {
  const { t, lang } = useI18n();
  const { client } = useActiveSession();
  const listId = useId();
  const [items, setItems] = useState<Item[]>([]);
  const [warehouses, setWarehouses] = useState<Warehouse[]>([]);
  const [item, setItem] = useState("");
  const [warehouseId, setWarehouseId] = useState("");
  const [from, setFrom] = useState(startOfYear);
  const [to, setTo] = useState(today);
  const [report, setReport] = useState<ItemMovement | null>(null);
  const [loading, setLoading] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const seq = useRef(0);

  useEffect(() => {
    Promise.all([client.listItems(), client.listWarehouses()]).then(
      ([i, w]) => {
        setItems(i.filter((x) => x.kind === "stock"));
        setWarehouses(w);
      },
      (err) => setError(errorText(err, lang, t)),
    );
  }, [client, lang, t]);

  async function load(e?: FormEvent) {
    e?.preventDefault();
    const picked = findItem(items, item);
    if (!picked) return setError(t("invoice.err.item"));
    if (!isValidDate(from) || !isValidDate(to) || from > to) return setError(t("movement.err.range"));
    const mine = ++seq.current;
    setLoading(true);
    setError(null);
    try {
      const r = await client.itemMovement(picked.id, from, to, warehouseId ? Number(warehouseId) : undefined);
      if (mine === seq.current) setReport(r);
    } catch (err) {
      if (mine === seq.current) setError(errorText(err, lang, t));
    } finally {
      if (mine === seq.current) setLoading(false);
    }
  }

  const name = (x: { name_ar: string; name_en: string | null }) => (lang === "en" && x.name_en ? x.name_en : x.name_ar);
  const picked = findItem(items, item);

  return (
    <div className="report">
      <form className="chart-bar" onSubmit={(e) => void load(e)}>
        <label className="inline">
          {t("invoice.item")}
          <input value={item} list={listId} dir="ltr" onChange={(e) => setItem(e.target.value)} aria-label={t("invoice.item")} />
          {picked && <span className="hint">{name(picked)}</span>}
        </label>
        <datalist id={listId}>
          {items.map((i) => (
            <option key={i.id} value={i.code}>
              {name(i)}
            </option>
          ))}
        </datalist>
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
      </form>

      {error && (
        <p className="error pad" role="alert">
          {error}
        </p>
      )}
      {!report && !error && <p className="hint pad">{t("movement.pick")}</p>}

      {report && (
        <>
          <h3 className="pad">
            <bdi dir="ltr">{report.item_code}</bdi> — {name({ name_ar: report.item_name_ar, name_en: report.item_name_en })} ({lang === "en" && report.unit_en ? report.unit_en : report.unit_ar})
          </h3>
          <div className="journal-grid-wrap">
            <table className="grid report-table">
              <thead>
                <tr>
                  <th className="date">{t("journal.date")}</th>
                  <th>{t("movement.doc")}</th>
                  <th className="num">{t("invoice.number")}</th>
                  <th>{t("invoice.warehouse")}</th>
                  <th>{t("movement.party")}</th>
                  <th className="qty">{t("movement.in")}</th>
                  <th className="qty">{t("movement.out")}</th>
                  <th className="money">{t("adjust.value")}</th>
                  <th className="qty">{t("movement.balanceQty")}</th>
                  <th className="money">{t("movement.balanceValue")}</th>
                </tr>
              </thead>
              <tbody>
                <tr className="opening">
                  <td className="date">{report.from}</td>
                  <td colSpan={7}>{t("movement.opening")}</td>
                  <td className="qty">{qty(report.opening_qty) || "0"}</td>
                  <td className="money">{money(report.opening_value)}</td>
                </tr>
                {report.rows.map((r, i) => (
                  <tr key={`${r.doc_type}-${r.doc_id}-${i}`}>
                    <td className="date">{r.date}</td>
                    <td>{t(DOC_NAME[r.doc_type])}</td>
                    <td className="num">{r.doc_number}</td>
                    <td>
                      <bdi dir="ltr">{r.warehouse_code}</bdi>
                    </td>
                    <td>{r.party_name ?? ""}</td>
                    <td className="qty plus">{qty(r.qty_in)}</td>
                    <td className="qty minus">{qty(r.qty_out)}</td>
                    <td className="money">{money(r.value)}</td>
                    <td className="qty">{qty(r.balance_qty) || "0"}</td>
                    <td className="money">{money(r.balance_value)}</td>
                  </tr>
                ))}
                {report.rows.length === 0 && (
                  <tr>
                    <td colSpan={10} className="empty">
                      {t("movement.none")}
                    </td>
                  </tr>
                )}
              </tbody>
              <tfoot>
                <tr className="closing">
                  <td className="date">{report.to}</td>
                  <td colSpan={4}>{t("movement.closing")}</td>
                  <td className="qty" data-testid="movement-in">
                    {qty(report.total_in)}
                  </td>
                  <td className="qty" data-testid="movement-out">
                    {qty(report.total_out)}
                  </td>
                  <td />
                  <td className="qty" data-testid="movement-closing">
                    {qty(report.closing_qty) || "0"}
                  </td>
                  <td className="money strong">{money(report.closing_value)}</td>
                </tr>
              </tfoot>
            </table>
          </div>
          {report.truncated && <p className="warn pad">{t("movement.truncated")}</p>}
        </>
      )}
    </div>
  );
}
