// Amounts are carried as integer halalas in `bigint`, never as `number`, so
// no value is ever rounded by floating point. The server speaks decimal
// strings with at most two fractional digits ("1150.00").

export type MoneyErrorCode = "format" | "decimals";

export class MoneyError extends Error {
  constructor(public readonly code: MoneyErrorCode) {
    super(code);
    this.name = "MoneyError";
  }
}

const ARABIC_INDIC = "٠١٢٣٤٥٦٧٨٩";
const EASTERN_ARABIC = "۰۱۲۳۴۵۶۷۸۹";

/** Maps Arabic-Indic and Eastern Arabic digits to ASCII, and the Arabic decimal and thousands separators. */
export function normalizeDigits(input: string): string {
  let out = "";
  for (const ch of input) {
    const a = ARABIC_INDIC.indexOf(ch);
    const e = EASTERN_ARABIC.indexOf(ch);
    if (a >= 0) out += String(a);
    else if (e >= 0) out += String(e);
    else if (ch === "٫") out += ".";
    else if (ch === "٬") out += ",";
    else out += ch;
  }
  return out;
}

const PATTERN = /^(-?)(\d+)(?:\.(\d+))?$/;

/**
 * Parses a decimal string into halalas. Accepts user input with Arabic digits
 * and thousands separators. Throws `MoneyError("format")` for anything that is
 * not a number and `MoneyError("decimals")` for more than two fractional digits.
 */
export function parseMoney(input: string): bigint {
  const s = normalizeDigits(input.trim()).replace(/,/g, "");
  const m = PATTERN.exec(s);
  if (!m) throw new MoneyError("format");
  const [, sign, whole, frac = ""] = m;
  if (frac.length > 2) throw new MoneyError("decimals");
  const halalas = BigInt(whole!) * 100n + BigInt(frac.padEnd(2, "0"));
  return sign === "-" ? -halalas : halalas;
}

/** Halalas as the server's wire format: "1150.00", "-0.05". */
export function toWire(halalas: bigint): string {
  const neg = halalas < 0n;
  const abs = neg ? -halalas : halalas;
  const whole = abs / 100n;
  const frac = (abs % 100n).toString().padStart(2, "0");
  return `${neg ? "-" : ""}${whole}.${frac}`;
}

/** Halalas for display, with thousands separators: "1,150.00". Negative values in parentheses when `accounting`. */
export function formatMoney(halalas: bigint, opts: { accounting?: boolean } = {}): string {
  const neg = halalas < 0n;
  const abs = neg ? -halalas : halalas;
  const whole = (abs / 100n).toString().replace(/\B(?=(\d{3})+(?!\d))/g, ",");
  const body = `${whole}.${(abs % 100n).toString().padStart(2, "0")}`;
  if (!neg) return body;
  return opts.accounting ? `(${body})` : `-${body}`;
}

export function sumMoney(values: Iterable<bigint>): bigint {
  let total = 0n;
  for (const v of values) total += v;
  return total;
}
