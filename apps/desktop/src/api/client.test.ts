import { describe, expect, it, vi } from "vitest";
import { ApiClient, ApiError, normalizeBaseUrl, type FetchFn } from "./client";

function json(status: number, body: unknown, headers: Record<string, string> = {}): Response {
  return new Response(JSON.stringify(body), { status, headers: { "Content-Type": "application/json", ...headers } });
}

describe("normalizeBaseUrl", () => {
  it("accepts http(s) and trims slashes", () => {
    expect(normalizeBaseUrl(" http://127.0.0.1:8080/ ")).toBe("http://127.0.0.1:8080");
    expect(normalizeBaseUrl("https://erp.local")).toBe("https://erp.local");
  });
  it.each(["", "127.0.0.1:8080", "ftp://x", "http://", "http:// x"])("rejects %s", (v) => {
    expect(normalizeBaseUrl(v)).toBeNull();
  });
});

describe("ApiClient", () => {
  it("logs in, keeps the token in memory and sends it as Bearer", async () => {
    const fetch = vi.fn<FetchFn>()
      .mockResolvedValueOnce(json(200, { token: "abc" }))
      .mockResolvedValueOnce(json(200, []));
    const c = new ApiClient({ baseUrl: "http://s", fetch });
    await c.login("admin", "pw");
    await c.listAccounts();
    const [url, init] = fetch.mock.calls[1]!;
    expect(url).toBe("http://s/accounts");
    expect((init!.headers as Record<string, string>).Authorization).toBe("Bearer abc");
    expect(localStorage.length).toBe(0);
    // The login request itself never carries a token.
    expect((fetch.mock.calls[0]![1]!.headers as Record<string, string>).Authorization).toBeUndefined();
  });

  it("maps server errors to ApiError with code and Arabic message", async () => {
    const fetch = vi.fn<FetchFn>().mockResolvedValue(json(409, { code: "duplicate_code", message_ar: "رمز مكرر" }));
    const c = new ApiClient({ baseUrl: "http://s", fetch });
    await expect(c.createAccount({ code: "1", name_ar: "x", kind: "asset" })).rejects.toMatchObject({
      status: 409,
      code: "duplicate_code",
      messageAr: "رمز مكرر",
    });
  });

  it("calls onUnauthorized and drops the token on 401, except on login", async () => {
    const onUnauthorized = vi.fn();
    const fetch = vi.fn<FetchFn>()
      .mockResolvedValueOnce(json(401, { code: "unauthorized" }))
      .mockResolvedValueOnce(json(200, { token: "t" }))
      .mockResolvedValueOnce(json(401, { code: "unauthorized" }));
    const c = new ApiClient({ baseUrl: "http://s", fetch, onUnauthorized });
    await expect(c.login("a", "b")).rejects.toBeInstanceOf(ApiError);
    expect(onUnauthorized).not.toHaveBeenCalled();
    await c.login("a", "b");
    await expect(c.me()).rejects.toBeInstanceOf(ApiError);
    expect(onUnauthorized).toHaveBeenCalledOnce();
    expect(c.hasToken()).toBe(false);
  });

  it("reports network failures as status 0", async () => {
    const c = new ApiClient({ baseUrl: "http://s", fetch: vi.fn<FetchFn>().mockRejectedValue(new TypeError("x")) });
    await expect(c.me()).rejects.toMatchObject({ status: 0, code: "network" });
  });

  it("keeps a generic code when the error body is not JSON", async () => {
    const c = new ApiClient({ baseUrl: "http://s", fetch: vi.fn<FetchFn>().mockResolvedValue(new Response("boom", { status: 502 })) });
    await expect(c.me()).rejects.toMatchObject({ status: 502, code: "http_502", messageAr: null });
  });

  it("downloads blobs with the server file name", async () => {
    const fetch = vi.fn<FetchFn>().mockResolvedValue(
      new Response("PDF", { status: 200, headers: { "Content-Disposition": 'attachment; filename="trial-balance-all.pdf"' } }),
    );
    const c = new ApiClient({ baseUrl: "http://s", fetch });
    const { blob, filename } = await c.requestBlob("/reports/trial-balance?format=pdf");
    expect(filename).toBe("trial-balance-all.pdf");
    expect(await blob.text()).toBe("PDF");
  });

  it("builds trial balance URLs with only the parameters given", async () => {
    const fetch = vi.fn<FetchFn>().mockImplementation(async () =>
      json(200, { as_of: null, branch_id: null, rows: [], total_debit: "0.00", total_credit: "0.00", balanced: true }),
    );
    const c = new ApiClient({ baseUrl: "http://s", fetch });
    await c.trialBalance();
    await c.trialBalance("2026-12-31");
    await c.trialBalanceFile("xlsx", "en");
    await c.trialBalanceFile("pdf", "ar", "2026-01-31");
    expect(fetch.mock.calls.map((x) => x[0])).toEqual([
      "http://s/reports/trial-balance",
      "http://s/reports/trial-balance?as_of=2026-12-31",
      "http://s/reports/trial-balance?format=xlsx&lang=en",
      "http://s/reports/trial-balance?as_of=2026-01-31&format=pdf&lang=ar",
    ]);
  });
});
