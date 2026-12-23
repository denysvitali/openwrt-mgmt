import {
  Badge,
  Card,
  Flex,
  Group,
  Code as Inline,
  RingProgress,
  SimpleGrid,
  Stack,
  Text,
} from "@mantine/core";
import type { Device } from "../../gen/openwrt_mgmt/portal/v1/portal_pb";
import { Charts } from "../Charts";
import { strain } from "../Devices";
import { bitRate, bytes, duration, percent } from "../format";
import { Key, Section } from "../ui";
import type { TabProps } from "./Edit";
import { Ports } from "./Ports";
import { Facts } from "./System";

export function Overview({
  device,
  detail,
  loadedAt,
}: TabProps & { loadedAt?: Date }) {
  const { report } = detail;
  return (
    <>
      {device.summary && <Gauges {...{ device, detail }} />}
      <Internet {...{ device, detail }} />
      {report && <Ports report={report} />}
      <Charts
        device={device.id}
        uplink={report?.uplinkDevice ?? ""}
        loadedAt={loadedAt}
      />
      <Hardware device={device} detail={detail} />
    </>
  );
}

function Gauges({ device, detail }: Pick<TabProps, "device" | "detail">) {
  const { summary } = device;
  const system = detail.report?.system;
  if (!summary) return null;
  const { cpu, temperature, memoryUsed, memoryTotal } = summary;
  const storage = system && Number(system.storageTotal);
  const used = storage && storage - Number(system.storageAvailable);
  return (
    <SimpleGrid cols={{ base: 2, md: 4 }} spacing={{ base: "sm", md: "md" }}>
      <Gauge
        label="Processor"
        value={cpu}
        about={`Load ${summary.load.toFixed(2)}`}
      />
      <Gauge
        label="Memory"
        value={memoryUsed / memoryTotal}
        about={`of ${bytes(memoryTotal)}`}
      />
      <Gauge
        label="Storage"
        value={storage ? (used ?? 0) / storage : undefined}
        about={storage ? `of ${bytes(storage)}` : "Not reported"}
      />
      <Gauge
        label="Temperature"
        value={temperature === undefined ? undefined : temperature / 110}
        text={
          temperature === undefined ? undefined : `${Math.round(temperature)}°`
        }
        about={temperature === undefined ? "No sensor" : "Hottest sensor"}
      />
    </SimpleGrid>
  );
}

function Gauge({
  label,
  value,
  text,
  about,
}: {
  label: string;
  /** From 0 to 1. */
  value?: number;
  text?: string;
  about: string;
}) {
  return (
    <Card padding="md">
      <Flex
        gap="sm"
        direction={{ base: "column", xs: "row" }}
        align="center"
        ta={{ base: "center", xs: "left" }}
      >
        <RingProgress
          size={68}
          thickness={6}
          roundCaps
          aria-label={label}
          sections={
            value === undefined
              ? []
              : [{ value: value * 100, color: strain(value) }]
          }
          label={
            <Text ta="center" size="xs" fw={700}>
              {value === undefined ? "–" : (text ?? percent(value))}
            </Text>
          }
        />
        <div style={{ minWidth: 0 }}>
          <Text size="sm" fw={600}>
            {label}
          </Text>
          <Text size="xs" c="dimmed">
            {about}
          </Text>
        </div>
      </Flex>
    </Card>
  );
}

function Internet({ device, detail }: Pick<TabProps, "device" | "detail">) {
  const { report } = detail;
  const uplinks = report?.interfaces.filter((i) => i.gateways.length) ?? [];
  if (!device.online || !report || !detail.fullControl) return null;
  const { summary } = device;
  return (
    <Section
      title={
        <Group gap="xs">
          Internet
          <Badge variant="dot" color={uplinks.length ? "green" : "red"}>
            {uplinks.length ? "Connected" : "No way to the internet"}
          </Badge>
        </Group>
      }
      action={
        summary?.receivedPerSec !== undefined && (
          <Text size="sm" fw={600} ta="right">
            ↓ {bitRate(summary.receivedPerSec)}
            <br />↑ {bitRate(summary.sentPerSec ?? 0)}
          </Text>
        )
      }
    >
      <Stack gap="md">
        {uplinks.map((uplink) => (
          <Facts
            key={uplink.name}
            facts={[
              ["Interface", `${uplink.name} (${uplink.proto})`],
              ["Address", uplink.addresses.map((a) => <div key={a}>{a}</div>)],
              ["Gateway", uplink.gateways.join(", ")],
              ["DNS", uplink.dns.join(", ")],
              ["Device", uplink.device],
              ["Up for", duration(Number(uplink.uptimeSecs))],
            ]}
          />
        ))}
      </Stack>
    </Section>
  );
}

function Hardware({
  device,
  detail,
}: {
  device: Device;
  detail: TabProps["detail"];
}) {
  const system = detail.report?.system;
  return (
    <Section title="Hardware and software">
      <Facts
        facts={[
          ["Model", device.model],
          ["Processor", system?.processor],
          ["Board", system?.board],
          ["OpenWrt", device.openwrtRelease],
          ["Target", device.openwrtTarget],
          ["Kernel", system?.kernel],
          ["Agent", device.agentVersion],
          ["Running for", system && duration(Number(system.uptimeSecs))],
          [
            "Load over 1, 5 and 15 minutes",
            system?.load.map((l) => l.toFixed(2)).join(", "),
          ],
          [
            "Connections",
            system?.maxConnections
              ? `${system.connections} of ${system.maxConnections}`
              : undefined,
          ],
          [
            "LAN",
            detail.report?.lanAddress && (
              <Inline>{detail.report.lanAddress}</Inline>
            ),
          ],
          ["Key", <Key key="key" value={device.fingerprint} />],
        ]}
      />
    </Section>
  );
}
