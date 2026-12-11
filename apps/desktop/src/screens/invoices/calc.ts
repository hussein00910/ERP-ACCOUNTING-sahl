// Invoice arithmetic, mirroring the server (invoices.rs) so the totals on
// screen match what will be posted. Money is in halalas, quantities in
// thousandths of a unit and VAT rates in basis points (1500 = 15%), all as
// bigint so nothing is rounded by floating point. The server stays the
// authority: it prices the invoice again and its answer is what is posted.

import { formatMoney, normalizeDigits, parseMoney } from "../../lib/money";

/** `a × b ÷ d` rounded half up, for non-negative values (the server's `mul_div_round`). */
export function mulDivRound(a: bigint, b: bigint, d: bigint): bigint {
  return (a * b + d / 2n) / d;
}

/** A quantity in thousandths, or null when it is not a number with at most three decimals. */
export function parseQty(input: string): bigint | null {
  const s = normalizeDigits(input.trim()).replace(/,/g, "");
  const m = /^(\d{1,12})(?:\.(\d{1,3}))?$/.exec(s);
  if (!m) return null;
  return BigInt(m[1]!) * 1000n + BigInt((m[2] ?? "").padEnd(3, "0"));
}

/** Thousandths as a quantity for display: 2500 → "2.5", 3000 → "3". */
export function formatQty(milli: bigint): string {
  const neg = milli < 0n;
  const abs = neg ? -milli : milli;
  const frac = (abs % 1000n).toString().padStart(3, "0").replace(/0+$/, "");
  const whole = (abs / 1000n).toString().replace(/\B(?=(\d{3})+(?!\d))/g, ",");
  return `${neg ? "-" : ""}${whole}${frac ? "." + frac : ""}`;
}

/** Thousandths in the server's wire format: 2500 → "2.5". */
export const qtyWire = (milli: bigint) => formatQty(milli).replace(/,/g, "");

/** Halalas from a server decimal string, zero when malformed. */
export function halalas(s: string): bigint {
  try {
    return parseMoney(s);
  } catch {
    return 0n;
  }
}

/** A VAT rate as the server sends it ("15.00") in basis points. */
export const rateBp = (rate: string) => halalas(rate);

/** "15.00" → "15%", "5.50" → "5.5%". */
export function formatRate(rate: string): string {
  const bp = rateBp(rate);
  const frac = (bp % 100n).toString().padStart(2, "0").replace(/0+$/, "");
  return `${bp / 100n}${frac ? "." + frac : ""}%`;
}

export interface LineAmounts {
  gross: bigint;
  discount: bigint;
  net: bigint;
  vat: bigint;
  total: bigint;
}

/** One line: quantity × price, less the discount, plus VAT on what is left. */
export function lineAmounts(qtyMilli: bigint, price: bigint, discount: bigint, bp: bigint): LineAmounts {
  const gross = mulDivRound(qtyMilli, price, 1000n);
  const net = gross - discount;
  const vat = net > 0n ? mulDivRound(net, bp, 10_000n) : 0n;
  return { gross, discount, net, vat, total: net + vat };
}

export function sumAmounts(lines: readonly LineAmounts[]): { net: bigint; vat: bigint; total: bigint } {
  let net = 0n;
  let vat = 0n;
  for (const l of lines) {
    net += l.net;
    vat += l.vat;
  }
  return { net, vat, total: net + vat };
}

/** Blank for zero. */
export const showMoney = (h: bigint) => (h === 0n ? "" : formatMoney(h));
