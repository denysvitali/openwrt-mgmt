import { NativeSelect } from "@mantine/core";
import { useState } from "react";
import type {
  Device,
  Metrics,
  Series,
} from "../gen/openwrt_mgmt/portal/v1/portal_pb";
import * as api from "./api";
import {
  add,
  Chart,
  combined,
  Charts as Group,
  type Line,
  line,
  Measurements,
  named,
  type Time,
  withHighest,
} from "./Chart";
import { bitRate, milliseconds, percent } from "./format";

/** In place of an interface: all that clients connect to. */
const WIFI = "wifi";
/** With more of them, the chart only shows the hottest. */
const MAX_SENSORS = 4;

export function Charts({
  device,
  uplink,
  loadedAt,
}: {
  device: Device;
  uplink: string;
  loadedAt?: Date;
}) {
  const [chosen, setChosen] = useState("");
  return (
    <Measurements
      title="Measurements"
      load={(hours) => api.metrics(device.id, hours)}
      router={device.id}
      subject={device.id}
      loadedAt={loadedAt}
    >
      {(data, time) => (
        <All {...{ device, uplink, data, time, chosen, setChosen }} />
      )}
    </Measurements>
  );
}

function All({
  device: { accessPoint },
  uplink,
  data,
  time,
  chosen,
  setChosen,
}: {
  device: Device;
  uplink: string;
  data: Metrics;
  time: Time;
  chosen: string;
  setChosen: (value: string) => void;
}) {
  const io = named(data, "system.network.io");
  const wifi = [...new Set(named(data, "wifi.clients").map(interfaceOf))];
  const interfaces = [...new Set(io.map(interfaceOf))];
  const choices = [
    ...(wifi.length ? [{ value: WIFI, label: "All Wi-Fi" }] : []),
    ...interfaces.map((value) => ({
      value,
      label: value === uplink && !accessPoint ? `${value} (internet)` : value,
    })),
  ];
  // The cable of an access point only shows what is for itself.
  const wanted = chosen || (accessPoint ? WIFI : uplink);
  const shown = choices.some((c) => c.value === wanted)
    ? wanted
    : (choices[0]?.value ?? "");
  const isShown = (s: Series) =>
    shown === WIFI ? wifi.includes(interfaceOf(s)) : interfaceOf(s) === shown;
  const faults = (name: string) => named(data, name).filter(isShown);
  const direction = (name: string, label: string) =>
    combined(
      io.filter(
        (s) => isShown(s) && s.attributes["network.io.direction"] === name,
      ),
      label,
      add,
    );

  const heat = named(data, "hw.temperature");
  return (
    <>
      <Group title="Connection">
        <Chart
          title="Traffic"
          lines={
            // The router sends what its clients download.
            shown === WIFI
              ? [
                  ...direction("transmit", "Download"),
                  ...direction("receive", "Upload"),
                ]
              : [
                  ...direction("receive", "Received"),
                  ...direction("transmit", "Sent"),
                ]
          }
          {...time}
          // Bytes, shown as bits.
          unit={1 / 8}
          max={1000 / 8}
          format={bitRate}
        >
          <NativeSelect
            size="xs"
            aria-label="Network interface"
            value={shown}
            onChange={(e) => setChosen(e.target.value)}
            data={choices}
          />
        </Chart>
        <Chart
          title="Wi-Fi clients"
          lines={combined(named(data, "wifi.clients"), "Clients", add)}
          {...time}
          max={4}
          format={(n) => String(Math.round(n * 10) / 10)}
        />
        <Chart
          title="Delay"
          about="How long an answer takes on average."
          // The next chart has the longest. Bands on top of each other make mud.
          lines={targets(data, "ping.time.average", line)}
          {...time}
          format={milliseconds}
        />
        <Chart
          title="Longest delay"
          about="The slowest answer of each minute. Calls and games stutter if it is high."
          lines={targets(data, "ping.time.longest")}
          {...time}
          format={milliseconds}
        />
        <Chart
          title="Packet loss"
          about="How many answers never came."
          lines={targets(data, "ping.loss")}
          {...time}
          max={0.05}
          format={percent}
        />
        <Chart
          title={`Lost on ${shown === WIFI ? "Wi-Fi" : shown}`}
          about="Broken packets, and those there was no room for, per second."
          lines={[
            ...combined(faults("system.network.errors"), "Broken", add),
            ...combined(
              faults("system.network.packet.dropped"),
              "Dropped",
              add,
            ),
          ]}
          {...time}
          format={(n) => String(Math.round(n * 100) / 100)}
        />
        {named(data, "system.network.connection.count").length > 0 && (
          <Chart
            title="Connections"
            about="How full the table of connections is. Once it is full, nothing new gets through."
            lines={used(data, "system.network.connection", "count")}
            {...time}
            max={1}
            format={percent}
          />
        )}
        {named(data, "hw.network.bandwidth.limit").length > 0 && (
          <Chart
            title="Speed of the cables"
            about="What each port has agreed on with the other end. Devices often slow down while they sleep."
            lines={named(data, "hw.network.bandwidth.limit").map((s) =>
              line(s, interfaceOf(s)),
            )}
            {...time}
            max={1000 / 8}
            unit={1 / 8}
            format={bitRate}
          />
        )}
      </Group>
      <Group title="Device">
        <Chart
          title="Processor"
          lines={named(data, "system.cpu.utilization").map((s) =>
            withHighest(s, "Used"),
          )}
          {...time}
          max={1}
          format={percent}
        />
        <Chart
          title="Memory"
          lines={used(data, "system.memory")}
          {...time}
          max={1}
          format={percent}
        />
        {named(data, "system.filesystem.usage").length > 0 && (
          <Chart
            title="Storage"
            lines={used(data, "system.filesystem")}
            {...time}
            max={1}
            format={percent}
          />
        )}
        {heat.length > 0 && (
          <Chart
            title="Temperature"
            lines={temperatures(heat)}
            {...time}
            max={60}
            format={(n) => `${Math.round(n)} °C`}
          />
        )}
      </Group>
    </>
  );
}

const interfaceOf = (s: Series) => s.attributes["network.interface.name"] ?? "";
/** How much is used of what there is. */
function used(data: Metrics, what: string, count = "usage"): Line[] {
  const limit = Math.max(
    ...named(data, `${what}.limit`).flatMap((s) => s.value),
  );
  return named(data, `${what}.${count}`).map((s) => {
    const { label, points } = line(s, "Used");
    return {
      label,
      points: new Map([...points].map(([at, v]) => [at, v / limit])),
    };
  });
}

function temperatures(series: Series[]): Line[] {
  // Older agents report some sensors twice, with one or the other.
  const nameOf = (s: Series) =>
    (s.attributes["hw.name"] || "Sensor").replaceAll("-", "_");
  const names = [...new Set(series.map(nameOf))];
  if (names.length > MAX_SENSORS)
    return combined(series, `Hottest of ${names.length}`, Math.max);
  return names.flatMap((name) =>
    combined(
      series.filter((s) => nameOf(s) === name),
      name,
      Math.max,
    ),
  );
}

const TARGETS: Record<string, string> = {
  gateway: "Gateway",
  dns: "DNS server",
  server: "This portal",
};

/** What the router pings. */
const targets = (data: Metrics, name: string, read = withHighest) =>
  Object.entries(TARGETS).flatMap(([target, label]) =>
    named(data, name)
      .filter((s) => s.attributes["ping.target"] === target)
      .map((s) => read(s, label)),
  );
