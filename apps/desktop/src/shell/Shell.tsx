import { useEffect, useRef, useState } from "react";
import { Info, Languages, LogOut, X } from "lucide-react";
import { useI18n } from "../i18n/I18n";
import type { MessageKey } from "../i18n/ar";
import { useActiveSession, useSession } from "../session/Session";
import { allScreens, getScreen, type MenuId } from "./registry";
import { roleName } from "../screens/admin/roles";

const MENUS: { id: MenuId; key: MessageKey }[] = [
  { id: "accounts", key: "menu.accounts" },
  { id: "sales", key: "menu.sales" },
  { id: "purchases", key: "menu.purchases" },
  { id: "inventory", key: "menu.inventory" },
  { id: "reports", key: "menu.reports" },
  { id: "admin", key: "menu.admin" },
];

export function Shell() {
  const { t, toggleLang } = useI18n();
  const { logout } = useSession();
  const { username, client, can, me } = useActiveSession();
  const [tabs, setTabs] = useState<string[]>([]);
  const [active, setActive] = useState<string | null>(null);
  const [openMenu, setOpenMenu] = useState<string | null>(null);
  const [about, setAbout] = useState(false);
  const menubar = useRef<HTMLDivElement>(null);
  const screens = allScreens().filter((s) => !s.permission || can(s.permission));

  useEffect(() => {
    if (!openMenu) return;
    const close = (e: MouseEvent) => {
      if (!menubar.current?.contains(e.target as Node)) setOpenMenu(null);
    };
    const esc = (e: KeyboardEvent) => e.key === "Escape" && setOpenMenu(null);
    document.addEventListener("mousedown", close);
    document.addEventListener("keydown", esc);
    return () => {
      document.removeEventListener("mousedown", close);
      document.removeEventListener("keydown", esc);
    };
  }, [openMenu]);

  function open(id: string) {
    setOpenMenu(null);
    setTabs((cur) => (cur.includes(id) ? cur : [...cur, id]));
    setActive(id);
  }

  function close(id: string) {
    setTabs((cur) => {
      const i = cur.indexOf(id);
      const next = cur.filter((x) => x !== id);
      if (active === id) setActive(next[Math.min(i, next.length - 1)] ?? null);
      return next;
    });
  }

  return (
    <div className="shell">
      <div className="menubar" role="menubar" ref={menubar}>
        <span className="brand">{t("app.name")}</span>
        <MenuButton label={t("menu.file")} id="file" openMenu={openMenu} setOpenMenu={setOpenMenu}>
          <button role="menuitem" onClick={() => logout()}>
            <LogOut size={15} aria-hidden /> {t("shell.logout")}
          </button>
        </MenuButton>
        {MENUS.filter((m) => screens.some((s) => s.menu === m.id)).map((m) => (
          <MenuButton key={m.id} label={t(m.key)} id={m.id} openMenu={openMenu} setOpenMenu={setOpenMenu}>
            {screens
              .filter((s) => s.menu === m.id)
              .map((s) => (
                <button key={s.id} role="menuitem" onClick={() => open(s.id)}>
                  <s.icon size={15} aria-hidden /> {t(s.titleKey)}
                </button>
              ))}
          </MenuButton>
        ))}
        <MenuButton label={t("menu.help")} id="help" openMenu={openMenu} setOpenMenu={setOpenMenu}>
          <button
            role="menuitem"
            onClick={() => {
              setOpenMenu(null);
              setAbout(true);
            }}
          >
            <Info size={15} aria-hidden /> {t("menu.about")}
          </button>
        </MenuButton>
      </div>

      <div className="toolbar" role="toolbar">
        {screens
          .filter((s) => s.toolbar)
          .map((s) => (
            <button key={s.id} className="tool" onClick={() => open(s.id)} title={t(s.titleKey)}>
              <s.icon size={26} strokeWidth={1.6} aria-hidden />
              <span>{t(s.titleKey)}</span>
            </button>
          ))}
        <span className="toolbar-spacer" />
        <button className="tool" onClick={toggleLang} title={t("lang.toggle")}>
          <Languages size={26} strokeWidth={1.6} aria-hidden />
          <span>{t("lang.toggle")}</span>
        </button>
        <button className="tool" onClick={() => logout()} title={t("shell.logout")}>
          <LogOut size={26} strokeWidth={1.6} aria-hidden />
          <span>{t("shell.logout")}</span>
        </button>
      </div>

      {tabs.length > 0 && (
        <div className="tabs" role="tablist">
          {tabs.map((id) => {
            const s = getScreen(id);
            if (!s) return null;
            return (
              <div key={id} className={`tab${id === active ? " active" : ""}`}>
                <button role="tab" aria-selected={id === active} onClick={() => setActive(id)}>
                  <s.icon size={14} aria-hidden /> {t(s.titleKey)}
                </button>
                <button className="tab-close" aria-label={`${t("shell.closeTab")}: ${t(s.titleKey)}`} onClick={() => close(id)}>
                  <X size={13} aria-hidden />
                </button>
              </div>
            );
          })}
        </div>
      )}

      <main className="workspace">
        {tabs.length === 0 && <p className="welcome">{t("shell.welcome")}</p>}
        {/* Every open tab stays mounted so its unsaved input survives switching tabs. */}
        {tabs.map((id) => {
          const s = getScreen(id);
          if (!s) return null;
          const Screen = s.component;
          return (
            <section key={id} role="tabpanel" hidden={id !== active} className="screen" aria-label={t(s.titleKey)}>
              <Screen />
            </section>
          );
        })}
      </main>

      <footer className="statusbar">
        <span>
          {t("shell.user")}: <b>{me.username ?? username}</b>
          {me.role && <> ({roleName(me.role, t)})</>}
        </span>
        <span>
          {t("shell.server")}: <bdi dir="ltr">{client.baseUrl}</bdi>
        </span>
        <span className="ok">● {t("shell.connected")}</span>
      </footer>

      {about && (
        <div className="modal-backdrop" onClick={() => setAbout(false)}>
          <div className="modal" role="dialog" aria-label={t("menu.about")} onClick={(e) => e.stopPropagation()}>
            <p>{t("about.text")}</p>
            <button className="btn" onClick={() => setAbout(false)}>
              {t("common.close")}
            </button>
          </div>
        </div>
      )}
    </div>
  );
}

function MenuButton(props: {
  label: string;
  id: string;
  openMenu: string | null;
  setOpenMenu: (id: string | null) => void;
  children: React.ReactNode;
}) {
  const isOpen = props.openMenu === props.id;
  return (
    <div className="menu">
      <button
        aria-haspopup="menu"
        aria-expanded={isOpen}
        onClick={() => props.setOpenMenu(isOpen ? null : props.id)}
        onMouseEnter={() => props.openMenu && props.setOpenMenu(props.id)}
      >
        {props.label}
      </button>
      {isOpen && (
        <div className="menu-list" role="menu">
          {props.children}
        </div>
      )}
    </div>
  );
}
