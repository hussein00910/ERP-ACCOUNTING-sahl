import { useCallback, useEffect, useMemo, useRef, useState, type KeyboardEvent } from "react";
import { ChevronDown, ChevronLeft, ChevronRight, FolderPlus, ListCollapse, ListTree, Plus, RefreshCw } from "lucide-react";
import type { Account } from "../../api/client";
import { errorText } from "../../api/errors";
import { useI18n } from "../../i18n/I18n";
import { useActiveSession } from "../../session/Session";
import { CreateAccountDialog } from "./CreateAccountDialog";
import { buildTree, filterTree, groupCodes, visibleRows, type TreeNode } from "./tree";

type Load = { state: "loading" } | { state: "error"; message: string } | { state: "ready"; accounts: Account[] };

export function ChartScreen() {
  const { t, lang, dir } = useI18n();
  const { client, can } = useActiveSession();
  const [load, setLoad] = useState<Load>({ state: "loading" });
  const [expanded, setExpanded] = useState<Set<string>>(new Set());
  const [selected, setSelected] = useState<string | null>(null);
  const [query, setQuery] = useState("");
  const [creating, setCreating] = useState<{ parent: Account | null } | null>(null);
  // The last created account, shown as a confirmation in the current language.
  const [flash, setFlash] = useState<Account | null>(null);
  const treeRef = useRef<HTMLUListElement>(null);
  const canWrite = can("accounts.write");

  const reload = useCallback(async () => {
    setLoad((cur) => (cur.state === "ready" ? cur : { state: "loading" }));
    try {
      const accounts = await client.listAccounts();
      setLoad({ state: "ready", accounts });
      return accounts;
    } catch (err) {
      setLoad({ state: "error", message: errorText(err, lang, t) });
      return null;
    }
  }, [client, lang, t]);

  useEffect(() => {
    let alive = true;
    client.listAccounts().then(
      (accounts) => {
        if (!alive) return;
        setLoad({ state: "ready", accounts });
        // Open the top level on first load so the main groups are visible.
        setExpanded(new Set(accounts.filter((a) => a.parent_code === null).map((a) => a.code)));
      },
      (err) => alive && setLoad({ state: "error", message: errorText(err, lang, t) }),
    );
    return () => {
      alive = false;
    };
    // Load once per mount; later loads go through `reload`.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [client]);

  const accounts = useMemo(() => (load.state === "ready" ? load.accounts : []), [load]);
  const byCode = useMemo(() => new Map(accounts.map((a) => [a.code, a])), [accounts]);
  const roots = useMemo(() => buildTree(accounts), [accounts]);
  const filtered = useMemo(() => filterTree(roots, query), [roots, query]);
  // While searching, the tree shows every ancestor of a match and cannot be folded:
  // toggles are ignored so they do not silently change the layout restored after the search.
  const searching = !!query.trim();
  const effectiveExpanded = searching ? filtered.expand : expanded;
  const rows = useMemo(() => visibleRows(filtered.roots, effectiveExpanded), [filtered, effectiveExpanded]);
  const current = selected ? byCode.get(selected) ?? null : null;

  function toggle(code: string, open?: boolean) {
    if (searching) return;
    setExpanded((cur) => {
      const next = new Set(cur);
      const shouldOpen = open ?? !next.has(code);
      if (shouldOpen) next.add(code);
      else next.delete(code);
      return next;
    });
  }

  function onTreeKey(e: KeyboardEvent<HTMLUListElement>) {
    if (rows.length === 0) return;
    const i = Math.max(0, rows.findIndex((r) => r.account.code === selected));
    const node = rows[i]!;
    const forward = dir === "rtl" ? "ArrowLeft" : "ArrowRight";
    const back = dir === "rtl" ? "ArrowRight" : "ArrowLeft";
    let handled = true;
    if (e.key === "ArrowDown") setSelected(rows[Math.min(i + 1, rows.length - 1)]!.account.code);
    else if (e.key === "ArrowUp") setSelected(rows[Math.max(i - 1, 0)]!.account.code);
    else if (e.key === "Home") setSelected(rows[0]!.account.code);
    else if (e.key === "End") setSelected(rows[rows.length - 1]!.account.code);
    else if (e.key === forward) {
      if (node.children.length > 0 && !effectiveExpanded.has(node.account.code)) toggle(node.account.code, true);
      else if (node.children.length > 0) setSelected(node.children[0]!.account.code);
    } else if (e.key === back) {
      if (!searching && node.children.length > 0 && effectiveExpanded.has(node.account.code)) toggle(node.account.code, false);
      else if (node.account.parent_code) setSelected(node.account.parent_code);
    } else if (e.key === "Enter" && node.children.length > 0 && !searching) toggle(node.account.code);
    else handled = false;
    if (handled) e.preventDefault();
  }

  // Keep the selected row in view during keyboard navigation.
  useEffect(() => {
    if (!selected) return;
    const el = treeRef.current?.querySelector(`[data-code="${CSS.escape(selected)}"]`);
    (el as HTMLElement | null)?.scrollIntoView?.({ block: "nearest" });
  }, [selected]);

  async function onCreated(created: Account) {
    setCreating(null);
    await reload();
    if (created.parent_code) {
      // Reveal the new account: open every ancestor.
      setExpanded((cur) => {
        const next = new Set(cur);
        for (let p: string | null = created.parent_code; p; p = byCode.get(p)?.parent_code ?? null) next.add(p);
        return next;
      });
    }
    setQuery("");
    setSelected(created.code);
    setFlash(created);
  }

  const childParent = current && !current.postable ? current : null;
  const Twisty = dir === "rtl" ? ChevronLeft : ChevronRight;

  return (
    <div className="chart">
      <div className="chart-bar">
        <button className="btn" onClick={() => setCreating({ parent: null })} disabled={!canWrite || load.state !== "ready"} title={canWrite ? undefined : t("chart.noWrite")}>
          <Plus size={16} aria-hidden /> {t("chart.new")}
        </button>
        <button className="btn" onClick={() => setCreating({ parent: childParent })} disabled={!canWrite || !childParent} title={canWrite ? undefined : t("chart.noWrite")}>
          <FolderPlus size={16} aria-hidden /> {t("chart.newChild")}
        </button>
        <button className="btn" onClick={() => setExpanded(groupCodes(roots))} disabled={!!query.trim()}>
          <ListTree size={16} aria-hidden /> {t("chart.expandAll")}
        </button>
        <button className="btn" onClick={() => setExpanded(new Set())} disabled={!!query.trim()}>
          <ListCollapse size={16} aria-hidden /> {t("chart.collapseAll")}
        </button>
        <button className="btn" onClick={() => void reload()}>
          <RefreshCw size={16} aria-hidden /> {t("common.refresh")}
        </button>
        <input type="search" placeholder={t("chart.filter")} aria-label={t("chart.filter")} value={query} onChange={(e) => setQuery(e.target.value)} />
        {flash && (
          <span className="success" role="status">
            {t("chart.created")}: {flash.code} — {flash.name_ar}
          </span>
        )}
        <span className="count">
          {t("chart.count")}: {accounts.length}
        </span>
      </div>

      <div className="tree">
        {load.state === "loading" && <p className="empty">{t("app.loading")}</p>}
        {load.state === "error" && (
          <div className="empty">
            <p className="error" role="alert">
              {load.message}
            </p>
            <button className="btn" onClick={() => void reload()}>
              {t("common.retry")}
            </button>
          </div>
        )}
        {load.state === "ready" && accounts.length === 0 && <p className="empty">{t("chart.empty")}</p>}
        {load.state === "ready" && accounts.length > 0 && rows.length === 0 && <p className="empty">{t("chart.noMatch")}</p>}
        {rows.length > 0 && (
          <ul role="tree" aria-label={t("screen.chart")} tabIndex={0} ref={treeRef} onKeyDown={onTreeKey}>
            {rows.map((n) => (
              <Row
                key={n.account.code}
                node={n}
                open={effectiveExpanded.has(n.account.code)}
                selected={n.account.code === selected}
                onSelect={() => setSelected(n.account.code)}
                onToggle={() => toggle(n.account.code)}
                Twisty={Twisty}
              />
            ))}
          </ul>
        )}
      </div>

      <aside className="details" aria-label={t("chart.details")}>
        {current ? <Details account={current} parent={current.parent_code ? byCode.get(current.parent_code) ?? null : null} /> : <p className="hint">{t("chart.selectHint")}</p>}
      </aside>

      {creating && (
        <CreateAccountDialog accounts={accounts} parent={creating.parent} onCancel={() => setCreating(null)} onCreated={(a) => void onCreated(a)} />
      )}
    </div>
  );
}

function Row(props: { node: TreeNode; open: boolean; selected: boolean; onSelect: () => void; onToggle: () => void; Twisty: typeof ChevronLeft }) {
  const { t, lang } = useI18n();
  const { node, open, selected } = props;
  const a = node.account;
  const hasKids = node.children.length > 0;
  const name = lang === "en" && a.name_en ? a.name_en : a.name_ar;
  return (
    <li
      role="treeitem"
      aria-level={node.depth + 1}
      aria-selected={selected}
      aria-expanded={hasKids ? open : undefined}
      data-code={a.code}
    >
      <div
        className={`tree-row${selected ? " selected" : ""}${a.active ? "" : " inactive"}`}
        style={{ paddingInlineStart: 8 + node.depth * 20 }}
        onClick={props.onSelect}
        onDoubleClick={hasKids ? props.onToggle : undefined}
      >
        <span
          className="twisty"
          onClick={(e) => {
            if (!hasKids) return;
            e.stopPropagation();
            props.onToggle();
          }}
          aria-hidden
        >
          {hasKids ? open ? <ChevronDown size={15} /> : <props.Twisty size={15} /> : null}
        </span>
        <span className="code">{a.code}</span>
        <span className="name">{name}</span>
        {!a.postable && <span className="badge group">{t("chart.group")}</span>}
        {!a.active && <span className="badge">{t("chart.inactive")}</span>}
      </div>
    </li>
  );
}

function Details({ account: a, parent }: { account: Account; parent: Account | null }) {
  const { t } = useI18n();
  return (
    <>
      <h3>
        <bdi>{a.code}</bdi> — {a.name_ar}
      </h3>
      <dl>
        <dt>{t("chart.code")}</dt>
        <dd>
          <bdi dir="ltr">{a.code}</bdi>
        </dd>
        <dt>{t("chart.nameAr")}</dt>
        <dd>{a.name_ar}</dd>
        <dt>{t("chart.nameEn")}</dt>
        <dd>{a.name_en ? <bdi dir="ltr">{a.name_en}</bdi> : "—"}</dd>
        <dt>{t("chart.kind")}</dt>
        <dd>{t(`kind.${a.kind}`)}</dd>
        <dt>{t("chart.type")}</dt>
        <dd>{a.postable ? t("chart.postable") : t("chart.group")}</dd>
        <dt>{t("chart.parent")}</dt>
        <dd>{parent ? `${parent.code} — ${parent.name_ar}` : t("chart.noParent")}</dd>
        <dt>{t("chart.status")}</dt>
        <dd>{a.active ? t("chart.active") : t("chart.inactive")}</dd>
      </dl>
    </>
  );
}
