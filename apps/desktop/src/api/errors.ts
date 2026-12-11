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
  invalid_kind: "Invalid type",
  invalid_party_kind: "Invalid type: customer or supplier",
  invalid_item_kind: "Invalid item type: stock or service",
  duplicate_warehouse: "This warehouse code is already used",
  invalid_vat_number: "Invalid VAT number: 15 digits starting and ending with 3",
  invalid_quantity: "Invalid quantity: a positive number with at most three decimals",
  invalid_vat_rate: "Invalid VAT rate: 0 to 100 with at most two decimals",
  invalid_unit: "Invalid unit name",
  invalid_barcode: "Invalid barcode",
  invalid_phone: "Invalid phone number",
  invalid_address: "Invalid address",
  unknown_setting: "Unknown posting setting",
  setting_kind_mismatch: "The account type does not fit this setting",
  setting_needs_group: "This setting needs a group account, not a posting sub-account",
  setting_missing: "Posting settings are incomplete: choose the accounts in the posting settings screen",
  group_not_configured: "The customers or suppliers group account is not set in the posting settings",
  group_full: "The group account is full: no room for more sub-accounts (9999)",
  duplicate_item: "This item code or barcode is already used",
  unknown_branch: "The branch does not exist",
  invalid_payment: "Invalid payment method (cash or credit)",
  invalid_ref: "Invalid supplier invoice number: at most 64 characters",
  too_many_lines: "Too many lines in one document",
  unknown_invoice: "The original invoice does not exist",
  invalid_original: "The original invoice does not fit this return",
  unknown_party: "The customer or supplier does not exist or is inactive",
  unknown_warehouse: "The warehouse does not exist or is inactive",
  party_required: "A credit invoice needs a customer or supplier",
  unknown_item: "The item does not exist or is inactive",
  invalid_discount: "The discount is larger than the line amount",
  return_exceeds: "The returned quantity is more than is left on the original invoice",
  insufficient_stock: "Not enough stock in the warehouse",
  amount_overflow: "The amount is too large",
  document_entry: "This entry comes from an invoice and cannot be reversed by hand: use a return",
};

export function errorText(err: unknown, lang: Lang, t: (k: MessageKey) => string): string {
  if (err instanceof ApiError) {
    if (err.status === 0) return t("error.network");
    if (lang === "ar" && err.messageAr) return err.messageAr;
    return EN[err.code] ?? err.messageAr ?? t("error.unknown");
  }
  return t("error.unknown");
}
