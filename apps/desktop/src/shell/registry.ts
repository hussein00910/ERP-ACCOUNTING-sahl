import type { ComponentType } from "react";
import type { LucideIcon } from "lucide-react";
import type { MessageKey } from "../i18n/ar";

export type MenuId = "accounts" | "sales" | "purchases" | "inventory" | "reports" | "admin";

export interface ScreenDef {
  id: string;
  titleKey: MessageKey;
  icon: LucideIcon;
  menu: MenuId;
  /** Shown on the toolbar as well as in the menu. */
  toolbar?: boolean;
  /** Hidden from menus and the toolbar for users without this permission. */
  permission?: string;
  component: ComponentType;
}

const screens = new Map<string, ScreenDef>();

/** Each screen module calls this once at import time; `main.tsx` imports the modules. */
export function registerScreen(def: ScreenDef): void {
  screens.set(def.id, def);
}

export function allScreens(): ScreenDef[] {
  return [...screens.values()];
}

export function getScreen(id: string): ScreenDef | undefined {
  return screens.get(id);
}
