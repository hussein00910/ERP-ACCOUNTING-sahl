import { useCallback, useEffect, useState, type FormEvent } from "react";
import { CircleCheck, CircleX, RefreshCw, Send, ShieldCheck, TriangleAlert } from "lucide-react";
import type { ZatcaEnvironment, ZatcaOnboardResult, ZatcaStatus } from "../../api/client";
import { errorText } from "../../api/errors";
import { useI18n } from "../../i18n/I18n";
import type { MessageKey } from "../../i18n/ar";
import { useActiveSession } from "../../session/Session";
import { Feedback, Field } from "../masters/common";
import { clean } from "../masters/validate";

const ENVIRONMENTS: ZatcaEnvironment[] = ["developer-portal", "simulation", "core"];

/**
 * ZATCA phase 2: registers this server's e-invoicing device (EGS) with the
 * Fatoora platform and shows how many invoices were cleared or reported.
 * The private key and certificates stay on the server.
 */
export function ZatcaScreen() {
  const { t, lang } = useI18n();
  const { client, can } = useActiveSession();
  const allowed = can("settings.manage");
  const [state, setState] = useState<ZatcaStatus | null>(null);
  const [environment, setEnvironment] = useState<ZatcaEnvironment>("developer-portal");
  const [otp, setOtp] = useState("");
  const [branch, setBranch] = useState("");
  const [industry, setIndustry] = useState("");
  const [result, setResult] = useState<ZatcaOnboardResult | null>(null);
  const [showForm, setShowForm] = useState(false);
  const [loading, setLoading] = useState(false);
  const [busy, setBusy] = useState(false);
  const [tried, setTried] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [done, setDone] = useState<string | null>(null);

  const load = useCallback(async () => {
    setLoading(true);
    try {
      setState(await client.zatcaStatus());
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

  const otpOk = /^\d{6}$/.test(clean(otp));

  async function onboard(e: FormEvent) {
    e.preventDefault();
    setTried(true);
    setError(null);
    setDone(null);
    if (!otpOk) return;
    setBusy(true);
    setResult(null);
    try {
      const out = await client.zatcaOnboard({
        environment,
        otp: clean(otp),
        branch_name: branch.trim() || undefined,
        industry: industry.trim() || undefined,
      });
      setResult(out);
      setOtp("");
      setTried(false);
      if (out.status === "ready") setShowForm(false);
      await load();
    } catch (err) {
      setError(errorText(err, lang, t));
    } finally {
      setBusy(false);
    }
  }

  async function retry() {
    setBusy(true);
    setError(null);
    setDone(null);
    try {
      const r = await client.zatcaRetry();
      setDone(t("zatca.retried").replace("{sent}", String(r.sent)).replace("{pending}", String(r.still_pending)));
      await load();
    } catch (err) {
      setError(errorText(err, lang, t));
    } finally {
      setBusy(false);
    }
  }

  const ready = state?.status === "ready";
  const formShown = showForm || !state?.onboarded || state.status !== "ready";

  return (
    <div className="report zatca">
      <div className="chart-bar">
        <button className="btn" onClick={() => void load()} disabled={loading}>
          <RefreshCw size={16} className={loading ? "spin" : undefined} aria-hidden /> {t("common.refresh")}
        </button>
        {ready && !showForm && (
          <button className="btn" onClick={() => setShowForm(true)}>
            <ShieldCheck size={16} aria-hidden /> {t("zatca.reonboard")}
          </button>
        )}
        {ready && (
          <button className="btn" onClick={() => void retry()} disabled={busy || state.pending === 0}>
            <Send size={16} aria-hidden /> {t("zatca.retry")}
          </button>
        )}
        <span className="hint">{t("zatca.hint")}</span>
      </div>
      <Feedback error={error} done={done} />

      {state && (
        <section className="zatca-status" aria-label={t("screen.zatca")}>
          {!state.onboarded ? (
            <p className="warn pad" role="note">
              <TriangleAlert size={16} aria-hidden /> {t("zatca.notOnboarded")}
            </p>
          ) : (
            <>
              <p className={ready ? "ok pad" : "warn pad"} role="status">
                {ready ? <CircleCheck size={16} aria-hidden /> : <TriangleAlert size={16} aria-hidden />}{" "}
                {t(ready ? "zatca.state.ready" : "zatca.state.compliance")}
              </p>
              <dl className="zatca-facts">
                <dt>{t("zatca.environment")}</dt>
                <dd>{state.environment && t(`zatca.env.${state.environment}` as MessageKey)}</dd>
                <dt>{t("zatca.commonName")}</dt>
                <dd>
                  <bdi dir="ltr">{state.common_name}</bdi>
                </dd>
                <dt>{t("zatca.onboardedAt")}</dt>
                <dd>
                  <bdi dir="ltr">{state.onboarded_at}</bdi>
                </dd>
                <dt>{t("zatca.counter")}</dt>
                <dd>{state.counter}</dd>
                <dt>{t("zatca.cleared")}</dt>
                <dd>{state.cleared}</dd>
                <dt>{t("zatca.reported")}</dt>
                <dd>{state.reported}</dd>
                <dt>{t("zatca.pending")}</dt>
                <dd>{state.pending}</dd>
                <dt>{t("zatca.rejected")}</dt>
                <dd className={state.rejected > 0 ? "error" : undefined}>{state.rejected}</dd>
              </dl>
            </>
          )}
        </section>
      )}

      {state && formShown && (
        <form className="company-form" onSubmit={(e) => void onboard(e)} noValidate aria-label={t("zatca.onboard")}>
          <Field label={t("zatca.environment")}>
            <select value={environment} onChange={(e) => setEnvironment(e.target.value as ZatcaEnvironment)} aria-label={t("zatca.environment")}>
              {ENVIRONMENTS.map((env) => (
                <option key={env} value={env}>
                  {t(`zatca.env.${env}` as MessageKey)}
                </option>
              ))}
            </select>
          </Field>
          <Field label={t("zatca.otp")} error={tried && !otpOk && t("zatca.otpHint")}>
            <input value={otp} onChange={(e) => setOtp(e.target.value)} aria-label={t("zatca.otp")} dir="ltr" inputMode="numeric" maxLength={6} aria-invalid={tried && !otpOk} placeholder="123345" />
          </Field>
          <Field label={t("zatca.branch")}>
            <input value={branch} onChange={(e) => setBranch(e.target.value)} aria-label={t("zatca.branch")} />
          </Field>
          <Field label={t("zatca.industry")}>
            <input value={industry} onChange={(e) => setIndustry(e.target.value)} aria-label={t("zatca.industry")} placeholder="Trading" />
          </Field>
          <p className="hint">{t("zatca.otpHint")}</p>
          {environment === "core" && (
            <p className="warn" role="note">
              <TriangleAlert size={16} aria-hidden /> {t("zatca.coreWarn")}
            </p>
          )}
          <div>
            <button type="submit" className="btn primary" disabled={busy}>
              <ShieldCheck size={16} aria-hidden /> {t("zatca.onboard")}
            </button>
            {busy && (
              <span className="hint" role="status">
                {" "}
                {t("zatca.onboarding")}
              </span>
            )}
          </div>
        </form>
      )}

      {result && (
        <section aria-label={t("zatca.steps")}>
          <h3>{t("zatca.steps")}</h3>
          <ol className="zatca-steps">
            {result.steps.map((s) => (
              <li key={s.step} className={s.ok ? "ok" : "error"}>
                {s.ok ? <CircleCheck size={16} aria-label="✓" /> : <CircleX size={16} aria-label="✗" />}{" "}
                {t(`zatca.step.${s.step}` as MessageKey)}
                {(s.outcome || s.validation_status) && (
                  <bdi dir="ltr" className="hint">
                    {" "}
                    {[s.validation_status, s.outcome].filter(Boolean).join(" · ")}
                  </bdi>
                )}
                {s.error && <div className="error">{s.error}</div>}
                {s.messages.length > 0 && (
                  <ul dir="ltr">
                    {s.messages.map((m) => (
                      <li key={m}>{m}</li>
                    ))}
                  </ul>
                )}
              </li>
            ))}
          </ol>
        </section>
      )}
    </div>
  );
}
