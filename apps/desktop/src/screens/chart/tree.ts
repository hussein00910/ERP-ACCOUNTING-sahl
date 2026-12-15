import type { Account } from "../../api/client";

export interface TreeNode {
  account: Account;
  children: TreeNode[];
  depth: number;
}

/** Builds the forest from the flat list (already sorted by code). Orphans whose parent is missing become roots. */
export function buildTree(accounts: readonly Account[]): TreeNode[] {
  const byCode = new Map<string, TreeNode>();
  for (const a of accounts) byCode.set(a.code, { account: a, children: [], depth: 0 });
  const roots: TreeNode[] = [];
  for (const a of accounts) {
    const node = byCode.get(a.code)!;
    const parent = a.parent_code ? byCode.get(a.parent_code) : undefined;
    if (parent) parent.children.push(node);
    else roots.push(node);
  }
  const setDepth = (nodes: TreeNode[], depth: number) => {
    for (const n of nodes) {
      n.depth = depth;
      setDepth(n.children, depth + 1);
    }
  };
  setDepth(roots, 0);
  return roots;
}

function norm(s: string): string {
  // Fold Arabic letter variants so "اصول" finds "أصول".
  return s
    .toLowerCase()
    .replace(/[أإآ]/g, "ا")
    .replace(/ى/g, "ي")
    .replace(/ة/g, "ه")
    .replace(/[ً-ْ]/g, "");
}

export function matches(a: Account, query: string): boolean {
  const q = norm(query.trim());
  if (!q) return true;
  return a.code.toLowerCase().startsWith(q) || norm(a.name_ar).includes(q) || norm(a.name_en ?? "").includes(q);
}

/** Keeps nodes that match and every ancestor of a match. Returns the codes that must be expanded to show them. */
export function filterTree(roots: TreeNode[], query: string): { roots: TreeNode[]; expand: Set<string> } {
  const expand = new Set<string>();
  if (!query.trim()) return { roots, expand };
  const walk = (nodes: TreeNode[]): TreeNode[] => {
    const out: TreeNode[] = [];
    for (const n of nodes) {
      const kids = walk(n.children);
      if (kids.length > 0) expand.add(n.account.code);
      if (kids.length > 0 || matches(n.account, query)) out.push({ ...n, children: kids });
    }
    return out;
  };
  return { roots: walk(roots), expand };
}

/** The visible rows in display order, given which groups are expanded. */
export function visibleRows(roots: TreeNode[], expanded: ReadonlySet<string>): TreeNode[] {
  const out: TreeNode[] = [];
  const walk = (nodes: TreeNode[]) => {
    for (const n of nodes) {
      out.push(n);
      if (n.children.length > 0 && expanded.has(n.account.code)) walk(n.children);
    }
  };
  walk(roots);
  return out;
}

/** Every code that has children, for "expand all". */
export function groupCodes(roots: TreeNode[]): Set<string> {
  const out = new Set<string>();
  const walk = (nodes: TreeNode[]) => {
    for (const n of nodes) {
      if (n.children.length > 0) out.add(n.account.code);
      walk(n.children);
    }
  };
  walk(roots);
  return out;
}

/**
 * Suggests the next free code: under a parent, the parent's code followed by the next
 * number after its last numeric child (1 → 11, 12; 11 → 1101 when children are 4 digits).
 * At the top level, the next single digit. Returns "" when nothing sensible fits.
 */
export function suggestCode(accounts: readonly Account[], parentCode: string | null): string {
  const taken = new Set(accounts.map((a) => a.code));
  const siblings = accounts.filter((a) => a.parent_code === parentCode).map((a) => a.code);
  const prefix = parentCode ?? "";
  const numeric = siblings.filter((c) => c.startsWith(prefix) && /^\d+$/.test(c.slice(prefix.length)) && c.length > prefix.length);
  if (numeric.length > 0) {
    const width = Math.max(...numeric.map((c) => c.length - prefix.length));
    const last = numeric.map((c) => BigInt(c.slice(prefix.length))).reduce((a, b) => (a > b ? a : b));
    for (let next = last + 1n; next.toString().length <= width; next++) {
      const code = prefix + next.toString().padStart(width, "0");
      if (!taken.has(code)) return code;
    }
    return "";
  }
  if (parentCode !== null && !/^\d+$/.test(parentCode)) return "";
  const width = parentCode === null ? 1 : parentCode.length >= 2 ? 2 : 1;
  for (let i = 1; i < 10 ** width; i++) {
    const code = prefix + String(i).padStart(width, "0");
    if (!taken.has(code)) return code;
  }
  return "";
}
