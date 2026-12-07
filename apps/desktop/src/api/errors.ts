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
  invalid_body: "The data sent is invalid or incomplete",
};

export function errorText(err: unknown, lang: Lang, t: (k: MessageKey) => string): string {
  if (err instanceof ApiError) {
    if (err.status === 0) return t("error.network");
    if (lang === "ar" && err.messageAr) return err.messageAr;
    return EN[err.code] ?? err.messageAr ?? t("error.unknown");
  }
  return t("error.unknown");
}
