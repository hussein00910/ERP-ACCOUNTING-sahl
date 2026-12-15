import { describe, expect, it } from "vitest";
import { formatQty, formatRate, lineAmounts, mulDivRound, parseQty, qtyWire, sumAmounts } from "./calc";

describe("invoice arithmetic", () => {
  it("rounds half up like the server", () => {
    expect(mulDivRound(5n, 1n, 10n)).toBe(1n); // 0.5 → 1
    expect(mulDivRound(4n, 1n, 10n)).toBe(0n);
    expect(mulDivRound(1500n, 2333n, 1000n)).toBe(3500n); // 3499.5 → 3500
  });

  it("reads quantities with up to three decimals, Arabic digits included", () => {
    expect(parseQty("2.5")).toBe(2500n);
    expect(parseQty("٣")).toBe(3000n);
    expect(parseQty("1,000.125")).toBe(1_000_125n);
    expect(parseQty("1.2345")).toBeNull();
    expect(parseQty("-1")).toBeNull();
    expect(parseQty("")).toBeNull();
    expect(formatQty(2500n)).toBe("2.5");
    expect(formatQty(1_000_000n)).toBe("1,000");
    expect(qtyWire(1_000_125n)).toBe("1000.125");
  });

  it("prices a line: quantity × price − discount, then VAT on the rest", () => {
    // 3 × 20.00 − 5.00 = 55.00; VAT 15% = 8.25
    expect(lineAmounts(3000n, 2000n, 500n, 1500n)).toEqual({ gross: 6000n, discount: 500n, net: 5500n, vat: 825n, total: 6325n });
    // 0.333 × 10.00 = 3.33; VAT 0.4995 → 0.50
    expect(lineAmounts(333n, 1000n, 0n, 1500n).vat).toBe(50n);
    // Zero-rated.
    expect(lineAmounts(1000n, 1000n, 0n, 0n).total).toBe(1000n);
  });

  it("adds lines and shows rates as percentages", () => {
    const s = sumAmounts([lineAmounts(1000n, 1000n, 0n, 1500n), lineAmounts(2000n, 500n, 0n, 500n)]);
    expect(s).toEqual({ net: 2000n, vat: 200n, total: 2200n });
    expect(formatRate("15.00")).toBe("15%");
    expect(formatRate("5.50")).toBe("5.5%");
  });
});
