import { useCallback, useEffect, useState, type FormEvent } from "react";
import { CheckCircle2, KeyRound, RefreshCw, UserCheck, UserPlus, UserX } from "lucide-react";
import type { Role, UserRow } from "../../api/client";
import { errorText } from "../../api/errors";
import { useI18n } from "../../i18n/I18n";
import type { MessageKey } from "../../i18n/ar";
import { useActiveSession } from "../../session/Session";
import { permissionName, roleName } from "./roles";

/** Same rules as the server, so most mistakes show before sending. */
export function usernameOk(s: string): boolean {
  const name = s.trim();
  const n = [...name].length;
  // eslint-disable-next-line no-control-regex
  return n >= 3 && n <= 64 && !/[\s\u0000-\u001f\u007f-\u009f]/.test(name);
}

export const passwordOk = (s: string) => [...s.trim()].length >= 12;

/** Local date and time of a UTC timestamp from the server. */
export function localTime(utc: string): string {
  const d = new Date(utc);
  if (Number.isNaN(d.getTime())) return utc;
  const p = (n: number) => String(n).padStart(2, "0");
  return `${d.getFullYear()}-${p(d.getMonth() + 1)}-${p(d.getDate())} ${p(d.getHours())}:${p(d.getMinutes())}`;
}

/**
 * Users and permissions: add a user, change a role, suspend or reactivate a
 * user and set a new password. The server refuses any change that would
 * leave nobody able to manage users, and says why.
 */
export function UsersScreen() {
  const { t, lang } = useI18n();
  const { client, can, me } = useActiveSession();
  const [users, setUsers] = useState<UserRow[]>([]);
  const [roles, setRoles] = useState<Role[]>([]);
  const [loading, setLoading] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [done, setDone] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  // New user form.
  const [username, setUsername] = useState("");
  const [password, setPassword] = useState("");
  const [role, setRole] = useState("accountant");
  const [tried, setTried] = useState(false);
  // Password dialog and confirmation.
  const [pwFor, setPwFor] = useState<UserRow | null>(null);
  const [newPw, setNewPw] = useState("");
  const [pwTried, setPwTried] = useState(false);
  /** Opens (or closes, with null) the password dialog with an empty field, so a password typed for one user never carries over to another. */
  const openPw = (u: UserRow | null) => {
    setPwFor(u);
    setNewPw("");
    setPwTried(false);
  };
  const [confirmOff, setConfirmOff] = useState<UserRow | null>(null);
  const allowed = can("users.manage");

  const load = useCallback(async () => {
    setLoading(true);
    try {
      const [u, r] = await Promise.all([client.listUsers(), client.listRoles()]);
      setUsers(u);
      setRoles(r);
    } catch (err) {
      setError(errorText(err, lang, t));
    } finally {
      setLoading(false);
    }
  }, [client, lang, t]);

  useEffect(() => {
    if (allowed) void load();
  }, [allowed, load]);

  if (!allowed) return <p className="placeholder">{t("users.noAccess")}</p>;

  async function run(work: () => Promise<unknown>, message: string) {
    setBusy(true);
    setError(null);
    setDone(null);
    try {
      await work();
      setDone(message);
      await load();
      return true;
    } catch (err) {
      setError(errorText(err, lang, t));
      return false;
    } finally {
      setBusy(false);
    }
  }

  async function add(e: FormEvent) {
    e.preventDefault();
    setTried(true);
    if (!usernameOk(username) || !passwordOk(password)) return;
    const name = username.trim();
    const ok = await run(() => client.createUser({ username: name, password, role }), `${t("users.created.ok")}: ${name}`);
    if (ok) {
      setUsername("");
      setPassword("");
      setTried(false);
    }
  }

  const change = (u: UserRow, body: Parameters<typeof client.updateUser>[1]) =>
    run(() => client.updateUser(u.id, body), `${t("users.updated.ok")}: ${u.username}`);

  async function savePassword(e: FormEvent) {
    e.preventDefault();
    setPwTried(true);
    if (!pwFor || !passwordOk(newPw)) return;
    if (await change(pwFor, { password: newPw })) {
      setPwFor(null);
      setNewPw("");
      setPwTried(false);
    }
  }

  const err = (show: boolean, key: MessageKey) => show && <span className="error small">{t(key)}</span>;

  return (
    <div className="report">
      <form className="chart-bar" onSubmit={add} noValidate>
        <label className="inline">
          {t("users.username")}
          <input value={username} onChange={(e) => setUsername(e.target.value)} aria-label={t("users.username")} aria-invalid={tried && !usernameOk(username)} autoComplete="off" />
        </label>
        <label className="inline">
          {t("users.password")}
          <input type="password" value={password} onChange={(e) => setPassword(e.target.value)} aria-label={t("users.password")} aria-invalid={tried && !passwordOk(password)} autoComplete="new-password" placeholder={t("users.passwordHint")} />
        </label>
        <label className="inline">
          {t("users.role")}
          <select value={role} onChange={(e) => setRole(e.target.value)} aria-label={t("users.role")}>
            {(roles.length ? roles.map((r) => r.name) : ["accountant", "admin"]).map((r) => (
              <option key={r} value={r}>
                {roleName(r, t)}
              </option>
            ))}
          </select>
        </label>
        <button type="submit" className="btn primary" disabled={busy}>
          <UserPlus size={16} aria-hidden /> {t("users.add")}
        </button>
        <button type="button" className="btn" onClick={() => void load()} disabled={loading}>
          <RefreshCw size={16} className={loading ? "spin" : undefined} aria-hidden /> {t("common.refresh")}
        </button>
        {err(tried && !usernameOk(username), "users.err.username")}
        {err(tried && !passwordOk(password), "users.err.password")}
      </form>

      {error && (
        <p className="error pad" role="alert">
          {error}
        </p>
      )}
      {done && (
        <div className="posted" role="status">
          <CheckCircle2 size={18} aria-hidden /> {done}
        </div>
      )}

      <div className="journal-grid-wrap">
        <table className="grid report-table">
          <thead>
            <tr>
              <th>{t("users.username")}</th>
              <th>{t("users.role")}</th>
              <th>{t("users.status")}</th>
              <th className="date">{t("users.created")}</th>
              <th />
            </tr>
          </thead>
          <tbody>
            {users.map((u) => (
              <tr key={u.id} className={u.active ? undefined : "zero"}>
                <td>
                  {u.username} {u.id === me.id && <span className="hint">{t("users.you")}</span>}
                </td>
                <td>
                  <select value={u.role} disabled={busy} onChange={(e) => void change(u, { role: e.target.value })} aria-label={`${t("users.role")}: ${u.username}`}>
                    {roles.map((r) => (
                      <option key={r.name} value={r.name}>
                        {roleName(r.name, t)}
                      </option>
                    ))}
                  </select>
                </td>
                <td>{t(u.active ? "users.active" : "users.inactive")}</td>
                <td className="date">
                  <bdi dir="ltr">{localTime(u.created_at)}</bdi>
                </td>
                <td>
                  {u.active ? (
                    <button className="btn" disabled={busy} onClick={() => setConfirmOff(u)} aria-label={`${t("users.deactivate")}: ${u.username}`}>
                      <UserX size={15} aria-hidden /> {t("users.deactivate")}
                    </button>
                  ) : (
                    <button className="btn" disabled={busy} onClick={() => void change(u, { active: true })} aria-label={`${t("users.activate")}: ${u.username}`}>
                      <UserCheck size={15} aria-hidden /> {t("users.activate")}
                    </button>
                  )}{" "}
                  <button className="btn" disabled={busy} onClick={() => openPw(u)} aria-label={`${t("users.setPassword")}: ${u.username}`}>
                    <KeyRound size={15} aria-hidden /> {t("users.setPassword")}
                  </button>
                </td>
              </tr>
            ))}
          </tbody>
        </table>

        {roles.length > 0 && (
          <>
            <h3 className="report-title">{t("users.permissions")}</h3>
            <table className="grid report-table fin-table">
              <tbody>
                {roles.map((r) => (
                  <tr key={r.name}>
                    <td className="code">{roleName(r.name, t)}</td>
                    <td>{r.permissions.map((p) => permissionName(p, t)).join(" · ")}</td>
                  </tr>
                ))}
              </tbody>
            </table>
          </>
        )}
      </div>

      {confirmOff && (
        <div className="modal-backdrop" onClick={() => setConfirmOff(null)}>
          <div className="modal" role="dialog" aria-label={t("users.deactivate")} onClick={(e) => e.stopPropagation()}>
            <h3>
              {t("users.deactivate")}: {confirmOff.username}
            </h3>
            <p>{t("users.confirmDeactivate")}</p>
            <div className="modal-actions">
              <button
                className="btn primary"
                onClick={() => {
                  const u = confirmOff;
                  setConfirmOff(null);
                  void change(u, { active: false });
                }}
              >
                {t("common.yes")}
              </button>
              <button className="btn" onClick={() => setConfirmOff(null)}>
                {t("common.cancel")}
              </button>
            </div>
          </div>
        </div>
      )}

      {pwFor && (
        <div className="modal-backdrop" onClick={() => openPw(null)}>
          <form className="modal" role="dialog" aria-label={t("users.setPassword")} onClick={(e) => e.stopPropagation()} onSubmit={savePassword} noValidate>
            <h3>
              {t("users.setPassword")}: {pwFor.username}
            </h3>
            <label className="inline">
              {t("users.newPassword")}
              <input type="password" value={newPw} onChange={(e) => setNewPw(e.target.value)} aria-label={t("users.newPassword")} autoComplete="new-password" placeholder={t("users.passwordHint")} autoFocus />
            </label>
            {err(pwTried && !passwordOk(newPw), "users.err.password")}
            <div className="modal-actions">
              <button type="submit" className="btn primary" disabled={busy}>
                {t("common.save")}
              </button>
              <button type="button" className="btn" onClick={() => openPw(null)}>
                {t("common.cancel")}
              </button>
            </div>
          </form>
        </div>
      )}
    </div>
  );
}
