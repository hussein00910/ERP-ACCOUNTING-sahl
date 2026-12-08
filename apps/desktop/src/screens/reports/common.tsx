// Pieces shared by the report screens: loading with "newest request wins",
// exporting exactly what is on screen, and the export buttons and messages.

import { useEffect, useMemo, useRef, useState } from "react";
import { FileSpreadsheet, FileText } from "lucide-react";
import { ApiError, type Account, type ExportFormat, type ReportParams, type ReportPath } from "../../api/client";
import { errorText } from "../../api/errors";
import { useI18n } from "../../i18n/I18n";
import { saveFile } from "../../lib/download";
import { formatMoney, parseMoney } from "../../lib/money";
import { useActiveSession } from "../../session/Session";

/** Halalas from a server decimal string; a malformed value shows as zero rather than breaking the report. */
export function amount(s: string): bigint {
  try {
    return parseMoney(s);
  } catch {
    return 0n;
  }
}

/** Blank for zero, so a report's columns read like a paper ledger. */
export const show = (h: bigint) => (h === 0n ? "" : formatMoney(h));

/** A balance with its sign: negative means the account sits on its abnormal side. */
export function signed(h: bigint): string {
  return h < 0n ? `(${formatMoney(-h)})` : formatMoney(h);
}

/** 1 January of the current year, as YYYY-MM-DD. */
export function startOfYear(now = new Date()): string {
  return `${now.getFullYear()}-01-01`;
}

/** The chart, for account pickers and English names (reports carry only Arabic names). */
export function useAccounts(): Account[] {
  const { client } = useActiveSession();
  const [accounts, setAccounts] = useState<Account[]>([]);
  useEffect(() => {
    let alive = true;
    client.listAccounts().then(
      (list) => alive && setAccounts(list),
      () => undefined,
    );
    return () => {
      alive = false;
    };
  }, [client]);
  return accounts;
}

/** Display name of an account in a report row: English when chosen and known, else the server's Arabic name. */
export function useNamer(accounts: Account[]): (code: string, nameAr: string) => string {
  const { lang } = useI18n();
  const en = useMemo(() => new Map(accounts.filter((a) => a.name_en).map((a) => [a.code, a.name_en!])), [accounts]);
  return (code, nameAr) => (lang === "en" && en.get(code)) || nameAr;
}

export interface ReportState<T> {
  data: T | null;
  loading: boolean;
  error: string | null;
  setError: (e: string | null) => void;
  exporting: ExportFormat | null;
  exported: string | null;
  load: (params: ReportParams) => Promise<void>;
  exportFile: (format: ExportFormat) => Promise<void>;
}

/**
 * Loads one report. Only the newest request may update the screen, so a slow
 * old answer never overwrites a newer one. Exports use the parameters of the
 * report on screen, not an edit the user has not applied yet.
 */
export function useReport<T>(path: ReportPath): ReportState<T> {
  const { t, lang } = useI18n();
  const { client } = useActiveSession();
  const [data, setData] = useState<T | null>(null);
  const [loading, setLoading] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [exporting, setExporting] = useState<ExportFormat | null>(null);
  const [exported, setExported] = useState<string | null>(null);
  const shown = useRef<ReportParams>({});
  const seq = useRef(0);

  async function load(params: ReportParams) {
    const n = ++seq.current;
    setLoading(true);
    setError(null);
    setExported(null);
    try {
      const report = await client.report<T>(path, params);
      if (n === seq.current) {
        shown.current = params;
        setData(report);
      }
    } catch (err) {
      if (n === seq.current) setError(errorText(err, lang, t));
    } finally {
      if (n === seq.current) setLoading(false);
    }
  }

  async function exportFile(format: ExportFormat) {
    if (exporting || !data) return;
    setExporting(format);
    setError(null);
    setExported(null);
    try {
      const { blob, filename } = await client.reportFile(path, format, lang, shown.current);
      const where = await saveFile(blob, filename ?? `${path}.${format}`, t(format === "pdf" ? "trial.exportPdf" : "trial.exportXlsx"));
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

  return { data, loading, error, setError, exporting, exported, load, exportFile };
}

export function ExportButtons({ report }: { report: ReportState<unknown> }) {
  const { t } = useI18n();
  const { can } = useActiveSession();
  const canExport = can("reports.export");
  return (
    <>
      {(["pdf", "xlsx"] as const).map((f) => (
        <button
          key={f}
          type="button"
          className="btn"
          onClick={() => void report.exportFile(f)}
          disabled={!canExport || !report.data || report.exporting !== null}
          title={canExport ? undefined : t("trial.noExport")}
        >
          {f === "pdf" ? <FileText size={16} aria-hidden /> : <FileSpreadsheet size={16} aria-hidden />}{" "}
          {report.exporting === f ? t("trial.exporting") : t(f === "pdf" ? "trial.exportPdf" : "trial.exportXlsx")}
        </button>
      ))}
    </>
  );
}

export function ReportMessages({ report }: { report: ReportState<unknown> }) {
  const { t } = useI18n();
  const { can } = useActiveSession();
  return (
    <>
      {!can("reports.export") && <p className="hint pad">{t("trial.noExport")}</p>}
      {report.error && (
        <p className="error pad" role="alert">
          {report.error}
        </p>
      )}
      {report.exported && (
        <p className="success pad" role="status">
          {t("trial.exported")}: <bdi dir="ltr">{report.exported}</bdi>
        </p>
      )}
    </>
  );
}

/** Shown instead of a report when the user lacks `reports.read`. */
export function NoReadAccess() {
  const { t } = useI18n();
  return (
    <p className="error pad" role="alert">
      {t("trial.noRead")}
    </p>
  );
}
