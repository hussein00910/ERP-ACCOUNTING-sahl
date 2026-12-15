import { useCallback, useEffect, useId, useMemo, useState, type FormEvent } from "react";
import { ArrowLeftRight, CheckCircle2, FilePlus2, Plus, Trash2 } from "lucide-react";
import type { Item, StockRow, Transfer, Warehouse } from "../../api/client";
import { errorText } from "../../api/errors";
import { useI18n } from "../../i18n/I18n";
import type { MessageKey } from "../../i18n/ar";
import { formatMoney } from "../../lib/money";
import { useActiveSession } from "../../session/Session";
import { isValidDate, today } from "../journal/entry";
import { findItem } from "../invoices/InvoiceScreen";
import { formatQty, halalas, parseQty, qtyWire } from "../invoices/calc";
import { valueOf } from "./common";

interface Row {
  key: number;
  item: string;
  qty: string;
}

let nextKey = 1;
const emptyRow = (): Row => ({ key: nextKey++, item: "", qty: "" });

/**
 * Moves stock from one warehouse to another at average cost. Total stock
 * value does not change, so no journal entry is posted.
 */
export function TransferScreen() {
  const { t, lang } = useI18n();
  const { client, can } = useActiveSession();
  const listId = useId();
  const [items, setItems] = useState<Item[]>([]);
  const [warehouses, setWarehouses] = useState<Warehouse[]>([]);
  const [fromId, setFromId] = useState("");
  const [toId, setToId] = useState("");
  const [stock, setStock] = useState<StockRow[]>([]);
  const [date, setDate] = useState(today);
  const [memo, setMemo] = useState("");
  const [rows, setRows] = useState<Row[]>(() => [emptyRow(), emptyRow(), emptyRow()]);
  const [tried, setTried] = useState(false);
  const [busy, setBusy] = useState(false);
  const [loadError, setLoadError] = useState<string | null>(null);
  const [serverError, setServerError] = useState<string | null>(null);
  const [posted, setPosted] = useState<Transfer | null>(null);

  useEffect(() => {
    let alive = true;
    Promise.all([client.listItems(), client.listWarehouses()]).then(
      ([i, w]) => {
        if (!alive) return;
        setItems(i.filter((x) => x.active && x.kind === "stock"));
        const active = w.filter((x) => x.active);
        setWarehouses(active);
        setFromId((cur) => cur || String(active[0]?.id ?? ""));
        setToId((cur) => cur || String(active[1]?.id ?? ""));
      },
      (err) => alive && setLoadError(errorText(err, lang, t)),
    );
    return () => {
      alive = false;
    };
  }, [client, lang, t]);

  const loadStock = useCallback(async () => {
    if (!fromId) return;
    try {
      setStock(await client.stock(Number(fromId)));
    } catch (err) {
      setLoadError(errorText(err, lang, t));
    }
  }, [client, fromId, lang, t]);

  useEffect(() => {
    void loadStock();
  }, [loadStock]);

  const byItem = useMemo(() => new Map(stock.map((s) => [s.item_id, s])), [stock]);
  const checks = rows.map((r) => {
    const errors: Partial<Record<"item" | "qty", MessageKey>> = {};
    const blank = !r.item.trim() && !r.qty.trim();
    const item = findItem(items, r.item);
    const s = item ? byItem.get(item.id) : undefined;
    const available = s ? (parseQty(s.qty) ?? 0n) : 0n;
    const qty = parseQty(r.qty);
    if (!blank) {
      if (!item) errors.item = "invoice.err.item";
      if (qty === null || qty === 0n) errors.qty = "invoice.err.qty";
      else if (item && qty > available) errors.qty = "adjust.err.short";
    }
    const value = item && qty && !errors.qty && s ? valueOf(qty, halalas(s.avg_cost)) : null;
    return { item, available, value, errors, blank };
  });
  const used = checks.filter((c) => !c.blank);
  const headerErrors: MessageKey[] = [];
  if (!isValidDate(date)) headerErrors.push("journal.err.date");
  if (!fromId || !toId) headerErrors.push("adjust.err.warehouse");
  else if (fromId === toId) headerErrors.push("transfer.err.same");
  if (used.length === 0) headerErrors.push("invoice.err.noLines");
  const ids = used.flatMap((c) => (c.item ? [c.item.id] : []));
  if (new Set(ids).size !== ids.length) headerErrors.push("adjust.err.duplicate");
  const valid = headerErrors.length === 0 && used.every((c) => Object.keys(c.errors).length === 0);
  const total = used.reduce((s, c) => s + (c.value ?? 0n), 0n);
  const name = (x: { name_ar: string; name_en: string | null }) => (lang === "en" && x.name_en ? x.name_en : x.name_ar);
  const setRow = (key: number, patch: Partial<Row>) => setRows((rs) => rs.map((r) => (r.key === key ? { ...r, ...patch } : r)));

  async function submit(e: FormEvent) {
    e.preventDefault();
    setTried(true);
    setServerError(null);
    if (!valid || busy) return;
    const lines = rows.flatMap((r, i) => (checks[i]!.blank ? [] : [{ item_id: checks[i]!.item!.id, qty: qtyWire(parseQty(r.qty)!) }]));
    setBusy(true);
    try {
      setPosted(await client.createTransfer({ date, from_warehouse_id: Number(fromId), to_warehouse_id: Number(toId), memo: memo.trim() || undefined, lines }));
      setRows([emptyRow(), emptyRow(), emptyRow()]);
      setMemo("");
      setTried(false);
      await loadStock();
    } catch (err) {
      setServerError(errorText(err, lang, t));
    } finally {
      setBusy(false);
    }
  }

  if (!can("inventory.post")) return <p className="hint pad">{t("adjust.noAccess")}</p>;

  const whOptions = warehouses.map((w) => (
    <option key={w.id} value={w.id}>
      {w.code} — {name(w)}
    </option>
  ));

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
        <label className="field">
          <span>{t("transfer.from")}</span>
          <select value={fromId} onChange={(e) => setFromId(e.target.value)} aria-invalid={tried && fromId === toId}>
            {whOptions}
          </select>
        </label>
        <label className="field">
          <span>{t("transfer.to")}</span>
          <select value={toId} onChange={(e) => setToId(e.target.value)} aria-invalid={tried && fromId === toId}>
            {whOptions}
          </select>
        </label>
        <label className="field wide">
          <span>{t("journal.memo")}</span>
          <input value={memo} onChange={(e) => setMemo(e.target.value)} />
        </label>
      </div>
      {warehouses.length < 2 && <p className="hint pad">{t("transfer.needTwo")}</p>}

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
              <th className="qty">{t("transfer.available")}</th>
              <th className="qty">{t("invoice.qty")}</th>
              <th className="money">{t("adjust.value")}</th>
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
                    <input value={r.item} list={listId} dir="ltr" aria-label={`${t("invoice.item")} ${n}`} aria-invalid={show && !!c.errors.item} onChange={(e) => setRow(r.key, { item: e.target.value })} />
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
                  <td className="qty">{c.item ? formatQty(c.available) : ""}</td>
                  <td className="qty">
                    <input value={r.qty} inputMode="decimal" dir="ltr" aria-label={`${t("invoice.qty")} ${n}`} aria-invalid={show && !!c.errors.qty} onChange={(e) => setRow(r.key, { qty: e.target.value })} />
                  </td>
                  <td className="money">{c.value ? formatMoney(c.value) : ""}</td>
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
              <td colSpan={5}>
                <button type="button" className="btn" onClick={() => setRows((rs) => [...rs, emptyRow()])}>
                  <Plus size={16} aria-hidden /> {t("invoice.addLine")}
                </button>
              </td>
              <td className="money strong" data-testid="transfer-value">
                {formatMoney(total)}
              </td>
              <td />
            </tr>
          </tfoot>
        </table>
      </div>

      {tried && !valid && (
        <ul className="error pad" role="alert">
          {[...new Set(headerErrors)].map((k) => (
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
          {t("transfer.posted")} {posted.number}: <bdi dir="ltr">{posted.from_warehouse_code}</bdi> {t("transfer.arrow")} <bdi dir="ltr">{posted.to_warehouse_code}</bdi> — {t("adjust.value")} {formatMoney(halalas(posted.value))}
        </div>
      )}

      <div className="actions-bar">
        <button type="submit" className="btn primary" disabled={busy}>
          <ArrowLeftRight size={16} aria-hidden /> {t("transfer.post")}
        </button>
        <button
          type="button"
          className="btn"
          onClick={() => {
            setPosted(null);
            setServerError(null);
            setTried(false);
            setRows([emptyRow(), emptyRow(), emptyRow()]);
          }}
        >
          <FilePlus2 size={16} aria-hidden /> {t("invoice.new")}
        </button>
      </div>
    </form>
  );
}
