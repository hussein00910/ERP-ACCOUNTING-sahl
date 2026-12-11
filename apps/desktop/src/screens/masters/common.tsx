import type { ReactNode } from "react";
import { CheckCircle2 } from "lucide-react";

/** Error and success lines shared by the master-data screens. */
export function Feedback({ error, done }: { error: string | null; done: string | null }) {
  return (
    <>
      {error && (
        <p className="error pad" role="alert">
          {error}
        </p>
      )}
      {done && (
        <div className="posted" role="status">
          <CheckCircle2 size={18} aria-hidden /> {done}
        </div>
      )}
    </>
  );
}

/** A labelled input row inside a dialog, with its error under it. */
export function Field({ label, error, children }: { label: string; error?: string | false; children: ReactNode }) {
  return (
    <label className="field">
      <span>{label}</span>
      {children}
      {error && <span className="error small">{error}</span>}
    </label>
  );
}

/** Case-insensitive match of `needle` against any of the texts. */
export const matches = (needle: string, ...texts: (string | null)[]) => {
  const n = needle.trim().toLowerCase();
  return n === "" || texts.some((x) => x?.toLowerCase().includes(n));
};
