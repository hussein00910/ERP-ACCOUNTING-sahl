import { LoginScreen } from "./session/LoginScreen";
import { useSession } from "./session/Session";
import { Shell } from "./shell/Shell";

export function App() {
  const { session } = useSession();
  // Keying the shell by session drops every open screen and its state on logout,
  // so nothing from one user is ever shown to the next.
  return session ? <Shell key={session.me.id + ":" + session.client.baseUrl} /> : <LoginScreen />;
}
