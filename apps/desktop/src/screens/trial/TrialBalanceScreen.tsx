import { useEffect, useMemo, useRef, useState, type FormEvent } from "react";
import { AlertTriangle, CheckCircle2, FileSpreadsheet, FileText, RefreshCw } from "lucide-react";
import { ApiError, type ExportFormat, type TrialBalance } from "../../api/client";
import { errorText } from "../../api/errors";
import { useI18n } from "../../i18n/I18n";
import { saveFile } from "../../lib/download";
import { formatMoney, parseMoney } from "../../lib/money";
import { useActiveSession } from "../../session/Session";
import { isValidDate } from "../journal/entry";

interface Row {
  code: string;
  name: string;
  debit: bigint;
  credit: bigint;
}

/** Halalas from a server decimal string; a malformed value shows as zero rather than breaking the report. */
function amount(s: string): bigint {
  try {
    return parseMoney(s);
  } catch {
    return 0n;
  }
}

const show = (h: bigint) => (h === 0n ? "" : formatMoney(h));

export function TrialBalanceScreen() {
  const { t, lang } = useI18n();
  const { client, can } = useActiveSession();
  const canRead = can("reports.read");
  const canExport = can("reports.export");
  const [asOf, setAsOf] = useState("");
  const [data, setData] = useState<TrialBalance | null>(null);
  const [loading, setLoading] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [hideZero, setHideZero] = useState(false);
  const [exporting, setExporting] = useState<ExportFormat | null>(null);
  const [exported, setExported] = useState<string | null>(null);
  const [namesEn, setNamesEn] = useState<Map<string, string>>(new Map());
  // Only the newest request may update the screen, so a slow old answer never overwrites a newer one.
  const seq = useRef(0);

  async function load(date: string) {
    if (!canRead) return;
    if (date && !isValidDate(date)) {
      setError(t("journal.err.date"));
      return;
    }
    const n = ++seq.current;
    setLoading(true);
    setError(null);
    setExported(null);
    try {
      const tb = await client.trialBalance(date || undefined);
      if (n === seq.current) setData(tb);
    } catch (err) {
      if (n === seq.current) setError(errorText(err, lang, t));
    } finally {
      if (n === seq.current) setLoading(false);
    }
  }

  useEffect(() => {
    void load("");
    // English names come from the chart; the report itself carries only Arabic names.
    let alive = true;
    client.listAccounts().then(
      (list) => alive && setNamesEn(new Map(list.filter((a) => a.name_en).map((a) => [a.code, a.name_en!]))),
      () => undefined,
    );
    return () => {
      alive = false;
    };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [client]);

  const rows: Row[] = useMemo(
    () =>
      (data?.rows ?? []).map((r) => ({
        code: r.code,
        name: (lang === "en" && namesEn.get(r.code)) || r.name_ar,
        debit: amount(r.debit),
        credit: amount(r.credit),
      })),
    [data, lang, namesEn],
  );
  const visible = hideZero ? rows.filter((r) => r.debit !== 0n || r.credit !== 0n) : rows;
  const totalDebit = data ? amount(data.total_debit) : 0n;
  const totalCredit = data ? amount(data.total_credit) : 0n;
  const diff = totalDebit > totalCredit ? totalDebit - totalCredit : totalCredit - totalDebit;

  function submit(e: FormEvent) {
    e.preventDefault();
    void load(asOf);
  }

  async function exportFile(format: ExportFormat) {
    if (exporting || !data) return;
    setExporting(format);
    setError(null);
    setExported(null);
    try {
      // Export exactly what is on screen: the date of the loaded report, not an unapplied edit.
      const shownAsOf = data.as_of ?? undefined;
      const { blob, filename } = await client.trialBalanceFile(format, lang, shownAsOf);
      const name = filename ?? `trial-balance-${shownAsOf ?? "all"}.${format}`;
      const where = await saveFile(blob, name, t(format === "pdf" ? "trial.exportPdf" : "trial.exportXlsx"));
      // null: the user closed the "Save as" dialog, which is not an error.
      if (where) setExported(where);
    } catch (err) {
      // A failed disk write (desktop) is not an ApiError; show its own text rather than "unknown error".
      if (err instanceof ApiError) setError(errorText(err, lang, t));
      else setError(`${t("trial.saveFailed")}: ${err instanceof Error ? err.message : String(err)}`);
    } finally {
      setExporting(null);
    }
  }

  if (!canRead) {
    return (
      <p className="error pad" role="alert">
        {t("trial.noRead")}
      </p>
    );
  }

  return (
    <div className="report">
      <form className="chart-bar" onSubmit={submit} noValidate>
        <label className="inline">
          {t("trial.asOf")}
          <input type="date" value={asOf} onChange={(e) => setAsOf(e.target.value)} title={t("trial.allDates")} />
        </label>
        <button type="submit" className="btn primary" disabled={loading}>
          <RefreshCw size={16} aria-hidden className={loading ? "spin" : undefined} /> {loading ? t("trial.loading") : t("trial.show")}
        </button>
        <span className="sep" aria-hidden />
        {(["pdf", "xlsx"] as const).map((f) => (
          <button
            key={f}
            type="button"
            className="btn"
            onClick={() => void exportFile(f)}
            disabled={!canExport || !data || exporting !== null}
            title={canExport ? undefined : t("trial.noExport")}
          >
            {f === "pdf" ? <FileText size={16} aria-hidden /> : <FileSpreadsheet size={16} aria-hidden />}{" "}
            {exporting === f ? t("trial.exporting") : t(f === "pdf" ? "trial.exportPdf" : "trial.exportXlsx")}
          </button>
        ))}
        <label className="inline check">
          <input type="checkbox" checked={hideZero} onChange={(e) => setHideZero(e.target.checked)} />
          {t("trial.hideZero")}
        </label>
        {data && (
          <span className="count">
            {data.as_of ? (
              <>
                {t("trial.asOfLabel")} <bdi dir="ltr">{data.as_of}</bdi>
              </>
            ) : (
              t("trial.allLabel")
            )}{" "}
            · {visible.length} {t("trial.accounts")}
          </span>
        )}
      </form>

      {!canExport && <p className="hint pad">{t("trial.noExport")}</p>}
      {error && (
        <p className="error pad" role="alert">
          {error}
        </p>
      )}
      {exported && (
        <p className="success pad" role="status">
          {t("trial.exported")}: <bdi dir="ltr">{exported}</bdi>
        </p>
      )}

      {data && (
        <div className="journal-grid-wrap">
          <table className="grid report-table" aria-busy={loading}>
            <thead>
              <tr>
                <th className="code">{t("trial.code")}</th>
                <th>{t("trial.name")}</th>
                <th className="money">{t("trial.debit")}</th>
                <th className="money">{t("trial.credit")}</th>
              </tr>
            </thead>
            <tbody>
              {visible.length === 0 && (
                <tr>
                  <td colSpan={4} className="empty">
                    {t("trial.empty")}
                  </td>
                </tr>
              )}
              {visible.map((r) => (
                <tr key={r.code} className={r.debit === 0n && r.credit === 0n ? "zero" : undefined}>
                  <td className="code">
                    <bdi dir="ltr">{r.code}</bdi>
                  </td>
                  <td>{r.name}</td>
                  <td className="money">{show(r.debit)}</td>
                  <td className="money">{show(r.credit)}</td>
                </tr>
              ))}
            </tbody>
            <tfoot>
              <tr>
                <td colSpan={2}>
                  <b>{t("trial.total")}</b>
                </td>
                <td className="money" data-testid="tb-total-debit">
                  {formatMoney(totalDebit)}
                </td>
                <td className="money" data-testid="tb-total-credit">
                  {formatMoney(totalCredit)}
                </td>
              </tr>
            </tfoot>
          </table>
          <p className={data.balanced ? "tb-state ok" : "tb-state bad"} data-testid="tb-state">
            {data.balanced ? (
              <>
                <CheckCircle2 size={16} aria-hidden /> {t("trial.balanced")}
              </>
            ) : (
              <>
                <AlertTriangle size={16} aria-hidden /> {t("trial.unbalanced")} <bdi dir="ltr">{formatMoney(diff)}</bdi>
              </>
            )}
          </p>
        </div>
      )}
    </div>
  );
}
