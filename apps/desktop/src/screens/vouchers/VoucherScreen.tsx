import { useEffect, useId, useMemo, useState, type FormEvent } from "react";
import { CheckCircle2, FilePlus2, Send } from "lucide-react";
import type { Account, VoucherKind } from "../../api/client";
import { errorText } from "../../api/errors";
import { useI18n } from "../../i18n/I18n";
import type { MessageKey } from "../../i18n/ar";
import { MoneyError, formatMoney, parseMoney, toWire } from "../../lib/money";
import { useActiveSession } from "../../session/Session";
import { isValidDate, today } from "../journal/entry";

interface Posted {
  id: number;
  voucherNo: number;
  amount: bigint;
}

/** Checks one account field the way the server will. */
function accountError(code: string, byCode: ReadonlyMap<string, Account>): MessageKey | null {
  const acc = byCode.get(code.trim());
  if (!code.trim()) return "voucher.err.accountRequired";
  if (!acc) return "journal.err.account";
  if (!acc.postable) return "journal.err.group";
  return null;
}

function amountCheck(s: string): { value: bigint; error: MessageKey | null } {
  if (!s.trim()) return { value: 0n, error: "voucher.err.amount" };
  try {
    const value = parseMoney(s);
    return { value, error: value > 0n ? null : "voucher.err.amount" };
  } catch (e) {
    return { value: 0n, error: e instanceof MoneyError && e.code === "decimals" ? "money.decimals" : "money.format" };
  }
}

/**
 * Receipt (cash in) or payment (cash out) voucher. A receipt debits the cash
 * account and credits the counter account; a payment does the opposite. The
 * server numbers each kind on its own gap-free sequence.
 */
export function VoucherScreen({ kind }: { kind: VoucherKind }) {
  const { t, lang } = useI18n();
  const { client, can } = useActiveSession();
  const listId = useId();
  const [accounts, setAccounts] = useState<Account[]>([]);
  const [loadError, setLoadError] = useState<string | null>(null);
  const [date, setDate] = useState(today);
  const [cash, setCash] = useState("");
  const [counter, setCounter] = useState("");
  const [amount, setAmount] = useState("");
  const [memo, setMemo] = useState("");
  const [tried, setTried] = useState(false);
  const [busy, setBusy] = useState(false);
  const [serverError, setServerError] = useState<string | null>(null);
  const [posted, setPosted] = useState<Posted | null>(null);
  const canPost = can("journal.post");
  const receipt = kind === "receipt";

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
  const name = (a: Account) => (lang === "en" && a.name_en ? a.name_en : a.name_ar);

  const dateOk = isValidDate(date);
  const cashErr = accountError(cash, byCode);
  let counterErr = accountError(counter, byCode);
  if (!counterErr && !cashErr && cash.trim() === counter.trim()) counterErr = "voucher.err.same";
  const amt = amountCheck(amount);
  const valid = dateOk && !cashErr && !counterErr && !amt.error;
  const locked = posted !== null;

  function edit<T>(set: (v: T) => void) {
    return (v: T) => {
      setServerError(null);
      set(v);
    };
  }

  /** A new voucher keeps the date and the cash account: they rarely change between vouchers. */
  function reset() {
    setCounter("");
    setAmount("");
    setMemo("");
    setTried(false);
    setServerError(null);
    setPosted(null);
  }

  async function submit(e: FormEvent) {
    e.preventDefault();
    if (busy || locked) return;
    setTried(true);
    if (!valid) return;
    setBusy(true);
    setServerError(null);
    try {
      const res = await client.postVoucher(kind, {
        date,
        cash_account: cash.trim(),
        counter_account: counter.trim(),
        amount: toWire(amt.value),
        memo: memo.trim() || undefined,
      });
      setPosted({ id: res.id, voucherNo: res.voucher_no, amount: amt.value });
    } catch (err) {
      setServerError(errorText(err, lang, t));
    } finally {
      setBusy(false);
    }
  }

  const field = (
    label: MessageKey,
    value: string,
    set: (v: string) => void,
    err: MessageKey | null,
    hint: MessageKey,
  ) => {
    const acc = byCode.get(value.trim());
    return (
      <label>
        {t(label)}
        <div className="acct-cell">
          <input dir="ltr" className="acct-code" list={listId} value={value} onChange={(e) => edit(set)(e.target.value)} aria-label={t(label)} aria-invalid={tried && !!err} />
          <span className="acct-name">{acc ? name(acc) : ""}</span>
        </div>
        {tried && err ? <span className="error small">{t(err)}</span> : <span className="hint small">{t(hint)}</span>}
      </label>
    );
  };

  return (
    <form className="journal voucher" onSubmit={submit} noValidate>
      <div className="chart-bar">
        <button type="submit" className="btn primary" disabled={!canPost || busy || locked} title={canPost ? undefined : t("journal.noPost")}>
          <Send size={16} aria-hidden /> {busy ? t("journal.posting") : t("voucher.post")}
        </button>
        <button type="button" className="btn" onClick={reset}>
          <FilePlus2 size={16} aria-hidden /> {t("voucher.new")}
        </button>
        {!canPost && <span className="hint">{t("journal.noPost")}</span>}
      </div>

      {loadError && (
        <p className="error pad" role="alert">
          {loadError}
        </p>
      )}

      {posted && (
        <div className="posted" role="status">
          <CheckCircle2 size={18} aria-hidden />
          <span>
            {t(receipt ? "voucher.postedReceipt" : "voucher.postedPayment")} <b>{posted.voucherNo}</b> — {t("voucher.amount")}{" "}
            <bdi dir="ltr">{formatMoney(posted.amount)}</bdi> — {t("voucher.entry")} <b>{posted.id}</b>
          </span>
        </div>
      )}

      <datalist id={listId}>
        {postable.map((a) => (
          <option key={a.code} value={a.code}>
            {name(a)}
          </option>
        ))}
      </datalist>

      <fieldset className="voucher-form" disabled={locked}>
        <label>
          {t("journal.date")}
          <input type="date" value={date} onChange={(e) => edit(setDate)(e.target.value)} aria-label={t("journal.date")} aria-invalid={tried && !dateOk} />
          {tried && !dateOk && <span className="error small">{t("journal.err.date")}</span>}
        </label>
        {field("voucher.cash", cash, setCash, cashErr, receipt ? "voucher.cashHintReceipt" : "voucher.cashHintPayment")}
        {field(receipt ? "voucher.from" : "voucher.to", counter, setCounter, counterErr, receipt ? "voucher.counterHintReceipt" : "voucher.counterHintPayment")}
        <label>
          {t("voucher.amount")}
          <input dir="ltr" className="money" inputMode="decimal" value={amount} onChange={(e) => edit(setAmount)(e.target.value)} aria-label={t("voucher.amount")} aria-invalid={tried && !!amt.error} />
          {tried && amt.error && <span className="error small">{t(amt.error)}</span>}
        </label>
        <label className="wide">
          {t("journal.memo")}
          <input value={memo} onChange={(e) => edit(setMemo)(e.target.value)} maxLength={500} aria-label={t("journal.memo")} />
        </label>
      </fieldset>

      {serverError && (
        <p className="error pad" role="alert">
          {serverError}
        </p>
      )}
    </form>
  );
}

export function ReceiptScreen() {
  return <VoucherScreen kind="receipt" />;
}

export function PaymentScreen() {
  return <VoucherScreen kind="payment" />;
}
