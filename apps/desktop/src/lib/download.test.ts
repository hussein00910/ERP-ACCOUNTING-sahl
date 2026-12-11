import { afterEach, describe, expect, it, vi } from "vitest";

const save = vi.fn();
const writeFile = vi.fn();
const httpFetch = vi.fn();
vi.mock("@tauri-apps/plugin-dialog", () => ({ save }));
vi.mock("@tauri-apps/plugin-fs", () => ({ writeFile }));
vi.mock("@tauri-apps/plugin-http", () => ({ fetch: httpFetch }));

import { desktopFetch, isDesktop, saveFile } from "./download";

function asDesktop() {
  (window as unknown as Record<string, unknown>).__TAURI_INTERNALS__ = {};
}

afterEach(() => {
  delete (window as unknown as Record<string, unknown>).__TAURI_INTERNALS__;
  vi.clearAllMocks();
});

describe("platform helpers", () => {
  it("uses the browser's own fetch and download outside the desktop app", async () => {
    expect(isDesktop()).toBe(false);
    expect(await desktopFetch()).toBeUndefined();
    URL.createObjectURL = vi.fn(() => "blob:x");
    URL.revokeObjectURL = vi.fn();
    const click = vi.spyOn(HTMLAnchorElement.prototype, "click").mockImplementation(() => undefined);
    expect(await saveFile(new Blob(["x"]), "a.pdf", "t")).toBe("a.pdf");
    expect(click).toHaveBeenCalledOnce();
    expect(save).not.toHaveBeenCalled();
  });

  it("routes requests through Tauri's HTTP plugin in the desktop app", async () => {
    asDesktop();
    httpFetch.mockResolvedValue(new Response("{}"));
    const f = (await desktopFetch())!;
    await f("http://192.168.1.10:8080/auth/me", { method: "GET" });
    expect(httpFetch).toHaveBeenCalledWith("http://192.168.1.10:8080/auth/me", { method: "GET" });
  });

  it("asks where to save with a native dialog and writes the bytes there", async () => {
    asDesktop();
    save.mockResolvedValue("C:\\Users\\me\\Documents\\trial-balance-all.xlsx");
    const where = await saveFile(new Blob([new Uint8Array([1, 2, 3])]), "trial-balance-all.xlsx", "تصدير Excel");
    expect(save).toHaveBeenCalledWith({
      title: "تصدير Excel",
      defaultPath: "trial-balance-all.xlsx",
      filters: [{ name: "Excel", extensions: ["xlsx"] }],
    });
    expect(writeFile).toHaveBeenCalledOnce();
    const [path, bytes] = writeFile.mock.calls[0]!;
    expect(path).toBe("C:\\Users\\me\\Documents\\trial-balance-all.xlsx");
    expect(Array.from(bytes as Uint8Array)).toEqual([1, 2, 3]);
    expect(where).toBe("C:\\Users\\me\\Documents\\trial-balance-all.xlsx");
  });

  it("writes nothing when the dialog is cancelled", async () => {
    asDesktop();
    save.mockResolvedValue(null);
    expect(await saveFile(new Blob(["x"]), "a.pdf", "t")).toBeNull();
    expect(writeFile).not.toHaveBeenCalled();
  });
});
