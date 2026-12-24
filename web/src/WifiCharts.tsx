import { NativeSelect } from "@mantine/core";
import { useState } from "react";
import type {
  Client,
  Device,
  Metrics,
  Series,
} from "../gen/openwrt_mgmt/portal/v1/portal_pb";
import * as api from "./api";
import {
  Chart,
  Charts,
  combined,
  type Line,
  line,
  Measurements,
  merged,
  named,
  share,
  type Time,
} from "./Chart";
import { bitRate, dbm, percent } from "./format";
import { nameOf } from "./ui";

/** Below that, nobody can hear anything. Above, it does not get any better. */
const SIGNAL = { min: -100, max: -30, format: dbm };
const RETRIES = "Sent again";
const LOSSES = "Lost";

/** The air around a router, and how well its clients hear it. */
export function RadioCharts({
  device,
  loadedAt,
}: {
  device: Device;
  loadedAt?: Date;
}) {
  const [chosen, setChosen] = useState("");
  return (
    <Measurements
      title="Signal and interference"
      load={(hours) => api.metrics(device.id, hours)}
      router={device.id}
      subject={device.id}
      loadedAt={loadedAt}
    >
      {(data, time) => <Radio {...{ data, time, chosen, setChosen }} />}
    </Measurements>
  );
}

const radioOf = ({ attributes }: Series) =>
  `${attributes["wifi.band"]} (${attributes["wifi.radio"]})`;

function Radio({
  data,
  time,
  chosen,
  setChosen,
}: {
  data: Metrics;
  time: Time;
  chosen: string;
  setChosen: (value: string) => void;
}) {
  const radios = [...new Set(named(data, "wifi.channel").map(radioOf))].sort();
  const shown = radios.includes(chosen) ? chosen : (radios[0] ?? "");
  const get = (name: string, label = "") =>
    named(data, name)
      .filter((s) => radioOf(s) === shown)
      .map((s) => line(s, label));
  const packets = get("wifi.packets");
  return (
    <Charts>
      <Chart
        title="Signal"
        about="As the router hears its clients. Above -65 dBm is good, below -75 dBm is bad."
        lines={[
          ...get("wifi.signal.average", "Average"),
          ...get("wifi.signal.lowest", "Weakest client"),
          ...get("wifi.noise", "Noise"),
        ]}
        {...time}
        {...SIGNAL}
      >
        <NativeSelect
          size="xs"
          aria-label="Radio"
          value={shown}
          onChange={(e) => setChosen(e.target.value)}
          data={radios}
        />
      </Chart>
      <Chart
        title="Use of the channel"
        about="How much of the time something is on the air. Interference is what comes from others."
        lines={air(data, shown)}
        {...time}
        max={1}
        format={percent}
      />
      <Chart
        title="Packet loss on Wi-Fi"
        about="Of the packets to clients. Some are always sent again."
        lines={[
          ...share(get("wifi.retries"), packets, RETRIES),
          ...share(get("wifi.losses"), packets, LOSSES),
        ]}
        {...time}
        max={0.1}
        format={percent}
      />
      <Chart
        title="Channel"
        lines={get("wifi.channel", "Channel")}
        {...time}
        max={4}
        format={(n) => String(Math.round(n))}
      />
    </Charts>
  );
}

/** Drivers differ in what they know, so some of the lines may be missing. */
function air(data: Metrics, radio: string): Line[] {
  const spent = (state: string) =>
    named(data, "wifi.channel.time")
      .filter(
        (s) =>
          radioOf(s) === radio && s.attributes["wifi.channel.state"] === state,
      )
      .map((s) => line(s, ""));
  const part = (state: string, label: string) =>
    share(spent(state), spent("active"), label);
  const busy = part("busy", "Busy");
  const sending = part("transmit", "Sending");
  const own = part("own_receive", "Receiving");
  // Without it, Wi-Fi of the neighbors cannot be told from that of clients.
  const received = own.length ? own : part("receive", "Receiving, also others");
  const left = (a: number, b: number) => Math.max(a - b, 0);
  const others = merged(
    merged(busy, sending, "", left),
    received,
    own.length ? "Interference" : "Interference, not Wi-Fi",
    left,
  );
  return [...busy, ...sending, ...received, ...others];
}

/** The Wi-Fi of one client, on whatever router it was. */
export function ClientCharts({
  client: { siteId, mac },
  devices,
}: {
  client: Client;
  devices: Device[];
}) {
  return (
    <Measurements
      title="Wi-Fi over time"
      load={(hours) => api.clientMetrics(siteId, mac, hours)}
      subject={`${siteId} ${mac}`}
    >
      {(data, time) => <Link {...{ data, time, devices }} />}
    </Measurements>
  );
}

function Link({
  data,
  time,
  devices,
}: {
  data: Metrics;
  time: Time;
  devices: Device[];
}) {
  const placeOf = (s: Series) => {
    const router = devices.find((d) => d.id === s.deviceId);
    const band = s.attributes["wifi.band"] ?? "";
    return `${router ? nameOf(router) : "Another router"}, ${band}`;
  };
  const signals = named(data, "wifi.client.signal");
  const places = [...new Set(signals.map(placeOf))].sort();
  const sum = (name: string) =>
    combined(named(data, name), "", (a, b) => a + b);
  const packets = sum("wifi.client.packets");
  const traffic = (name: string, label: string) =>
    combined(named(data, name), label, (a, b) => a + b);
  const speed = (name: string, label: string) =>
    combined(named(data, name), label, Math.max);
  return (
    <Charts cols={1}>
      <Chart
        title="Signal"
        lines={places.flatMap((place) =>
          combined(
            signals.filter((s) => placeOf(s) === place),
            place,
            Math.max,
          ),
        )}
        {...time}
        {...SIGNAL}
      />
      <Chart
        title="Packet loss"
        lines={[
          ...share(sum("wifi.client.retries"), packets, RETRIES),
          ...share(sum("wifi.client.losses"), packets, LOSSES),
        ]}
        {...time}
        max={0.1}
        format={percent}
      />
      <Chart
        title="Traffic"
        about="Over Wi-Fi, also to other devices at home."
        // Bytes, shown as bits.
        unit={1 / 8}
        max={1000 / 8}
        format={bitRate}
        lines={[
          ...traffic("wifi.client.transmit", "Download"),
          ...traffic("wifi.client.receive", "Upload"),
        ]}
        {...time}
      />
      <Chart
        title="Speed of the link"
        // Bits already.
        format={(n) => bitRate(n / 8)}
        lines={[
          ...speed("wifi.client.transmit.bitrate", "Download"),
          ...speed("wifi.client.receive.bitrate", "Upload"),
        ]}
        {...time}
        max={1000}
      />
    </Charts>
  );
}
