import { useEffect, useId, useMemo, useState, type FormEvent } from "react";
import { CheckCircle2, FilePlus2, Plus, Send, Trash2, Undo2 } from "lucide-react";
import type { Account } from "../../api/client";
import { errorText } from "../../api/errors";
import { useI18n } from "../../i18n/I18n";
import { formatMoney } from "../../lib/money";
import { useActiveSession } from "../../session/Session";
import { checkEntry, emptyLine, isValidDate, today, type LineDraft } from "./entry";
import { ReverseDialog } from "./ReverseDialog";

const START_LINES = 4;

export function JournalScreen() {
  const { t, lang } = useI18n();
  const { client, can } = useActiveSession();
  const listId = useId();
  const [accounts, setAccounts] = useState<Account[]>([]);
  const [loadError, setLoadError] = useState<string | null>(null);
  const [date, setDate] = useState(today);
  const [memo, setMemo] = useState("");
  const [lines, setLines] = useState<LineDraft[]>(() => Array.from({ length: START_LINES }, emptyLine));
  const [tried, setTried] = useState(false);
  const [busy, setBusy] = useState(false);
  const [serverError, setServerError] = useState<string | null>(null);
  const [posted, setPosted] = useState<number | null>(null);
  const [reversing, setReversing] = useState<number | "" | null>(null);
  const [reversed, setReversed] = useState<number | null>(null);
  const canPost = can("journal.post");
  const canReverse = can("journal.reverse");

  useEffect(() => {
    let alive = true;
    client.listAccounts().then(
      (a) => alive && setAccounts(a),
      (err) => alive && setLoadError(errorText(err, lang, t)),
    );
    return () => {
      alive = false;
    };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [client]);

  const byCode = useMemo(() => new Map(accounts.map((a) => [a.code, a])), [accounts]);
  const postable = useMemo(() => accounts.filter((a) => a.postable && a.active), [accounts]);
  const check = useMemo(() => checkEntry(lines, byCode), [lines, byCode]);
  const dateOk = isValidDate(date);
  const diff = check.totalDebit - check.totalCredit;
  const locked = posted !== null;

  function update(key: number, patch: Partial<LineDraft>) {
    setServerError(null);
    setLines((cur) => {
      const next = cur.map((l) => (l.key === key ? { ...l, ...patch } : l));
      // Typing in the last line opens a new empty one, as in a paper journal.
      const last = next[next.length - 1]!;
      if (last.key === key && (last.account || last.debit || last.credit)) next.push(emptyLine());
      return next;
    });
  }

  function remove(key: number) {
    setLines((cur) => (cur.length <= 2 ? cur.map((l) => (l.key === key ? { ...emptyLine(), key } : l)) : cur.filter((l) => l.key !== key)));
  }

  function reset() {
    setDate(today());
    setMemo("");
    setLines(Array.from({ length: START_LINES }, emptyLine));
    setTried(false);
    setServerError(null);
    setPosted(null);
    setReversed(null);
  }

  async function submit(e: FormEvent) {
    e.preventDefault();
    if (busy || locked) return;
    setTried(true);
    if (!dateOk || !check.payload) return;
    setBusy(true);
    setServerError(null);
    try {
      const { id } = await client.postJournal({ date, memo: memo.trim() || undefined, lines: check.payload });
      setPosted(id);
    } catch (err) {
      setServerError(errorText(err, lang, t));
    } finally {
      setBusy(false);
    }
  }

  const name = (a: Account) => (lang === "en" && a.name_en ? a.name_en : a.name_ar);

  return (
    <form className="journal" onSubmit={submit} noValidate>
      <div className="chart-bar">
        <button type="submit" className="btn primary" disabled={!canPost || busy || locked} title={canPost ? undefined : t("journal.noPost")}>
          <Send size={16} aria-hidden /> {busy ? t("journal.posting") : t("journal.post")}
        </button>
        <button type="button" className="btn" onClick={reset}>
          <FilePlus2 size={16} aria-hidden /> {t("journal.new")}
        </button>
        <button type="button" className="btn" onClick={() => setReversing("")} disabled={!canReverse} title={canReverse ? undefined : t("journal.noReverse")}>
          <Undo2 size={16} aria-hidden /> {t("journal.reverse")}
        </button>
        {!canPost && <span className="hint">{t("journal.noPost")}</span>}
      </div>

      {loadError && (
        <p className="error pad" role="alert">
          {loadError}
        </p>
      )}

      {posted !== null && (
        <div className="posted" role="status">
          <CheckCircle2 size={18} aria-hidden />
          <span>
            {t("journal.posted")} <b>{posted}</b>
          </span>
          {reversed !== null && (
            <span>
              — {t("journal.reversed")} <b>{reversed}</b>
            </span>
          )}
          {canReverse && reversed === null && (
            <button type="button" className="btn" onClick={() => setReversing(posted)}>
              <Undo2 size={15} aria-hidden /> {t("journal.reverseThis")}
            </button>
          )}
        </div>
      )}

      <fieldset className="journal-head" disabled={locked}>
        <label>
          {t("journal.date")}
          <input type="date" value={date} onChange={(e) => setDate(e.target.value)} aria-invalid={tried && !dateOk} />
          {tried && !dateOk && <span className="error small">{t("journal.err.date")}</span>}
        </label>
        <label className="grow">
          {t("journal.memo")}
          <input value={memo} onChange={(e) => setMemo(e.target.value)} maxLength={500} />
        </label>
      </fieldset>

      <datalist id={listId}>
        {postable.map((a) => (
          <option key={a.code} value={a.code}>
            {name(a)}
          </option>
        ))}
      </datalist>

      <fieldset className="journal-grid-wrap" disabled={locked}>
        <table className="grid">
          <thead>
            <tr>
              <th className="num">#</th>
              <th>{t("journal.account")}</th>
              <th className="money">{t("journal.debit")}</th>
              <th className="money">{t("journal.credit")}</th>
              <th>{t("journal.lineMemo")}</th>
              <th aria-label={t("journal.removeLine")} />
            </tr>
          </thead>
          <tbody>
            {lines.map((l, i) => {
              const c = check.lines[i]!;
              const acc = byCode.get(l.account.trim());
              const showErr = tried && c.error;
              return (
                <tr key={l.key} className={showErr ? "bad" : undefined}>
                  <td className="num">{i + 1}</td>
                  <td>
                    <div className="acct-cell">
                      <input
                        dir="ltr"
                        className="acct-code"
                        list={listId}
                        value={l.account}
                        onChange={(e) => update(l.key, { account: e.target.value })}
                        aria-label={`${t("journal.account")} ${i + 1}`}
                      />
                      <span className="acct-name">{acc ? name(acc) : ""}</span>
                    </div>
                    {showErr && <span className="error small">{t(c.error!)}</span>}
                  </td>
                  <td>
                    <input dir="ltr" className="money" inputMode="decimal" value={l.debit} onChange={(e) => update(l.key, { debit: e.target.value })} aria-label={`${t("journal.debit")} ${i + 1}`} />
                  </td>
                  <td>
                    <input dir="ltr" className="money" inputMode="decimal" value={l.credit} onChange={(e) => update(l.key, { credit: e.target.value })} aria-label={`${t("journal.credit")} ${i + 1}`} />
                  </td>
                  <td>
                    <input value={l.memo} onChange={(e) => update(l.key, { memo: e.target.value })} maxLength={500} aria-label={`${t("journal.lineMemo")} ${i + 1}`} />
                  </td>
                  <td>
                    <button type="button" className="icon-btn" onClick={() => remove(l.key)} aria-label={`${t("journal.removeLine")} ${i + 1}`}>
                      <Trash2 size={15} aria-hidden />
                    </button>
                  </td>
                </tr>
              );
            })}
          </tbody>
          <tfoot>
            <tr>
              <td />
              <td>
                <button type="button" className="btn ghost" onClick={() => setLines((cur) => [...cur, emptyLine()])}>
                  <Plus size={15} aria-hidden /> {t("journal.addLine")}
                </button>
                <b className="total-label">{t("journal.total")}</b>
              </td>
              <td className="money" data-testid="total-debit">
                {formatMoney(check.totalDebit)}
              </td>
              <td className="money" data-testid="total-credit">
                {formatMoney(check.totalCredit)}
              </td>
              <td colSpan={2}>
                {diff === 0n && check.totalDebit > 0n ? (
                  <span className="success">{t("journal.balanced")}</span>
                ) : (
                  <span className="warn">
                    {t("journal.difference")}: <bdi dir="ltr">{formatMoney(diff < 0n ? -diff : diff)}</bdi>
                  </span>
                )}
              </td>
            </tr>
          </tfoot>
        </table>
      </fieldset>

      <p className="hint pad">{t("journal.hint")}</p>
      {tried && check.error && (
        <p className="error pad" role="alert">
          {t(check.error)}
        </p>
      )}
      {serverError && (
        <p className="error pad" role="alert">
          {serverError}
        </p>
      )}

      {reversing !== null && (
        <ReverseDialog
          initialId={reversing}
          initialDate={date}
          onCancel={() => setReversing(null)}
          onDone={(id) => {
            // The dialog stays open to show the new entry's number; the user closes it.
            if (reversing === posted) setReversed(id);
          }}
        />
      )}
    </form>
  );
}
