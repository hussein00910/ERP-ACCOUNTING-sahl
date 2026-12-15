import { useCallback, useEffect, useState, type FormEvent } from "react";
import { RefreshCw, Save } from "lucide-react";
import type { Company } from "../../api/client";
import { errorText } from "../../api/errors";
import { useI18n } from "../../i18n/I18n";
import type { MessageKey } from "../../i18n/ar";
import { useActiveSession } from "../../session/Session";
import { Feedback, Field } from "./common";
import { vatNumberOk } from "./validate";

type Text = Exclude<keyof Company, "name_ar">;
const FIELDS: { key: Text; label: MessageKey; ltr?: boolean }[] = [
  { key: "name_en", label: "company.nameEn", ltr: true },
  { key: "vat_number", label: "company.vatNumber", ltr: true },
  { key: "cr_number", label: "company.crNumber", ltr: true },
  { key: "phone", label: "company.phone", ltr: true },
  { key: "building_no", label: "company.buildingNo", ltr: true },
  { key: "street", label: "company.street" },
  { key: "district", label: "company.district" },
  { key: "city", label: "company.city" },
  { key: "postal_code", label: "company.postalCode", ltr: true },
];

const EMPTY: Company = {
  name_ar: "",
  name_en: null,
  vat_number: null,
  cr_number: null,
  street: null,
  building_no: null,
  district: null,
  city: null,
  postal_code: null,
  phone: null,
};

/** UTF-8 bytes: the QR code stores the seller name with a one-byte length (at most 255). */
const utf8Bytes = (s: string) => new TextEncoder().encode(s).length;

/** The seller printed on tax invoices and stamped in their QR code. */
export function CompanyScreen() {
  const { t, lang } = useI18n();
  const { client, can } = useActiveSession();
  const [form, setForm] = useState<Company>(EMPTY);
  const [loading, setLoading] = useState(false);
  const [busy, setBusy] = useState(false);
  const [tried, setTried] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [done, setDone] = useState<string | null>(null);
  const allowed = can("settings.manage");

  const load = useCallback(async () => {
    setLoading(true);
    try {
      setForm(await client.company());
    } catch (err) {
      setError(errorText(err, lang, t));
    } finally {
      setLoading(false);
    }
  }, [client, lang, t]);

  useEffect(() => {
    if (allowed) void load();
  }, [allowed, load]);

  if (!allowed) return <p className="placeholder">{t("posting.noAccess")}</p>;

  const name = form.name_ar.trim();
  const nameOk = name !== "" && [...name].length <= 200 && utf8Bytes(name) <= 255;
  const vatOk = vatNumberOk(form.vat_number ?? "");

  async function save(e: FormEvent) {
    e.preventDefault();
    setTried(true);
    setDone(null);
    setError(null);
    if (!nameOk || !vatOk) return;
    setBusy(true);
    try {
      setForm(await client.saveCompany(form));
      setDone(t("company.saved"));
      setTried(false);
    } catch (err) {
      setError(errorText(err, lang, t));
    } finally {
      setBusy(false);
    }
  }

  return (
    <form className="report" onSubmit={(e) => void save(e)} noValidate>
      <div className="chart-bar">
        <button type="submit" className="btn primary" disabled={busy}>
          <Save size={16} aria-hidden /> {t("common.save")}
        </button>
        <button type="button" className="btn" onClick={() => void load()} disabled={loading}>
          <RefreshCw size={16} className={loading ? "spin" : undefined} aria-hidden /> {t("common.refresh")}
        </button>
        <span className="hint">{t("company.hint")}</span>
      </div>
      <Feedback error={error} done={done} />
      {!form.vat_number && !loading && (
        <p className="warn pad" role="note">
          {t("company.needVat")}
        </p>
      )}
      <div className="company-form">
        <Field label={t("company.nameAr")} error={tried && !nameOk && t("company.err.name")}>
          <input value={form.name_ar} onChange={(e) => setForm({ ...form, name_ar: e.target.value })} aria-label={t("company.nameAr")} aria-invalid={tried && !nameOk} />
        </Field>
        {FIELDS.map(({ key, label, ltr }) => (
          <Field key={key} label={t(label)} error={key === "vat_number" && tried && !vatOk && t("masters.err.vatNumber")}>
            <input
              value={form[key] ?? ""}
              onChange={(e) => setForm({ ...form, [key]: e.target.value || null })}
              aria-label={t(label)}
              dir={ltr ? "ltr" : undefined}
              aria-invalid={key === "vat_number" && tried && !vatOk}
              placeholder={key === "vat_number" ? "3xxxxxxxxxxxxx3" : undefined}
            />
          </Field>
        ))}
      </div>
    </form>
  );
}
