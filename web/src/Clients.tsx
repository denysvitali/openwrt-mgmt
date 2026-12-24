import { create } from "@bufbuild/protobuf";
import {
  Anchor,
  Button,
  Card,
  EmptyState,
  Group,
  NativeSelect,
  Stack,
  TextInput,
} from "@mantine/core";
import {
  IconDeviceDesktop,
  IconDevices,
  IconDevicesOff,
  IconPin,
  IconPinFilled,
  IconSearch,
  IconWifi,
  IconWifi1,
  IconWifi2,
} from "@tabler/icons-react";
import { useState } from "react";
import type {
  Client,
  Device,
  Site,
  SiteDetail,
} from "../gen/openwrt_mgmt/portal/v1/portal_pb";
import {
  type Reservation,
  ReservationSchema,
} from "../gen/openwrt_mgmt/settings/v1/settings_pb";
import { type Act, Loading } from "./App";
import * as api from "./api";
import { band, bitRate, bytes, dbm, downUp, duration } from "./format";
import { ReservationForm } from "./Site";
import {
  Dialog,
  ErrorNotice,
  Facts,
  type Filter,
  Filters,
  Header,
  List,
  nameOf,
  Status,
  useAction,
  useLoad,
} from "./ui";
import { setParams, useView } from "./view";
import { ClientCharts } from "./WifiCharts";

const ALL: Filter<Client> = { label: "All", test: () => true };
const FILTERS = [
  ALL,
  { label: "Wi-Fi", test: (c: Client) => !!c.wifi },
  { label: "Cable", test: (c: Client) => !c.wifi && !c.away },
  { label: "Away", test: (c: Client) => c.away },
  { label: "Lost after a change", test: (c: Client) => c.missing },
];

const isV4 = (address: string) => /^\d+\./.test(address);
const label = (c: Client) => c.name || c.addresses[0] || c.mac;
/** Those that are here come first, then by name. */
const order = (a: Client, b: Client) =>
  Number(a.away) - Number(b.away) ||
  Number(!a.name) - Number(!b.name) ||
  label(a).localeCompare(label(b), undefined, { numeric: true });

function matches(c: Client, search: string) {
  const text = search.trim().toLowerCase();
  return [c.name, c.mac, c.network, c.wifi?.ssid ?? "", ...c.addresses].some(
    (value) => value.toLowerCase().includes(text),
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
  const { params } = useView();
  const filter = FILTERS.find((f) => f.label === params.get("filter")) ?? ALL;
  const search = params.get("search") ?? "";
  const site = sites.find((s) => String(s.id) === params.get("site"));
  const found = (data?.clients ?? []).filter(
    (c) => (!site || c.siteId === site.id) && matches(c, search),
  );
  const shown = found.filter(filter.test);
  return (
    <>
      <Header
        title="Clients"
        about="Everything that uses your routers, updated every minute"
      />
      {error && <ErrorNotice>{error}</ErrorNotice>}
      {!data && !error && <Loading />}
      {data && data.clients.length > 0 && (
        <Stack gap="sm">
          <Group gap="sm">
            <TextInput
              type="search"
              flex="1 1 200px"
              leftSection={<IconSearch size={18} />}
              aria-label="Search by name, address, Wi-Fi or network"
              placeholder="Search clients"
              value={search}
              onChange={(event) => setParams({ search: event.target.value })}
            />
            {sites.length > 1 && (
              <NativeSelect
                aria-label="Site"
                value={String(site?.id ?? "")}
                onChange={(event) => setParams({ site: event.target.value })}
                data={[
                  { value: "", label: "All sites" },
                  ...sites.map((s) => ({ value: String(s.id), label: s.name })),
                ]}
              />
            )}
          </Group>
          <Filters
            filters={FILTERS}
            items={found}
            chosen={filter}
            onChange={({ label }) =>
              setParams({ filter: label === ALL.label ? "" : label })
            }
          />
        </Stack>
      )}
      {data && (
        <Card padding={0}>
          {shown.length > 0 ? (
            <ClientList clients={shown} devices={devices} act={act} />
          ) : (
            <EmptyState
              p="lg"
              icon={data.clients.length ? <IconSearch /> : <IconDevicesOff />}
              title={
                data.clients.length ? "No matching clients" : "No clients yet"
              }
              description={
                data.clients.length
                  ? undefined
                  : "Your routers report who is connected about a minute after they come online."
              }
            />
          )}
        </Card>
      )}
    </>
  );
}

/** Where a client is, in a few words. */
function Place({ client }: { client: Client }) {
  const { wifi, port, away, missing } = client;
  if (missing) return <Status color="orange">Lost after a change</Status>;
  if (away) return <Status color="gray">Away</Status>;
  return (
    <Status color="green">
      {wifi
        ? `${wifi.ssid}, ${band(wifi.frequencyMhz)}`
        : `Cable${port && `, ${port}`}`}
    </Status>
  );
}

const signal = ({ wifi }: Client) => wifi && dbm(wifi.signalDbm);
/** The link itself, not how much it is used. */
const speed = ({ wifi }: Client) =>
  wifi &&
  wifi.downloadBitrate > 0 &&
  downUp(
    bitRate(Number(wifi.downloadBitrate) / 8),
    bitRate(Number(wifi.uploadBitrate) / 8),
  );
const traffic = ({ wifi }: Client) =>
  wifi &&
  downUp(
    bytes(Number(wifi.downloadedBytes)),
    bytes(Number(wifi.uploadedBytes)),
  );
const since = ({ wifi }: Client) =>
  wifi && duration(Number(wifi.connectedSecs));

export function ClientList({
  clients,
  devices,
  act,
}: {
  clients: Client[];
  /** To name the router of each. */
  devices: Device[];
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
              aria-label="Has a fixed address"
            />
          )
        }
        onShow={(c) => setShown(key(c))}
        columns={[
          { title: "Status", cell: (c) => <Place client={c} /> },
          ...(devices.length > 1
            ? [{ title: "Router", cell: name, by: name }]
            : []),
          { title: "Network", cell: (c) => c.network, by: (c) => c.network },
          {
            title: "IP address",
            cell: ({ addresses }) => {
              const v4 = addresses.filter(isV4);
              return (v4.length ? v4 : addresses.slice(0, 1)).join(", ");
            },
            by: ({ addresses }) => addresses.find(isV4) ?? addresses[0],
          },
          { title: "MAC address", cell: (c) => c.mac, minor: true },
          {
            title: "Signal",
            cell: signal,
            minor: true,
            // The weakest first.
            by: (c) => c.wifi?.signalDbm,
          },
          {
            title: "Traffic",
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
        ]}
      />
      {client && (
        <Details
          key={shown}
          client={client}
          router={routerOf(client)}
          devices={devices}
          act={act}
          onClose={() => setShown("")}
        />
      )}
    </>
  );
}

function Details({
  client,
  router,
  devices,
  act,
  onClose,
}: {
  client: Client;
  router?: Device;
  devices: Device[];
  act: Act;
  onClose: () => void;
}) {
  const { mac, name, addresses, siteId, fixed } = client;
  const [reserving, setReserving] = useState<{
    detail: SiteDetail;
    item: Reservation;
  }>();
  const { busy, error, run } = useAction();
  const ip = addresses.find(isV4);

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
          ["Signal", signal(client)],
          ["Link speed", speed(client)],
          ["Traffic", traffic(client)],
          ["Connected for", since(client)],
          ["MAC address", mac],
          [
            addresses.length > 1 ? "Addresses" : "Address",
            addresses.length > 0 &&
              addresses.map((a) => <div key={a}>{a}</div>),
          ],
        ]}
      />
      {error && <ErrorNotice>{error}</ErrorNotice>}
      {(fixed || ip) && (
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
      {(client.wifi || client.away) && (
        <ClientCharts client={client} devices={devices} />
      )}
    </Dialog>
  );
}

/** How it is connected, and how well. */
function Connection({ client: { wifi, away } }: { client: Client }) {
  if (away) return <IconDevices size={18} opacity={0.5} />;
  if (!wifi) return <IconDeviceDesktop size={18} />;
  const [color, Bars] =
    wifi.signalDbm > -65
      ? (["green", IconWifi] as const)
      : wifi.signalDbm > -75
        ? (["orange", IconWifi2] as const)
        : (["red", IconWifi1] as const);
  const together = { size: 18, style: { gridArea: "1 / 1" } };
  return (
    <span style={{ display: "grid" }}>
      <IconWifi {...together} opacity={0.25} />
      <Bars {...together} color={`var(--mantine-color-${color}-6)`} />
    </span>
  );
}
