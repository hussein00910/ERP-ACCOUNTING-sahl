// Display names for role, permission and audit-action codes sent by the
// server. An unknown code (from a newer server) is shown as it is.

import type { MessageKey } from "../../i18n/ar";

type T = (k: MessageKey) => string;

const ROLES: Record<string, MessageKey> = {
  admin: "role.admin",
  accountant: "role.accountant",
};

const PERMISSIONS: Record<string, MessageKey> = {
  "accounts.write": "perm.accounts.write",
  "audit.read": "perm.audit.read",
  "backups.read": "perm.backups.read",
  "backups.run": "perm.backups.run",
  "journal.post": "perm.journal.post",
  "journal.reverse": "perm.journal.reverse",
  "reports.export": "perm.reports.export",
  "reports.read": "perm.reports.read",
  "users.manage": "perm.users.manage",
};

const ACTIONS: Record<string, MessageKey> = {
  "accounts.create": "action.accounts.create",
  "auth.denied": "action.auth.denied",
  "auth.forbidden": "action.auth.forbidden",
  "auth.login": "action.auth.login",
  "auth.login_failed": "action.auth.login_failed",
  "backup.run": "action.backup.run",
  "journal.post": "action.journal.post",
  "journal.reverse": "action.journal.reverse",
  "report.export": "action.report.export",
  "user.bootstrap_admin": "action.user.bootstrap_admin",
  "user.create": "action.user.create",
  "user.update": "action.user.update",
};

export const KNOWN_ACTIONS = Object.keys(ACTIONS);

export const roleName = (code: string, t: T) => (ROLES[code] ? t(ROLES[code]) : code);
export const permissionName = (code: string, t: T) => (PERMISSIONS[code] ? t(PERMISSIONS[code]) : code);
export const actionName = (code: string, t: T) => (ACTIONS[code] ? t(ACTIONS[code]) : code);
