import { useState } from "react";
import { createPortal } from "react-dom";
import { errorText } from "../../api/errors";
import { useI18n } from "../../i18n/I18n";
import { useActiveSession } from "../../session/Session";
import { isValidDate } from "./entry";

export function ReverseDialog(props: { initialId: number | ""; initialDate: string; onCancel: () => void; onDone: (reversalId: number) => void }) {
  const { t, lang } = useI18n();
  const { client } = useActiveSession();
  const [entry, setEntry] = useState(String(props.initialId));
  const [date, setDate] = useState(props.initialDate);
  const [memo, setMemo] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [done, setDone] = useState<number | null>(null);

  async function submit() {
    // Once reversed, the entry cannot be reversed again; Enter must not resend it.
    if (busy || done !== null) return;
    if (!/^\d+$/.test(entry.trim()) || Number(entry) <= 0) return setError(t("journal.err.entryNo"));
    if (!isValidDate(date)) return setError(t("journal.err.date"));
    setBusy(true);
    setError(null);
    try {
      const { id } = await client.reverseJournal(Number(entry), date, memo.trim() || undefined);
      setDone(id);
      props.onDone(id);
    } catch (err) {
      setError(errorText(err, lang, t));
    } finally {
      setBusy(false);
    }
  }

  // Rendered outside the journal form so its fields do not submit that form.
  return createPortal(
    <div className="modal-backdrop" onMouseDown={props.onCancel}>
      <div
        className="modal"
        role="dialog"
        aria-modal="true"
        aria-label={t("journal.reverseTitle")}
        onMouseDown={(e) => e.stopPropagation()}
        onKeyDown={(e) => {
          if (e.key === "Escape") props.onCancel();
          // Enter on a focused button activates that button, not the reversal.
          if (e.key === "Enter" && !(e.target instanceof HTMLButtonElement)) {
            e.preventDefault();
            void submit();
          }
        }}
      >
        <h3>{t("journal.reverseTitle")}</h3>
        <label>
          {t("journal.entryNo")}
          <input dir="ltr" inputMode="numeric" value={entry} onChange={(e) => setEntry(e.target.value)} autoFocus={props.initialId === ""} />
        </label>
        <label>
          {t("journal.date")}
          <input type="date" value={date} onChange={(e) => setDate(e.target.value)} />
        </label>
        <label>
          {t("journal.memo")}
          <input value={memo} onChange={(e) => setMemo(e.target.value)} maxLength={500} />
        </label>
        {error && (
          <p className="error" role="alert">
            {error}
          </p>
        )}
        {done !== null && (
          <p className="success" role="status">
            {t("journal.reversed")} {done}
          </p>
        )}
        <div className="modal-actions">
          <button type="button" className="btn" onClick={props.onCancel}>
            {done !== null ? t("common.close") : t("common.cancel")}
          </button>
          <button type="button" className="btn primary" onClick={() => void submit()} disabled={busy || done !== null}>
            {t("journal.reverse")}
          </button>
        </div>
      </div>
    </div>,
    document.body,
  );
}
