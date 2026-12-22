import {
  useCallback,
  useEffect,
  useRef,
  useState,
  useSyncExternalStore,
} from "react";
import {
  type Invitation,
  type Membership,
  type Overview,
  Role,
  type Session,
} from "../gen/openwrt_mgmt/portal/v1/portal_pb";
import "./App.css";
import { type Adding, AddRouter } from "./AddRouter";
import * as api from "./api";
import { Devices } from "./Devices";
import { Login } from "./Login";
import { Router } from "./Router";
import { Settings } from "./Settings";
import { Site as SitePage } from "./Site";
import { Sites } from "./Sites";
import { ErrorNotice, Icon, useAction, useFocusRescue } from "./ui";

const NAME = "openwrt-mgmt";
const POLL_MS = 5000;
const SKELETON_DELAY_MS = 300;
const TITLES = { routers: "Routers", sites: "Sites", settings: "Settings" };

/** Makes a change, then loads its result. Throws if the change failed. */
export type Act = (change: () => Promise<unknown>) => Promise<void>;

export function App() {
  const [session, setSession] = useState<Session>();
  const [error, setError] = useState("");
  const [orgId, setOrgId] = useState(() => localStorage.getItem("org") ?? "");
  // Kept here so that a new token outlives the session it was made in.
  const [adding, setAdding] = useState<Adding>();
  useFocusRescue();

  const load = useCallback(async () => {
    try {
      const session = await api.session();
      setSession(session);
      setError("");
      // Stays there when another one comes first in the list.
      setOrgId((id) => id || String(session.orgs[0]?.id ?? ""));
    } catch (e) {
      setError((e as Error).message);
    }
  }, []);
  useEffect(() => {
    load();
  }, [load]);

  if (!session)
    return (
      <main className="shell-main">
        {error ? <LoadFailed reason={error} retry={load} /> : <Skeleton />}
      </main>
    );
  if (!session.user) return <Login method={session.method} onDone={load} />;

  const org =
    session.orgs.find((o) => String(o.id) === orgId) ?? session.orgs[0];
  if (!org)
    return (
      <main className="shell-main">
        <div className="card empty">
          <h1>No access</h1>
          <p>
            {session.user} does not belong to an organization anymore. Ask an
            admin to add you again.
          </p>
          <button
            type="button"
            className="button"
            onClick={() => api.logout().then(load)}
          >
            Log out
          </button>
        </div>
      </main>
    );
  // Before anything below asks for data.
  api.chooseOrg(org.id);
  return (
    <Portal
      key={org.id}
      session={session}
      org={org}
      onSessionChanged={load}
      onOrg={(id) => {
        localStorage.setItem("org", String(id));
        setOrgId(String(id));
        setAdding(undefined);
        location.hash = "#routers";
      }}
      onLogOut={async () => {
        await api.logout();
        setAdding(undefined);
        await load();
      }}
      adding={adding}
      setAdding={setAdding}
    />
  );
}

function Portal({
  session,
  org,
  onSessionChanged,
  onOrg,
  onLogOut,
  adding,
  setAdding,
}: {
  session: Session;
  org: Membership;
  /** Also if it ended. */
  onSessionChanged: () => void;
  onOrg: (id: bigint) => void;
  onLogOut: () => void;
  adding?: Adding;
  setAdding: (adding?: Adding) => void;
}) {
  const [overview, setOverview] = useState<Overview>();
  const [loadedAt, setLoadedAt] = useState<Date>();
  const [loadError, setLoadError] = useState("");
  const view = useView();
  const latest = useRef(0);
  const settled = useRef(0);
  const loggedOut = useRef(onSessionChanged);
  loggedOut.current = onSessionChanged;

  const refresh = useCallback(async () => {
    // A slow answer must not replace a newer one.
    latest.current += 1;
    const request = latest.current;
    try {
      const result = await api.overview();
      if (request !== latest.current) return;
      settled.current = request;
      setOverview(result);
      setLoadedAt(new Date());
      setLoadError("");
    } catch (e) {
      if (request !== latest.current) return;
      settled.current = request;
      if (e instanceof api.LoggedOut) loggedOut.current();
      else setLoadError((e as Error).message);
    }
  }, []);

  useEffect(() => {
    function poll() {
      // Replacing a request that is still running would starve a slow server.
      if (!document.hidden && settled.current === latest.current) refresh();
    }
    refresh();
    const timer = setInterval(poll, POLL_MS);
    document.addEventListener("visibilitychange", poll);
    return () => {
      clearInterval(timer);
      document.removeEventListener("visibilitychange", poll);
      latest.current += 1;
      settled.current = latest.current;
    };
  }, [refresh]);

  const pending = overview?.devices.filter((d) => !d.approved).length ?? 0;
  const count = pending ? `(${pending}) ` : "";
  const title = `${count}${TITLES[view.page]} · ${NAME}`;
  useEffect(() => {
    document.title = title;
    return () => {
      document.title = NAME;
    };
  }, [title]);

  // biome-ignore lint/correctness/useExhaustiveDependencies: a new view starts at its top
  useEffect(() => {
    // Newer browsers return a promise here, which must not become the cleanup.
    scrollTo(0, 0);
  }, [view.page, view.id]);

  const act: Act = async (change) => {
    try {
      await change();
    } catch (e) {
      if (e instanceof api.LoggedOut) loggedOut.current();
      throw e;
    }
    await refresh();
  };

  function content({ sites, devices, latestAgent }: Overview) {
    if (view.page === "settings" && org.role === Role.ADMIN)
      return (
        <Settings
          session={session}
          org={org}
          act={act}
          onOrgsChanged={onSessionChanged}
        />
      );
    if (view.id !== undefined) {
      const device = devices.find((d) => d.id === view.id && d.approved);
      if (view.page === "routers" && device)
        return (
          <Router
            key={device.id}
            device={device}
            loadedAt={loadedAt}
            latest={latestAgent}
            act={act}
          />
        );
      if (view.page === "sites" && sites.some((s) => s.id === view.id))
        return (
          <SitePage
            key={view.id}
            id={view.id}
            autoUpdate={sites.some((s) => s.id === view.id && s.autoUpdate)}
            devices={devices.filter((d) => d.siteId === view.id)}
            act={act}
          />
        );
    }
    return view.page === "sites" ? (
      <Sites
        sites={sites}
        devices={devices}
        act={act}
        onAddRouter={(site) => setAdding({ site })}
      />
    ) : (
      <Devices
        devices={devices}
        sites={sites}
        act={act}
        onAddRouter={() => setAdding({})}
      />
    );
  }

  const stale = loadedAt && loadError && (
    <ErrorNotice>
      <strong>Cannot refresh, showing old data</strong> from{" "}
      {loadedAt.toLocaleString([], {
        dateStyle: "medium",
        timeStyle: "short",
      })}
      . {loadError}
    </ErrorNotice>
  );

  return (
    <>
      <header className="shell-header">
        <div className="shell-bar">
          <div className="shell-brand">
            <img src="/icon.svg" alt="" width="24" height="24" />
            <span>{NAME}</span>
          </div>
          <nav className="shell-nav" aria-label="Main">
            <a
              href="#routers"
              aria-current={view.page === "routers" ? "page" : undefined}
            >
              Routers
              {pending > 0 && (
                <span className="badge warn">
                  {pending}
                  <span className="visually-hidden"> waiting for approval</span>
                </span>
              )}
            </a>
            <a
              href="#sites"
              aria-current={view.page === "sites" ? "page" : undefined}
            >
              Sites
            </a>
            {org.role === Role.ADMIN && (
              <a
                href="#settings"
                aria-current={view.page === "settings" ? "page" : undefined}
              >
                Settings
              </a>
            )}
          </nav>
          {stale && <span className="badge bad shell-old">Old data</span>}
          <Account
            session={session}
            org={org}
            onOrg={onOrg}
            onLogOut={onLogOut}
          />
        </div>
      </header>
      <main
        // The server refuses changes too. This only hides the buttons.
        className={`shell-main ${org.role === Role.VIEWER ? "read-only" : ""}`}
        tabIndex={-1}
      >
        {stale}
        {session.invitations.map((invitation) => (
          <Invited
            key={invitation.id}
            invitation={invitation}
            onAnswered={onSessionChanged}
          />
        ))}
        {!overview &&
          (loadError ? (
            <LoadFailed reason={loadError} retry={refresh} />
          ) : (
            <Skeleton />
          ))}
        {overview && content(overview)}
      </main>
      {overview && adding && (
        <AddRouter
          adding={adding}
          setAdding={setAdding}
          sites={overview.sites}
          devices={overview.devices}
          latest={overview.latestAgent}
          act={act}
        />
      )}
    </>
  );
}

function Invited({
  invitation,
  onAnswered,
}: {
  invitation: Invitation;
  onAnswered: () => void;
}) {
  const { busy, error, run } = useAction();
  const answer = async (accept: boolean) => {
    if (await run(() => api.answerInvitation(invitation.id, accept)))
      onAnswered();
  };
  return (
    <section className="card shell-invitation">
      <p>
        You are invited to the organization <strong>{invitation.org}</strong>.
        Its admins see your name and address if you join.
      </p>
      {error && <ErrorNotice>{error}</ErrorNotice>}
      <div className="dialog-actions">
        <button
          type="button"
          className="button"
          aria-disabled={busy}
          onClick={() => answer(false)}
        >
          Decline
        </button>
        <button
          type="button"
          className="button primary"
          aria-disabled={busy}
          onClick={() => answer(true)}
        >
          Join
        </button>
      </div>
    </section>
  );
}

/** Who is logged in, and for which organization. */
function Account({
  session,
  org,
  onOrg,
  onLogOut,
}: {
  session: Session;
  org: Membership;
  onOrg: (id: bigint) => void;
  onLogOut: () => void;
}) {
  return (
    <div className="shell-account">
      <button
        type="button"
        className="button ghost"
        popoverTarget="account"
        aria-label={`Account, ${org.name}`}
      >
        <Icon name="person" />
        <span>{org.name}</span>
      </button>
      <div id="account" popover="auto" className="card shell-menu">
        <p className="muted">{session.user}</p>
        {session.orgs.length > 1 && (
          <label className="field">
            Organization
            <select
              className="input"
              value={String(org.id)}
              onChange={(e) => onOrg(BigInt(e.target.value))}
            >
              {session.orgs.map((o) => (
                <option key={o.id} value={String(o.id)}>
                  {o.name}
                </option>
              ))}
            </select>
          </label>
        )}
        <button type="button" className="button" onClick={onLogOut}>
          Log out
        </button>
      </div>
    </div>
  );
}

function LoadFailed({
  reason,
  retry,
}: {
  reason: string;
  retry: () => Promise<void>;
}) {
  const { busy, run } = useAction();
  return (
    <div className="card empty">
      <Icon name="alert" />
      <div role="alert">
        <h1>Cannot load your routers</h1>
        <p className="muted">{reason}</p>
      </div>
      <button
        type="button"
        className="button primary shell-retry"
        aria-disabled={busy}
        onClick={() => run(retry)}
      >
        {busy ? "Trying…" : "Retry"}
      </button>
    </div>
  );
}

/** Stays away at first, so that a fast load does not flash. */
function Skeleton() {
  const [visible, setVisible] = useState(false);
  useEffect(() => {
    const timer = setTimeout(() => setVisible(true), SKELETON_DELAY_MS);
    return () => clearTimeout(timer);
  }, []);
  return (
    <div role="status">
      {visible && (
        <div className="shell-skeleton">
          <span className="visually-hidden">Loading</span>
          <i className="shell-skeleton-title" />
          <div className="card">
            {[1, 2, 3, 4, 5].map((row) => (
              <div key={row}>
                <i />
                <i />
                <i />
              </div>
            ))}
          </div>
        </div>
      )}
    </div>
  );
}

/** The view is in the URL's hash, so reload and the back button work. */
function useView() {
  const hash = useSyncExternalStore(
    (changed) => {
      addEventListener("hashchange", changed);
      return () => removeEventListener("hashchange", changed);
    },
    () => location.hash,
  );
  const [, page, id] =
    /^#(sites|routers|settings)(?:\/(\d+))?$/.exec(hash) ?? [];
  return {
    page: (page ?? "routers") as keyof typeof TITLES,
    id: id ? BigInt(id) : undefined,
  };
}
