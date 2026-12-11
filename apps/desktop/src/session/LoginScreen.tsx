import { useState, type FormEvent } from "react";
import { Languages, LogIn } from "lucide-react";
import { normalizeBaseUrl } from "../api/client";
import { errorText } from "../api/errors";
import { useI18n } from "../i18n/I18n";
import { savedServer, useSession } from "./Session";

export function LoginScreen() {
  const { t, lang, toggleLang } = useI18n();
  const { login, endedReason } = useSession();
  const [server, setServer] = useState(savedServer);
  const [username, setUsername] = useState("");
  const [password, setPassword] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);

  async function submit(e: FormEvent) {
    e.preventDefault();
    if (busy) return;
    const base = normalizeBaseUrl(server);
    if (!base) return setError(t("login.badServer"));
    if (!username.trim() || !password) return setError(t("login.required"));
    setBusy(true);
    setError(null);
    try {
      await login(base, username.trim(), password);
    } catch (err) {
      setError(errorText(err, lang, t));
      setPassword("");
      setBusy(false);
    }
  }

  return (
    <div className="login-page">
      <form className="login-card" onSubmit={submit} noValidate>
        <div className="login-head">
          <h1>{t("app.name")}</h1>
          <button type="button" className="btn ghost" onClick={toggleLang}>
            <Languages size={16} aria-hidden /> {t("lang.toggle")}
          </button>
        </div>
        <h2>{t("login.title")}</h2>
        {endedReason === "expired" && !error && (
          <p className="notice" role="status">
            {t("session.expired")}
          </p>
        )}
        <label>
          {t("login.server")}
          <input dir="ltr" value={server} onChange={(e) => setServer(e.target.value)} autoComplete="url" />
        </label>
        <label>
          {t("login.username")}
          <input value={username} onChange={(e) => setUsername(e.target.value)} autoComplete="username" autoFocus />
        </label>
        <label>
          {t("login.password")}
          <input type="password" value={password} onChange={(e) => setPassword(e.target.value)} autoComplete="current-password" />
        </label>
        {error && (
          <p className="error" role="alert">
            {error}
          </p>
        )}
        <button type="submit" className="btn primary" disabled={busy}>
          <LogIn size={16} aria-hidden /> {busy ? t("login.submitting") : t("login.submit")}
        </button>
      </form>
    </div>
  );
}
