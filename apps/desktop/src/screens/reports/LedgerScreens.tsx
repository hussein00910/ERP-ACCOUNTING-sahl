import { useEffect, useId, useState, type FormEvent, type ReactNode } from "react";
import { RefreshCw } from "lucide-react";
import type { AccountStatement, GeneralLedger } from "../../api/client";
import { useI18n } from "../../i18n/I18n";
import { formatMoney } from "../../lib/money";
import { useActiveSession } from "../../session/Session";
import { isValidDate, today } from "../journal/entry";
import { ExportButtons, NoReadAccess, ReportMessages, amount, show, signed, startOfYear, useAccounts, useNamer, useReport } from "./common";

type Body = Pick<AccountStatement, "opening_balance" | "rows" | "total_debit" | "total_credit" | "closing_balance">;

/** Opening balance, the lines with their running balance, totals and closing balance of one account. */
function StatementRows({ body, heading }: { body: Body; heading?: ReactNode }) {
  const { t } = useI18n();
  return (
    <>
      {heading}
      <tr className="opening">
        <td colSpan={5}>{t("ledger.opening")}</td>
        <td className="money">{signed(amount(body.opening_balance))}</td>
      </tr>
      {body.rows.map((r, i) => (
        <tr key={`${r.entry_id}-${i}`}>
          <td className="date">
            <bdi dir="ltr">{r.date}</bdi>
          </td>
          <td className="num">{r.entry_id}</td>
          <td>{r.memo}</td>
          <td className="money">{show(amount(r.debit))}</td>
          <td className="money">{show(amount(r.credit))}</td>
          <td className="money">{signed(amount(r.running_balance))}</td>
        </tr>
      ))}
      {body.rows.length === 0 && (
        <tr>
          <td colSpan={6} className="empty">
            {t("ledger.noLines")}
          </td>
        </tr>
      )}
      <tr className="subtotal">
        <td colSpan={3}>{t("ledger.totals")}</td>
        <td className="money">{formatMoney(amount(body.total_debit))}</td>
        <td className="money">{formatMoney(amount(body.total_credit))}</td>
        <td className="money" data-testid="closing">
          {signed(amount(body.closing_balance))}
        </td>
      </tr>
    </>
  );
}

function LedgerHead() {
  const { t } = useI18n();
  return (
    <thead>
      <tr>
        <th className="date">{t("journal.date")}</th>
        <th className="num">{t("ledger.entry")}</th>
        <th>{t("journal.memo")}</th>
        <th className="money">{t("journal.debit")}</th>
        <th className="money">{t("journal.credit")}</th>
        <th className="money">{t("ledger.balance")}</th>
      </tr>
    </thead>
  );
}

function Period({ from, to, setFrom, setTo }: { from: string; to: string; setFrom: (v: string) => void; setTo: (v: string) => void }) {
  const { t } = useI18n();
  return (
    <>
      <label className="inline">
        {t("ledger.from")}
        <input type="date" value={from} onChange={(e) => setFrom(e.target.value)} aria-label={t("ledger.from")} />
      </label>
      <label className="inline">
        {t("ledger.to")}
        <input type="date" value={to} onChange={(e) => setTo(e.target.value)} aria-label={t("ledger.to")} />
      </label>
    </>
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

export function AccountStatementScreen() {
  const { t, lang } = useI18n();
  const { can } = useActiveSession();
  const listId = useId();
  const accounts = useAccounts();
  const nameOf = useNamer(accounts);
  const report = useReport<AccountStatement>("account-statement");
  const [account, setAccount] = useState("");
  const [from, setFrom] = useState(startOfYear);
  const [to, setTo] = useState(today);
  const postable = accounts.filter((a) => a.postable);
  const picked = accounts.find((a) => a.code === account.trim());

  if (!can("reports.read")) return <NoReadAccess />;

  function submit(e: FormEvent) {
    e.preventDefault();
    if (!account.trim()) return report.setError(t("voucher.err.accountRequired"));
    if (!isValidDate(from) || !isValidDate(to)) return report.setError(t("journal.err.date"));
    void report.load({ account: account.trim(), from, to });
  }

  const d = report.data;
  return (
    <div className="report">
      <form className="chart-bar" onSubmit={submit} noValidate>
        <label className="inline">
          {t("journal.account")}
          <input dir="ltr" className="acct-code" list={listId} value={account} onChange={(e) => setAccount(e.target.value)} aria-label={t("journal.account")} />
          <span className="acct-name">{picked ? (lang === "en" && picked.name_en) || picked.name_ar : ""}</span>
        </label>
        <datalist id={listId}>
          {postable.map((a) => (
            <option key={a.code} value={a.code}>
              {(lang === "en" && a.name_en) || a.name_ar}
            </option>
          ))}
        </datalist>
        <Period from={from} to={to} setFrom={setFrom} setTo={setTo} />
        <ShowButton loading={report.loading} />
        <span className="sep" aria-hidden />
        <ExportButtons report={report} />
      </form>
      <ReportMessages report={report} />
      {d && (
        <div className="journal-grid-wrap">
          <h3 className="report-title">
            <bdi dir="ltr">{d.account.code}</bdi> — {nameOf(d.account.code, d.account.name_ar)}
            <span className="count">
              {" "}
              · {t(d.account.normal_side === "debit" ? "ledger.debitNature" : "ledger.creditNature")} · {t("ledger.from")} <bdi dir="ltr">{d.from}</bdi> {t("ledger.to")} <bdi dir="ltr">{d.to}</bdi>
            </span>
          </h3>
          <table className="grid report-table">
            <LedgerHead />
            <tbody>
              <StatementRows body={d} />
            </tbody>
          </table>
          <p className="hint pad">{t("ledger.signHint")}</p>
        </div>
      )}
    </div>
  );
}

export function GeneralLedgerScreen() {
  const { t } = useI18n();
  const { can } = useActiveSession();
  const accounts = useAccounts();
  const nameOf = useNamer(accounts);
  const report = useReport<GeneralLedger>("general-ledger");
  const [from, setFrom] = useState(startOfYear);
  const [to, setTo] = useState(today);
  const [accountFrom, setAccountFrom] = useState("");
  const [accountTo, setAccountTo] = useState("");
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
    void report.load({ from, to, account_from: accountFrom.trim() || undefined, account_to: accountTo.trim() || undefined });
  }

  const d = report.data;
  return (
    <div className="report">
      <form className="chart-bar" onSubmit={submit} noValidate>
        <Period from={from} to={to} setFrom={setFrom} setTo={setTo} />
        <label className="inline">
          {t("ledger.accountFrom")}
          <input dir="ltr" className="acct-code" value={accountFrom} onChange={(e) => setAccountFrom(e.target.value)} aria-label={t("ledger.accountFrom")} />
        </label>
        <label className="inline">
          {t("ledger.accountTo")}
          <input dir="ltr" className="acct-code" value={accountTo} onChange={(e) => setAccountTo(e.target.value)} aria-label={t("ledger.accountTo")} />
        </label>
        <ShowButton loading={report.loading} />
        <span className="sep" aria-hidden />
        <ExportButtons report={report} />
        {d && (
          <span className="count">
            {d.accounts.length} {t("trial.accounts")}
          </span>
        )}
      </form>
      <ReportMessages report={report} />
      {d && (
        <div className="journal-grid-wrap">
          <table className="grid report-table">
            <LedgerHead />
            <tbody>
              {d.accounts.length === 0 && (
                <tr>
                  <td colSpan={6} className="empty">
                    {t("ledger.empty")}
                  </td>
                </tr>
              )}
              {d.accounts.map((a) => (
                <StatementRows
                  key={a.account.code}
                  body={a}
                  heading={
                    <tr className="group-head">
                      <td colSpan={6}>
                        <bdi dir="ltr">{a.account.code}</bdi> — {nameOf(a.account.code, a.account.name_ar)}
                      </td>
                    </tr>
                  }
                />
              ))}
            </tbody>
          </table>
          <p className="hint pad">{t("ledger.signHint")}</p>
        </div>
      )}
    </div>
  );
}
