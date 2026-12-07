import { useState, type FormEvent } from "react";
import { ACCOUNT_KINDS, type Account, type AccountKind } from "../../api/client";
import { errorText } from "../../api/errors";
import { useI18n } from "../../i18n/I18n";
import { useActiveSession } from "../../session/Session";
import { suggestCode } from "./tree";

export function CreateAccountDialog(props: {
  accounts: readonly Account[];
  parent: Account | null;
  onCancel: () => void;
  onCreated: (a: Account) => void;
}) {
  const { t, lang } = useI18n();
  const { client } = useActiveSession();
  const { parent } = props;
  const [code, setCode] = useState(() => suggestCode(props.accounts, parent?.code ?? null));
  const [nameAr, setNameAr] = useState("");
  const [nameEn, setNameEn] = useState("");
  const [kind, setKind] = useState<AccountKind>(parent?.kind ?? "asset");
  const [group, setGroup] = useState(parent === null);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);

  async function submit(e: FormEvent) {
    e.preventDefault();
    if (busy) return;
    if (!code.trim()) return setError(t("chart.codeRequired"));
    if (!nameAr.trim()) return setError(t("chart.nameRequired"));
    setBusy(true);
    setError(null);
    try {
      const created = await client.createAccount({
        code: code.trim(),
        name_ar: nameAr.trim(),
        name_en: nameEn.trim() || null,
        kind,
        parent_code: parent?.code ?? null,
        postable: !group,
      });
      props.onCreated(created);
    } catch (err) {
      setError(errorText(err, lang, t));
      setBusy(false);
    }
  }

  return (
    <div className="modal-backdrop" onMouseDown={props.onCancel}>
      <form
        className="modal"
        role="dialog"
        aria-modal="true"
        aria-label={t("chart.createTitle")}
        onMouseDown={(e) => e.stopPropagation()}
        onKeyDown={(e) => e.key === "Escape" && props.onCancel()}
        onSubmit={submit}
        noValidate
      >
        <h3>{t("chart.createTitle")}</h3>
        <label>
          {t("chart.parent")}
          <input value={parent ? `${parent.code} — ${parent.name_ar}` : t("chart.noParent")} readOnly disabled />
        </label>
        <label>
          {t("chart.code")}
          <input dir="ltr" value={code} onChange={(e) => setCode(e.target.value)} maxLength={32} autoFocus />
        </label>
        {parent && <p className="hint">{t("chart.childHint")}</p>}
        <label>
          {t("chart.nameAr")}
          <input dir="rtl" value={nameAr} onChange={(e) => setNameAr(e.target.value)} maxLength={200} />
        </label>
        <label>
          {t("chart.nameEn")}
          <input dir="ltr" value={nameEn} onChange={(e) => setNameEn(e.target.value)} maxLength={200} />
        </label>
        <label>
          {t("chart.kind")}
          {/* A sub-account always has its parent's kind; the server enforces this too. */}
          <select value={kind} onChange={(e) => setKind(e.target.value as AccountKind)} disabled={parent !== null}>
            {ACCOUNT_KINDS.map((k) => (
              <option key={k} value={k}>
                {t(`kind.${k}`)}
              </option>
            ))}
          </select>
        </label>
        <label className="check">
          <input type="checkbox" checked={group} onChange={(e) => setGroup(e.target.checked)} />
          {t("chart.isGroup")}
        </label>
        {error && (
          <p className="error" role="alert">
            {error}
          </p>
        )}
        <div className="modal-actions">
          <button type="button" className="btn" onClick={props.onCancel}>
            {t("common.cancel")}
          </button>
          <button type="submit" className="btn primary" disabled={busy}>
            {t("common.save")}
          </button>
        </div>
      </form>
    </div>
  );
}
