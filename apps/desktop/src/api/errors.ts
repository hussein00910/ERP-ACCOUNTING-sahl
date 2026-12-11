import type { Lang } from "../i18n/I18n";
import type { MessageKey } from "../i18n/ar";
import { ApiError } from "./client";

// English text for the server codes a user is most likely to meet. Arabic
// always uses the server's own `message_ar`.
const EN: Record<string, string> = {
  unauthorized: "Wrong username or password",
  forbidden: "You do not have permission to do this",
  duplicate_code: "This account code is already used",
  invalid_code: "Invalid account code: at most 32 characters, no control characters",
  invalid_name: "Invalid name: at most 200 characters, no control characters",
  empty_code: "Account code is required",
  empty_name: "Arabic name is required",
  kind_mismatch: "The kind must match the parent account's kind",
  unknown_parent: "The parent account does not exist",
  parent_not_group: "The parent is not a group account",
  unbalanced: "The entry is not balanced: total debit must equal total credit",
  unknown_account: "An account in the request does not exist",
  not_postable: "A group account cannot be posted to; pick a posting sub-account",
  too_few_lines: "An entry needs at least two lines",
  invalid_line: "Each line needs a positive amount on exactly one side",
  invalid_amount: "Invalid amount: a positive number with at most two decimals",
  invalid_date: "Invalid date",
  date_out_of_range: "The date must be between 2000-01-01 and 2100-12-31",
  invalid_reversal_date: "The reversal date cannot be before the original entry's date",
  already_reversed: "This entry was already reversed",
  cannot_reverse_reversal: "A reversing entry cannot itself be reversed",
  zero_amount: "The amount must be greater than zero",
  same_account: "The cash or bank account and the counter account must be different",
  not_found: "Not found",
  invalid_body: "The data sent is invalid or incomplete",
  invalid_username: "Invalid username: 3 to 64 characters, no spaces",
  weak_password: "Weak password: at least 12 characters",
  unknown_role: "The role does not exist",
  last_admin: "Not allowed: at least one active user must keep the right to manage users",
  duplicate_username: "This username is already used",
  invalid_range: "The start date cannot be after the end date",
};

export function errorText(err: unknown, lang: Lang, t: (k: MessageKey) => string): string {
  if (err instanceof ApiError) {
    if (err.status === 0) return t("error.network");
    if (lang === "ar" && err.messageAr) return err.messageAr;
    return EN[err.code] ?? err.messageAr ?? t("error.unknown");
  }
  return t("error.unknown");
}
