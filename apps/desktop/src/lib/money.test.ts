import { describe, expect, it } from "vitest";
import { formatMoney, MoneyError, normalizeDigits, parseMoney, sumMoney, toWire } from "./money";

describe("parseMoney", () => {
  it.each([
    ["0", 0n],
    ["1150.00", 115000n],
    ["1150.5", 115050n],
    ["1,234,567.89", 123456789n],
    ["  12 ".trim(), 1200n],
    ["-0.05", -5n],
    ["١٬٢٣٤٫٥٠", 123450n],
    ["۹۹", 9900n],
    ["92233720368547758.07", 9223372036854775807n],
  ])("parses %s", (input, expected) => {
    expect(parseMoney(input)).toBe(expected);
  });

  it.each(["", "abc", "1.2.3", "1e5", ".5", "5.", "+5", "١x"])("rejects %s as format", (input) => {
    expect(() => parseMoney(input)).toThrow(MoneyError);
    try {
      parseMoney(input);
    } catch (e) {
      expect((e as MoneyError).code).toBe("format");
    }
  });

  it("rejects three decimals", () => {
    try {
      parseMoney("1.005");
      expect.unreachable();
    } catch (e) {
      expect((e as MoneyError).code).toBe("decimals");
    }
  });
});

describe("formatting", () => {
  it("writes wire format", () => {
    expect(toWire(115000n)).toBe("1150.00");
    expect(toWire(-5n)).toBe("-0.05");
    expect(toWire(0n)).toBe("0.00");
  });

  it("round-trips every wire value", () => {
    for (const v of [0n, 1n, 99n, 100n, -101n, 9223372036854775807n]) {
      expect(parseMoney(toWire(v))).toBe(v);
    }
  });

  it("formats with separators", () => {
    expect(formatMoney(123456789n)).toBe("1,234,567.89");
    expect(formatMoney(-150n)).toBe("-1.50");
    expect(formatMoney(-150n, { accounting: true })).toBe("(1.50)");
  });

  it("normalizes digits and sums", () => {
    expect(normalizeDigits("٠١٢")).toBe("012");
    expect(sumMoney([1n, 2n, 3n])).toBe(6n);
  });
});
