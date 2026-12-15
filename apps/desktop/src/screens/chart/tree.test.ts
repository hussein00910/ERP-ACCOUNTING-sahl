import { describe, expect, it } from "vitest";
import { acct } from "../../test/fakeServer";
import { buildTree, filterTree, groupCodes, matches, suggestCode, visibleRows } from "./tree";

const chart = [
  acct("1", "الأصول", "asset", null, false),
  acct("11", "الأصول المتداولة", "asset", "1", false),
  acct("1101", "الصندوق", "asset", "11", true),
  acct("1102", "البنك", "asset", "11", true, { name_en: "Bank" }),
  acct("2", "الخصوم", "liability", null, false),
  acct("4", "الإيرادات", "revenue", null, false),
  acct("41", "المبيعات", "revenue", "4", true),
];

describe("buildTree", () => {
  it("nests by parent code with depths", () => {
    const roots = buildTree(chart);
    expect(roots.map((r) => r.account.code)).toEqual(["1", "2", "4"]);
    const cur = roots[0]!.children[0]!;
    expect(cur.account.code).toBe("11");
    expect(cur.depth).toBe(1);
    expect(cur.children.map((c) => c.depth)).toEqual([2, 2]);
  });

  it("treats an account with a missing parent as a root", () => {
    expect(buildTree([acct("99", "يتيم", "asset", "9", true)])[0]!.depth).toBe(0);
  });
});

describe("visibility and filtering", () => {
  it("shows children only under expanded groups", () => {
    const roots = buildTree(chart);
    expect(visibleRows(roots, new Set()).map((n) => n.account.code)).toEqual(["1", "2", "4"]);
    expect(visibleRows(roots, new Set(["1", "11"])).map((n) => n.account.code)).toEqual(["1", "11", "1101", "1102", "2", "4"]);
    expect([...groupCodes(roots)].sort()).toEqual(["1", "11", "4"]);
  });

  it("matches code prefixes, Arabic names with letter variants, and English names", () => {
    expect(matches(chart[2]!, "110")).toBe(true);
    expect(matches(chart[2]!, "10")).toBe(false);
    expect(matches(chart[0]!, "اصول")).toBe(true);
    expect(matches(chart[3]!, "bank")).toBe(true);
  });

  it("keeps ancestors of matches and expands them", () => {
    const { roots, expand } = filterTree(buildTree(chart), "البنك");
    expect(visibleRows(roots, expand).map((n) => n.account.code)).toEqual(["1", "11", "1102"]);
  });
});

describe("suggestCode", () => {
  it("continues the sibling numbering under a parent", () => {
    expect(suggestCode(chart, "11")).toBe("1103");
    expect(suggestCode(chart, "4")).toBe("42");
  });
  it("starts a new level from the parent code", () => {
    expect(suggestCode(chart, "2")).toBe("21");
    expect(suggestCode(chart, "1101")).toBe("110101");
  });
  it("suggests the digit after the last top-level account", () => {
    expect(suggestCode(chart, null)).toBe("5");
  });
  it("gives up on non-numeric codes", () => {
    expect(suggestCode([acct("A", "x", "asset", null, false)], "A")).toBe("");
  });
});
