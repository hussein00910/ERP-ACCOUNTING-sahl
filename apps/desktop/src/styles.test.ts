import { readFileSync, readdirSync } from "node:fs";
import { join } from "node:path";
import { describe, expect, it } from "vitest";

function cssFiles(dir: string): string[] {
  return readdirSync(dir, { withFileTypes: true }).flatMap((e) =>
    e.isDirectory() ? cssFiles(join(dir, e.name)) : e.name.endsWith(".css") ? [join(dir, e.name)] : [],
  );
}

describe("CSS", () => {
  it("uses logical properties only, so RTL and LTR share one stylesheet", () => {
    const files = cssFiles(join(import.meta.dirname));
    expect(files.length).toBeGreaterThan(0);
    for (const f of files) {
      const css = readFileSync(f, "utf8").replace(/\/\*[\s\S]*?\*\//g, "");
      expect(css, f).not.toMatch(/(?<![\w-])(left|right)\s*:/);
      expect(css, f).not.toMatch(/(margin|padding|border)-(left|right)/);
      expect(css, f).not.toMatch(/text-align\s*:\s*(left|right)/);
      expect(css, f).not.toMatch(/float\s*:\s*(left|right)/);
    }
  });
});
