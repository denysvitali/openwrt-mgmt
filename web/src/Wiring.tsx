import { Anchor, Badge, Group, Text } from "@mantine/core";
import type { ReactNode } from "react";
import type {
  Client,
  Device,
  RouterLink,
} from "../gen/openwrt_mgmt/portal/v1/portal_pb";
import * as api from "./api";
import { label } from "./Clients";
import { RouterIcon } from "./Devices";
import { linkSpeed } from "./format";
import { ErrorNotice, nameOf, Section, Status, useLoad } from "./ui";

const WIFI = "Wi-Fi";
/** Of those behind one port, before a link to all of the router. */
const NAMED = 3;

const byPort = (a: string, b: string) =>
  Number(a === WIFI) - Number(b === WIFI) ||
  a.localeCompare(b, undefined, { numeric: true });

/** What is behind which port of the routers of a site. */
export function Wiring({
  devices,
  loadedAt,
}: {
  /** Of the site, without those that wait for approval. */
  devices: Device[];
  loadedAt?: Date;
}) {
  // Routers send once a minute.
  const minute = Math.floor((loadedAt?.getTime() ?? 0) / 60_000);
  const { data, error } = useLoad(api.clients, [minute]);
  const links = new Map(data?.links.map((l) => [l.deviceId, l]));
  const online = devices.filter((d) => d.online);
  // One that is offline is not a parent either.
  const parentOf = (d: Device) =>
    online.find((p) => p.id === links.get(d.id)?.parentId);
  const top = devices.filter((d) => !d.online || !parentOf(d));

  function router(device: Device, link?: RouterLink): ReactNode {
    const { id } = device;
    const below = online.filter((d) => parentOf(d)?.id === id);
    const groups = new Map<string, Client[]>();
    for (const client of data?.clients ?? []) {
      if (client.deviceId !== id || client.away) continue;
      const port = client.wifi ? WIFI : client.port || "Cable";
      groups.set(port, [...(groups.get(port) ?? []), client]);
    }
    const children = [
      ...below.map((d) => {
        const link = links.get(d.id);
        const port = link?.wifi ? WIFI : (link?.parentPort ?? "");
        return { key: String(d.id), port, content: router(d, link) };
      }),
      ...[...groups].map(([port, clients]) => ({
        key: port,
        port,
        content: <Behind clients={clients} id={id} />,
      })),
    ].sort((a, b) => byPort(a.port, b.port));
    return (
      <>
        <Group gap="xs">
          <RouterIcon device={device} size={18} />
          <Anchor href={`#routers/${id}`} size="sm" fw={500} c="inherit">
            {nameOf(device)}
          </Anchor>
          <Place device={device} link={links.get(id)} among={online.length} />
          {!!link?.speed && (
            <Text size="xs" c="dimmed">
              {linkSpeed(link.speed)}
            </Text>
          )}
        </Group>
        {children.length > 0 && (
          <ul>
            {children.map(({ key, port, content }) => (
              <li key={key}>
                <Badge color="gray">{port}</Badge>
                <div>{content}</div>
              </li>
            ))}
          </ul>
        )}
      </>
    );
  }

  return (
    <Section
      title="Connections"
      about="What the ports of each router lead to. A switch does not show up itself."
    >
      {error && <ErrorNotice>{error}</ErrorNotice>}
      {data && (
        <ul className="tree">
          {top.map((d) => (
            <li key={d.id}>
              <div>{router(d)}</div>
            </li>
          ))}
        </ul>
      )}
    </Section>
  );
}

/** What to know about a router that is not behind another one. */
function Place({
  device,
  link,
  among,
}: {
  device: Device;
  link?: RouterLink;
  /** How many are online. */
  among: number;
}): ReactNode {
  if (!device.online) return <Status color="red">Offline</Status>;
  if (!link || link.parentId) return null;
  const text = !device.accessPoint
    ? link.uplink && `Internet on ${link.uplink}`
    : among > 1 && "No other router sees where it is connected";
  return (
    text && (
      <Text size="xs" c="dimmed">
        {text}
      </Text>
    )
  );
}

/** Those behind one port, or on the Wi-Fi. */
function Behind({ clients, id }: { clients: Client[]; id: bigint }) {
  const more = clients.length - NAMED;
  return (
    <Text size="sm">
      {clients.slice(0, NAMED).map(label).join(", ")}
      {more > 0 && (
        <>
          {" and "}
          <Anchor href={`#routers/${id}/clients`} inherit>
            {more} more
          </Anchor>
        </>
      )}
    </Text>
  );
}
