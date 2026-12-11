import { describe, expect, it } from "vitest";
import { translate } from "../i18n/I18n";
import { ApiError } from "./client";
import { errorText } from "./errors";

const tAr = (k: Parameters<typeof translate>[1]) => translate("ar", k);
const tEn = (k: Parameters<typeof translate>[1]) => translate("en", k);

describe("errorText", () => {
  it("uses the server Arabic message in Arabic and the code map in English", () => {
    const e = new ApiError(409, "duplicate_code", "رمز الحساب مستخدم من قبل");
    expect(errorText(e, "ar", tAr)).toBe("رمز الحساب مستخدم من قبل");
    expect(errorText(e, "en", tEn)).toBe("This account code is already used");
  });
  it("handles network and unknown errors", () => {
    expect(errorText(new ApiError(0, "network", null), "ar", tAr)).toBe(translate("ar", "error.network"));
    expect(errorText(new Error("x"), "en", tEn)).toBe(translate("en", "error.unknown"));
    expect(errorText(new ApiError(422, "weird", "رسالة"), "en", tEn)).toBe("رسالة");
  });
});
