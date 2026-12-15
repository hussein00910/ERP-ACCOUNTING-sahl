import { createContext, useCallback, useContext, useMemo, useRef, useState, type ReactNode } from "react";
import { ApiClient, type FetchFn, type Me } from "../api/client";

export interface Session {
  client: ApiClient;
  username: string;
  me: Me;
}

export type LogoutReason = "user" | "expired";

interface SessionValue {
  session: Session | null;
  /** Why the last session ended, so the login screen can say so. Cleared on the next login. */
  endedReason: LogoutReason | null;
  login: (baseUrl: string, username: string, password: string) => Promise<void>;
  logout: (reason?: LogoutReason) => void;
}

const SessionContext = createContext<SessionValue | null>(null);

const SERVER_KEY = "erp.server";
export const DEFAULT_SERVER = "http://127.0.0.1:8080";

export function savedServer(): string {
  try {
    return localStorage.getItem(SERVER_KEY) ?? DEFAULT_SERVER;
  } catch {
    return DEFAULT_SERVER;
  }
}

export function SessionProvider({ children, fetch }: { children: ReactNode; fetch?: FetchFn }) {
  const [session, setSession] = useState<Session | null>(null);
  const [endedReason, setEndedReason] = useState<LogoutReason | null>(null);
  // Each login gets a generation number so a 401 from an old client cannot end a newer session.
  const generation = useRef(0);

  const logout = useCallback((reason: LogoutReason = "user") => {
    generation.current += 1;
    setSession((current) => {
      current?.client.setToken(null);
      return null;
    });
    setEndedReason(reason);
  }, []);

  const login = useCallback(
    async (baseUrl: string, username: string, password: string) => {
      const gen = ++generation.current;
      const client = new ApiClient({
        baseUrl,
        fetch,
        onUnauthorized: () => {
          if (generation.current === gen) logout("expired");
        },
      });
      await client.login(username, password);
      const me = await client.me();
      if (generation.current !== gen) return;
      try {
        localStorage.setItem(SERVER_KEY, baseUrl);
      } catch {
        // Not fatal: the address is only a convenience for the next start.
      }
      setEndedReason(null);
      setSession({ client, username, me });
    },
    [fetch, logout],
  );

  const value = useMemo(() => ({ session, endedReason, login, logout }), [session, endedReason, login, logout]);
  return <SessionContext.Provider value={value}>{children}</SessionContext.Provider>;
}

export function useSession(): SessionValue {
  const ctx = useContext(SessionContext);
  if (!ctx) throw new Error("useSession outside SessionProvider");
  return ctx;
}

/** For screens rendered inside the shell, where a session always exists. */
export function useActiveSession(): Session & { can: (perm: string) => boolean } {
  const { session } = useSession();
  if (!session) throw new Error("useActiveSession without a session");
  return { ...session, can: (perm) => session.me.permissions.includes(perm) };
}
