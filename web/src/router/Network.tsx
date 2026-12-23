import { Alert, Badge, Group, SegmentedControl, Text } from "@mantine/core";
import {
  IconArrowsSplit2,
  IconInfoCircle,
  IconNetwork,
  IconPlugConnected,
  IconRoute,
  IconWorld,
} from "@tabler/icons-react";
import { bytes, duration, linkSpeed } from "../format";
import { ErrorNotice, List, Section, Status, useAction } from "../ui";
import { type Entry, names, one, type Values } from "./config";
import { EntryList, type Field, save, type TabProps } from "./Edit";
import { Ports } from "./Ports";

const PROTOCOLS: Record<string, string> = {
  static: "Fixed address",
  dhcp: "Automatic (DHCP)",
  dhcpv6: "Automatic IPv6 (DHCPv6)",
  pppoe: "Login at the provider (PPPoE)",
  none: "No address",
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
      label: "IPv4 address",
      help: "With the size of the network, such as 192.168.1.1/24",
      kind: "list",
      when: has("static"),
    },
    { name: "netmask", label: "Netmask", when: () => false },
    { name: "gateway", label: "Gateway", when: has("static") },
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
      label: "Size of the IPv6 network it hands on",
      placeholder: "60",
      kind: "number",
      when: has("static"),
    },
    { name: "username", label: "User name", when: has("pppoe") },
    {
      name: "password",
      label: "Password",
      kind: "password",
      when: has("pppoe"),
    },
    {
      name: "peerdns",
      label: "Use the DNS servers of the provider",
      kind: "switch",
      on: true,
      when: has("dhcp", "dhcpv6", "pppoe"),
    },
    {
      name: "dns",
      label: "DNS servers",
      kind: "list",
      placeholder: "9.9.9.9",
      when: (v) => !has("none")(v),
    },
    {
      name: "defaultroute",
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
    empty: "Tell the router how to reach networks behind other routers.",
    start: { interface: ["lan"] },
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
        fixed={(e) => e.name === "lan"}
        warning={(e) =>
          e.name === "lan" && (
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
      {report && <Ports report={report} />}
      <EntryList
        {...props}
        title="Bridges and devices"
        about="A bridge joins ports to one network, like a switch"
        empty="There are no bridges or devices with settings of their own."
        start={{ type: ["bridge"] }}
        icon={() => <IconPlugConnected size={18} />}
        fixed={(e) => one(e, "name") === report?.lanDevice}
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
              choices: [
                { value: "", label: "Existing port" },
                { value: "bridge", label: "Bridge" },
                { value: "8021q", label: "VLAN" },
              ],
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
          { title: "Kind", cell: (e) => one(e, "type") || "port" },
          { title: "Ports", cell: (e) => one(e, "ports") },
          { title: "MAC address", cell: (e) => one(e, "macaddr") },
        ]}
      />
      <EntryList
        {...props}
        title="VLANs on bridges"
        empty="Splits the ports of a bridge into separate networks. Once there is one, the bridge only lets through what is listed."
        start={{ device: [report?.lanDevice || "br-lan"] }}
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
              { title: "MAC address", cell: (d) => d.mac },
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

function Role({ device, detail, act }: TabProps) {
  const { busy, error, run } = useAction();
  return (
    <Section
      title="Role in the site"
      about="The gateway connects the site to the internet and hands out addresses. This decides what the router gets from the site, it does not change its LAN."
    >
      <SegmentedControl
        disabled={busy}
        aria-label="Role in the site"
        value={detail.settings?.accessPoint ? "ap" : "gateway"}
        onChange={(value) =>
          run(() =>
            act(() =>
              save(device.id, (s) => ({ ...s, accessPoint: value === "ap" })),
            ),
          )
        }
        data={[
          { value: "gateway", label: "Gateway" },
          { value: "ap", label: "Access point" },
        ]}
      />
      {error && <ErrorNotice>{error}</ErrorNotice>}
    </Section>
  );
}
