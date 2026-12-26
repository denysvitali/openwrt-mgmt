import { NativeSelect } from "@mantine/core";
import { useState } from "react";
import type {
  Device,
  Metrics,
  Series,
  Switch,
} from "../../gen/openwrt_mgmt/portal/v1/portal_pb";
import * as api from "../api";
import {
  add,
  Chart,
  Charts,
  combined,
  line,
  Measurements,
  named,
  type Time,
  withHighest,
} from "../Chart";
import { bitRate } from "../format";

/** More lines in one chart are hard to tell apart. */
const BUSIEST = 4;

/** What went over the ports of a switch. `names` are those of the ports, by number. */
export function SwitchCharts({
  device,
  item,
  names,
}: {
  device: Device;
  item: Switch;
  names: Map<string, string>;
}) {
  const [chosen, setChosen] = useState("");
  return (
    <Measurements
      title="Measurements"
      load={(hours) => api.switchMetrics(device.id, item.id, hours)}
      // It only knows the switch while it is there.
      router={device.id}
      subject={`${item.id}`}
      loadedAt={new Date(Number(item.readAt) * 1000)}
    >
      {(data, time) => <Ports {...{ data, time, names, chosen, setChosen }} />}
    </Measurements>
  );
}

const portOf = (s: Series) => s.attributes["network.interface.name"] ?? "";
const sum = (s: Series) => s.value.reduce(add, 0);

function Ports({
  data,
  time,
  names,
  chosen,
  setChosen,
}: {
  data: Metrics;
  time: Time;
  names: Map<string, string>;
  chosen: string;
  setChosen: (value: string) => void;
}) {
  const io = named(data, "system.network.io");
  const used = new Map<string, number>();
  for (const s of io) used.set(portOf(s), (used.get(portOf(s)) ?? 0) + sum(s));
  const busiest = [...used].sort(([, a], [, b]) => b - a).map(([port]) => port);
  const shown = used.has(chosen) ? chosen : (busiest[0] ?? "");
  const nameOf = (port: string) => names.get(port) ?? `Port ${port}`;
  const of = (port: string) => (s: Series) => portOf(s) === port;
  const direction = (name: string, label: string) =>
    io
      .filter(of(shown))
      .filter((s) => s.attributes["network.io.direction"] === name)
      .map((s) => line(s, label));
  // Bytes, shown as bits.
  const speed = { unit: 1 / 8, max: 1000 / 8, format: bitRate };
  return (
    <Charts>
      <Chart
        title="Busiest ports"
        about="Both ways together."
        lines={busiest
          .slice(0, BUSIEST)
          .flatMap((port) => combined(io.filter(of(port)), nameOf(port), add))}
        {...time}
        {...speed}
      />
      <Chart
        title="Traffic of a port"
        about="As what is plugged in sees it."
        lines={[
          // The switch sends what the other end downloads.
          ...direction("transmit", "Download"),
          ...direction("receive", "Upload"),
        ]}
        {...time}
        {...speed}
      >
        <NativeSelect
          size="xs"
          aria-label="Port"
          value={shown}
          onChange={(e) => setChosen(e.target.value)}
          data={[...used.keys()]
            .sort((a, b) => Number(a) - Number(b))
            .map((value) => ({ value, label: nameOf(value) }))}
        />
      </Chart>
      <Chart
        title={`Broken packets on ${nameOf(shown)}`}
        about="That arrived there, per second. Often, it is a bad cable or plug."
        lines={named(data, "system.network.errors")
          .filter(of(shown))
          .map((s) => line(s, "Broken"))}
        {...time}
        format={(n) => String(Math.round(n * 100) / 100)}
      />
      <Chart
        title="Temperature"
        lines={named(data, "hw.temperature").map((s) =>
          withHighest(s, "Switch"),
        )}
        {...time}
        max={60}
        format={(n) => `${Math.round(n)} °C`}
      />
    </Charts>
  );
}
