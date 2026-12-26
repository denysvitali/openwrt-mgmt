import { Stack, Text } from "@mantine/core";
import {
  IconArrowRight,
  IconDoorEnter,
  IconListCheck,
  IconShield,
} from "@tabler/icons-react";
import { OpeningStatus } from "../Devices";
import { Facts, Section, Status } from "../ui";
import { type Entry, isOn, names, one } from "./config";
import { EntryCard, EntryList, type Field, type TabProps } from "./Edit";

const POLICIES = [
  { value: "ACCEPT", label: "Allow" },
  { value: "REJECT", label: "Refuse" },
  { value: "DROP", label: "Ignore silently" },
];
const FAMILY: Field = {
  name: "family",
  rare: true,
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
    <Status
      color={
        // A rule that is off does nothing.
        !value || !isOn(one(entry, "enabled"), true)
          ? "gray"
          : value === "ACCEPT"
            ? "green"
            : "red"
      }
    >
      {label}
    </Status>
  );
}

/** Zones can be about networks that are long gone. */
function Networks({ entry, known }: { entry: Entry; known: string[] }) {
  const all = one(entry, "network").split(" ").filter(Boolean);
  const there = all.filter((name) => known.includes(name));
  if (there.length) return there.join(", ");
  return (
    <Text size="sm" c="dimmed" title={all.join(", ")}>
      {all.length ? "None that exist" : "None"}
    </Text>
  );
}

/** Rules can be about several protocols, and call the same thing differently. */
const protocol = (entry: Entry) => {
  const value = one(entry, "proto").toLowerCase();
  if (["all", "any", "*"].includes(value)) return "Any protocol";
  return (value || "tcp udp").toUpperCase().replaceAll(" ", " and ");
};

export function Firewall(props: TabProps) {
  const { detail, device } = props;
  const zoneNames = names(detail, "zone");
  const networks = names(detail, "interface");
  const { lanZone: lan, internetZone: wan } = detail;
  const zones = zoneNames.map((value) => ({ value, label: value }));
  const zone = (value: string, none: string) =>
    value === "*" ? "Anywhere" : value || none;

  return (
    <>
      {device.openings.length > 0 && (
        <Section
          title={device.networkInFront ? "From outside" : "From the internet"}
          about={
            device.networkInFront
              ? `What the firewall of this router lets in right now. Another router is in front of it, so the internet only gets here if that one lets it, but everything in ${device.networkInFront} can.`
              : "What the firewall of this router lets in right now"
          }
        >
          <Stack gap={6}>
            {device.openings.map((opening) => (
              <OpeningStatus key={opening.text} opening={opening} />
            ))}
          </Stack>
        </Section>
      )}
      <EntryList
        {...props}
        title="Port forwards"
        about="Lets the internet reach a device inside"
        empty="Lets the internet reach a device inside, such as a game server."
        icon={() => <IconDoorEnter size={18} />}
        toggle={TOGGLE}
        start={{
          src: [wan],
          dest: [lan],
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
              group: "From",
              label: "Port on the internet",
              help: "A port, or a range such as 5000-5010",
              required: true,
            },
            {
              name: "dest_ip",
              group: "To",
              label: "Address of the device",
              placeholder: "192.168.1.20",
              help: "Give the device a fixed address, so that it stays the same.",
              required: true,
            },
            {
              name: "dest_port",
              group: "To",
              label: "Port on the device",
              placeholder: "The same",
            },
            {
              name: "src",
              group: "From",
              label: "Zone",
              kind: "select",
              choices: zones,
              required: true,
            },
            {
              name: "dest",
              group: "To",
              label: "Zone",
              kind: "select",
              choices: zones,
            },
            {
              name: "src_ip",
              rare: true,
              label: "Only from these addresses",
              placeholder: "Anywhere",
            },
            {
              name: "reflection",
              rare: true,
              label: "Also works from inside, with the public address",
              kind: "switch",
              on: true,
            },
          ],
        }}
        columns={[
          { title: "Protocol", cell: protocol },
          {
            title: "From",
            cell: (e) =>
              `${one(e, "src")}, port ${one(e, "src_dport") || "any"}`,
          },
          {
            title: "To",
            cell: (e) =>
              [one(e, "dest_ip"), one(e, "dest_port")]
                .filter(Boolean)
                .join(":"),
          },
        ]}
      />
      <EntryList
        {...props}
        title="Rules"
        about="The first one that matches decides"
        empty="Rules are exceptions from what the zones say."
        icon={() => <IconListCheck size={18} />}
        toggle={TOGGLE}
        start={{ src: [wan || lan], proto: ["tcp udp"], target: ["ACCEPT"] }}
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
              group: "From",
              label: "Zone",
              kind: "select",
              choices: [
                ...zones,
                { value: "*", label: "Anywhere" },
                { value: "", label: "The router itself" },
              ],
            },
            {
              name: "src_ip",
              rare: true,
              label: "From these addresses",
              placeholder: "Any",
            },
            {
              name: "src_port",
              group: "From",
              label: "Ports",
              placeholder: "Any",
              // Hardly ever what people want.
              when: () => false,
            },
            {
              name: "dest",
              group: "To",
              label: "Zone",
              kind: "select",
              choices: [
                { value: "", label: "The router itself" },
                ...zones,
                { value: "*", label: "Anywhere else" },
              ],
            },
            {
              name: "dest_ip",
              group: "To",
              label: "Addresses",
              placeholder: "Any",
            },
            {
              name: "dest_port",
              group: "To",
              label: "Ports",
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
            {
              name: "src_mac",
              group: "From",
              label: "MAC address",
              when: () => false,
            },
            {
              name: "start_time",
              label: "From, each day",
              when: () => false,
            },
            {
              name: "stop_time",
              label: "To, each day",
              when: () => false,
            },
            {
              name: "weekdays",
              label: "Only on",
              when: () => false,
            },
            {
              name: "limit",
              label: "At most",
              placeholder: "10/second",
              when: () => false,
            },
            FAMILY,
          ],
        }}
        columns={[
          { title: "Action", cell: (e) => <Policy entry={e} name="target" /> },
          {
            title: "Protocol",
            cell: (e) => `${protocol(e)} ${one(e, "dest_port")}`,
          },
          {
            title: "From",
            cell: (e) => `${zone(one(e, "src"), "Router")} ${one(e, "src_ip")}`,
          },
          {
            title: "To",
            cell: (e) =>
              `${zone(one(e, "dest"), "Router")} ${one(e, "dest_ip")}`,
          },
        ]}
      />
      <EntryList
        {...props}
        title="Zones"
        about="Groups of networks with the same rights"
        empty="The router did not report any."
        icon={() => <IconShield size={18} />}
        start={{ input: ["REJECT"], output: ["ACCEPT"], forward: ["REJECT"] }}
        fixed={(e) => [lan, wan].includes(one(e, "name"))}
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
              suggestions: networks,
            },
            {
              ...policy("input", "To the router itself"),
              group: "Connections",
            },
            { ...policy("output", "From the router"), group: "Connections" },
            {
              ...policy("forward", "Between networks of this zone"),
              group: "Connections",
            },
            {
              name: "masq",
              group: "Connections",
              label: "Hide devices behind the router's address (NAT)",
              help: "Needed on the way to the internet.",
              kind: "switch",
            },
            {
              name: "mtu_fix",
              rare: true,
              label: "Fix the size of packets (MSS clamping)",
              kind: "switch",
            },
            FAMILY,
          ],
        }}
        columns={[
          {
            title: "Networks",
            cell: (e) => <Networks entry={e} known={networks} />,
          },
          {
            title: "To the router",
            cell: (e) => <Policy entry={e} name="input" />,
          },
          {
            title: "Between its networks",
            cell: (e) => <Policy entry={e} name="forward" />,
          },
          {
            title: "NAT",
            cell: (e) => (isOn(one(e, "masq"), false) ? "On" : "Off"),
          },
        ]}
      />
      <EntryList
        {...props}
        title="Who reaches whom"
        about="Everything else between zones is not allowed"
        empty="No zone reaches another one."
        icon={() => <IconArrowRight size={18} />}
        toggle={TOGGLE}
        start={{ src: [lan], dest: [wan] }}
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
        columns={[
          {
            title: "Applies to",
            cell: (e) =>
              one(e, "family")
                ? `${one(e, "family").replace("ipv", "IPv")} only`
                : "IPv4 and IPv6",
          },
        ]}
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
          <Facts
            facts={[
              ["To the router", <Policy key="in" entry={e} name="input" />],
              ["From the router", <Policy key="out" entry={e} name="output" />],
              [
                "Through the router",
                <Policy key="through" entry={e} name="forward" />,
              ],
              [
                "Flow offloading",
                isOn(one(e, "flow_offloading"), false) && "On",
              ],
            ]}
          />
        )}
      </EntryCard>
    </>
  );
}
