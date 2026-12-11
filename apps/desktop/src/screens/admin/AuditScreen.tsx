import { useEffect, useRef, useState, type FormEvent } from "react";
import { ChevronDown, RefreshCw } from "lucide-react";
import type { AuditFilter, AuditRow, UserRow } from "../../api/client";
import { errorText } from "../../api/errors";
import { useI18n } from "../../i18n/I18n";
import { useActiveSession } from "../../session/Session";
import { today } from "../journal/entry";
import { KNOWN_ACTIONS, actionName } from "./roles";
import { localTime } from "./UsersScreen";

/** The first day of the current month, as YYYY-MM-DD. */
function monthStart(): string {
  return today().slice(0, 8) + "01";
}

/** Short readable text for an audit row's details. */
function detailsText(d: Record<string, unknown>): string {
  return Object.entries(d)
    .map(([k, v]) => `${k}: ${typeof v === "string" ? v : JSON.stringify(v)}`)
    .join(" · ");
}

/**
 * The append-only activity log: who did what and when, newest first, read a
 * page at a time. Times are shown in this computer's time zone, and the date
 * filter uses this computer's days.
 */
export function AuditScreen() {
  const { t, lang } = useI18n();
  const { client, can } = useActiveSession();
  const [from, setFrom] = useState(monthStart);
  const [to, setTo] = useState(today);
  const [userId, setUserId] = useState("");
  const [action, setAction] = useState("");
  const [users, setUsers] = useState<UserRow[]>([]);
  const [rows, setRows] = useState<AuditRow[]>([]);
  const [next, setNext] = useState<number | null>(null);
  const [loading, setLoading] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const shown = useRef<AuditFilter>({});
  const seq = useRef(0);
  const allowed = can("audit.read");

  async function fetchPage(filter: AuditFilter, append: boolean) {
    const mine = ++seq.current;
    setLoading(true);
    setError(null);
    try {
      const page = await client.auditLog(filter);
      if (mine !== seq.current) return;
      setRows((cur) => (append ? [...cur, ...page.rows] : page.rows));
      setNext(page.next_before_id);
    } catch (err) {
      if (mine === seq.current) setError(errorText(err, lang, t));
    } finally {
      if (mine === seq.current) setLoading(false);
    }
  }

  function show(e?: FormEvent) {
    e?.preventDefault();
    const filter: AuditFilter = { from: from || undefined, to: to || undefined, user_id: userId || undefined, action: action || undefined };
    shown.current = filter;
    void fetchPage(filter, false);
  }

  useEffect(() => {
    if (!allowed) return;
    show();
    if (can("users.manage")) client.listUsers().then(setUsers, () => undefined);
    // Load once on open; later loads come from the form.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [allowed]);

  if (!allowed) return <p className="placeholder">{t("audit.noAccess")}</p>;

  return (
    <div className="report">
      <form className="chart-bar" onSubmit={show} noValidate>
        <label className="inline">
          {t("audit.from")}
          <input type="date" value={from} onChange={(e) => setFrom(e.target.value)} aria-label={t("audit.from")} />
        </label>
        <label className="inline">
          {t("audit.to")}
          <input type="date" value={to} onChange={(e) => setTo(e.target.value)} aria-label={t("audit.to")} />
        </label>
        {users.length > 0 && (
          <label className="inline">
            {t("audit.user")}
            <select value={userId} onChange={(e) => setUserId(e.target.value)} aria-label={t("audit.user")}>
              <option value="">{t("audit.all")}</option>
              {users.map((u) => (
                <option key={u.id} value={String(u.id)}>
                  {u.username}
                </option>
              ))}
            </select>
          </label>
        )}
        <label className="inline">
          {t("audit.action")}
          <select value={action} onChange={(e) => setAction(e.target.value)} aria-label={t("audit.action")}>
            <option value="">{t("audit.all")}</option>
            {KNOWN_ACTIONS.map((a) => (
              <option key={a} value={a}>
                {actionName(a, t)}
              </option>
            ))}
          </select>
        </label>
        <button type="submit" className="btn primary" disabled={loading}>
          <RefreshCw size={16} className={loading ? "spin" : undefined} aria-hidden /> {t("audit.show")}
        </button>
      </form>

      {error && (
        <p className="error pad" role="alert">
          {error}
        </p>
      )}

      <div className="journal-grid-wrap">
        <table className="grid report-table">
          <thead>
            <tr>
              <th className="date">{t("audit.at")}</th>
              <th>{t("audit.user")}</th>
              <th>{t("audit.action")}</th>
              <th>{t("audit.target")}</th>
              <th>{t("audit.details")}</th>
            </tr>
          </thead>
          <tbody>
            {rows.map((r) => (
              <tr key={r.id}>
                <td className="date">
                  <bdi dir="ltr">{localTime(r.at)}</bdi>
                </td>
                <td>{r.username ?? t("audit.system")}</td>
                <td>{actionName(r.action, t)}</td>
                <td>
                  <bdi dir="ltr">
                    {r.target_type}
                    {r.target_id !== null ? ` #${r.target_id}` : ""}
                  </bdi>
                </td>
                <td className="details">
                  <bdi>{detailsText(r.details)}</bdi>
                </td>
              </tr>
            ))}
            {!loading && rows.length === 0 && !error && (
              <tr>
                <td colSpan={5} className="empty">
                  {t("audit.empty")}
                </td>
              </tr>
            )}
          </tbody>
        </table>
        {next !== null && (
          <p className="pad">
            <button className="btn" disabled={loading} onClick={() => void fetchPage({ ...shown.current, before_id: String(next) }, true)}>
              <ChevronDown size={16} aria-hidden /> {t("audit.more")}
            </button>
          </p>
        )}
      </div>
    </div>
  );
}
