import { describe, expect, it } from "vitest";
import { codeOk, phoneOk, priceOk, qtyOk, rateOk, vatNumberOk } from "./validate";

describe("master data checks", () => {
  it("accepts KSA VAT numbers only", () => {
    expect(vatNumberOk("")).toBe(true);
    expect(vatNumberOk("300000000000003")).toBe(true);
    expect(vatNumberOk("٣٠٠٠٠٠٠٠٠٠٠٠٠٠٣")).toBe(true);
    expect(vatNumberOk("100000000000003")).toBe(false);
    expect(vatNumberOk("30000000000003")).toBe(false);
  });
  it("checks prices, rates and quantities", () => {
    expect(priceOk("12.5")).toBe(true);
    expect(priceOk("1,250.00")).toBe(true);
    expect(priceOk("-1")).toBe(false);
    expect(priceOk("1.234")).toBe(false);
    expect(rateOk("15")).toBe(true);
    expect(rateOk("100")).toBe(true);
    expect(rateOk("100.5")).toBe(false);
    expect(qtyOk("2.500")).toBe(true);
    expect(qtyOk("1.0005")).toBe(false);
  });
  it("checks codes and phones", () => {
    expect(codeOk("A-1")).toBe(true);
    expect(codeOk("A 1")).toBe(false);
    expect(codeOk(" ")).toBe(false);
    expect(phoneOk("+966 50 000 0000")).toBe(true);
    expect(phoneOk("call me")).toBe(false);
  });
});
