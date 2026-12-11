import { useCallback, useEffect, useState, type FormEvent } from "react";
import { Plus, RefreshCw } from "lucide-react";
import type { Warehouse } from "../../api/client";
import { errorText } from "../../api/errors";
import { useI18n } from "../../i18n/I18n";
import { useActiveSession } from "../../session/Session";
import { Feedback } from "./common";
import { codeOk, nameOk } from "./validate";

/** Warehouses. The main warehouse `01` exists from the start. */
export function WarehousesScreen() {
  const { t, lang } = useI18n();
  const { client, can } = useActiveSession();
  const [rows, setRows] = useState<Warehouse[]>([]);
  const [code, setCode] = useState("");
  const [nameAr, setNameAr] = useState("");
  const [nameEn, setNameEn] = useState("");
  const [tried, setTried] = useState(false);
  const [loading, setLoading] = useState(false);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [done, setDone] = useState<string | null>(null);
  const writable = can("masters.write");

  const load = useCallback(async () => {
    setLoading(true);
    try {
      setRows(await client.listWarehouses());
    } catch (err) {
      setError(errorText(err, lang, t));
    } finally {
      setLoading(false);
    }
  }, [client, lang, t]);

  useEffect(() => {
    void load();
  }, [load]);

  async function add(e: FormEvent) {
    e.preventDefault();
    setTried(true);
    if (!codeOk(code) || !nameOk(nameAr)) return;
    setBusy(true);
    setError(null);
    setDone(null);
    try {
      const w = await client.createWarehouse({ code: code.trim(), name_ar: nameAr.trim(), name_en: nameEn.trim() });
      setDone(`${t("warehouses.created")}: ${w.name_ar}`);
      setCode("");
      setNameAr("");
      setNameEn("");
      setTried(false);
      await load();
    } catch (err) {
      setError(errorText(err, lang, t));
    } finally {
      setBusy(false);
    }
  }

  return (
    <div className="report">
      <form className="chart-bar" onSubmit={add} noValidate>
        {writable && (
          <>
            <label className="inline">
              {t("warehouses.code")}
              <input value={code} onChange={(e) => setCode(e.target.value)} aria-label={t("warehouses.code")} aria-invalid={tried && !codeOk(code)} dir="ltr" className="short" />
            </label>
            <label className="inline">
              {t("masters.nameAr")}
              <input value={nameAr} onChange={(e) => setNameAr(e.target.value)} aria-label={t("masters.nameAr")} aria-invalid={tried && !nameOk(nameAr)} />
            </label>
            <label className="inline">
              {t("masters.nameEn")}
              <input value={nameEn} onChange={(e) => setNameEn(e.target.value)} aria-label={t("masters.nameEn")} dir="ltr" />
            </label>
            <button type="submit" className="btn primary" disabled={busy}>
              <Plus size={16} aria-hidden /> {t("warehouses.add")}
            </button>
          </>
        )}
        <button type="button" className="btn" onClick={() => void load()} disabled={loading}>
          <RefreshCw size={16} className={loading ? "spin" : undefined} aria-hidden /> {t("common.refresh")}
        </button>
        {tried && !codeOk(code) && <span className="error small">{t("masters.err.code")}</span>}
        {tried && !nameOk(nameAr) && <span className="error small">{t("masters.err.name")}</span>}
      </form>

      <Feedback error={error} done={done} />

      <div className="journal-grid-wrap">
        <table className="grid report-table">
          <thead>
            <tr>
              <th className="code">{t("warehouses.code")}</th>
              <th>{t("masters.name")}</th>
              <th>{t("users.status")}</th>
            </tr>
          </thead>
          <tbody>
            {rows.map((r) => (
              <tr key={r.id} className={r.active ? undefined : "zero"}>
                <td className="code">
                  <bdi dir="ltr">{r.code}</bdi>
                </td>
                <td>{lang === "en" && r.name_en ? r.name_en : r.name_ar}</td>
                <td>{t(r.active ? "users.active" : "users.inactive")}</td>
              </tr>
            ))}
          </tbody>
        </table>
      </div>
    </div>
  );
}
