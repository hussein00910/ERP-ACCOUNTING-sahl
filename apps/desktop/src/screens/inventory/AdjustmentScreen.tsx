import { useCallback, useEffect, useId, useMemo, useState, type FormEvent } from "react";
import { CheckCircle2, ClipboardCheck, FilePlus2, Plus, RefreshCw, Send, Trash2 } from "lucide-react";
import type { Adjustment, AdjustmentKind, AdjustmentLineInput, Item, StockRow, Warehouse } from "../../api/client";
import { errorText } from "../../api/errors";
import { useI18n } from "../../i18n/I18n";
import type { MessageKey } from "../../i18n/ar";
import { formatMoney } from "../../lib/money";
import { useActiveSession } from "../../session/Session";
import { isValidDate, today } from "../journal/entry";
import { matches } from "../masters/common";
import { findItem } from "../invoices/InvoiceScreen";
import { formatQty, halalas, parseQty, qtyWire } from "../invoices/calc";
import { moneyWire, parseCost, parseSignedQty, valueOf } from "./common";

interface Row {
  key: number;
  item: string;
  /** Signed change (adjust) or counted quantity (count). */
  qty: string;
  cost: string;
}

interface RowCheck {
  item: Item | null;
  book: bigint;
  change: bigint | null;
  value: bigint | null;
  errors: Partial<Record<"item" | "qty" | "cost", MessageKey>>;
  blank: boolean;
}

let nextKey = 1;
const emptyRow = (item = ""): Row => ({ key: nextKey++, item, qty: "", cost: "" });

/**
 * Stock adjustment (`adjust`: signed changes such as damage or found goods)
 * or stocktake (`count`: the counted quantity of each item, the difference
 * from the books is posted). Increases are valued at the cost typed, or the
 * average cost; decreases at the average cost. The server posts one journal
 * entry for the net value against the stock adjustment account.
 */
export function AdjustmentScreen({ kind }: { kind: AdjustmentKind }) {
  const { t, lang } = useI18n();
  const { client, can } = useActiveSession();
  const listId = useId();
  const count = kind === "count";
  const [items, setItems] = useState<Item[]>([]);
  const [warehouses, setWarehouses] = useState<Warehouse[]>([]);
  const [warehouseId, setWarehouseId] = useState("");
  const [stock, setStock] = useState<StockRow[]>([]);
  const [date, setDate] = useState(today);
  const [memo, setMemo] = useState("");
  const [rows, setRows] = useState<Row[]>(() => (count ? [] : [emptyRow(), emptyRow(), emptyRow()]));
  const [search, setSearch] = useState("");
  const [tried, setTried] = useState(false);
  const [busy, setBusy] = useState(false);
  const [loadError, setLoadError] = useState<string | null>(null);
  const [serverError, setServerError] = useState<string | null>(null);
  const [posted, setPosted] = useState<Adjustment | null>(null);
  const canPost = can("inventory.post");

  useEffect(() => {
    let alive = true;
    Promise.all([client.listItems(), client.listWarehouses()]).then(
      ([i, w]) => {
        if (!alive) return;
        setItems(i.filter((x) => x.active && x.kind === "stock"));
        const active = w.filter((x) => x.active);
        setWarehouses(active);
        setWarehouseId((cur) => cur || String((active.find((x) => x.code === "01") ?? active[0])?.id ?? ""));
      },
      (err) => alive && setLoadError(errorText(err, lang, t)),
    );
    return () => {
      alive = false;
    };
  }, [client, lang, t]);

  const loadStock = useCallback(async () => {
    if (!warehouseId) return;
    try {
      const list = await client.stock(Number(warehouseId));
      setStock(list);
      // A stocktake starts with every stock item of the warehouse, uncounted.
      if (count) setRows(list.map((s) => emptyRow(s.code)));
    } catch (err) {
      setLoadError(errorText(err, lang, t));
    }
  }, [client, warehouseId, count, lang, t]);

  useEffect(() => {
    void loadStock();
  }, [loadStock]);

  const byItem = useMemo(() => new Map(stock.map((s) => [s.item_id, s])), [stock]);

  const checks: RowCheck[] = useMemo(
    () =>
      rows.map((r) => {
        const errors: RowCheck["errors"] = {};
        const blank = count ? !r.qty.trim() && !r.cost.trim() : !r.item.trim() && !r.qty.trim() && !r.cost.trim();
        const item = findItem(items, r.item);
        const s = item ? byItem.get(item.id) : undefined;
        const book = s ? (parseQty(s.qty) ?? 0n) : 0n;
        const avg = s ? halalas(s.avg_cost) : 0n;
        if (blank) return { item, book, change: null, value: null, errors, blank };
        if (!item) errors.item = "invoice.err.item";
        let change: bigint | null = null;
        if (count) {
          const c = parseQty(r.qty);
          if (c === null) errors.qty = "adjust.err.counted";
          else change = c - book;
        } else {
          const c = parseSignedQty(r.qty);
          if (c === null || c === 0n) errors.qty = "adjust.err.qty";
          else change = c;
        }
        const cost = parseCost(r.cost);
        if (cost === "bad") errors.cost = "adjust.err.cost";
        if (change !== null && change < 0n && -change > book) errors.qty = "adjust.err.short";
        if (change !== null && change > 0n && cost === null && book === 0n) errors.cost = "adjust.err.costRequired";
        let value: bigint | null = null;
        if (change !== null && !errors.qty && cost !== "bad") value = valueOf(change, change > 0n && typeof cost === "bigint" ? cost : avg);
        return { item, book, change, value, errors, blank };
      }),
    [rows, items, byItem, count],
  );

  const used = checks.filter((c) => !c.blank);
  const net = used.reduce((s, c) => s + (c.value ?? 0n), 0n);
  const headerErrors: MessageKey[] = [];
  if (!isValidDate(date)) headerErrors.push("journal.err.date");
  if (!warehouseId) headerErrors.push("adjust.err.warehouse");
  if (used.length === 0) headerErrors.push(count ? "adjust.err.noCounts" : "invoice.err.noLines");
  const seen = new Set<number>();
  for (const c of used) {
    if (c.item && seen.has(c.item.id)) headerErrors.push("adjust.err.duplicate");
    if (c.item) seen.add(c.item.id);
  }
  const valid = headerErrors.length === 0 && used.every((c) => Object.keys(c.errors).length === 0);
  const name = (x: { name_ar: string; name_en: string | null }) => (lang === "en" && x.name_en ? x.name_en : x.name_ar);
  const setRow = (key: number, patch: Partial<Row>) => setRows((rs) => rs.map((r) => (r.key === key ? { ...r, ...patch } : r)));

  async function submit(e: FormEvent) {
    e.preventDefault();
    setTried(true);
    setServerError(null);
    if (!valid || busy) return;
    const lines: AdjustmentLineInput[] = rows.flatMap((r, i) => {
      const c = checks[i]!;
      if (c.blank) return [];
      const line: AdjustmentLineInput = { item_id: c.item!.id };
      if (count) line.counted = qtyWire(parseQty(r.qty)!);
      else line.qty = qtyWire(parseSignedQty(r.qty)!);
      if (typeof parseCost(r.cost) === "bigint") line.unit_cost = moneyWire(r.cost);
      return [line];
    });
    setBusy(true);
    try {
      const doc = await client.createAdjustment({ kind, date, warehouse_id: Number(warehouseId), memo: memo.trim() || undefined, lines });
      setPosted(doc);
      setMemo("");
      setTried(false);
      if (!count) setRows([emptyRow(), emptyRow(), emptyRow()]);
      await loadStock();
    } catch (err) {
      setServerError(errorText(err, lang, t));
    } finally {
      setBusy(false);
    }
  }

  if (!canPost) return <p className="hint pad">{t("adjust.noAccess")}</p>;

  const shown = rows.map((r, i) => ({ r, c: checks[i]!, n: i + 1 })).filter(({ r, c }) => !count || matches(search, r.item, c.item?.name_ar ?? null, c.item?.name_en ?? null));
  const signedMoney = (v: bigint) => (v < 0n ? `(${formatMoney(-v)})` : formatMoney(v));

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
          <span>{t("invoice.warehouse")}</span>
          <select value={warehouseId} onChange={(e) => setWarehouseId(e.target.value)}>
            {warehouses.map((w) => (
              <option key={w.id} value={w.id}>
                {w.code} — {name(w)}
              </option>
            ))}
          </select>
        </label>
        <label className="field wide">
          <span>{t("journal.memo")}</span>
          <input value={memo} onChange={(e) => setMemo(e.target.value)} />
        </label>
        {count && (
          <label className="field">
            <span>{t("items.search")}</span>
            <input type="search" value={search} onChange={(e) => setSearch(e.target.value)} />
          </label>
        )}
        {count && (
          <button type="button" className="btn" onClick={() => void loadStock()}>
            <RefreshCw size={16} aria-hidden /> {t("adjust.reload")}
          </button>
        )}
      </div>
      <p className="hint pad">{t(count ? "adjust.countHint" : "adjust.adjustHint")}</p>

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
              <th className="qty">{t("adjust.book")}</th>
              <th className="qty">{t(count ? "adjust.counted" : "adjust.change")}</th>
              {count && <th className="qty">{t("adjust.diff")}</th>}
              <th className="money">{t("adjust.unitCost")}</th>
              <th className="money">{t("adjust.value")}</th>
              {!count && <th aria-label={t("invoice.removeLine")} />}
            </tr>
          </thead>
          <tbody>
            {shown.map(({ r, c, n }) => {
              const show = tried && !c.blank;
              const unit = c.item ? (lang === "en" && c.item.unit_en ? c.item.unit_en : c.item.unit_ar) : "";
              return (
                <tr key={r.key}>
                  <td className="num">{n}</td>
                  <td className="code">
                    {count ? (
                      <bdi dir="ltr">{r.item}</bdi>
                    ) : (
                      <input value={r.item} list={listId} dir="ltr" aria-label={`${t("invoice.item")} ${n}`} aria-invalid={show && !!c.errors.item} onChange={(e) => setRow(r.key, { item: e.target.value })} />
                    )}
                  </td>
                  <td>
                    {c.item ? (
                      <>
                        {name(c.item)} <span className="unit">({unit})</span>
                      </>
                    ) : (
                      show && c.errors.item && <span className="error small">{t(c.errors.item)}</span>
                    )}
                  </td>
                  <td className="qty">{c.item ? formatQty(c.book) : ""}</td>
                  <td className="qty">
                    <input
                      value={r.qty}
                      inputMode="decimal"
                      dir="ltr"
                      placeholder={count ? formatQty(c.book) : undefined}
                      aria-label={`${t(count ? "adjust.counted" : "adjust.change")} ${n}`}
                      aria-invalid={show && !!c.errors.qty}
                      onChange={(e) => setRow(r.key, { qty: e.target.value })}
                    />
                  </td>
                  {count && <td className={`qty ${c.change && c.change > 0n ? "plus" : c.change && c.change < 0n ? "minus" : ""}`}>{c.change !== null && c.change !== 0n ? formatQty(c.change) : ""}</td>}
                  <td className="money">
                    <input
                      value={r.cost}
                      inputMode="decimal"
                      dir="ltr"
                      disabled={c.change !== null && c.change <= 0n}
                      placeholder={c.item && byItem.get(c.item.id) ? byItem.get(c.item.id)!.avg_cost : undefined}
                      aria-label={`${t("adjust.unitCost")} ${n}`}
                      aria-invalid={show && !!c.errors.cost}
                      onChange={(e) => setRow(r.key, { cost: e.target.value })}
                    />
                  </td>
                  <td className="money">{c.value !== null && c.value !== 0n ? signedMoney(c.value) : ""}</td>
                  {!count && (
                    <td>
                      <button type="button" className="icon-btn" aria-label={`${t("invoice.removeLine")} ${n}`} onClick={() => setRows((rs) => (rs.length > 1 ? rs.filter((x) => x.key !== r.key) : [emptyRow()]))}>
                        <Trash2 size={16} aria-hidden />
                      </button>
                    </td>
                  )}
                </tr>
              );
            })}
            {count && rows.length === 0 && (
              <tr>
                <td colSpan={7} className="empty">
                  {t("stock.empty")}
                </td>
              </tr>
            )}
          </tbody>
          <tfoot>
            <tr>
              <td colSpan={count ? 7 : 6}>
                {!count && (
                  <button type="button" className="btn" onClick={() => setRows((rs) => [...rs, emptyRow()])}>
                    <Plus size={16} aria-hidden /> {t("invoice.addLine")}
                  </button>
                )}{" "}
                {t("adjust.netValue")}
              </td>
              <td className="money strong" data-testid="adjust-net">
                {signedMoney(net)}
              </td>
              {!count && <td />}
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
          {t(posted.kind === "count" ? "adjust.postedCount" : "adjust.postedAdjust")} {posted.number} — {t("adjust.value")} {signedMoney(halalas(posted.value))}
          {posted.entry_id ? ` — ${t("invoice.entry")} ${posted.entry_id}` : ` — ${t("adjust.noEntry")}`}
        </div>
      )}

      <div className="actions-bar">
        <button type="submit" className="btn primary" disabled={busy}>
          {count ? <ClipboardCheck size={16} aria-hidden /> : <Send size={16} aria-hidden />} {t(count ? "adjust.postCount" : "adjust.post")}
        </button>
        <button
          type="button"
          className="btn"
          onClick={() => {
            setPosted(null);
            setServerError(null);
            setTried(false);
            setMemo("");
            if (count) void loadStock();
            else setRows([emptyRow(), emptyRow(), emptyRow()]);
          }}
        >
          <FilePlus2 size={16} aria-hidden /> {t("invoice.new")}
        </button>
      </div>
    </form>
  );
}

export const StockAdjustmentScreen = () => <AdjustmentScreen kind="adjust" />;
export const StocktakeScreen = () => <AdjustmentScreen kind="count" />;
