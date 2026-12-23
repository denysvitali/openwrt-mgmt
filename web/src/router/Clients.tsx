import { create } from "@bufbuild/protobuf";
import { TextInput } from "@mantine/core";
import {
  IconDeviceDesktop,
  IconPin,
  IconSearch,
  IconWifi,
  IconWifi1,
  IconWifi2,
} from "@tabler/icons-react";
import { useState } from "react";
import type { SiteDetail } from "../../gen/openwrt_mgmt/portal/v1/portal_pb";
import {
  type Reservation,
  ReservationSchema,
} from "../../gen/openwrt_mgmt/settings/v1/settings_pb";
import * as api from "../api";
import { band, bytes, duration } from "../format";
import { ReservationForm } from "../Site";
import {
  ErrorNotice,
  IconButton,
  List,
  Section,
  Status,
  useAction,
} from "../ui";
import type { TabProps } from "./Edit";

type Client = {
  mac: string;
  ip?: string;
  hostname?: string;
  wifi?: {
    name: string;
    signal: number;
    secs: number;
    down: number;
    up: number;
  };
  /** The cable or bridge it was seen on. */
  device?: string;
};

/** Everything that says something about a device, by its MAC address. */
function collect({ detail }: TabProps) {
  const clients = new Map<string, Client>();
  const add = (address: string, facts: Partial<Client>) => {
    const mac = address.toLowerCase();
    clients.set(mac, { ...facts, ...clients.get(mac), mac });
  };
  const { report } = detail;
  for (const ap of report?.accessPoints ?? [])
    for (const s of ap.stations)
      add(s.mac, {
        wifi: {
          name: `${ap.ssid}, ${band(ap.frequencyMhz)}`,
          signal: s.signalDbm,
          secs: Number(s.connectedSecs),
          // The router's side is the other way around.
          down: Number(s.txBytes),
          up: Number(s.rxBytes),
        },
      });
  for (const { mac, ip, hostname } of report?.leases ?? [])
    add(mac, { ip, hostname });
  const gateways = report?.interfaces.flatMap((i) => i.gateways) ?? [];
  for (const { mac, ip, device } of report?.neighbors ?? [])
    if (!gateways.includes(ip)) add(mac, { ip, device });
  return [...clients.values()].sort(
    (a, b) =>
      Number(!!b.wifi) - Number(!!a.wifi) ||
      (a.hostname || "~").localeCompare(b.hostname || "~"),
  );
}

function Signal({ dbm }: { dbm: number }) {
  const [color, Icon] =
    dbm > -65
      ? (["green", IconWifi] as const)
      : dbm > -75
        ? (["orange", IconWifi2] as const)
        : (["red", IconWifi1] as const);
  return <Icon size={18} color={`var(--mantine-color-${color}-6)`} />;
}

export function Clients(props: TabProps) {
  const { device, act } = props;
  const [reserving, setReserving] = useState<{
    detail: SiteDetail;
    item: Reservation;
  }>();
  const [search, setSearch] = useState("");
  const { busy, error, run } = useAction();
  const all = collect(props);
  const text = search.trim().toLowerCase();
  const shown = all.filter((c) =>
    [c.mac, c.ip, c.hostname, c.wifi?.name].some((v) =>
      v?.toLowerCase().includes(text),
    ),
  );

  function reserve({ mac, ip = "", hostname = "" }: Client) {
    // What the server accepts as a name.
    const name = hostname.replace(/[^A-Za-z0-9-]/g, "-").replace(/^-+/, "");
    run(async () => {
      const detail = await api.site(device.siteId);
      if (detail.unavailable) throw new Error(detail.unavailable);
      const known = detail.settings?.reservations.find((r) => r.mac === mac);
      const item = known ?? create(ReservationSchema, { name, mac, ip });
      setReserving({ detail, item });
    });
  }

  return (
    <Section
      title={`Clients${all.length ? ` (${all.length})` : ""}`}
      about={
        device.online
          ? "Everything this router knows of. The list is updated every minute."
          : "The router is offline."
      }
    >
      {error && <ErrorNotice>{error}</ErrorNotice>}
      {all.length > 8 && (
        <TextInput
          type="search"
          leftSection={<IconSearch size={18} />}
          aria-label="Search clients"
          placeholder="Search clients"
          value={search}
          onChange={(e) => setSearch(e.target.value)}
        />
      )}
      <List
        items={shown}
        id={(c) => c.mac}
        title="Name"
        name={(c) => c.hostname || c.ip || c.mac}
        icon={(c) =>
          c.wifi ? (
            <Signal dbm={c.wifi.signal} />
          ) : (
            <IconDeviceDesktop size={18} />
          )
        }
        columns={[
          {
            title: "Connection",
            cell: ({ wifi, device }) =>
              wifi ? (
                `${wifi.name}, ${wifi.signal} dBm`
              ) : device ? (
                `Cable, ${device}`
              ) : (
                <Status color="gray">Was here</Status>
              ),
          },
          { title: "IP address", cell: (c) => c.ip },
          { title: "MAC address", cell: (c) => c.mac },
          {
            title: "Traffic",
            cell: ({ wifi }) =>
              wifi && `↓ ${bytes(wifi.down)} ↑ ${bytes(wifi.up)}`,
          },
          {
            title: "Connected for",
            cell: ({ wifi }) => wifi && duration(wifi.secs),
          },
        ]}
        actions={(client) =>
          client.ip &&
          /^\d+\./.test(client.ip) && (
            <IconButton
              label={`Fix the address of ${client.hostname || client.mac}`}
              disabled={busy}
              onClick={() => reserve(client)}
            >
              <IconPin size={18} />
            </IconButton>
          )
        }
      />
      {reserving && (
        <ReservationForm
          id={device.siteId}
          detail={reserving.detail}
          item={reserving.item}
          act={act}
          onClose={() => setReserving(undefined)}
          onSaved={() => setReserving(undefined)}
        />
      )}
    </Section>
  );
}
