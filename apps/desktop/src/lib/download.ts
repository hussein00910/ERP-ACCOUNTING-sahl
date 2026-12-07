import type { FetchFn } from "../api/client";

/** True inside the Tauri desktop app, false in a browser or the test runner. */
export function isDesktop(): boolean {
  return typeof window !== "undefined" && "__TAURI_INTERNALS__" in window;
}

/**
 * In the desktop app, requests go through Tauri's HTTP plugin (Rust), which is
 * not bound by the browser's CORS rules; erp-server sends no CORS headers.
 * In a browser there is nothing to replace, so this is undefined.
 */
export async function desktopFetch(): Promise<FetchFn | undefined> {
  if (!isDesktop()) return undefined;
  const { fetch } = await import("@tauri-apps/plugin-http");
  return (input, init) => fetch(input, init);
}

/** Hands a file to the browser's own download flow through a temporary object URL. */
export function saveBlob(blob: Blob, filename: string): void {
  const url = URL.createObjectURL(blob);
  const a = document.createElement("a");
  a.href = url;
  a.download = filename;
  a.rel = "noopener";
  document.body.appendChild(a);
  a.click();
  a.remove();
  // Give the browser time to start the download before the URL is freed.
  setTimeout(() => URL.revokeObjectURL(url), 30_000);
}

const FILTERS: Record<string, { name: string; extensions: string[] }> = {
  pdf: { name: "PDF", extensions: ["pdf"] },
  xlsx: { name: "Excel", extensions: ["xlsx"] },
};

/**
 * Saves a downloaded file. The desktop app asks where with the system's
 * "Save as" dialog; a browser uses its download flow. Returns where the file
 * went (a full path on the desktop, the file name in a browser), or null when
 * the user cancelled the dialog.
 */
export async function saveFile(blob: Blob, filename: string, title: string): Promise<string | null> {
  if (!isDesktop()) {
    saveBlob(blob, filename);
    return filename;
  }
  const [{ save }, { writeFile }] = await Promise.all([import("@tauri-apps/plugin-dialog"), import("@tauri-apps/plugin-fs")]);
  const ext = filename.split(".").pop()?.toLowerCase() ?? "";
  const filter = FILTERS[ext];
  const path = await save({ title, defaultPath: filename, filters: filter ? [filter] : undefined });
  if (!path) return null;
  await writeFile(path, new Uint8Array(await blob.arrayBuffer()));
  return path;
}
