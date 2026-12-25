import { Group, ScrollArea, SimpleGrid, Text, TextInput } from "@mantine/core";
import { IconSearch } from "@tabler/icons-react";
import { type ReactNode, useState } from "react";
import {
  Https,
  type Limits as RouterLimits,
} from "../../gen/openwrt_mgmt/agent/v1/agent_pb";
import type { Device } from "../../gen/openwrt_mgmt/portal/v1/portal_pb";
import { dateTime } from "../format";
import { Openwrt } from "../Openwrt";
import { Facts, Section, Status } from "../ui";
import { type Entry, isOn, one } from "./config";
import { EntryCard, type TabProps } from "./Edit";
import { posix, ZONES } from "./timezone";

export function System(props: TabProps & { devices: Device[] }) {
  const { report } = props.detail;
  return (
    <>
      <Limits limits={report?.limits} />
      {!report?.limits?.onlyMonitor && (
        <Openwrt
          device={props.device}
          status={report?.firmware}
          problem={props.detail.openwrtProblem}
          others={props.devices.some((d) => d.openwrtSilent)}
          act={props.act}
        />
      )}
      <EntryCard
        {...props}
        title="Identity"
        about="What this router is called, and its time zone"
        kind={{
          of: ["system", "system"],
          noun: "system",
          label: () => "System",
          fields: [
            {
              name: "hostname",
              label: "Name of the router",
              help: "Letters, digits and dashes",
              required: true,
            },
            { name: "description", label: "Description" },
            { name: "notes", label: "Notes" },
            {
              name: "zonename",
              label: "Time zone",
              kind: "select",
              choices: ZONES.map((value) => ({
                value,
                label: value.replaceAll("_", " "),
              })),
              also: (zone) => ({ timezone: [posix(zone)] }),
            },
          ],
        }}
      >
        {(e) => (
          <Facts
            facts={[
              ["Name", one(e, "hostname")],
              ["Description", one(e, "description")],
              ["Notes", one(e, "notes")],
              ["Time zone", one(e, "zonename") || one(e, "timezone") || "UTC"],
              ["Its clock", report?.system && dateTime(report.system.time)],
            ]}
          />
        )}
      </EntryCard>
      <EntryCard
        {...props}
        title="Time"
        about="Without the right time, encrypted connections fail"
        kind={{
          of: ["system", "timeserver"],
          noun: "time",
          label: () => "Time servers",
          fields: [
            {
              name: "enabled",
              label: "Get the time from the internet",
              kind: "switch",
              on: true,
            },
            { name: "server", label: "Time servers", kind: "list" },
            {
              name: "use_dhcp",
              label: "Also use those of the provider",
              kind: "switch",
              on: true,
            },
            {
              name: "enable_server",
              label: "Be a time server for the network",
              kind: "switch",
            },
          ],
        }}
      >
        {(e) => (
          <Facts
            facts={[
              [
                "Time servers",
                isOn(one(e, "enabled"), true)
                  ? one(e, "server").replaceAll(" ", ", ") || "None"
                  : "Not from the internet",
              ],
              [
                "Serves the network",
                isOn(one(e, "enable_server"), false) && "Yes",
              ],
            ]}
          />
        )}
      </EntryCard>
      <EntryCard
        {...props}
        title="Web interface"
        about="LuCI, the pages of the router itself"
        only={(e) => e.name === "main"}
        kind={{
          of: ["uhttpd", "uhttpd"],
          noun: "web interface",
          label: () => "Web interface",
          fields: [
            {
              name: "redirect_https",
              label: "Always use HTTPS",
              help: "For this router, this counts more than what its site says.",
              kind: "switch",
            },
          ],
        }}
      >
        {(e) => <WebInterface entry={e} https={report?.https} />}
      </EntryCard>
      <Names
        title="Services"
        items={(report?.services ?? []).map((s) => ({
          name: s.name,
          about: s.running ? (
            <Status color="green">Running</Status>
          ) : (
            // It should run, unless it only has something to do at the start.
            <Status color="gray">{s.enabled ? "At start" : "Off"}</Status>
          ),
        }))}
      />
      <Names
        title="Installed packages"
        items={(report?.packages ?? []).map((p) => ({
          name: p.name,
          about: (
            <Text size="xs" c="dimmed" truncate title={p.version}>
              {p.version}
            </Text>
          ),
        }))}
      />
    </>
  );
}

/** What this server may not do here, whatever is set in the portal. */
function Limits({ limits }: { limits?: RouterLimits }) {
  const all = [
    limits?.onlyMonitor && "It only allows monitoring and updates of its agent",
    limits?.noTailscale && "It does not allow Tailscale",
    limits?.noWifiPasswords && "It does not give out its Wi-Fi passwords",
  ].filter(Boolean);
  if (all.length === 0) return null;
  return (
    <Section
      title="Limits"
      about="Set on the router itself, or because its OpenWrt is older than 25.12"
    >
      {all.map((limit) => (
        <Status key={String(limit)} color="gray">
          {limit}
        </Status>
      ))}
    </Section>
  );
}

function WebInterface({ entry, https }: { entry: Entry; https?: Https }) {
  const only = isOn(one(entry, "redirect_https"), false);
  const lacking = only ? "orange" : "gray";
  switch (https) {
    case Https.ON:
      return only ? (
        <Status color="green">Opens with HTTPS only</Status>
      ) : (
        <Status color="gray">Opens with and without HTTPS</Status>
      );
    case Https.OFF:
      return (
        <Status color={lacking}>
          {entry.hidden.includes("listen_https")
            ? "No HTTPS, because it has no certificate yet"
            : "No HTTPS, because its config has no address for that (listen_https)"}
        </Status>
      );
    case Https.PORT_TAKEN:
      return (
        <Status color={lacking}>
          No HTTPS, because another program on this router uses its port
        </Status>
      );
    case Https.UNSUPPORTED:
      return (
        <Status color={lacking}>
          No HTTPS. Install the package luci-ssl on this router, and restart it.
        </Status>
      );
    default:
      return <Status color="gray">Not running</Status>;
  }
}

/** A long list to look something up in. */
function Names({
  title,
  items,
}: {
  title: string;
  items: { name: string; about: ReactNode }[];
}) {
  const [search, setSearch] = useState("");
  if (items.length === 0) return null;
  const shown = items.filter((i) => i.name.includes(search.toLowerCase()));
  return (
    <Section title={`${title} (${items.length})`}>
      <TextInput
        type="search"
        leftSection={<IconSearch size={18} />}
        aria-label={`Search ${title.toLowerCase()}`}
        placeholder="Search"
        value={search}
        onChange={(e) => setSearch(e.target.value)}
      />
      <ScrollArea.Autosize mah={320} type="auto">
        <SimpleGrid
          cols={{ base: 1, xs: 2, lg: 3 }}
          spacing="lg"
          verticalSpacing={6}
          pr="md"
        >
          {shown.map(({ name, about }) => (
            <Group key={name} justify="space-between" wrap="nowrap" gap="xs">
              <Text size="sm" truncate title={name} flex="none" maw="70%">
                {name}
              </Text>
              {about}
            </Group>
          ))}
        </SimpleGrid>
      </ScrollArea.Autosize>
    </Section>
  );
}
