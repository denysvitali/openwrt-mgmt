import {
  IconAddressBook,
  IconMapPin2,
  IconWorldWww,
} from "@tabler/icons-react";
import { Facts } from "../ui";
import { type Entry, isOn, lanOf, names, one } from "./config";
import { EntryCard, EntryList, type Field, type TabProps } from "./Edit";

const v6 = (name: string, label: string): Field => ({
  name,
  rare: true,
  label,
  kind: "select",
  choices: [
    { value: "", label: "Off" },
    { value: "server", label: "On" },
    { value: "relay", label: "From the provider (relay)" },
    { value: "hybrid", label: "On, or relay if possible" },
    { value: "disabled", label: "Off, whatever the default is" },
  ],
});

/** The first and last number that devices get, as they are counted in UCI. */
function range(entry: Entry) {
  const start = Number(one(entry, "start"));
  const limit = Number(one(entry, "limit"));
  if (!start || !limit) return "";
  // Only counts from the start of the network, which is what we know of it.
  return `${start} to ${start + limit - 1}`;
}

export function Dhcp(props: TabProps) {
  const networks = names(props.detail, "interface").map((value) => ({
    value,
    label: value,
  }));
  return (
    <>
      <EntryList
        {...props}
        title="Address pools"
        about="Which addresses devices get in each network"
        empty="This router does not hand out addresses."
        icon={() => <IconAddressBook size={18} />}
        toggle={{ name: "ignore", not: true }}
        start={{
          interface: [lanOf(props.detail)],
          start: ["100"],
          limit: ["150"],
          leasetime: ["12h"],
        }}
        kind={{
          of: ["dhcp", "dhcp"],
          noun: "address pool",
          label: (e) => one(e, "interface") || e.name || "Pool",
          fields: [
            {
              name: "ignore",
              label: "Hand out addresses",
              kind: "switch",
              not: true,
            },
            {
              name: "interface",
              label: "Network",
              kind: "select",
              choices: networks,
              required: true,
            },
            {
              name: "start",
              label: "First address",
              help: "Counted from the start of the network: 100 is 192.168.1.100",
              kind: "number",
            },
            { name: "limit", label: "How many", kind: "number" },
            {
              name: "leasetime",
              label: "Valid for",
              placeholder: "12h",
              help: "Such as 30m, 12h or 7d",
            },
            {
              name: "dhcp_option",
              rare: true,
              label: "DHCP options",
              help: "Such as 6,192.168.1.5 for another DNS server",
              kind: "list",
            },
            {
              name: "force",
              rare: true,
              label: "Even if there is another DHCP server",
              kind: "switch",
            },
            v6("ra", "Announce IPv6 (RA)"),
            v6("dhcpv6", "Hand out IPv6 addresses (DHCPv6)"),
          ],
        }}
        columns={[
          {
            title: "Addresses",
            cell: (e) => {
              if (isOn(one(e, "ignore"), false)) return "Off";
              // Such as the one of the lan, on a router without one.
              const used = networks.some(
                (n) => n.value === one(e, "interface"),
              );
              return used ? range(e) : "No such network";
            },
          },
          { title: "Valid for", cell: (e) => one(e, "leasetime") },
          {
            title: "IPv6",
            cell: (e) =>
              ["server", "hybrid"].includes(one(e, "ra")) ? "On" : "Off",
          },
        ]}
      />
      <EntryList
        {...props}
        title="Fixed addresses"
        about="Only on this router. Those of the site are easier to keep."
        empty="Give a device the same address every time. If you add it to the site instead, it stays when you replace this router."
        icon={() => <IconMapPin2 size={18} />}
        start={{}}
        kind={{
          of: ["dhcp", "host"],
          noun: "fixed address",
          label: (e) => one(e, "name") || one(e, "mac") || "Device",
          fields: [
            { name: "name", label: "Name", placeholder: "printer" },
            {
              name: "mac",
              label: "MAC address",
              placeholder: "02:00:00:aa:bb:cc",
              required: true,
            },
            {
              name: "ip",
              label: "IP address",
              placeholder: "192.168.1.20",
              required: true,
            },
            { name: "leasetime", label: "Valid for", when: () => false },
          ],
        }}
        columns={[
          { title: "IP address", plain: true, cell: (e) => one(e, "ip") },
          { title: "MAC address", plain: true, cell: (e) => one(e, "mac") },
        ]}
      />
      <EntryList
        {...props}
        title="Local names"
        about="Names that this router answers itself"
        empty="Give an address a name that works in your network, such as nas.lan."
        icon={() => <IconWorldWww size={18} />}
        start={{}}
        kind={{
          of: ["dhcp", "domain"],
          noun: "local name",
          label: (e) => one(e, "name") || "Name",
          fields: [
            {
              name: "name",
              label: "Name",
              placeholder: "nas.lan",
              required: true,
            },
            {
              name: "ip",
              label: "IP address",
              placeholder: "192.168.1.20",
              required: true,
            },
          ],
        }}
        columns={[
          { title: "IP address", plain: true, cell: (e) => one(e, "ip") },
        ]}
      />
      <EntryCard
        {...props}
        title="DNS"
        about="How this router looks up names for all devices"
        kind={{
          of: ["dhcp", "dnsmasq"],
          noun: "DNS",
          label: () => "DNS",
          fields: [
            {
              name: "server",
              label: "Ask these servers",
              help: "Or /example.com/10.0.0.1 to ask a server about one domain only",
              kind: "list",
            },
            {
              name: "noresolv",
              label: "Also ask the servers of the provider",
              kind: "switch",
              not: true,
            },
            { name: "domain", label: "Domain of your network" },
            {
              name: "local",
              rare: true,
              label: "Never ask others about",
              placeholder: "/lan/",
            },
            {
              name: "rebind_protection",
              label: "Refuse public names with private addresses",
              help: "Keeps websites from attacking devices at home (DNS rebinding).",
              kind: "switch",
              on: true,
            },
            {
              name: "rebind_domain",
              rare: true,
              label: "Except for these domains",
              kind: "list",
              when: (v) => isOn(v.rebind_protection?.[0] ?? "", true),
            },
            {
              name: "filter_aaaa",
              rare: true,
              label: "Leave out IPv6 addresses",
              kind: "switch",
            },
            {
              name: "localservice",
              rare: true,
              label: "Only answer devices in own networks",
              kind: "switch",
              on: true,
            },
            {
              name: "cachesize",
              rare: true,
              label: "Names to remember",
              kind: "number",
              placeholder: "1000",
            },
          ],
        }}
      >
        {(e) => (
          <Facts
            facts={[
              [
                "Asks",
                one(e, "server").replaceAll(" ", ", ") ||
                  "The servers of the provider",
              ],
              ["Domain", one(e, "domain")],
              [
                "Public names with private addresses",
                isOn(one(e, "rebind_protection"), true) ? "Refused" : "Allowed",
              ],
            ]}
          />
        )}
      </EntryCard>
    </>
  );
}
