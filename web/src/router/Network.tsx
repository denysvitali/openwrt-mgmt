import { create } from "@bufbuild/protobuf";
import {
  Alert,
  Badge,
  Button,
  Group,
  NativeSelect,
  SegmentedControl,
  SimpleGrid,
  Text,
} from "@mantine/core";
import {
  IconAccessPoint,
  IconArrowsSplit2,
  IconInfoCircle,
  IconNetwork,
  IconPlugConnected,
  IconRoute,
  IconWorld,
} from "@tabler/icons-react";
import { useContext } from "react";
import type { SiteNetwork } from "../../gen/openwrt_mgmt/portal/v1/portal_pb";
import {
  OwnNetworkSchema,
  type Port,
  PortSchema,
} from "../../gen/openwrt_mgmt/settings/v1/settings_pb";
import { bytes, duration, linkSpeed } from "../format";
import { CanEdit, ErrorNotice, List, Section, Status, useAction } from "../ui";
import {
  type Entry,
  lanDevices,
  lanOf,
  names,
  one,
  type Values,
} from "./config";
import { EntryList, type Field, save, type TabProps } from "./Edit";
import { Ports } from "./Ports";
import { Shaping } from "./Shaping";

const PROTOCOLS: Record<string, string> = {
  static: "Fixed address",
  dhcp: "Automatic (DHCP)",
  dhcpv6: "Automatic IPv6 (DHCPv6)",
  pppoe: "Login at the provider (PPPoE)",
  none: "No address",
};

const DEVICES: Record<string, string> = {
  "": "Port",
  bridge: "Bridge",
  "8021q": "VLAN",
};

const has =
  (...protocols: string[]) =>
  (values: Values) =>
    protocols.includes(values.proto?.[0] ?? "");

function interfaceFields({ detail }: TabProps): Field[] {
  const devices = detail.report?.devices ?? [];
  return [
    { name: "disabled", label: "Turned on", kind: "switch", not: true },
    {
      name: "proto",
      label: "How it gets its address",
      kind: "select",
      required: true,
      choices: Object.entries(PROTOCOLS).map(([value, label]) => ({
        value,
        label,
      })),
    },
    {
      name: "device",
      label: "Device",
      help: "A port, a bridge, or a VLAN such as br-lan.20",
      kind: "select",
      choices: [
        { value: "", label: "None" },
        ...devices
          .filter((d) => !/^(phy|wlan|tailscale|ifb)/.test(d.name))
          .map(({ name }) => ({ value: name, label: name })),
        ...names(detail, "interface").map((name) => ({
          value: `@${name}`,
          label: `Same as ${name}`,
        })),
      ],
    },
    {
      name: "ipaddr",
      group: "Addresses",
      label: "IPv4 address",
      help: "With the size of the network, such as 192.168.1.1/24",
      kind: "list",
      when: has("static"),
    },
    {
      name: "netmask",
      group: "Addresses",
      label: "Netmask",
      when: () => false,
    },
    {
      name: "gateway",
      group: "Addresses",
      label: "Gateway",
      when: has("static"),
    },
    {
      name: "ip6addr",
      rare: true,
      label: "IPv6 address",
      kind: "list",
      when: has("static"),
    },
    { name: "ip6gw", rare: true, label: "IPv6 gateway", when: has("static") },
    {
      name: "ip6assign",
      group: "Addresses",
      label: "Size of the IPv6 network it hands on",
      placeholder: "60",
      kind: "number",
      when: has("static"),
    },
    {
      name: "username",
      group: "Login",
      label: "User name",
      when: has("pppoe"),
    },
    {
      name: "password",
      group: "Login",
      label: "Password",
      kind: "password",
      when: has("pppoe"),
    },
    {
      name: "peerdns",
      group: "Internet and DNS",
      label: "Use the DNS servers of the provider",
      kind: "switch",
      on: true,
      when: has("dhcp", "dhcpv6", "pppoe"),
    },
    {
      name: "dns",
      group: "Internet and DNS",
      label: "DNS servers",
      kind: "list",
      placeholder: "9.9.9.9",
      when: (v) => !has("none")(v),
    },
    {
      name: "defaultroute",
      group: "Internet and DNS",
      label: "Use it to reach the internet",
      kind: "switch",
      on: true,
      when: has("dhcp", "pppoe"),
    },
    {
      name: "metric",
      rare: true,
      label: "Priority",
      help: "Of several ways to the internet, the lowest number wins.",
      kind: "number",
    },
    {
      name: "mtu",
      rare: true,
      label: "MTU",
      kind: "number",
      placeholder: "1500",
    },
    {
      name: "macaddr",
      rare: true,
      label: "MAC address",
      placeholder: "The device's own",
    },
  ];
}

export function Network(props: TabProps) {
  const { device, detail } = props;
  const report = detail.report;
  const lan = lanOf(detail);
  const [lanDevice, lanBridge] = lanDevices(detail);
  const networks = names(detail, "interface").map((value) => ({
    value,
    label: value,
  }));
  const deviceNames = report?.devices.map((d) => d.name) ?? [];
  const live = (entry: Entry) =>
    report?.interfaces.find((i) => i.name === entry.name);
  const route = (v6: boolean): Field[] => [
    { name: "disabled", label: "Turned on", kind: "switch", not: true },
    {
      name: "target",
      label: "Destination",
      placeholder: v6 ? "fd00:20::/64" : "10.20.0.0/24",
      required: true,
    },
    { name: "netmask", label: "Netmask", when: () => false },
    { name: "gateway", label: "Next router" },
    {
      name: "interface",
      label: "Network",
      kind: "select",
      choices: networks,
      required: true,
    },
    { name: "metric", rare: true, label: "Priority", kind: "number" },
  ];
  const routes = {
    title: "IPv4 routes",
    about: "How to reach networks behind other routers",
    empty: "Tell the router how to reach networks behind other routers.",
    start: { interface: [lan] },
    icon: () => <IconRoute size={18} />,
    toggle: { name: "disabled", not: true },
    columns: [
      { title: "Next router", cell: (e: Entry) => one(e, "gateway") },
      { title: "Network", cell: (e: Entry) => one(e, "interface") },
    ],
  };

  return (
    <>
      <Role {...props} />
      <PortNetworks {...props} />
      <EntryList
        {...props}
        title="Interfaces"
        about="The networks of this router"
        empty="The router did not report any."
        naming
        start={{ proto: ["static"] }}
        icon={(e) =>
          live(e)?.gateways.length ? (
            <IconWorld size={18} />
          ) : (
            <IconNetwork size={18} />
          )
        }
        only={(e) => e.name !== "loopback"}
        // Without it, almost nothing works.
        fixed={(e) => e.name === lan}
        warning={(e) =>
          e.name === lan && (
            <Alert color="orange" icon={<IconInfoCircle size={20} />}>
              Everything behind the router depends on this network. After
              changing its address, devices have to connect again to get a new
              one. The router goes back by itself if it cannot reach this
              server.
            </Alert>
          )
        }
        kind={{
          of: ["network", "interface"],
          noun: "interface",
          fields: interfaceFields(props),
          label: (e) => e.name,
        }}
        columns={[
          {
            title: "Status",
            cell: (e) => {
              const now = live(e);
              if (!now) return null;
              return (
                <Group gap="xs">
                  <Status color={now.up ? "green" : "gray"}>
                    {now.up
                      ? `Up for ${duration(Number(now.uptimeSecs))}`
                      : "Down"}
                  </Status>
                  {now.errors.map((error) => (
                    <Badge key={error} color="red">
                      {error}
                    </Badge>
                  ))}
                </Group>
              );
            },
          },
          {
            title: "Kind",
            cell: (e) => PROTOCOLS[one(e, "proto")] ?? one(e, "proto"),
          },
          {
            title: "Device",
            cell: (e) => one(e, "device") || live(e)?.device,
          },
          {
            title: "Addresses",
            cell: (e) => {
              const now = live(e)?.addresses ?? [];
              return (now.length ? now : e.values.ipaddr)?.map((address) => (
                <div key={address}>{address}</div>
              ));
            },
          },
        ]}
      />
      <Shaping {...props} />
      {report && <Ports report={report} />}
      <EntryList
        {...props}
        title="Bridges and devices"
        about="A bridge joins ports to one network, like a switch"
        empty="There are no bridges or devices with settings of their own."
        start={{ type: ["bridge"] }}
        icon={() => <IconPlugConnected size={18} />}
        fixed={(e) => [lanDevice, lanBridge].includes(one(e, "name"))}
        kind={{
          of: ["network", "device"],
          noun: "device",
          label: (e) => one(e, "name") || "Device",
          fields: [
            {
              name: "name",
              label: "Name",
              placeholder: "br-guest",
              required: true,
            },
            {
              name: "type",
              label: "Kind",
              kind: "select",
              choices: Object.entries(DEVICES).map(([value, label]) => ({
                value,
                label,
              })),
            },
            {
              name: "ports",
              label: "Ports",
              kind: "list",
              suggestions: deviceNames,
              when: (v) => v.type?.[0] === "bridge",
            },
            {
              name: "ifname",
              label: "On top of",
              placeholder: "eth0",
              when: (v) => v.type?.[0] === "8021q",
            },
            {
              name: "vid",
              label: "VLAN",
              kind: "number",
              when: (v) => v.type?.[0] === "8021q",
            },
            { name: "macaddr", rare: true, label: "MAC address" },
            {
              name: "mtu",
              rare: true,
              label: "MTU",
              kind: "number",
              placeholder: "1500",
            },
            {
              name: "stp",
              label: "Prevent loops (STP)",
              kind: "switch",
              when: (v) => v.type?.[0] === "bridge",
            },
            {
              name: "igmp_snooping",
              label: "Send multicast only where it is wanted",
              kind: "switch",
              when: (v) => v.type?.[0] === "bridge",
            },
          ],
        }}
        columns={[
          {
            title: "Kind",
            cell: (e) => DEVICES[one(e, "type")] ?? one(e, "type"),
          },
          {
            title: "Ports",
            cell: (e) =>
              one(e, "vid")
                ? `${one(e, "ifname")}, VLAN ${one(e, "vid")}`
                : one(e, "ports"),
          },
          { title: "MAC address", plain: true, cell: (e) => one(e, "macaddr") },
        ]}
      />
      <EntryList
        {...props}
        title="VLANs on bridges"
        about="The bridge only lets through what is listed"
        empty="Splits the ports of a bridge into separate networks. Once there is one, the bridge only lets through what is listed."
        start={{ device: [lanBridge || "br-lan"] }}
        icon={() => <IconArrowsSplit2 size={18} />}
        warning={() => (
          <Alert color="orange" icon={<IconInfoCircle size={20} />}>
            With the first VLAN on a bridge, its interface has to use the device
            of that VLAN, such as br-lan.1. Otherwise the router goes back to
            the old config.
          </Alert>
        )}
        kind={{
          of: ["network", "bridge-vlan"],
          noun: "VLAN",
          label: (e) => `VLAN ${one(e, "vlan")}`,
          fields: [
            {
              name: "device",
              label: "Bridge",
              required: true,
            },
            { name: "vlan", label: "VLAN", kind: "number", required: true },
            {
              name: "ports",
              label: "Ports",
              help: "Such as lan1:u* for untagged and lan4:t for tagged",
              kind: "list",
            },
          ],
        }}
        columns={[
          { title: "Bridge", cell: (e) => one(e, "device") },
          { title: "Ports", cell: (e) => one(e, "ports") },
        ]}
      />
      <EntryList
        {...props}
        {...routes}
        kind={{
          of: ["network", "route"],
          noun: "route",
          fields: route(false),
          label: (e) => one(e, "target") || "Route",
        }}
      />
      <EntryList
        {...props}
        {...routes}
        title="IPv6 routes"
        kind={{
          of: ["network", "route6"],
          noun: "IPv6 route",
          fields: route(true),
          label: (e) => one(e, "target") || "Route",
        }}
      />
      {(report?.devices.length ?? 0) > 0 && (
        <Section title="Traffic" about="Of each device since it was started">
          <List
            items={report?.devices ?? []}
            id={(d) => d.name}
            title="Device"
            name={(d) => d.name}
            columns={[
              {
                title: "Link",
                cell: (d) => (
                  <Status color={d.up && d.carrier ? "green" : "gray"}>
                    {!d.up || !d.carrier
                      ? "Down"
                      : d.speed
                        ? `${linkSpeed(d.speed)}${d.halfDuplex ? ", half duplex" : ""}`
                        : "Up"}
                  </Status>
                ),
              },
              { title: "Received", cell: (d) => bytes(Number(d.rxBytes)) },
              { title: "Sent", cell: (d) => bytes(Number(d.txBytes)) },
              { title: "MAC address", plain: true, cell: (d) => d.mac },
              { title: "Members", cell: (d) => d.members.join(", ") },
            ]}
          />
        </Section>
      )}
      {device.online || (
        <Text size="sm" c="dimmed">
          The router is offline. Changes wait until it is back.
        </Text>
      )}
    </>
  );
}

function Role(props: TabProps) {
  const { device, detail, act } = props;
  const { busy, error, run } = useAction();
  const canEdit = useContext(CanEdit);
  const isAccessPoint = detail.settings?.accessPoint ?? false;
  const set = (accessPoint: boolean) =>
    run(() => act(() => save(device.id, (s) => ({ ...s, accessPoint }))));
  return (
    <Section
      title="Role in the site"
      about="The gateway connects the site to the internet and hands out addresses."
      action={
        <SegmentedControl
          disabled={busy || !canEdit}
          aria-label="Role in the site"
          value={isAccessPoint ? "ap" : "gateway"}
          onChange={(value) => set(value === "ap")}
          data={[
            { value: "gateway", label: "Gateway" },
            { value: "ap", label: "Access point" },
          ]}
        />
      }
    >
      {device.accessPoint && !isAccessPoint && (
        <Alert color="blue" icon={<IconAccessPoint size={20} />}>
          <Group justify="space-between" gap="sm">
            <Text size="sm" flex="1 1 240px">
              This router reaches the internet through its LAN, so it is
              probably an access point.
            </Text>
            <Button
              className="edits"
              size="xs"
              loading={busy}
              onClick={() => set(true)}
            >
              Make it an access point
            </Button>
          </Group>
        </Alert>
      )}
      <SimpleGrid cols={{ base: 1, sm: 2, lg: 3 }}>
        {detail.networks.map((network) => (
          <NetworkChoice key={network.id} network={network} {...props} />
        ))}
      </SimpleGrid>
      <Text size="sm" c="dimmed">
        The router's own networks keep their address, DHCP and firewall. The
        site only puts its Wi-Fi into them.
      </Text>
      {error && <ErrorNotice>{error}</ErrorNotice>}
    </Section>
  );
}

/** Which network of the site is on which port. */
function PortNetworks(props: TabProps) {
  const { detail } = props;
  const created = detail.networks.filter((n) => n.id !== 0 && !n.interface);
  const given = detail.settings?.ports.some((p) => p.network !== 0);
  if (created.length === 0 && !given) return null;
  return (
    <Section
      title="Networks on the ports"
      about="Give a port to a network of the site, such as the one for cameras. What is plugged in there needs no VLAN."
    >
      {detail.portsProblem ? (
        <Text size="sm" c="dimmed">
          {detail.portsProblem}
        </Text>
      ) : (
        <SimpleGrid cols={{ base: 2, sm: 3, lg: 4 }}>
          {detail.ports.map((port) => (
            <PortChoice
              key={port.name}
              port={port}
              networks={created}
              {...props}
            />
          ))}
        </SimpleGrid>
      )}
    </Section>
  );
}

function PortChoice({
  port: { name, network },
  networks,
  device,
  detail,
  act,
}: TabProps & { port: Port; networks: SiteNetwork[] }) {
  const { busy, error, run } = useAction();
  const canEdit = useContext(CanEdit);
  const link = detail.report?.devices.find((d) => d.name === name);
  const choices = [
    { value: "0", label: "LAN" },
    ...networks.map((n) => ({ value: String(n.id), label: n.name })),
  ];
  const isGone = !choices.some((c) => c.value === String(network));
  if (isGone) choices.unshift({ value: String(network), label: "Choose…" });
  return (
    <NativeSelect
      label={name}
      description={link && (link.carrier ? "Something is plugged in" : "Empty")}
      disabled={busy || !canEdit}
      value={network}
      errorProps={{ role: error ? "alert" : undefined }}
      error={error || (isGone && "Its network is gone")}
      onChange={(e) => {
        const chosen = Number(e.target.value);
        run(() =>
          act(() =>
            save(device.id, (s) => ({
              ...s,
              ports: [
                ...s.ports.filter((p) => p.name !== name),
                create(PortSchema, { name, network: chosen }),
              ],
            })),
          ),
        );
      }}
      data={choices}
    />
  );
}

/** Which network of the router is this one of the site. */
export function NetworkChoice({
  network: { id, name, vlan, interface: chosen, problem },
  device,
  detail,
  act,
}: Pick<TabProps, "device" | "detail" | "act"> & { network: SiteNetwork }) {
  const { busy, error, run } = useAction();
  const canEdit = useContext(CanEdit);
  const own = names(detail, "interface", (e) => !e.fromSite);
  const isLan = id === 0;
  const choices = own.map((value) => ({ value, label: value }));
  if (!isLan) choices.unshift({ value: "", label: "Created by the site" });
  if (!choices.some((c) => c.value === chosen))
    choices.unshift({
      value: chosen,
      label: isLan && problem ? "Choose…" : chosen,
    });
  const set = (name: string) =>
    run(() =>
      act(() =>
        save(device.id, (s) => ({
          ...s,
          ownNetworks: [
            ...s.ownNetworks.filter((o) => o.network !== id),
            ...(name
              ? [create(OwnNetworkSchema, { network: id, interface: name })]
              : []),
          ],
        })),
      ),
    );
  return (
    <NativeSelect
      label={isLan ? "LAN of the site" : `${name}, VLAN ${vlan}`}
      disabled={busy || !canEdit || own.length === 0}
      value={chosen}
      errorProps={{ role: error ? "alert" : undefined }}
      error={error || problem}
      onChange={(e) => set(e.target.value)}
      data={choices}
    />
  );
}
