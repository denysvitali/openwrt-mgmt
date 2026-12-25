import {
  Alert,
  AppShell,
  Avatar,
  Box,
  Button,
  Card,
  EmptyState,
  Group,
  Indicator,
  Menu,
  Skeleton,
  Stack,
  Text,
  Tooltip,
  UnstyledButton,
  useMantineColorScheme,
  VisuallyHidden,
} from "@mantine/core";
import { useHotkeys } from "@mantine/hooks";
import {
  IconCloudOff,
  IconDevices,
  IconHistory,
  IconLock,
  IconLogout,
  IconMapPin,
  IconMapPinOff,
  IconRefresh,
  IconRouter,
  IconSearch,
  IconSettings,
} from "@tabler/icons-react";
import {
  type ReactElement,
  type ReactNode,
  useCallback,
  useEffect,
  useMemo,
  useRef,
  useState,
} from "react";
import {
  type Invitation,
  LoginMethod,
  type Membership,
  type Overview,
  Role,
  type Session,
} from "../gen/openwrt_mgmt/portal/v1/portal_pb";
import { type Adding, AddRouter } from "./AddRouter";
import { Archived } from "./Archived";
import { News } from "./announce";
import * as api from "./api";
import { Blueprint } from "./Blueprint";
import { Clients } from "./Clients";
import { Crash } from "./Crash";
import { Devices } from "./Devices";
import { Events } from "./Events";
import { useKeptFocus } from "./focus";
import { Login } from "./Login";
import { Outages } from "./Outages";
import { Waiting } from "./Review";
import { partOfRouter, Router } from "./router/Router";
import { Search } from "./Search";
import { Settings } from "./Settings";
import { partOfSite, Site as SitePage } from "./Site";
import { Sites } from "./Sites";
import { Access, CanEdit, ErrorNotice, Header, useAction } from "./ui";
import { setParams, useView } from "./view";

const NAME = "openwrt-mgmt";
const POLL_MS = 5000;
const SKELETON_DELAY_MS = 300;
const PAGES = [
  { page: "routers", title: "Routers", icon: IconRouter },
  { page: "clients", title: "Clients", icon: IconDevices },
  { page: "sites", title: "Sites", icon: IconMapPin },
  { page: "activity", title: "Activity", icon: IconHistory },
  { page: "settings", title: "Settings", icon: IconSettings },
] as const;

/** Makes a change, then loads its result. Throws if the change failed. */
export type Act = (change: () => Promise<unknown>) => Promise<void>;

export function App() {
  useKeptFocus();
  const [session, setSession] = useState<Session>();
  const [error, setError] = useState("");
  const [orgId, setOrgId] = useState(() => localStorage.getItem("org") ?? "");
  // Kept here so that a new token outlives the session it was made in.
  const [adding, setAdding] = useState<Adding>();
  const linked = useView().params.get("org");
  const org = session && chooseOrg(session.orgs, orgId, linked);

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

  const changeOrg = useCallback((id: bigint) => {
    localStorage.setItem("org", String(id));
    setOrgId(String(id));
    setAdding(undefined);
  }, []);
  // The link has done its job. From here on, the menu decides.
  const id = org?.id;
  useEffect(() => {
    if (linked === null || id === undefined) return;
    changeOrg(id);
    setParams({ org: "" });
  }, [linked, id, changeOrg]);

  if (!session)
    return (
      <Stack p="md" maw={1200} mx="auto">
        {error ? <LoadFailed reason={error} retry={load} /> : <Loading />}
      </Stack>
    );
  if (!session.user) return <Login session={session} onDone={load} />;

  if (!org)
    return (
      <Stack p="md" maw={600} mx="auto" pt="10vh">
        <Card>
          <EmptyState
            icon={<IconLock />}
            title="No access"
            description={`${session.user} does not belong to an organization anymore. Ask an admin to add you again.`}
          >
            <EmptyState.Actions>
              <Button onClick={() => api.logout().then(load)}>Log out</Button>
            </EmptyState.Actions>
          </EmptyState>
        </Card>
      </Stack>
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
        changeOrg(id);
        location.hash = "#routers";
      }}
      onLogOut={async (everywhere) => {
        await api.logout(everywhere);
        setAdding(undefined);
        await load();
      }}
      adding={adding}
      setAdding={setAdding}
    />
  );
}

/** The one a link names, or else the one from last time. */
function chooseOrg(orgs: Membership[], id: string, linked: string | null) {
  const last = orgs.find((o) => String(o.id) === id);
  // Names can repeat.
  if (last && last.name === linked) return last;
  return orgs.find((o) => o.name === linked) ?? last ?? orgs[0];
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
  onLogOut: (everywhere: boolean) => void;
  adding?: Adding;
  setAdding: (adding?: Adding) => void;
}) {
  const [overview, setOverview] = useState<Overview>();
  const [loadedAt, setLoadedAt] = useState<Date>();
  const [loadError, setLoadError] = useState("");
  const [searching, setSearching] = useState(false);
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
  const pages = PAGES.filter(
    ({ page }) => page !== "settings" || org.role === Role.ADMIN,
  );
  // They are on the page of the sites.
  const section = view.page === "blueprints" ? "sites" : view.page;
  const router = [
    ...(overview?.devices ?? []),
    ...(overview?.archived ?? []),
  ].find((d) => d.id === view.id);
  const named = {
    sites: overview?.sites,
    blueprints: overview?.blueprints,
  }[view.page as string];
  const subject =
    view.page === "routers"
      ? router && (router.hostname.trim() || "Unnamed router")
      : named?.find((s) => s.id === view.id)?.name;
  const partOf = view.page === "routers" ? partOfRouter : partOfSite;
  const part = subject && view.page !== "blueprints" && partOf(view.tab);
  const title = `${count}${part ? `${part} · ` : ""}${subject ?? PAGES.find((p) => p.page === section)?.title} · ${NAME}`;
  useEffect(() => {
    document.title = title;
    return () => {
      document.title = NAME;
    };
  }, [title]);

  const access = useMemo(() => {
    const whole = org.sites.length === 0;
    const editable = org.sites.filter((s) => s.role >= Role.EDITOR);
    return {
      whole,
      mayEdit: (site: bigint) =>
        whole
          ? org.role >= Role.EDITOR
          : editable.some((s) => s.siteId === site),
    };
  }, [org]);
  // Lists look at each site themselves.
  const siteId = view.page === "sites" ? view.id : router?.siteId;
  const readOnly = !(siteId === undefined
    ? [org, ...org.sites].some((r) => r.role >= Role.EDITOR)
    : access.mayEdit(siteId));
  // Dialogs are outside of the page's own elements.
  useEffect(() => {
    document.body.classList.toggle("read-only", readOnly);
  }, [readOnly]);

  const main = useRef<HTMLElement>(null);
  const first = useRef(true);
  // biome-ignore lint/correctness/useExhaustiveDependencies: a new view starts at its top
  useEffect(() => {
    // Newer browsers return a promise here, which must not become the cleanup.
    scrollTo(0, 0);
    // Screen readers would stay at a link that is gone.
    if (!first.current) main.current?.focus({ preventScroll: true });
    first.current = false;
  }, [view.page, view.id]);

  useHotkeys(
    [
      [
        "mod+K",
        () => {
          // A result would lead away from what another dialog is about.
          if (!document.querySelector("[role=dialog]")) setSearching(true);
        },
      ],
    ],
    // In fields too.
    [],
  );

  const act: Act = async (change) => {
    try {
      await change();
    } catch (e) {
      if (e instanceof api.LoggedOut) loggedOut.current();
      throw e;
    }
    await refresh();
  };

  function content(overview: Overview) {
    const { sites, blueprints, devices, archived, rollingAgent } = overview;
    if (view.page === "settings" && org.role === Role.ADMIN)
      return (
        <Settings
          session={session}
          org={org}
          sites={sites}
          act={act}
          onOrgsChanged={onSessionChanged}
        />
      );
    if (view.id !== undefined) {
      const device = devices.find((d) => d.id === view.id);
      if (view.page === "routers" && device?.approved)
        return (
          <Router
            key={device.id}
            device={device}
            devices={devices}
            sites={sites.filter((s) => access.mayEdit(s.id))}
            tab={view.tab}
            loadedAt={loadedAt}
            act={act}
          />
        );
      const old = archived.find((d) => d.id === view.id);
      if (view.page === "routers" && old)
        return (
          <Archived
            key={old.id}
            router={old}
            devices={devices}
            loadedAt={loadedAt}
            act={act}
          />
        );
      const site = sites.find((s) => s.id === view.id);
      if (view.page === "sites" && site)
        return (
          <SitePage
            key={site.id}
            site={site}
            sites={sites}
            blueprints={blueprints}
            devices={devices}
            archived={archived}
            rollingAgent={rollingAgent}
            loadedAt={loadedAt}
            act={act}
            onAddRouter={() => setAdding({ site })}
          />
        );
      if (view.page === "blueprints")
        return blueprints.some((b) => b.id === view.id) ? (
          <Blueprint key={view.id} id={view.id} act={act} />
        ) : (
          <NotHere what="blueprint" href="#sites" all="sites" />
        );
      // Those that wait for approval are in the list.
      if (view.page === "routers" && !device)
        return <NotHere what="router" href="#routers" />;
      if (view.page === "sites") return <NotHere what="site" href="#sites" />;
    }
    if (view.page === "clients")
      return (
        <Clients
          sites={sites}
          devices={devices}
          loadedAt={loadedAt}
          act={act}
        />
      );
    if (view.page === "activity")
      return (
        <>
          <Header title="Activity" about={`In ${org.name}`} />
          <Outages of="" devices={devices} loadedAt={loadedAt} />
          <Events
            known={(e) =>
              e.deviceId
                ? [...devices, ...archived].some((d) => d.id === e.deviceId)
                : sites.some((s) => s.id === e.siteId)
            }
            loadedAt={loadedAt}
          />
        </>
      );
    return section === "sites" ? (
      <Sites
        sites={sites}
        blueprints={blueprints}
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

  return (
    <Access value={access}>
      <CanEdit value={!readOnly}>
        <AppShell
          padding={{ base: "md", sm: "lg" }}
          header={{ height: 52 }}
          navbar={{ width: 60, breakpoint: "sm", collapsed: { mobile: true } }}
          footer={{
            height: {
              base: "calc(3.5rem + env(safe-area-inset-bottom))",
              sm: "0rem",
            },
          }}
        >
          <UnstyledButton
            className="shell-skip"
            onClick={() => main.current?.focus()}
          >
            Skip to content
          </UnstyledButton>
          <AppShell.Header className="shell-bar">
            <Group h="100%" px="md" justify="space-between" wrap="nowrap">
              <a href="#routers" className="shell-brand">
                <img src="/icon.svg" alt="" width="26" height="26" />
                {NAME}
              </a>
              <UnstyledButton
                className="shell-search"
                aria-label="Search"
                aria-keyshortcuts="Control+K Meta+K"
                onClick={() => setSearching(true)}
              >
                <IconSearch size={18} />
                <Text span size="sm" flex={1} visibleFrom="xs">
                  Search
                </Text>
                <Text span size="xs" visibleFrom="sm" aria-hidden>
                  {/Mac/.test(navigator.platform) ? "⌘ K" : "Ctrl K"}
                </Text>
              </UnstyledButton>
              <Account
                session={session}
                org={org}
                onOrg={onOrg}
                onLogOut={onLogOut}
              >
                <UnstyledButton
                  className="shell-account"
                  aria-label={`Account, ${org.name}`}
                >
                  <Text size="sm" fw={500} truncate visibleFrom="xs">
                    {org.name}
                  </Text>
                  <Avatar
                    size={28}
                    color="brand"
                    name={session.user}
                    aria-hidden
                  />
                </UnstyledButton>
              </Account>
            </Group>
          </AppShell.Header>

          <AppShell.Navbar
            className="shell-bar"
            p={10}
            visibleFrom="sm"
            aria-label="Main"
          >
            <Stack gap={6}>
              {pages.map(({ page, title, icon: Icon }) => (
                <Tooltip key={page} label={title} position="right" withArrow>
                  <a
                    className="shell-link"
                    href={`#${page}`}
                    aria-label={title}
                    aria-current={section === page ? "page" : undefined}
                  >
                    <Badged count={page === "routers" ? pending : 0}>
                      <Icon size={22} stroke={1.6} />
                    </Badged>
                  </a>
                </Tooltip>
              ))}
            </Stack>
          </AppShell.Navbar>

          <AppShell.Footer className="shell-bar" hiddenFrom="sm">
            <nav className="shell-tabs" aria-label="Main">
              {pages.map(({ page, title, icon: Icon }) => (
                <a
                  key={page}
                  href={`#${page}`}
                  aria-current={section === page ? "page" : undefined}
                >
                  <Badged count={page === "routers" ? pending : 0}>
                    <Icon size={22} stroke={1.6} />
                  </Badged>
                  {title}
                </a>
              ))}
            </nav>
          </AppShell.Footer>

          <AppShell.Main ref={main} className="shell-main" tabIndex={-1}>
            <Stack gap="md" maw={1440} mx="auto">
              {loadedAt && loadError && (
                <Alert
                  color="orange"
                  role="alert"
                  icon={<IconCloudOff size={20} />}
                  title="Cannot refresh, showing old data"
                >
                  From{" "}
                  {loadedAt.toLocaleString([], {
                    dateStyle: "medium",
                    timeStyle: "short",
                  })}
                  . {loadError}
                </Alert>
              )}
              {/* Read with each answer of the server, which all draw this again. */}
              {api.outdated && (
                <Alert
                  icon={<IconRefresh size={20} />}
                  title={<News text="The portal was updated" />}
                >
                  <Group justify="space-between">
                    This page is still the old one.
                    <Button size="xs" onClick={() => location.reload()}>
                      Reload
                    </Button>
                  </Group>
                </Alert>
              )}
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
                  <Loading />
                ))}
              {overview && <Crash view={view.path}>{content(overview)}</Crash>}
              {overview && (
                <Waiting
                  devices={overview.devices.filter((d) =>
                    access.mayEdit(d.siteId),
                  )}
                  sites={overview.sites}
                  blueprints={overview.blueprints}
                  router={view.page === "routers" ? view.id : undefined}
                  site={view.page === "sites" ? view.id : undefined}
                  blueprint={view.page === "blueprints" ? view.id : undefined}
                  act={act}
                />
              )}
            </Stack>
          </AppShell.Main>

          {overview && searching && (
            <Search
              overview={overview}
              pages={pages.map(({ page, title, icon: Icon }) => ({
                href: `#${page}`,
                name: title,
                icon: <Icon size={18} stroke={1.6} />,
              }))}
              onClose={() => setSearching(false)}
            />
          )}
          {overview && adding && (
            <AddRouter
              adding={adding}
              setAdding={setAdding}
              sites={overview.sites.filter((s) => access.mayEdit(s.id))}
              devices={overview.devices}
              latest={overview.latestAgent}
              act={act}
            />
          )}
        </AppShell>
      </CanEdit>
    </Access>
  );
}

/** Does not tell if it exists elsewhere, as the server does not say. */
const NotHere = ({
  what,
  href,
  all = `${what}s`,
}: {
  what: string;
  href: string;
  all?: string;
}) => (
  <Card>
    <EmptyState
      icon={<IconMapPinOff />}
      title={`This ${what} is not here`}
      description="It was removed, or it belongs to another organization."
    >
      <EmptyState.Actions>
        <Button component="a" href={href}>
          Show all {all}
        </Button>
      </EmptyState.Actions>
    </EmptyState>
  </Card>
);

/** Counts the routers that wait for approval. */
const Badged = ({
  count,
  children,
}: {
  count: number;
  children: ReactNode;
}) => (
  <Indicator
    label={
      <>
        {count}
        <VisuallyHidden> waiting for approval</VisuallyHidden>
      </>
    }
    size={16}
    offset={{ x: -2, y: 3 }}
    color="orange"
    disabled={count === 0}
  >
    {children}
  </Indicator>
);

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
    <Card component="section">
      <Stack>
        <Text>
          You are invited to the organization <strong>{invitation.org}</strong>.
          Its admins see your name and address if you join.
        </Text>
        {error && <ErrorNotice>{error}</ErrorNotice>}
        <Group justify="flex-end">
          <Button
            variant="default"
            disabled={busy}
            onClick={() => answer(false)}
          >
            Decline
          </Button>
          <Button loading={busy} onClick={() => answer(true)}>
            Join
          </Button>
        </Group>
      </Stack>
    </Card>
  );
}

const COLORS = [
  ["auto", "Like the system"],
  ["light", "Light colors"],
  ["dark", "Dark colors"],
] as const;

/** Who is logged in, and for which organization. */
function Account({
  session,
  org,
  onOrg,
  onLogOut,
  children,
}: {
  session: Session;
  org: Membership;
  onOrg: (id: bigint) => void;
  onLogOut: (everywhere: boolean) => void;
  /** Opens the menu. */
  children: ReactElement;
}) {
  const { colorScheme, setColorScheme } = useMantineColorScheme();
  return (
    <Menu width={260} shadow="md" position="bottom-end">
      <Menu.Target>{children}</Menu.Target>
      <Menu.Dropdown>
        <Menu.Label>{session.user}</Menu.Label>
        {session.orgs.length > 1 && <Menu.Divider />}
        {session.orgs.length > 1 &&
          session.orgs.map((o) => (
            <Menu.RadioItem
              key={o.id}
              value={String(o.id)}
              checked={o.id === org.id}
              closeMenuOnClick
              onChange={() => onOrg(o.id)}
            >
              {o.name}
            </Menu.RadioItem>
          ))}
        <Menu.Divider />
        <Menu.Label>Colors</Menu.Label>
        {COLORS.map(([scheme, name]) => (
          <Menu.RadioItem
            key={scheme}
            value={scheme}
            checked={colorScheme === scheme}
            closeMenuOnClick={false}
            onChange={() => setColorScheme(scheme)}
          >
            {name}
          </Menu.RadioItem>
        ))}
        <Menu.Divider />
        <Menu.Item
          leftSection={<IconLogout size={16} />}
          onClick={() => onLogOut(false)}
        >
          Log out
        </Menu.Item>
        <Menu.Item leftSection={<Box w={16} />} onClick={() => onLogOut(true)}>
          {session.method === LoginMethod.PASSWORD
            ? "Log out everyone"
            : "Log out everywhere"}
        </Menu.Item>
      </Menu.Dropdown>
    </Menu>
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
    <Card role="alert">
      <EmptyState
        color="red"
        icon={<IconCloudOff />}
        title="Cannot load your routers"
        description={reason}
      >
        <EmptyState.Actions>
          <Button loading={busy} onClick={() => run(retry)}>
            Retry
          </Button>
        </EmptyState.Actions>
      </EmptyState>
    </Card>
  );
}

/** Stays away at first, so that a fast load does not flash. */
export function Loading() {
  const [visible, setVisible] = useState(false);
  useEffect(() => {
    const timer = setTimeout(() => setVisible(true), SKELETON_DELAY_MS);
    return () => clearTimeout(timer);
  }, []);
  return (
    <div role="status">
      {visible && (
        <Stack>
          <VisuallyHidden>Loading</VisuallyHidden>
          <Skeleton h={28} w={180} />
          <Skeleton h={140} radius="lg" />
          <Skeleton h={220} radius="lg" />
        </Stack>
      )}
    </div>
  );
}
