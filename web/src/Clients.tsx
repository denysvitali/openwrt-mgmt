import { create } from "@bufbuild/protobuf";
import {
  Anchor,
  Button,
  Card,
  EmptyState,
  Group,
  NativeSelect,
  SegmentedControl,
  Text,
  VisuallyHidden,
} from "@mantine/core";
import {
  IconArrowsDownUp,
  IconBan,
  IconDeviceDesktop,
  IconDevices,
  IconDevicesOff,
  IconPin,
  IconPinFilled,
  IconPlugConnectedX,
  IconWifi,
  IconWifi1,
  IconWifi2,
} from "@tabler/icons-react";
import { useContext, useState } from "react";
import type {
  Client,
  ClientTraffic,
  Device,
  Site,
  SiteDetail,
} from "../gen/openwrt_mgmt/portal/v1/portal_pb";
import {
  type BlockedDevice,
  BlockedDeviceSchema,
  type Reservation,
  ReservationSchema,
} from "../gen/openwrt_mgmt/settings/v1/settings_pb";
import { type Act, Loading } from "./App";
import * as api from "./api";
import { band, bitRate, bytes, dbm, duration, inMac } from "./format";
import { LimitForm, ReservationForm } from "./Site";
import {
  Access,
  Dialog,
  DownUp,
  ErrorNotice,
  Facts,
  type Filter,
  Header,
  List,
  NoMatches,
  nameOf,
  Stat,
  Stats,
  Status,
  Toolbar,
  useAction,
  useFilters,
  useLoad,
} from "./ui";
import { ClientCharts } from "./WifiCharts";

const FILTERS: Filter<Client>[] = [
  { label: "All", test: () => true },
  { label: "Wi-Fi", test: (c) => !!c.wifi },
  { label: "Cable", test: (c) => !c.wifi && !c.away },
  { label: "Away", test: (c) => c.away },
  { label: "Lost after a change", test: (c) => c.missing },
  {
    label: "Paused or blocked",
    test: (c) => c.paused || c.pausedAtTimes || c.blocked,
  },
];

const isV4 = (address: string) => /^\d+\./.test(address);
export const label = (c: Client) => c.name || c.addresses[0] || c.mac;
/** Those that are here come first, then by name. */
const order = (a: Client, b: Client) =>
  Number(a.away) - Number(b.away) ||
  Number(!a.name) - Number(!b.name) ||
  label(a).localeCompare(label(b), undefined, { numeric: true });

export function matches(c: Client, search: string) {
  const text = search.trim().toLowerCase();
  return (
    [
      c.name,
      c.mac,
      c.network,
      c.switchName,
      c.wifi?.ssid ?? "",
      ...c.addresses,
    ].some((value) => value.toLowerCase().includes(text)) || inMac(c.mac, text)
  );
}

/** Everything on the networks of all sites, whichever router it uses. */
export function Clients({
  sites,
  devices,
  loadedAt,
  act,
}: {
  sites: Site[];
  devices: Device[];
  /** When the device list was loaded. The clients are loaded with it. */
  loadedAt?: Date;
  act: Act;
}) {
  const { data, error } = useLoad(api.clients, [loadedAt]);
  const { filter, search, site: siteId } = useFilters(FILTERS);
  const [ranking, setRanking] = useState(false);
  const site = sites.find((s) => String(s.id) === siteId);
  const found = (data?.clients ?? []).filter(
    (c) => (!site || c.siteId === site.id) && matches(c, search),
  );
  const shown = found.filter(filter.test);
  return (
    <>
      <Header
        title="Clients"
        about="Everything that uses your routers, updated every minute"
      >
        {data && sites.length > 0 && (
          <Button
            variant="default"
            style={{ flexShrink: 0 }}
            leftSection={<IconArrowsDownUp size={18} />}
            onClick={() => setRanking(true)}
          >
            Most traffic
          </Button>
        )}
      </Header>
      {data && ranking && (
        <Traffic
          sites={sites}
          first={site ?? sites[0]}
          clients={data.clients}
          onClose={() => setRanking(false)}
        />
      )}
      {error && <ErrorNotice>{error}</ErrorNotice>}
      {!data && !error && <Loading />}
      {data && data.clients.length > 0 && (
        <>
          <Toolbar
            what="clients"
            by="name, address, Wi-Fi or network"
            sites={sites}
            filters={FILTERS}
            items={found}
          />
          {shown.length > 0 ? (
            <Card padding={0}>
              <ClientList
                clients={shown}
                devices={devices}
                routers={devices}
                act={act}
              />
            </Card>
          ) : (
            <NoMatches what="clients" />
          )}
        </>
      )}
      {data?.clients.length === 0 && (
        <Card>
          <EmptyState
            icon={<IconDevicesOff />}
            title="No clients yet"
            description={
              devices.length
                ? "Your routers report who is connected about a minute after they come online."
                : "Add a router first. It reports who is connected to it."
            }
          >
            {devices.length === 0 && (
              <EmptyState.Actions>
                <Button component="a" href="#routers">
                  Go to routers
                </Button>
              </EmptyState.Actions>
            )}
          </EmptyState>
        </Card>
      )}
    </>
  );
}

/** Who is using up the line. */
function Traffic({
  sites,
  first,
  clients,
  onClose,
}: {
  sites: Site[];
  first?: Site;
  /** To name them. */
  clients: Client[];
  onClose: () => void;
}) {
  const [site, setSite] = useState(first?.id ?? 0n);
  const [hours, setHours] = useState("24");
  const { data, error } = useLoad(
    () => api.traffic(site, Number(hours)),
    [site, hours],
  );
  const total = (c: ClientTraffic) =>
    Number(c.downloadedBytes) + Number(c.uploadedBytes);
  return (
    <Dialog title="Most traffic" kind="side" onClose={onClose}>
      <Text size="sm" c="dimmed">
        Over Wi-Fi, also to other devices at home. Nobody measures what goes
        over cables.
      </Text>
      <Group gap="sm">
        {sites.length > 1 && (
          <NativeSelect
            flex={1}
            aria-label="Site"
            value={String(site)}
            onChange={(event) => setSite(BigInt(event.target.value))}
            data={sites.map((s) => ({ value: String(s.id), label: s.name }))}
          />
        )}
        <SegmentedControl
          size="xs"
          aria-label="Time range"
          value={hours}
          onChange={setHours}
          data={[
            { value: "1", label: "Last hour" },
            { value: "24", label: "Last day" },
          ]}
        />
      </Group>
      {error && <ErrorNotice>{error}</ErrorNotice>}
      {!data && !error && <Loading />}
      {data?.clients.length === 0 && (
        <Text size="sm">
          Nothing yet. Routers measure this once their agent is up to date.
        </Text>
      )}
      <List
        items={data?.clients ?? []}
        order="Most first"
        id={(c) => c.mac}
        title="Name"
        name={({ mac }) => {
          const known = clients.find((c) => c.siteId === site && c.mac === mac);
          return known ? label(known) : mac;
        }}
        columns={[
          {
            title: "Download",
            cell: (c) => bytes(Number(c.downloadedBytes)),
          },
          { title: "Upload", cell: (c) => bytes(Number(c.uploadedBytes)) },
          {
            title: "Total",
            cell: (c) => bytes(total(c)),
            by: total,
            descending: true,
          },
        ]}
      />
    </Dialog>
  );
}

/** Where a client is, in a few words. */
function Place({ client }: { client: Client }) {
  const { wifi, port, away, missing, blocked, paused } = client;
  const cable = client.switchName
    ? `${client.switchName}, port ${client.switchPort}`
    : port;
  // Until it is applied, it can still be there.
  if (blocked && (away || missing))
    return <Status color="gray">Blocked</Status>;
  if (missing) return <Status color="orange">Lost after a change</Status>;
  if (away) return <Status color="gray">Away</Status>;
  return (
    <Status color={paused ? "gray" : "green"}>
      {paused && "Paused, "}
      {wifi
        ? `${wifi.ssid}, ${band(wifi.frequencyMhz)}`
        : `Cable${cable && `, ${cable}`}`}
    </Status>
  );
}

/** How well its router hears it: a color and a word. */
const quality = (dbm: number) =>
  dbm > -65
    ? (["green", "Good"] as const)
    : dbm > -75
      ? (["orange", "Fair"] as const)
      : (["red", "Weak"] as const);

const Signal = ({ dbm: value }: { dbm: number }) => (
  <Status color={quality(value)[0]}>
    {dbm(value)}
    <VisuallyHidden>, {quality(value)[1]}</VisuallyHidden>
  </Status>
);

const traffic = ({ wifi }: Client) =>
  wifi && (
    <DownUp
      down={bytes(Number(wifi.downloadedBytes))}
      up={bytes(Number(wifi.uploadedBytes))}
    />
  );
const since = ({ wifi }: Client) =>
  wifi && duration(Number(wifi.connectedSecs));

export function ClientList({
  clients,
  devices,
  routers,
  act,
}: {
  clients: Client[];
  /** To name the router of each. */
  devices: Device[];
  /** Of the organization. */
  routers: Device[];
  act: Act;
}) {
  // Keeps up with the list, for as long as the client is in it.
  const [shown, setShown] = useState("");
  const key = (c: Client) => `${c.siteId} ${c.mac}`;
  const client = clients.find((c) => key(c) === shown);
  const routerOf = (c: Client) => devices.find((d) => d.id === c.deviceId);
  const name = (c: Client) => {
    const router = routerOf(c);
    return router && nameOf(router);
  };
  return (
    <>
      <List
        items={[...clients].sort(order)}
        order="Connected first"
        id={key}
        title="Name"
        name={label}
        icon={(c) => <Connection client={c} />}
        badge={(c) =>
          c.fixed && (
            <IconPinFilled
              size={14}
              opacity={0.5}
              role="img"
              aria-label="Has a fixed address"
            />
          )
        }
        onShow={(c) => setShown(key(c))}
        columns={[
          { title: "Status", cell: (c) => <Place client={c} /> },
          {
            title: "Signal",
            cell: ({ wifi }) => wifi && <Signal dbm={wifi.signalDbm} />,
            minor: ({ wifi }) => !wifi || quality(wifi.signalDbm)[1] !== "Weak",
            // The weakest first.
            by: ({ wifi }) => wifi?.signalDbm,
          },
          ...(devices.length > 1
            ? [{ title: "Router", plain: true, cell: name, by: name }]
            : []),
          {
            title: "Network",
            plain: true,
            cell: (c) => c.network,
            by: (c) => c.network,
          },
          {
            title: "IP address",
            plain: true,
            cell: ({ addresses }) => {
              const v4 = addresses.filter(isV4);
              return (v4.length ? v4 : addresses.slice(0, 1)).join(", ");
            },
            by: ({ addresses }) => addresses.find(isV4) ?? addresses[0],
          },
          {
            title: "Traffic",
            plain: true,
            cell: traffic,
            minor: true,
            by: ({ wifi }) =>
              wifi && Number(wifi.downloadedBytes) + Number(wifi.uploadedBytes),
            descending: true,
          },
          {
            title: "Connected for",
            cell: since,
            minor: true,
            by: ({ wifi }) => wifi && Number(wifi.connectedSecs),
          },
          {
            title: "MAC address",
            plain: true,
            cell: (c) => (
              <Text span size="xs" c="dimmed">
                {c.mac}
              </Text>
            ),
            minor: true,
          },
        ]}
      />
      {client && (
        <Details
          key={shown}
          client={client}
          router={routerOf(client)}
          devices={devices}
          routers={routers}
          act={act}
          onClose={() => setShown("")}
        />
      )}
    </>
  );
}

/** The speed of the link itself, not how much it is used. */
const linked = (bitrate: bigint) =>
  bitrate > 0 && `link ${bitRate(Number(bitrate) / 8)}`;

function Details({
  client,
  router,
  devices,
  routers,
  act,
  onClose,
}: {
  client: Client;
  router?: Device;
  devices: Device[];
  routers: Device[];
  act: Act;
  onClose: () => void;
}) {
  const { mac, name, addresses, siteId, fixed, wifi } = client;
  const [reserving, setReserving] = useState<{
    detail: SiteDetail;
    item: Reservation;
  }>();
  const [limiting, setLimiting] = useState<{
    detail: SiteDetail;
    item: BlockedDevice;
  }>();
  const { busy, error, run } = useAction();
  const ip = addresses.find(isV4);
  const mayEdit = useContext(Access).mayEdit(siteId);

  const reserve = () =>
    run(async () => {
      const detail = await api.site(siteId);
      if (detail.unavailable) throw new Error(detail.unavailable);
      const known = detail.settings?.reservations.find((r) => r.mac === mac);
      // What the server accepts as a name.
      const clean = name.replace(/[^A-Za-z0-9-]/g, "-").replace(/^-+/, "");
      const item = known ?? create(ReservationSchema, { name: clean, mac, ip });
      setReserving({ detail, item });
    });

  const limit = () =>
    run(async () => {
      const detail = await api.site(siteId);
      if (detail.unavailable) throw new Error(detail.unavailable);
      const { paused = [], blocked = [] } = detail.settings ?? {};
      const known = [...paused, ...blocked].find((d) => d.mac === mac);
      const item = known ?? create(BlockedDeviceSchema, { name, mac });
      setLimiting({ detail, item });
    });

  if (limiting)
    return (
      <LimitForm
        save={(detail) => api.saveSite(siteId, detail)}
        detail={limiting.detail}
        item={limiting.item}
        routers={routers.filter((d) => d.siteId === siteId)}
        act={act}
        onClose={onClose}
        onSaved={onClose}
      />
    );
  if (reserving)
    return (
      <ReservationForm
        save={(detail) => api.saveSite(siteId, detail)}
        detail={reserving.detail}
        item={reserving.item}
        act={act}
        onClose={onClose}
        onSaved={onClose}
      />
    );
  return (
    <Dialog title={label(client)} kind="side" onClose={onClose}>
      {wifi && (
        <Stats>
          <Stat
            label="Signal"
            value={dbm(wifi.signalDbm)}
            about={
              <Status color={quality(wifi.signalDbm)[0]}>
                {quality(wifi.signalDbm)[1]}
              </Status>
            }
          />
          <Stat
            label="Connected for"
            value={duration(Number(wifi.connectedSecs))}
          />
          <Stat
            label="Downloaded"
            value={bytes(Number(wifi.downloadedBytes))}
            about={linked(wifi.downloadBitrate)}
          />
          <Stat
            label="Uploaded"
            value={bytes(Number(wifi.uploadedBytes))}
            about={linked(wifi.uploadBitrate)}
          />
        </Stats>
      )}
      <Facts
        cols={2}
        facts={[
          ["Status", <Place key="place" client={client} />],
          [
            "Router",
            router && (
              <Anchor size="sm" href={`#routers/${router.id}`}>
                {nameOf(router)}
              </Anchor>
            ),
          ],
          ["Network", client.network],
          [
            addresses.length > 1 ? "Addresses" : "Address",
            addresses.length > 0 &&
              addresses.map((a) => <div key={a}>{a}</div>),
          ],
          ["MAC address", mac],
        ]}
      />
      {error && <ErrorNotice>{error}</ErrorNotice>}
      {mayEdit && (fixed || ip) && (
        <Button
          className="edits"
          variant="light"
          leftSection={
            fixed ? <IconPinFilled size={18} /> : <IconPin size={18} />
          }
          loading={busy}
          onClick={reserve}
        >
          {fixed ? "Change its fixed address" : `Always give it ${ip}`}
        </Button>
      )}
      {mayEdit && (
        <Group className="edits" gap="sm" grow>
          {client.wifi && router && (
            <Button
              variant="default"
              leftSection={<IconPlugConnectedX size={18} />}
              loading={busy}
              onClick={() =>
                run(() => act(() => api.disconnect(router.id, mac)))
              }
            >
              Disconnect
            </Button>
          )}
          <Button
            variant="default"
            leftSection={<IconBan size={18} />}
            loading={busy}
            onClick={limit}
          >
            {client.blocked
              ? "Blocked"
              : client.paused
                ? "Paused"
                : client.pausedAtTimes
                  ? "Paused at times"
                  : "Pause or block"}
          </Button>
        </Group>
      )}
      {(wifi || client.away) && (
        <ClientCharts client={client} devices={devices} />
      )}
    </Dialog>
  );
}

/** How it is connected, and how well. */
function Connection({ client: { wifi, away } }: { client: Client }) {
  if (away) return <IconDevices size={18} opacity={0.5} />;
  if (!wifi) return <IconDeviceDesktop size={18} />;
  const [color] = quality(wifi.signalDbm);
  const Bars = { green: IconWifi, orange: IconWifi2, red: IconWifi1 }[color];
  const together = { size: 18, style: { gridArea: "1 / 1" } };
  return (
    <span style={{ display: "grid" }}>
      <IconWifi {...together} opacity={0.25} />
      <Bars {...together} color={`var(--mantine-color-${color}-6)`} />
    </span>
  );
}
