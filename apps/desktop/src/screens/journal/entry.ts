import type { Account, JournalLineIn } from "../../api/client";
import type { MessageKey } from "../../i18n/ar";
import { MoneyError, parseMoney, toWire } from "../../lib/money";

export interface LineDraft {
  key: number;
  account: string;
  debit: string;
  credit: string;
  memo: string;
}

export interface LineCheck {
  /** Parsed amounts, 0 when blank or invalid. */
  debit: bigint;
  credit: bigint;
  error: MessageKey | null;
  blank: boolean;
}

export interface EntryCheck {
  lines: LineCheck[];
  totalDebit: bigint;
  totalCredit: bigint;
  /** Entry-level problem, shown under the grid. */
  error: MessageKey | null;
  /** The request lines, present only when everything is valid. */
  payload: JournalLineIn[] | null;
}

let nextKey = 1;
export function emptyLine(): LineDraft {
  return { key: nextKey++, account: "", debit: "", credit: "", memo: "" };
}

function amount(s: string): { value: bigint; error: MessageKey | null } {
  if (!s.trim()) return { value: 0n, error: null };
  try {
    return { value: parseMoney(s), error: null };
  } catch (e) {
    return { value: 0n, error: e instanceof MoneyError && e.code === "decimals" ? "money.decimals" : "money.format" };
  }
}

export function isValidDate(s: string): boolean {
  const m = /^(\d{4})-(\d{2})-(\d{2})$/.exec(s);
  if (!m) return false;
  const d = new Date(Date.UTC(+m[1]!, +m[2]! - 1, +m[3]!));
  return d.getUTCFullYear() === +m[1]! && d.getUTCMonth() === +m[2]! - 1 && d.getUTCDate() === +m[3]!;
}

/** Today in the computer's local time zone, as YYYY-MM-DD. */
export function today(now = new Date()): string {
  const p = (n: number) => String(n).padStart(2, "0");
  return `${now.getFullYear()}-${p(now.getMonth() + 1)}-${p(now.getDate())}`;
}

/** Checks the draft the way the server will, so most mistakes are caught before posting. */
export function checkEntry(drafts: readonly LineDraft[], byCode: ReadonlyMap<string, Account>): EntryCheck {
  const lines: LineCheck[] = drafts.map((d) => {
    const blank = !d.account.trim() && !d.debit.trim() && !d.credit.trim() && !d.memo.trim();
    const debit = amount(d.debit);
    const credit = amount(d.credit);
    let error: MessageKey | null = debit.error ?? credit.error;
    if (!blank && !error) {
      const acc = byCode.get(d.account.trim());
      if (!acc) error = "journal.err.account";
      else if (!acc.postable) error = "journal.err.group";
      else if (debit.value < 0n || credit.value < 0n || (debit.value > 0n) === (credit.value > 0n)) error = "journal.err.side";
    }
    return { debit: debit.value, credit: credit.value, error: blank ? null : error, blank };
  });
  const used = lines.filter((l) => !l.blank);
  const totalDebit = used.reduce((s, l) => s + l.debit, 0n);
  const totalCredit = used.reduce((s, l) => s + l.credit, 0n);
  let error: MessageKey | null = null;
  if (used.length < 2) error = "journal.err.fewLines";
  else if (!used.some((l) => l.error) && totalDebit !== totalCredit) error = "journal.err.unbalanced";
  const ok = !error && !used.some((l) => l.error);
  const payload = ok
    ? drafts
        .filter((_, i) => !lines[i]!.blank)
        .map((d, j) => {
          const l = used[j]!;
          const line: JournalLineIn = { account: d.account.trim() };
          if (l.debit > 0n) line.debit = toWire(l.debit);
          else line.credit = toWire(l.credit);
          if (d.memo.trim()) line.memo = d.memo.trim();
          return line;
        })
    : null;
  return { lines, totalDebit, totalCredit, error, payload };
}
