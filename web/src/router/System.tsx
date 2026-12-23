import {
  Badge,
  Group,
  ScrollArea,
  SimpleGrid,
  Text,
  TextInput,
} from "@mantine/core";
import { IconSearch } from "@tabler/icons-react";
import { type ReactNode, useState } from "react";
import { Section } from "../ui";
import { isOn, one } from "./config";
import { EntryCard, type TabProps } from "./Edit";
import { posix, ZONES } from "./timezone";

export function System(props: TabProps) {
  const { report } = props.detail;
  return (
    <>
      <EntryCard
        {...props}
        title="Identity"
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
              [
                "Its clock",
                report?.system &&
                  new Date(Number(report.system.time) * 1000).toLocaleString(
                    [],
                    { dateStyle: "medium", timeStyle: "short" },
                  ),
              ],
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
          <Group>
            <Text size="sm">
              {isOn(one(e, "enabled"), true)
                ? one(e, "server") || "No servers"
                : "Not from the internet"}
            </Text>
            {isOn(one(e, "enable_server"), false) && (
              <Badge color="gray">Serves the network</Badge>
            )}
          </Group>
        )}
      </EntryCard>
      <Names
        title="Services"
        items={(report?.services ?? []).map((s) => ({
          name: s.name,
          about: s.running ? (
            <Badge color="green">Running</Badge>
          ) : (
            <Badge color="gray">{s.enabled ? "At start" : "Off"}</Badge>
          ),
        }))}
      />
      <Names
        title="Installed packages"
        items={(report?.packages ?? []).map((p) => ({
          name: p.name,
          about: (
            <Text size="xs" c="dimmed">
              {p.version}
            </Text>
          ),
        }))}
      />
    </>
  );
}

export function Facts({ facts }: { facts: [string, ReactNode][] }) {
  return (
    <SimpleGrid component="dl" cols={{ base: 2, md: 3 }} m={0} spacing="md">
      {facts
        .filter(([, value]) => value)
        .map(([label, value]) => (
          <div key={label}>
            <Text component="dt" size="xs" c="dimmed">
              {label}
            </Text>
            <Text component="dd" size="sm" fw={500} m={0}>
              {value}
            </Text>
          </div>
        ))}
    </SimpleGrid>
  );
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
              <Text size="sm" truncate title={name}>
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
