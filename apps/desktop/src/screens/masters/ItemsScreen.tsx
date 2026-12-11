import { useCallback, useEffect, useState, type FormEvent } from "react";
import { Pencil, Plus, RefreshCw } from "lucide-react";
import type { Item, ItemInput, ItemKind } from "../../api/client";
import { errorText } from "../../api/errors";
import { useI18n } from "../../i18n/I18n";
import { useActiveSession } from "../../session/Session";
import { Feedback, Field, matches } from "./common";
import { clean, codeOk, nameOk, priceOk, qtyOk, rateOk, wire } from "./validate";

interface Form {
  code: string;
  barcode: string;
  name_ar: string;
  name_en: string;
  unit_ar: string;
  unit_en: string;
  kind: ItemKind;
  sale_price: string;
  vat_rate: string;
  min_qty: string;
  active: boolean;
}

const EMPTY: Form = { code: "", barcode: "", name_ar: "", name_en: "", unit_ar: "", unit_en: "", kind: "stock", sale_price: "", vat_rate: "15", min_qty: "", active: true };

const formOf = (i: Item): Form => ({
  code: i.code,
  barcode: i.barcode ?? "",
  name_ar: i.name_ar,
  name_en: i.name_en ?? "",
  unit_ar: i.unit_ar,
  unit_en: i.unit_en ?? "",
  kind: i.kind,
  sale_price: i.sale_price,
  vat_rate: i.vat_rate,
  min_qty: i.min_qty,
  active: i.active,
});

/** Every check the server also makes, so the dialog shows mistakes first. */
export function itemFormOk(f: Form): boolean {
  return codeOk(f.code) && nameOk(f.name_ar) && nameOk(f.unit_ar) && priceOk(f.sale_price) && rateOk(f.vat_rate) && qtyOk(f.min_qty) && !/\s/.test(clean(f.barcode));
}

/** Items (goods counted in warehouses, or services) with their sale price, VAT rate and shortage limit. */
export function ItemsScreen() {
  const { t, lang } = useI18n();
  const { client, can } = useActiveSession();
  const [rows, setRows] = useState<Item[]>([]);
  const [filter, setFilter] = useState("");
  const [loading, setLoading] = useState(false);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [done, setDone] = useState<string | null>(null);
  const [open, setOpen] = useState(false);
  const [editing, setEditing] = useState<Item | null>(null);
  const [form, setForm] = useState<Form>(EMPTY);
  const [tried, setTried] = useState(false);
  const writable = can("masters.write");

  const load = useCallback(async () => {
    setLoading(true);
    try {
      setRows(await client.listItems());
    } catch (err) {
      setError(errorText(err, lang, t));
    } finally {
      setLoading(false);
    }
  }, [client, lang, t]);

  useEffect(() => {
    void load();
  }, [load]);

  const show = (item: Item | null) => {
    setEditing(item);
    setForm(item ? formOf(item) : EMPTY);
    setTried(false);
    setError(null);
    setOpen(true);
  };

  async function save(e: FormEvent) {
    e.preventDefault();
    setTried(true);
    if (!itemFormOk(form)) return;
    const body: ItemInput = {
      code: form.code.trim(),
      barcode: clean(form.barcode),
      name_ar: form.name_ar.trim(),
      name_en: form.name_en.trim(),
      unit_ar: form.unit_ar.trim(),
      unit_en: form.unit_en.trim(),
      kind: form.kind,
      sale_price: wire(form.sale_price) || "0",
      vat_rate: wire(form.vat_rate) || "0",
      min_qty: wire(form.min_qty) || "0",
    };
    setBusy(true);
    setError(null);
    setDone(null);
    try {
      if (editing) await client.updateItem(editing.id, { ...body, active: form.active });
      else await client.createItem(body);
      setDone(`${t(editing ? "masters.saved" : "items.created")}: ${body.name_ar}`);
      setOpen(false);
      await load();
    } catch (err) {
      setError(errorText(err, lang, t));
    } finally {
      setBusy(false);
    }
  }

  const set = (k: keyof Form) => (e: { target: { value: string } }) => setForm({ ...form, [k]: e.target.value });
  const shown = rows.filter((r) => matches(filter, r.code, r.barcode, r.name_ar, r.name_en));

  return (
    <div className="report">
      <div className="chart-bar">
        {writable && (
          <button className="btn primary" onClick={() => show(null)}>
            <Plus size={16} aria-hidden /> {t("items.add")}
          </button>
        )}
        <input value={filter} onChange={(e) => setFilter(e.target.value)} placeholder={t("items.search")} aria-label={t("common.search")} />
        <button className="btn" onClick={() => void load()} disabled={loading}>
          <RefreshCw size={16} className={loading ? "spin" : undefined} aria-hidden /> {t("common.refresh")}
        </button>
        <span className="count">{shown.length}</span>
      </div>

      <Feedback error={open ? null : error} done={done} />

      <div className="journal-grid-wrap">
        <table className="grid report-table">
          <thead>
            <tr>
              <th className="code">{t("items.code")}</th>
              <th>{t("masters.name")}</th>
              <th>{t("items.unit")}</th>
              <th>{t("items.kind")}</th>
              <th className="num">{t("items.price")}</th>
              <th className="num">{t("items.vatRate")}</th>
              <th className="num">{t("items.minQty")}</th>
              <th>{t("items.barcode")}</th>
              {writable && <th />}
            </tr>
          </thead>
          <tbody>
            {shown.length === 0 && (
              <tr>
                <td colSpan={9} className="hint">
                  {t("items.empty")}
                </td>
              </tr>
            )}
            {shown.map((r) => (
              <tr key={r.id} className={r.active ? undefined : "zero"}>
                <td className="code">
                  <bdi dir="ltr">{r.code}</bdi>
                </td>
                <td>{lang === "en" && r.name_en ? r.name_en : r.name_ar}</td>
                <td>{lang === "en" && r.unit_en ? r.unit_en : r.unit_ar}</td>
                <td>{t(r.kind === "stock" ? "items.stock" : "items.service")}</td>
                <td className="num">{r.sale_price}</td>
                <td className="num">{r.vat_rate}%</td>
                <td className="num">{r.kind === "stock" ? r.min_qty : ""}</td>
                <td>
                  <bdi dir="ltr">{r.barcode ?? ""}</bdi>
                </td>
                {writable && (
                  <td>
                    <button className="btn" onClick={() => show(r)} aria-label={`${t("masters.edit")}: ${r.name_ar}`}>
                      <Pencil size={15} aria-hidden /> {t("masters.edit")}
                    </button>
                  </td>
                )}
              </tr>
            ))}
          </tbody>
        </table>
      </div>

      {open && (
        <div className="modal-backdrop" onClick={() => setOpen(false)}>
          <form className="modal form-grid two" role="dialog" aria-label={t(editing ? "masters.edit" : "items.add")} onClick={(e) => e.stopPropagation()} onSubmit={save} noValidate>
            <h3>{editing ? `${t("masters.edit")}: ${editing.name_ar}` : t("items.add")}</h3>
            <Field label={t("items.code")} error={tried && !codeOk(form.code) && t("masters.err.code")}>
              <input value={form.code} onChange={set("code")} aria-label={t("items.code")} dir="ltr" autoFocus />
            </Field>
            <Field label={t("items.barcode")}>
              <input value={form.barcode} onChange={set("barcode")} aria-label={t("items.barcode")} dir="ltr" />
            </Field>
            <Field label={t("masters.nameAr")} error={tried && !nameOk(form.name_ar) && t("masters.err.name")}>
              <input value={form.name_ar} onChange={set("name_ar")} aria-label={t("masters.nameAr")} />
            </Field>
            <Field label={t("masters.nameEn")}>
              <input value={form.name_en} onChange={set("name_en")} aria-label={t("masters.nameEn")} dir="ltr" />
            </Field>
            <Field label={t("items.unitAr")} error={tried && !nameOk(form.unit_ar) && t("items.err.unit")}>
              <input value={form.unit_ar} onChange={set("unit_ar")} aria-label={t("items.unitAr")} placeholder={t("items.unitHint")} />
            </Field>
            <Field label={t("items.unitEn")}>
              <input value={form.unit_en} onChange={set("unit_en")} aria-label={t("items.unitEn")} dir="ltr" />
            </Field>
            <Field label={t("items.kind")}>
              <select value={form.kind} onChange={(e) => setForm({ ...form, kind: e.target.value as ItemKind })} aria-label={t("items.kind")}>
                <option value="stock">{t("items.stock")}</option>
                <option value="service">{t("items.service")}</option>
              </select>
            </Field>
            <Field label={t("items.price")} error={tried && !priceOk(form.sale_price) && t("items.err.price")}>
              <input value={form.sale_price} onChange={set("sale_price")} aria-label={t("items.price")} dir="ltr" inputMode="decimal" />
            </Field>
            <Field label={t("items.vatRate")} error={tried && !rateOk(form.vat_rate) && t("items.err.vatRate")}>
              <input value={form.vat_rate} onChange={set("vat_rate")} aria-label={t("items.vatRate")} dir="ltr" inputMode="decimal" />
            </Field>
            {form.kind === "stock" && (
              <Field label={t("items.minQty")} error={tried && !qtyOk(form.min_qty) && t("items.err.qty")}>
                <input value={form.min_qty} onChange={set("min_qty")} aria-label={t("items.minQty")} dir="ltr" inputMode="decimal" />
              </Field>
            )}
            {editing && (
              <label className="inline">
                <input type="checkbox" checked={form.active} onChange={(e) => setForm({ ...form, active: e.target.checked })} /> {t("users.active")}
              </label>
            )}
            <Feedback error={error} done={null} />
            <div className="modal-actions">
              <button type="submit" className="btn primary" disabled={busy}>
                {t("common.save")}
              </button>
              <button type="button" className="btn" onClick={() => setOpen(false)}>
                {t("common.cancel")}
              </button>
            </div>
          </form>
        </div>
      )}
    </div>
  );
}
