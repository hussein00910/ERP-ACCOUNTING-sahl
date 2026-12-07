import { describe, expect, it } from "vitest";
import { acct } from "../../test/fakeServer";
import { checkEntry, emptyLine, isValidDate, today, type LineDraft } from "./entry";

const byCode = new Map(
  [acct("1", "الأصول", "asset", null, false), acct("1101", "الصندوق", "asset", "1", true), acct("41", "المبيعات", "revenue", null, true)].map((a) => [a.code, a]),
);
const line = (account: string, debit = "", credit = "", memo = ""): LineDraft => ({ ...emptyLine(), account, debit, credit, memo });

describe("checkEntry", () => {
  it("builds the request for a balanced entry and skips blank lines", () => {
    const r = checkEntry([line("1101", "1,150.5"), line(""), line("41", "", "١١٥٠٫٥٠", "بيع نقدي")], byCode);
    expect(r.error).toBeNull();
    expect(r.totalDebit).toBe(115050n);
    expect(r.payload).toEqual([
      { account: "1101", debit: "1150.50" },
      { account: "41", credit: "1150.50", memo: "بيع نقدي" },
    ]);
  });

  it("flags unbalanced entries", () => {
    const r = checkEntry([line("1101", "10"), line("41", "", "9.99")], byCode);
    expect(r.error).toBe("journal.err.unbalanced");
    expect(r.payload).toBeNull();
  });

  it("flags line problems", () => {
    const r = checkEntry([line("9", "1"), line("1", "1"), line("41", "1", "1"), line("41"), line("1101", "1.005"), line("1101", "x")], byCode);
    expect(r.lines.map((l) => l.error)).toEqual([
      "journal.err.account",
      "journal.err.group",
      "journal.err.side",
      "journal.err.side",
      "money.decimals",
      "money.format",
    ]);
    expect(r.payload).toBeNull();
  });

  it("needs two lines", () => {
    expect(checkEntry([line("1101", "1"), line("")], byCode).error).toBe("journal.err.fewLines");
  });
});

describe("dates", () => {
  it("validates real calendar dates", () => {
    expect(isValidDate("2026-02-28")).toBe(true);
    expect(isValidDate("2026-02-30")).toBe(false);
    expect(isValidDate("2026-2-3")).toBe(false);
  });
  it("formats today locally", () => {
    expect(today(new Date(2026, 11, 7, 23, 59))).toBe("2026-12-07");
  });
});
