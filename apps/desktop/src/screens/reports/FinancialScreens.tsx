import { useEffect, useState, type FormEvent } from "react";
import { AlertTriangle, CheckCircle2, RefreshCw } from "lucide-react";
import type { BalanceSheet, IncomeStatement, Section } from "../../api/client";
import { useI18n } from "../../i18n/I18n";
import type { MessageKey } from "../../i18n/ar";
import { formatMoney } from "../../lib/money";
import { useActiveSession } from "../../session/Session";
import { isValidDate, today } from "../journal/entry";
import { ExportButtons, NoReadAccess, ReportMessages, amount, signed, startOfYear, useAccounts, useNamer, useReport } from "./common";

/** One section rolled up the chart: groups in bold, children indented under their parent. */
function SectionRows({ title, section, totalKey, nameOf }: { title: MessageKey; section: Section; totalKey: MessageKey; nameOf: (code: string, nameAr: string) => string }) {
  const { t } = useI18n();
  return (
    <>
      <tr className="group-head">
        <td colSpan={3}>{t(title)}</td>
      </tr>
      {section.rows.map((r) => (
        <tr key={r.code} className={r.postable ? (amount(r.amount) === 0n ? "zero" : undefined) : "group"}>
          <td className="code">
            <bdi dir="ltr">{r.code}</bdi>
          </td>
          <td style={{ paddingInlineStart: 8 + r.depth * 20 }}>{nameOf(r.code, r.name_ar)}</td>
          <td className="money">{signed(amount(r.amount))}</td>
        </tr>
      ))}
      {section.rows.length === 0 && (
        <tr>
          <td colSpan={3} className="empty">
            {t("fin.noAccounts")}
          </td>
        </tr>
      )}
      <tr className="subtotal">
        <td colSpan={2}>{t(totalKey)}</td>
        <td className="money">{signed(amount(section.total))}</td>
      </tr>
    </>
  );
}

function FinHead() {
  const { t } = useI18n();
  return (
    <thead>
      <tr>
        <th className="code">{t("trial.code")}</th>
        <th>{t("trial.name")}</th>
        <th className="money">{t("voucher.amount")}</th>
      </tr>
    </thead>
  );
}

function ShowButton({ loading }: { loading: boolean }) {
  const { t } = useI18n();
  return (
    <button type="submit" className="btn primary" disabled={loading}>
      <RefreshCw size={16} aria-hidden className={loading ? "spin" : undefined} /> {loading ? t("trial.loading") : t("trial.show")}
    </button>
  );
}

export function IncomeStatementScreen() {
  const { t } = useI18n();
  const { can } = useActiveSession();
  const nameOf = useNamer(useAccounts());
  const report = useReport<IncomeStatement>("income-statement");
  const [from, setFrom] = useState(startOfYear);
  const [to, setTo] = useState(today);
  const canRead = can("reports.read");

  useEffect(() => {
    if (canRead) void report.load({ from, to });
    // Load once on open with the default period.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [canRead]);

  if (!canRead) return <NoReadAccess />;

  function submit(e: FormEvent) {
    e.preventDefault();
    if (!isValidDate(from) || !isValidDate(to)) return report.setError(t("journal.err.date"));
    void report.load({ from, to });
  }

  const d = report.data;
  const net = d ? amount(d.net_income) : 0n;
  return (
    <div className="report">
      <form className="chart-bar" onSubmit={submit} noValidate>
        <label className="inline">
          {t("ledger.from")}
          <input type="date" value={from} onChange={(e) => setFrom(e.target.value)} aria-label={t("ledger.from")} />
        </label>
        <label className="inline">
          {t("ledger.to")}
          <input type="date" value={to} onChange={(e) => setTo(e.target.value)} aria-label={t("ledger.to")} />
        </label>
        <ShowButton loading={report.loading} />
        <span className="sep" aria-hidden />
        <ExportButtons report={report} />
      </form>
      <ReportMessages report={report} />
      {d && (
        <div className="journal-grid-wrap">
          <table className="grid report-table fin-table">
            <FinHead />
            <tbody>
              <SectionRows title="fin.revenue" section={d.revenue} totalKey="fin.totalRevenue" nameOf={nameOf} />
              <SectionRows title="fin.expenses" section={d.expenses} totalKey="fin.totalExpenses" nameOf={nameOf} />
            </tbody>
            <tfoot>
              <tr className={net < 0n ? "loss" : "profit"}>
                <td colSpan={2}>
                  <b>{t(net < 0n ? "fin.netLoss" : "fin.netIncome")}</b>
                </td>
                <td className="money" data-testid="net-income">
                  {formatMoney(net < 0n ? -net : net)}
                </td>
              </tr>
            </tfoot>
          </table>
        </div>
      )}
    </div>
  );
}

export function BalanceSheetScreen() {
  const { t } = useI18n();
  const { can } = useActiveSession();
  const nameOf = useNamer(useAccounts());
  const report = useReport<BalanceSheet>("balance-sheet");
  const [asOf, setAsOf] = useState("");
  const canRead = can("reports.read");

  useEffect(() => {
    if (canRead) void report.load({});
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [canRead]);

  if (!canRead) return <NoReadAccess />;

  function submit(e: FormEvent) {
    e.preventDefault();
    if (asOf && !isValidDate(asOf)) return report.setError(t("journal.err.date"));
    void report.load({ as_of: asOf || undefined });
  }

  const d = report.data;
  const diff = d ? amount(d.assets.total) - amount(d.total_liabilities_and_equity) : 0n;
  return (
    <div className="report">
      <form className="chart-bar" onSubmit={submit} noValidate>
        <label className="inline">
          {t("trial.asOf")}
          <input type="date" value={asOf} onChange={(e) => setAsOf(e.target.value)} title={t("trial.allDates")} aria-label={t("trial.asOf")} />
        </label>
        <ShowButton loading={report.loading} />
        <span className="sep" aria-hidden />
        <ExportButtons report={report} />
        {d && (
          <span className="count">
            {d.as_of ? (
              <>
                {t("trial.asOfLabel")} <bdi dir="ltr">{d.as_of}</bdi>
              </>
            ) : (
              t("trial.allLabel")
            )}
          </span>
        )}
      </form>
      <ReportMessages report={report} />
      {d && (
        <div className="journal-grid-wrap">
          <table className="grid report-table fin-table">
            <FinHead />
            <tbody>
              <SectionRows title="fin.assets" section={d.assets} totalKey="fin.totalAssets" nameOf={nameOf} />
              <SectionRows title="fin.liabilities" section={d.liabilities} totalKey="fin.totalLiabilities" nameOf={nameOf} />
              <SectionRows title="fin.equity" section={d.equity} totalKey="fin.totalEquity" nameOf={nameOf} />
              <tr>
                <td />
                <td>{t("fin.periodResult")}</td>
                <td className="money">{signed(amount(d.net_income))}</td>
              </tr>
            </tbody>
            <tfoot>
              <tr>
                <td colSpan={2}>
                  <b>{t("fin.totalLiabEquity")}</b>
                </td>
                <td className="money" data-testid="total-le">
                  {signed(amount(d.total_liabilities_and_equity))}
                </td>
              </tr>
            </tfoot>
          </table>
          <p className={d.balanced ? "tb-state ok" : "tb-state bad"} data-testid="bs-state">
            {d.balanced ? (
              <>
                <CheckCircle2 size={16} aria-hidden /> {t("fin.balanced")}
              </>
            ) : (
              <>
                <AlertTriangle size={16} aria-hidden /> {t("fin.unbalanced")} <bdi dir="ltr">{formatMoney(diff < 0n ? -diff : diff)}</bdi>
              </>
            )}
          </p>
        </div>
      )}
    </div>
  );
}
