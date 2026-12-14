import { useCallback, useEffect, useState } from "react";
import { RefreshCw, Save } from "lucide-react";
import { POSTING_KEYS, type Account, type AccountKind, type PostingKey } from "../../api/client";
import { errorText } from "../../api/errors";
import { useI18n } from "../../i18n/I18n";
import type { MessageKey } from "../../i18n/ar";
import { useActiveSession } from "../../session/Session";
import { Feedback } from "./common";

/** The account kind each setting needs, and whether it is a group (customers and suppliers get sub-accounts under it). Mirrors the server. */
export const POSTING_RULES: Record<PostingKey, { kind: AccountKind; group: boolean }> = {
  customers_group: { kind: "asset", group: true },
  suppliers_group: { kind: "liability", group: true },
  cash: { kind: "asset", group: false },
  sales: { kind: "revenue", group: false },
  sales_returns: { kind: "revenue", group: false },
  vat_output: { kind: "liability", group: false },
  vat_input: { kind: "asset", group: false },
  inventory: { kind: "asset", group: false },
  cogs: { kind: "expense", group: false },
  purchases: { kind: "expense", group: false },
  stock_adjustment: { kind: "expense", group: false },
};

/** The accounts a setting may point to. */
export const candidates = (key: PostingKey, accounts: Account[]) =>
  accounts.filter((a) => a.active && a.kind === POSTING_RULES[key].kind && a.postable !== POSTING_RULES[key].group);

/**
 * Which accounts sales, purchases and stock documents post to. Customers and
 * suppliers cannot be added until their group accounts are chosen here.
 */
export function PostingSettingsScreen() {
  const { t, lang } = useI18n();
  const { client, can } = useActiveSession();
  const [accounts, setAccounts] = useState<Account[]>([]);
  const [saved, setSaved] = useState<Partial<Record<PostingKey, string>>>({});
  const [draft, setDraft] = useState<Partial<Record<PostingKey, string>>>({});
  const [loading, setLoading] = useState(false);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [done, setDone] = useState<string | null>(null);
  const allowed = can("settings.manage");

  const load = useCallback(async () => {
    setLoading(true);
    try {
      const [a, s] = await Promise.all([client.listAccounts(), client.postingSettings()]);
      const current = Object.fromEntries(s.filter((x) => x.account_code).map((x) => [x.key, x.account_code!]));
      setAccounts(a);
      setSaved(current);
      setDraft(current);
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

  const changed = Object.fromEntries(POSTING_KEYS.filter((k) => draft[k] && draft[k] !== saved[k]).map((k) => [k, draft[k]!]));
  const dirty = Object.keys(changed).length > 0;

  async function save() {
    setBusy(true);
    setError(null);
    setDone(null);
    try {
      await client.savePostingSettings(changed);
      setDone(t("posting.saved"));
      await load();
    } catch (err) {
      setError(errorText(err, lang, t));
    } finally {
      setBusy(false);
    }
  }

  return (
    <div className="report">
      <div className="chart-bar">
        <button className="btn primary" onClick={() => void save()} disabled={busy || !dirty}>
          <Save size={16} aria-hidden /> {t("common.save")}
        </button>
        <button className="btn" onClick={() => void load()} disabled={loading}>
          <RefreshCw size={16} className={loading ? "spin" : undefined} aria-hidden /> {t("common.refresh")}
        </button>
        <span className="hint">{t("posting.hint")}</span>
      </div>

      <Feedback error={error} done={done} />

      <div className="journal-grid-wrap">
        <table className="grid report-table fin-table">
          <tbody>
            {POSTING_KEYS.map((k) => {
              const options = candidates(k, accounts);
              // Keep a saved account selectable even if it no longer fits (e.g. it was deactivated).
              const current = accounts.find((a) => a.code === saved[k]);
              if (current && !options.includes(current)) options.unshift(current);
              const label = t(`posting.${k}` as MessageKey);
              return (
                <tr key={k}>
                  <td>
                    {label}
                    <div className="hint">{t(POSTING_RULES[k].group ? "posting.needsGroup" : "posting.needsPostable")}</div>
                  </td>
                  <td>
                    <select value={draft[k] ?? ""} onChange={(e) => setDraft({ ...draft, [k]: e.target.value })} aria-label={label}>
                      <option value="">{t("posting.notSet")}</option>
                      {options.map((a) => (
                        <option key={a.code} value={a.code}>
                          {a.code} — {lang === "en" && a.name_en ? a.name_en : a.name_ar}
                        </option>
                      ))}
                    </select>
                  </td>
                </tr>
              );
            })}
          </tbody>
        </table>
      </div>
    </div>
  );
}
