/**
 * Hands a downloaded file to the user through a temporary object URL.
 * In the browser and the Vite dev server this opens the normal "save" flow.
 * The Tauri build (task 6) replaces this with a native save dialog.
 */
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
