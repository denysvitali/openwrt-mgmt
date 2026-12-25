import { Alert, Group, SimpleGrid, Stack, Text } from "@mantine/core";
import { IconPlugConnected } from "@tabler/icons-react";
import type { Report } from "../../gen/openwrt_mgmt/agent/v1/agent_pb";
import type { Device } from "../../gen/openwrt_mgmt/portal/v1/portal_pb";
import { Charts } from "../Charts";
import { Months } from "../Daily";
import { bitRate, bytes, duration, percent } from "../format";
import { Outages } from "../Outages";
import {
  DownUp,
  Facts,
  Key,
  nameOf,
  Section,
  Stat,
  Stats,
  Status,
  Way,
} from "../ui";
import type { TabProps } from "./Edit";
import { Ports } from "./Ports";

export function Overview({
  device,
  detail,
  loadedAt,
}: TabProps & { loadedAt?: Date }) {
  const { report } = detail;
  const outages = (
    <Outages
      of={`devices/${device.id}`}
      devices={[device]}
      loadedAt={loadedAt}
    />
  );
  return (
    <>
      {/* Since when it is away, and what happened before. */}
      {!device.online && outages}
      {device.online && report && detail.fullControl && (
        <SimpleGrid cols={{ base: 1, lg: 2 }}>
          <Uplink device={device} report={report} />
          <Ports report={report} />
        </SimpleGrid>
      )}
      {device.summary && <Gauges {...{ device, detail }} />}
      <Charts
        device={device}
        uplink={report?.uplinkDevice ?? ""}
        loadedAt={loadedAt}
      />
      {device.online && outages}
      <Months of={`devices/${device.id}`} name={nameOf(device)} />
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
  const heat = temperature ?? 0;
  const { connections = 0, maxConnections = 0 } = system ?? {};
  return (
    <Stats>
      <Stat
        label="Processor"
        value={cpu === undefined ? "–" : percent(cpu)}
        about={`Load ${summary.load.toFixed(2)}`}
        share={cpu ?? 0}
      />
      <Stat
        label="Memory"
        value={percent(memoryUsed / memoryTotal)}
        about={`of ${bytes(memoryTotal)}`}
        share={memoryUsed / memoryTotal}
      />
      {storage && (
        <Stat
          label="Storage"
          value={percent((used ?? 0) / storage)}
          about={`of ${bytes(storage)}`}
          share={(used ?? 0) / storage}
        />
      )}
      {maxConnections > 0 && (
        <Stat
          label="Connections"
          value={percent(connections / maxConnections)}
          about={`${connections} of ${maxConnections}`}
          share={connections / maxConnections}
        />
      )}
      {temperature !== undefined && (
        <Stat
          label="Temperature"
          value={`${Math.round(heat)} °C`}
          // Chips slow down at about this point.
          share={heat / 105}
        />
      )}
      <Stat
        label="Wi-Fi clients"
        value={summary.wifiClients}
        about={
          summary.wifiClients > 0 &&
          summary.wifiDownloadPerSec !== undefined && (
            <DownUp
              down={bitRate(summary.wifiDownloadPerSec)}
              up={bitRate(summary.wifiUploadPerSec ?? 0)}
            />
          )
        }
      />
      <Stat label="Running for" value={duration(summary.uptimeSecs)} />
    </Stats>
  );
}

/** How it reaches the internet, or the gateway in front of it. */
function Uplink({ device, report }: { device: Device; report: Report }) {
  const uplinks = report.interfaces.filter((i) => i.gateways.length);
  const { summary, accessPoint } = device;
  return (
    <Section
      title={
        <Group gap="xs">
          {accessPoint ? "Uplink" : "Internet"}
          <Status color={uplinks.length ? "green" : "red"}>
            {uplinks.length ? "Connected" : "No way to the internet"}
          </Status>
        </Group>
      }
      action={
        // What it passes on for others does not show up there.
        !accessPoint &&
        summary?.receivedPerSec !== undefined && (
          <Text size="sm" fw={600} ta="right">
            <Way
              arrow="↓"
              name="Down"
              value={bitRate(summary.receivedPerSec)}
            />
            <br />
            <Way arrow="↑" name="Up" value={bitRate(summary.sentPerSec ?? 0)} />
          </Text>
        )
      }
    >
      <Stack gap="md">
        {device.slowCable && (
          <Alert
            color="orange"
            icon={<IconPlugConnected size={20} />}
            title={`The cable at ${device.slowCable.port} is slower than before`}
          >
            It runs with {bitRate(device.slowCable.speed * 125_000)}, and had{" "}
            {bitRate(device.slowCable.best * 125_000)} within the last week.
            Often, the cable or its plug is broken. If this is how it should be,
            the notice goes away after a week.
          </Alert>
        )}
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
          ["LAN", detail.report?.lanAddress],
          ["Key", <Key key="key" value={device.fingerprint} />],
        ]}
      />
    </Section>
  );
}
