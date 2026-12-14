import { normalizeDigits, parseMoney } from "../../lib/money";
import { parseQty } from "../invoices/calc";

/** A signed quantity in milli-units ("-2.5" → -2500n), or null when not a valid quantity. */
export function parseSignedQty(input: string): bigint | null {
  const s = normalizeDigits(input.trim()).replace(/^[−–]/, "-");
  const neg = s.startsWith("-");
  const q = parseQty(neg ? s.slice(1) : s.replace(/^\+/, ""));
  return q === null ? null : neg ? -q : q;
}

/** A non-negative amount in halalas; null when blank, "bad" when invalid. */
export function parseCost(input: string): bigint | null | "bad" {
  if (!input.trim()) return null;
  try {
    const v = parseMoney(input);
    return v < 0n ? "bad" : v;
  } catch {
    return "bad";
  }
}

/** Value of a quantity (milli-units) at a unit cost (halalas), rounded half away from zero. */
export function valueOf(qtyMilli: bigint, unitCost: bigint): bigint {
  const p = qtyMilli * unitCost;
  const neg = p < 0n;
  const abs = neg ? -p : p;
  const r = (abs + 500n) / 1000n;
  return neg ? -r : r;
}

/** The money string sent to the server, as typed (digits normalised, no thousands separators). */
export const moneyWire = (s: string) => normalizeDigits(s.trim()).replace(/,/g, "");
