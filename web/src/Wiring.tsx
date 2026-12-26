import { Anchor, Badge, Group, Text } from "@mantine/core";
import { IconServer2 } from "@tabler/icons-react";
import type { ReactNode } from "react";
import type {
  Client,
  Device,
  RouterLink,
  SwitchLink,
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

/** The parts below something, by the port they are behind. */
type Child = { key: string; port: string; content: ReactNode };

const Children = ({ of }: { of: Child[] }) =>
  of.length > 0 && (
    <ul>
      {of
        .sort((a, b) => byPort(a.port, b.port))
        .map(({ key, port, content }) => (
          <li key={key}>
            <Badge color="gray">{port}</Badge>
            <div>{content}</div>
          </li>
        ))}
    </ul>
  );

const onPort = (port: number | string) => `Port ${port}`;

/** What is behind which port of the routers and switches of a site. */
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
  const switches = (data?.switches ?? []).filter((s) =>
    online.some((d) => d.id === s.deviceId),
  );
  // Without a place, they are at the router that reads them.
  const above = (s: SwitchLink) => s.parentId || s.deviceId;
  /** The switch a router or device is on, if that one is shown. */
  const on = (id?: bigint) => switches.find((s) => s.id === id);

  function grouped(clients: Client[], port: (client: Client) => string) {
    const groups = new Map<string, Client[]>();
    for (const client of clients)
      groups.set(port(client), [...(groups.get(port(client)) ?? []), client]);
    return [...groups];
  }

  function between(link: SwitchLink): ReactNode {
    const { id, deviceId, name, address, speed } = link;
    const clients = (data?.clients ?? []).filter(
      (c) => c.switchId === id && !c.away,
    );
    return (
      <>
        <Group gap="xs">
          <IconServer2 size={18} />
          <Anchor
            href={`#routers/${deviceId}/switches`}
            size="sm"
            fw={500}
            c="inherit"
          >
            {name || address}
          </Anchor>
          {speed > 0 && (
            <Text size="xs" c="dimmed">
              {linkSpeed(speed)}
            </Text>
          )}
        </Group>
        <Children
          of={[
            ...switches
              .filter((s) => s.parentSwitchId === id)
              .map((s) => ({
                key: `s${s.id}`,
                port: onPort(s.parentPort),
                content: between(s),
              })),
            ...online
              .filter((d) => parentOf(d) && links.get(d.id)?.switchId === id)
              .map((d) => ({
                key: String(d.id),
                port: onPort(links.get(d.id)?.switchPort ?? ""),
                content: router(d, links.get(d.id)),
              })),
            ...grouped(clients, (c) => onPort(c.switchPort)).map(
              ([port, clients]) => ({
                key: port,
                port,
                content: <Behind clients={clients} id={deviceId} />,
              }),
            ),
          ]}
        />
      </>
    );
  }

  function router(device: Device, link?: RouterLink): ReactNode {
    const { id } = device;
    const below = online.filter(
      (d) => parentOf(d)?.id === id && !on(links.get(d.id)?.switchId),
    );
    // The switches themselves are not among the devices, as they are in the tree.
    const isShown = (c: Client) =>
      on(c.switchId) || switches.some((s) => c.addresses.includes(s.address));
    const clients = (data?.clients ?? []).filter(
      (c) => c.deviceId === id && !c.away && !isShown(c),
    );
    const children: Child[] = [
      ...below.map((d) => {
        const link = links.get(d.id);
        const port = link?.wifi ? WIFI : (link?.parentPort ?? "");
        return { key: String(d.id), port, content: router(d, link) };
      }),
      ...switches
        .filter((s) => above(s) === id && !on(s.parentSwitchId))
        .map((s) => ({
          key: `s${s.id}`,
          port: s.parentPort || "Cable",
          content: between(s),
        })),
      ...grouped(clients, (c) => (c.wifi ? WIFI : c.port || "Cable")).map(
        ([port, clients]) => ({
          key: port,
          port,
          content: <Behind clients={clients} id={id} />,
        }),
      ),
    ];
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
        <Children of={children} />
      </>
    );
  }

  return (
    <Section
      title="Connections"
      about="What the ports of each router lead to. A switch only shows up if a router reads it."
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
