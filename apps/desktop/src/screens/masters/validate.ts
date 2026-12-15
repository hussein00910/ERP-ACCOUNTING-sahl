// Client-side checks that mirror the server's rules for master data, so most
// mistakes show before anything is sent. Each takes the raw input, which may
// use Arabic digits; `clean` gives the ASCII form the server expects.

import { normalizeDigits } from "../../lib/money";

export const clean = (s: string) => normalizeDigits(s.trim());

/** A number as the server expects it: ASCII digits, no thousands separators. */
export const wire = (s: string) => clean(s).replace(/,/g, "");

/** Required code: 1 to 32 characters without spaces. */
export const codeOk = (s: string) => {
  const c = s.trim();
  return c.length > 0 && [...c].length <= 32 && !/\s/.test(c);
};

/** Required name, at most 200 characters. */
export const nameOk = (s: string) => s.trim().length > 0 && [...s.trim()].length <= 200;

/** KSA VAT registration number (optional): 15 digits starting and ending with 3. */
export const vatNumberOk = (s: string) => clean(s) === "" || /^3\d{13}3$/.test(clean(s));

/** Optional non-negative price with at most two decimals. */
export const priceOk = (s: string) => clean(s) === "" || /^\d{1,13}(\.\d{1,2})?$/.test(clean(s).replace(/,/g, ""));

/** Optional VAT percent from 0 to 100 with at most two decimals. */
export const rateOk = (s: string) => {
  const v = clean(s);
  return v === "" || (/^\d{1,3}(\.\d{1,2})?$/.test(v) && Number(v) <= 100);
};

/** Optional non-negative quantity with at most three decimals. */
export const qtyOk = (s: string) => clean(s) === "" || /^\d{1,12}(\.\d{1,3})?$/.test(clean(s));

/** Optional phone: digits, spaces and + - ( ), at most 40 characters. */
export const phoneOk = (s: string) => clean(s) === "" || (/^[\d\s+\-()]+$/.test(clean(s)) && clean(s).length <= 40);

/** Optional national-address building number: exactly 4 digits. */
export const buildingNoOk = (s: string) => clean(s) === "" || /^\d{4}$/.test(clean(s));

/** Optional national-address postal code: exactly 5 digits. */
export const postalCodeOk = (s: string) => clean(s) === "" || /^\d{5}$/.test(clean(s));
