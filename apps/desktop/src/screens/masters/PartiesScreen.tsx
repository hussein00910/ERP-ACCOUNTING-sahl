import { useCallback, useEffect, useState, type FormEvent } from "react";
import { Pencil, Plus, RefreshCw } from "lucide-react";
import type { Party, PartyKind } from "../../api/client";
import { errorText } from "../../api/errors";
import { useI18n } from "../../i18n/I18n";
import { useActiveSession } from "../../session/Session";
import { Feedback, Field, matches } from "./common";
import { buildingNoOk, clean, nameOk, phoneOk, postalCodeOk, vatNumberOk } from "./validate";

interface Form {
  name_ar: string;
  name_en: string;
  vat_number: string;
  phone: string;
  address: string;
  street: string;
  building_no: string;
  district: string;
  city: string;
  postal_code: string;
  active: boolean;
}

const EMPTY: Form = {
  name_ar: "",
  name_en: "",
  vat_number: "",
  phone: "",
  address: "",
  street: "",
  building_no: "",
  district: "",
  city: "",
  postal_code: "",
  active: true,
};

const formOf = (p: Party): Form => ({
  name_ar: p.name_ar,
  name_en: p.name_en ?? "",
  vat_number: p.vat_number ?? "",
  phone: p.phone ?? "",
  address: p.address ?? "",
  street: p.street ?? "",
  building_no: p.building_no ?? "",
  district: p.district ?? "",
  city: p.city ?? "",
  postal_code: p.postal_code ?? "",
  active: p.active,
});

/**
 * Customers or suppliers. Each one gets its own sub-account, made by the
 * server under the group chosen in the posting settings, so its balance and
 * statement come from the ordinary account reports.
 */
function PartiesScreen({ kind }: { kind: PartyKind }) {
  const { t, lang } = useI18n();
  const { client, can } = useActiveSession();
  const [rows, setRows] = useState<Party[]>([]);
  const [filter, setFilter] = useState("");
  const [loading, setLoading] = useState(false);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [done, setDone] = useState<string | null>(null);
  // The dialog: `editing` is null for a new party.
  const [open, setOpen] = useState(false);
  const [editing, setEditing] = useState<Party | null>(null);
  const [form, setForm] = useState<Form>(EMPTY);
  const [tried, setTried] = useState(false);
  const writable = can("masters.write");
  const p = kind === "customer" ? "customers" : "suppliers";

  const load = useCallback(async () => {
    setLoading(true);
    try {
      setRows(await client.listParties(kind));
    } catch (err) {
      setError(errorText(err, lang, t));
    } finally {
      setLoading(false);
    }
  }, [client, kind, lang, t]);

  useEffect(() => {
    void load();
  }, [load]);

  const show = (party: Party | null) => {
    setEditing(party);
    setForm(party ? formOf(party) : EMPTY);
    setTried(false);
    setError(null);
    setOpen(true);
  };

  const valid =
    nameOk(form.name_ar) && vatNumberOk(form.vat_number) && phoneOk(form.phone) && buildingNoOk(form.building_no) && postalCodeOk(form.postal_code);

  async function save(e: FormEvent) {
    e.preventDefault();
    setTried(true);
    if (!valid) return;
    const fields = {
      name_ar: form.name_ar.trim(),
      name_en: form.name_en.trim(),
      vat_number: clean(form.vat_number),
      phone: clean(form.phone),
      address: form.address.trim(),
      street: form.street.trim(),
      building_no: clean(form.building_no),
      district: form.district.trim(),
      city: form.city.trim(),
      postal_code: clean(form.postal_code),
    };
    setBusy(true);
    setError(null);
    setDone(null);
    try {
      if (editing) {
        await client.updateParty(editing.id, { ...fields, active: form.active });
        setDone(`${t("masters.saved")}: ${fields.name_ar}`);
      } else {
        const created = await client.createParty({ kind, ...fields });
        setDone(`${t(`${p}.created`)}: ${created.name_ar} (${t("masters.account")} ${created.account_code})`);
      }
      setOpen(false);
      await load();
    } catch (err) {
      setError(errorText(err, lang, t));
    } finally {
      setBusy(false);
    }
  }

  const set = (k: keyof Form) => (e: { target: { value: string } }) => setForm({ ...form, [k]: e.target.value });
  const shown = rows.filter((r) => matches(filter, r.name_ar, r.name_en, r.account_code, r.vat_number, r.phone));

  return (
    <div className="report">
      <div className="chart-bar">
        {writable && (
          <button className="btn primary" onClick={() => show(null)}>
            <Plus size={16} aria-hidden /> {t(`${p}.add`)}
          </button>
        )}
        <input value={filter} onChange={(e) => setFilter(e.target.value)} placeholder={t("common.search")} aria-label={t("common.search")} />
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
              <th className="code">{t("masters.account")}</th>
              <th>{t("masters.name")}</th>
              <th>{t("masters.vatNumber")}</th>
              <th>{t("masters.phone")}</th>
              <th>{t("users.status")}</th>
              {writable && <th />}
            </tr>
          </thead>
          <tbody>
            {shown.length === 0 && (
              <tr>
                <td colSpan={6} className="hint">
                  {t(`${p}.empty`)}
                </td>
              </tr>
            )}
            {shown.map((r) => (
              <tr key={r.id} className={r.active ? undefined : "zero"}>
                <td className="code">
                  <bdi dir="ltr">{r.account_code}</bdi>
                </td>
                <td>{lang === "en" && r.name_en ? r.name_en : r.name_ar}</td>
                <td>
                  <bdi dir="ltr">{r.vat_number ?? ""}</bdi>
                </td>
                <td>
                  <bdi dir="ltr">{r.phone ?? ""}</bdi>
                </td>
                <td>{t(r.active ? "users.active" : "users.inactive")}</td>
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
          <form className="modal form-grid" role="dialog" aria-label={t(editing ? "masters.edit" : `${p}.add`)} onClick={(e) => e.stopPropagation()} onSubmit={save} noValidate>
            <h3>{editing ? `${t("masters.edit")}: ${editing.name_ar}` : t(`${p}.add`)}</h3>
            <Field label={t("masters.nameAr")} error={tried && !nameOk(form.name_ar) && t("masters.err.name")}>
              <input value={form.name_ar} onChange={set("name_ar")} aria-label={t("masters.nameAr")} autoFocus />
            </Field>
            <Field label={t("masters.nameEn")}>
              <input value={form.name_en} onChange={set("name_en")} aria-label={t("masters.nameEn")} dir="ltr" />
            </Field>
            <Field label={t("masters.vatNumber")} error={tried && !vatNumberOk(form.vat_number) && t("masters.err.vatNumber")}>
              <input value={form.vat_number} onChange={set("vat_number")} aria-label={t("masters.vatNumber")} dir="ltr" inputMode="numeric" placeholder="3xxxxxxxxxxxxx3" />
            </Field>
            <Field label={t("masters.phone")} error={tried && !phoneOk(form.phone) && t("masters.err.phone")}>
              <input value={form.phone} onChange={set("phone")} aria-label={t("masters.phone")} dir="ltr" inputMode="tel" />
            </Field>
            <Field label={t("masters.address")}>
              <input value={form.address} onChange={set("address")} aria-label={t("masters.address")} />
            </Field>
            {kind === "customer" && (
              <fieldset className="address-set">
                <legend>{t("parties.nationalAddress")}</legend>
                <Field label={t("company.buildingNo")} error={tried && !buildingNoOk(form.building_no) && t("masters.err.buildingNo")}>
                  <input value={form.building_no} onChange={set("building_no")} aria-label={t("company.buildingNo")} dir="ltr" inputMode="numeric" maxLength={4} />
                </Field>
                <Field label={t("company.street")}>
                  <input value={form.street} onChange={set("street")} aria-label={t("company.street")} />
                </Field>
                <Field label={t("company.district")}>
                  <input value={form.district} onChange={set("district")} aria-label={t("company.district")} />
                </Field>
                <Field label={t("company.city")}>
                  <input value={form.city} onChange={set("city")} aria-label={t("company.city")} />
                </Field>
                <Field label={t("company.postalCode")} error={tried && !postalCodeOk(form.postal_code) && t("masters.err.postalCode")}>
                  <input value={form.postal_code} onChange={set("postal_code")} aria-label={t("company.postalCode")} dir="ltr" inputMode="numeric" maxLength={5} />
                </Field>
              </fieldset>
            )}
            {editing && (
              <label className="inline">
                <input type="checkbox" checked={form.active} onChange={(e) => setForm({ ...form, active: e.target.checked })} /> {t("users.active")}
              </label>
            )}
            {!editing && <p className="hint">{t(`${p}.accountHint`)}</p>}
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

export const CustomersScreen = () => <PartiesScreen kind="customer" />;
export const SuppliersScreen = () => <PartiesScreen kind="supplier" />;
