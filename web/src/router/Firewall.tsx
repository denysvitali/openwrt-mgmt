import { Badge, Group, Code as Inline, Text } from "@mantine/core";
import {
  IconArrowRight,
  IconDoorEnter,
  IconListCheck,
  IconShield,
} from "@tabler/icons-react";
import { type Entry, isOn, names, one } from "./config";
import { EntryCard, EntryList, type Field, type TabProps } from "./Edit";

const POLICIES = [
  { value: "ACCEPT", label: "Allow" },
  { value: "REJECT", label: "Refuse" },
  { value: "DROP", label: "Ignore silently" },
];
const FAMILY: Field = {
  name: "family",
  label: "Applies to",
  kind: "select",
  choices: [
    { value: "", label: "IPv4 and IPv6" },
    { value: "ipv4", label: "IPv4 only" },
    { value: "ipv6", label: "IPv6 only" },
  ],
};
const ENABLED: Field = {
  name: "enabled",
  label: "Turned on",
  kind: "switch",
  on: true,
};
const PROTOCOL: Field = {
  name: "proto",
  label: "Protocol",
  kind: "select",
  choices: [
    { value: "tcp udp", label: "TCP and UDP" },
    { value: "tcp", label: "TCP" },
    { value: "udp", label: "UDP" },
    { value: "icmp", label: "ICMP (ping)" },
    { value: "all", label: "Anything" },
  ],
};
const TOGGLE = { name: "enabled", not: false };

const policy = (name: string, label: string, help?: string): Field => ({
  name,
  label,
  help,
  kind: "select",
  choices: POLICIES,
  required: true,
});

function Policy({ entry, name }: { entry: Entry; name: string }) {
  const value = one(entry, name).toUpperCase();
  const label = POLICIES.find((p) => p.value === value)?.label ?? "–";
  return (
    <Badge color={value === "ACCEPT" ? "green" : value ? "red" : "gray"}>
      {label}
    </Badge>
  );
}

/** Rules can be about several protocols, and call the same thing differently. */
const protocol = (entry: Entry) => {
  const value = one(entry, "proto").toLowerCase();
  if (["all", "any", "*"].includes(value)) return "Any protocol";
  return (value || "tcp udp").toUpperCase().replaceAll(" ", " and ");
};

export function Firewall(props: TabProps) {
  const { detail } = props;
  const zoneNames = names(detail, "zone");
  const zones = zoneNames.map((value) => ({ value, label: value }));
  const zone = (value: string, none: string) =>
    value === "*" ? "Anywhere" : value || none;

  return (
    <>
      <EntryList
        {...props}
        title="Port forwards"
        about="Lets the internet reach a device at home"
        empty="Lets the internet reach a device at home, such as a game server."
        icon={() => <IconDoorEnter size={18} />}
        toggle={TOGGLE}
        start={{
          src: ["wan"],
          dest: ["lan"],
          proto: ["tcp udp"],
          target: ["DNAT"],
        }}
        only={(e) => ["", "DNAT"].includes(one(e, "target").toUpperCase())}
        kind={{
          of: ["firewall", "redirect"],
          noun: "port forward",
          label: (e) => one(e, "name") || `Port ${one(e, "src_dport") || "?"}`,
          fields: [
            ENABLED,
            { name: "name", label: "Name", placeholder: "Game server" },
            PROTOCOL,
            {
              name: "src_dport",
              label: "Port on the internet",
              help: "A port, or a range such as 5000-5010",
              required: true,
            },
            {
              name: "dest_ip",
              label: "Address of the device",
              placeholder: "192.168.1.20",
              help: "Give the device a fixed address, so that it stays the same.",
              required: true,
            },
            {
              name: "dest_port",
              label: "Port on the device",
              placeholder: "The same",
            },
            { name: "src", label: "From", kind: "select", choices: zones },
            { name: "dest", label: "To", kind: "select", choices: zones },
            {
              name: "src_ip",
              label: "Only from these addresses",
              placeholder: "Anywhere",
            },
            {
              name: "reflection",
              label: "Also works from inside, with the public address",
              kind: "switch",
              on: true,
            },
          ],
        }}
        facts={(e) => (
          <>
            <span>{protocol(e)}</span>
            <Group component="span" gap={6}>
              {one(e, "src")} port {one(e, "src_dport") || "any"}
              <IconArrowRight size={14} />
              <Inline>
                {one(e, "dest_ip")}
                {one(e, "dest_port") && `:${one(e, "dest_port")}`}
              </Inline>
            </Group>
          </>
        )}
      />
      <EntryList
        {...props}
        title="Rules"
        about="The first one that matches decides"
        empty="Rules are exceptions from what the zones say."
        icon={() => <IconListCheck size={18} />}
        toggle={TOGGLE}
        start={{ src: ["wan"], proto: ["tcp udp"], target: ["ACCEPT"] }}
        kind={{
          of: ["firewall", "rule"],
          noun: "rule",
          label: (e) => one(e, "name") || "Rule without a name",
          fields: [
            ENABLED,
            { name: "name", label: "Name", placeholder: "Allow SSH" },
            policy("target", "Do this"),
            PROTOCOL,
            {
              name: "src",
              label: "From",
              kind: "select",
              choices: [
                ...zones,
                { value: "*", label: "Anywhere" },
                { value: "", label: "The router itself" },
              ],
            },
            {
              name: "src_ip",
              label: "From these addresses",
              placeholder: "Any",
            },
            {
              name: "src_port",
              label: "From these ports",
              placeholder: "Any",
              // Hardly ever what people want.
              when: () => false,
            },
            {
              name: "dest",
              label: "To",
              kind: "select",
              choices: [
                { value: "", label: "The router itself" },
                ...zones,
                { value: "*", label: "Anywhere else" },
              ],
            },
            {
              name: "dest_ip",
              label: "To these addresses",
              placeholder: "Any",
            },
            {
              name: "dest_port",
              label: "To these ports",
              placeholder: "Any, or for example 80 443",
              when: (v) => !["icmp", "all"].includes(v.proto?.[0] ?? ""),
            },
            {
              name: "icmp_type",
              label: "Kinds of ICMP",
              kind: "list",
              suggestions: ["echo-request", "echo-reply", "time-exceeded"],
              when: (v) => v.proto?.[0] === "icmp",
            },
            { name: "src_mac", label: "MAC address", when: () => false },
            {
              name: "limit",
              label: "At most",
              placeholder: "10/second",
              when: () => false,
            },
            FAMILY,
          ],
        }}
        facts={(e) => (
          <>
            <Policy entry={e} name="target" />
            <span>
              {protocol(e)}
              {one(e, "dest_port") && ` ${one(e, "dest_port")}`}
            </span>
            <Group component="span" gap={6}>
              {zone(one(e, "src"), "Router")} {one(e, "src_ip")}
              <IconArrowRight size={14} />
              {zone(one(e, "dest"), "Router")} {one(e, "dest_ip")}
            </Group>
          </>
        )}
      />
      <EntryList
        {...props}
        title="Zones"
        about="Groups of networks with the same rights"
        empty="The router did not report any."
        icon={() => <IconShield size={18} />}
        start={{ input: ["REJECT"], output: ["ACCEPT"], forward: ["REJECT"] }}
        fixed={(e) => ["lan", "wan"].includes(one(e, "name"))}
        kind={{
          of: ["firewall", "zone"],
          noun: "zone",
          label: (e) => one(e, "name") || "Zone",
          fields: [
            {
              name: "name",
              label: "Name",
              help: "Up to 11 letters, digits, - and _",
              required: true,
            },
            {
              name: "network",
              label: "Networks",
              kind: "list",
              suggestions: names(detail, "interface"),
            },
            policy("input", "Connections to the router itself"),
            policy("output", "Connections from the router"),
            policy("forward", "Between networks of this zone"),
            {
              name: "masq",
              label: "Hide devices behind the router's address (NAT)",
              help: "Needed on the way to the internet.",
              kind: "switch",
            },
            {
              name: "mtu_fix",
              label: "Fix the size of packets (MSS clamping)",
              kind: "switch",
            },
            FAMILY,
          ],
        }}
        facts={(e) => (
          <>
            <span>{one(e, "network") || "No networks"}</span>
            <Group component="span" gap={6}>
              To the router <Policy entry={e} name="input" />
            </Group>
            <Group component="span" gap={6}>
              Between its networks <Policy entry={e} name="forward" />
            </Group>
            {isOn(one(e, "masq"), false) && <Badge color="gray">NAT</Badge>}
          </>
        )}
      />
      <EntryList
        {...props}
        title="Who reaches whom"
        about="Everything else between zones is not allowed"
        empty="No zone reaches another one."
        icon={() => <IconArrowRight size={18} />}
        toggle={TOGGLE}
        start={{ src: ["lan"], dest: ["wan"] }}
        kind={{
          of: ["firewall", "forwarding"],
          noun: "permission",
          label: (e) => `${one(e, "src")} → ${one(e, "dest")}`,
          fields: [
            ENABLED,
            {
              name: "src",
              label: "This zone",
              kind: "select",
              choices: zones,
              required: true,
            },
            {
              name: "dest",
              label: "reaches",
              kind: "select",
              choices: zones,
              required: true,
            },
            FAMILY,
          ],
        }}
        facts={(e) => {
          const family = one(e, "family");
          return family && <span>{family.replace("ipv", "IPv")} only</span>;
        }}
      />
      <EntryCard
        {...props}
        title="Defaults"
        about="For what no zone is about"
        kind={{
          of: ["firewall", "defaults"],
          noun: "defaults",
          label: () => "Firewall defaults",
          fields: [
            policy("input", "To the router"),
            policy("output", "From the router"),
            policy("forward", "Through the router"),
            {
              name: "syn_flood",
              label: "Protect against SYN floods",
              kind: "switch",
            },
            {
              name: "drop_invalid",
              label: "Ignore packets that belong to no connection",
              kind: "switch",
            },
            {
              name: "flow_offloading",
              label: "Speed up connections (flow offloading)",
              help: "Traffic shaping such as SQM does not see these connections.",
              kind: "switch",
            },
            {
              name: "flow_offloading_hw",
              label: "Use the hardware for it",
              kind: "switch",
              when: (v) => isOn(v.flow_offloading?.[0] ?? "", false),
            },
          ],
        }}
      >
        {(e) => (
          <Group>
            {(
              [
                ["input", "To the router"],
                ["output", "From the router"],
                ["forward", "Through the router"],
              ] as const
            ).map(([name, label]) => (
              <Group key={name} gap={6}>
                <Text size="sm" c="dimmed">
                  {label}
                </Text>
                <Policy entry={e} name={name} />
              </Group>
            ))}
            {isOn(one(e, "flow_offloading"), false) && (
              <Badge color="gray">Flow offloading</Badge>
            )}
          </Group>
        )}
      </EntryCard>
    </>
  );
}
