import { useCallback, useEffect, useRef, useState } from "react";
import type { Overview } from "../gen/openwrt_mgmt/portal/v1/portal_pb";
import * as api from "./api";
import { Devices } from "./Devices";
import { Login } from "./Login";
import { Sites } from "./Sites";

const POLL_MS = 5000;

/** Runs a change, then shows its result. False if it failed. */
export type Act = (change: () => Promise<unknown>) => Promise<boolean>;

export function App() {
  const [loggedOut, setLoggedOut] = useState(false);
  if (loggedOut) return <Login onDone={() => setLoggedOut(false)} />;
  return <Portal onLoggedOut={() => setLoggedOut(true)} />;
}

function Portal({ onLoggedOut }: { onLoggedOut: () => void }) {
  const [overview, setOverview] = useState<Overview>();
  const [loadError, setLoadError] = useState("");
  const [actError, setActError] = useState("");
  const latest = useRef(0);
  const loggedOut = useRef(onLoggedOut);
  loggedOut.current = onLoggedOut;

  const refresh = useCallback(async () => {
    // A slow answer must not replace a newer one.
    latest.current += 1;
    const request = latest.current;
    try {
      const result = await api.overview();
      if (request !== latest.current) return;
      setOverview(result);
      setLoadError("");
    } catch (e) {
      if (request !== latest.current) return;
      if (e instanceof api.LoggedOut) loggedOut.current();
      else setLoadError((e as Error).message);
    }
  }, []);

  useEffect(() => {
    refresh();
    const timer = setInterval(refresh, POLL_MS);
    return () => {
      clearInterval(timer);
      latest.current += 1;
    };
  }, [refresh]);

  const act: Act = async (change) => {
    setActError("");
    try {
      await change();
      await refresh();
      return true;
    } catch (e) {
      if (e instanceof api.LoggedOut) loggedOut.current();
      else setActError((e as Error).message);
      return false;
    }
  };

  return (
    <main>
      <h1>Routers</h1>
      {[loadError, actError].filter(Boolean).map((error) => (
        <p key={error} className="bad" role="alert">
          {error}
        </p>
      ))}
      {overview && (
        <>
          <Devices devices={overview.devices} act={act} />
          <Sites sites={overview.sites} act={act} />
        </>
      )}
    </main>
  );
}
