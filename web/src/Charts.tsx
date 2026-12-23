import {
  Group,
  NativeSelect,
  SegmentedControl,
  SimpleGrid,
  Text,
  Title,
} from "@mantine/core";
import { type CSSProperties, type PointerEvent, useId, useState } from "react";
import type {
  Device,
  Metrics,
  Series,
} from "../gen/openwrt_mgmt/portal/v1/portal_pb";
import * as api from "./api";
import { bitRate, percent } from "./format";
import { ErrorNotice, Section, useLoad } from "./ui";

const RANGES = [
  [1, "Hour"],
  [24, "Day"],
  [24 * 7, "Week"],
  [24 * 30, "Month"],
] as const;

type Line = { label: string; points: Map<number, number> };

const COLORS = ["#1f80ff", "#a259ff", "#f5a524", "#17c3b2"];
const WIDTH = 600;
const HEIGHT = 120;
/** In place of an interface: all that clients connect to. */
const WIFI = "wifi";
/** With more of them, the chart only shows the hottest. */
const MAX_SENSORS = 4;

export function Charts({
  device: { id, accessPoint },
  uplink,
  loadedAt,
}: {
  device: Device;
  uplink: string;
  loadedAt?: Date;
}) {
  const [hours, setHours] = useState<number>(24);
  const [chosen, setChosen] = useState("");
  // Routers send once a minute.
  const minute = Math.floor((loadedAt?.getTime() ?? 0) / 60_000);
  const { data, error } = useLoad(
    () => api.metrics(id, hours),
    [id, hours, minute],
  );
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
  const direction = (name: string, label: string) =>
    combined(
      io.filter(
        (s) =>
          (shown === WIFI
            ? wifi.includes(interfaceOf(s))
            : interfaceOf(s) === shown) &&
          s.attributes["network.io.direction"] === name,
      ),
      label,
      add,
    );

  return (
    <Section
      title="Measurements"
      action={
        <SegmentedControl
          size="xs"
          aria-label="Time range"
          value={String(hours)}
          onChange={(value) => setHours(Number(value))}
          data={RANGES.map(([value, label]) => ({
            value: String(value),
            label,
          }))}
        />
      }
    >
      {error && <ErrorNotice>{error}</ErrorNotice>}
      {data?.series.length === 0 && (
        <Text c="dimmed">Nothing was measured in this time.</Text>
      )}
      {data && data.series.length > 0 && (
        <SimpleGrid cols={{ base: 1, md: 2 }} spacing="xl" verticalSpacing="lg">
          <Chart
            title="Processor"
            lines={named(data, "system.cpu.utilization").map((s) =>
              line(s, "Used"),
            )}
            step={data.step}
            hours={hours}
            max={1}
            format={percent}
          />
          <Chart
            title="Memory"
            lines={memory(data)}
            step={data.step}
            hours={hours}
            max={1}
            format={percent}
          />
          <Chart
            title="Network"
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
            step={data.step}
            hours={hours}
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
            step={data.step}
            hours={hours}
            max={4}
            format={(n) => String(Math.round(n * 10) / 10)}
          />
          {named(data, "hw.temperature").length > 0 && (
            <Chart
              title="Temperature"
              lines={temperatures(named(data, "hw.temperature"))}
              step={data.step}
              hours={hours}
              max={60}
              format={(n) => `${Math.round(n)} °C`}
            />
          )}
        </SimpleGrid>
      )}
    </Section>
  );
}

const named = (data: Metrics | undefined, name: string) =>
  data?.series.filter((s) => s.name === name) ?? [];
const interfaceOf = (s: Series) => s.attributes["network.interface.name"] ?? "";
const line = (s: Series, label: string): Line => ({
  label,
  points: new Map(s.at.map((at, i) => [Number(at), s.value[i] ?? 0])),
});

function memory(data: Metrics): Line[] {
  const limit = Math.max(
    ...named(data, "system.memory.limit").flatMap((s) => s.value),
  );
  return named(data, "system.memory.usage").map((s) => {
    const { label, points } = line(s, "Used");
    return {
      label,
      points: new Map([...points].map(([at, v]) => [at, v / limit])),
    };
  });
}

const add = (a: number, b: number) => a + b;

/** One line from several, for example the clients of all Wi-Fi networks. */
function combined(
  series: Series[],
  label: string,
  combine: (a: number, b: number) => number,
): Line[] {
  const points = new Map<number, number>();
  for (const s of series)
    for (const [at, value] of line(s, "").points) {
      const before = points.get(at);
      points.set(at, before === undefined ? value : combine(before, value));
    }
  const sorted = [...points].sort(([a], [b]) => a - b);
  return points.size ? [{ label, points: new Map(sorted) }] : [];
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

/** The next number whose half is short to write too. */
function scale(value: number) {
  if (value <= 1) return 1;
  const unit = 10 ** Math.floor(Math.log10(value));
  const steps = [1, 1.2, 1.6, 2, 2.4, 3, 4, 5, 6, 8];
  return unit * (steps.find((s) => s * unit >= value) ?? 10);
}

function Chart({
  title,
  lines: all,
  step,
  hours,
  max = 0,
  format,
  children,
}: {
  title: string;
  lines: Line[];
  step: number;
  hours: number;
  /** The scale goes at least up to here. */
  max?: number;
  format: (value: number) => string;
  children?: React.ReactNode;
}) {
  const id = useId();
  const [hovered, setHovered] = useState<number>();
  // A counter has no rate until the second measurement.
  const lines = all.filter((l) => l.points.size > 0);
  const values = lines.flatMap((l) => [...l.points.values()]);
  const top = scale(Math.max(max, ...values));
  const now = Date.now() / 1000;
  const end = Math.floor(now / step) * step;
  const start = end - hours * 3600;
  const x = (at: number) => ((at - start) / (end - start)) * WIDTH;
  const y = (value: number) => HEIGHT - (value / top) * HEIGHT;

  function path({ points }: Line, area = false) {
    let previous = Number.NEGATIVE_INFINITY;
    let out = "";
    const close = () =>
      area && out ? `L${x(previous).toFixed(1)} ${HEIGHT}Z` : "";
    for (const [at, value] of points) {
      if (at < start) continue;
      // No line across the time the router was away.
      const pen = at - previous > step * 2.5 ? "M" : "L";
      // Makes a single point visible.
      const dot = pen === "M" && !area ? "h0.01" : "";
      const point = `${x(at).toFixed(1)} ${y(value).toFixed(1)}${dot}`;
      if (pen === "M" && area)
        out += `${close()}M${x(at).toFixed(1)} ${HEIGHT}L${point}`;
      else out += pen + point;
      previous = at;
    }
    return out + close();
  }

  function hover(event: PointerEvent<SVGSVGElement>) {
    const box = event.currentTarget.getBoundingClientRect();
    const at = start + ((event.clientX - box.left) / box.width) * (end - start);
    setHovered(Math.round(at / step) * step);
  }

  const last = Math.max(...lines.flatMap((l) => [...l.points.keys()]));
  const at = hovered ?? last;
  return (
    <figure className="chart">
      <Group justify="space-between" h={30}>
        <Title order={3} size="sm">
          {title}
        </Title>
        {children}
      </Group>
      {lines.length === 0 ? (
        <Text c="dimmed" size="sm">
          No data
        </Text>
      ) : (
        <>
          <Group gap="md" mb={6}>
            {lines.map(({ label, points }, i) => {
              const value = points.get(at);
              return (
                <Text
                  key={label}
                  size="sm"
                  className="chart-key"
                  style={color(i)}
                >
                  {label}{" "}
                  <strong>{value === undefined ? "–" : format(value)}</strong>
                </Text>
              );
            })}
            <Text size="xs" c="dimmed" ml="auto">
              {new Date(at * 1000).toLocaleString(
                [],
                hours > 24
                  ? { dateStyle: "short", timeStyle: "short" }
                  : { timeStyle: "short" },
              )}
            </Text>
          </Group>
          <div className="chart-plot">
            {[1, 0.5].map((part) => (
              <span
                key={part}
                className="chart-mark"
                style={{ top: `${(1 - part) * 100}%` }}
              >
                {format(top * part)}
              </span>
            ))}
            <svg
              viewBox={`0 0 ${WIDTH} ${HEIGHT}`}
              preserveAspectRatio="none"
              role="img"
              aria-label={`${title}, last ${hours} hours, at most ${format(Math.max(...values))}`}
              onPointerMove={hover}
              onPointerDown={hover}
              onPointerLeave={() => setHovered(undefined)}
            >
              {lines.map((l, i) => (
                <g key={l.label} style={color(i)}>
                  <linearGradient id={`${id}-${i}`} x2="0" y2="1">
                    <stop
                      offset="0"
                      stopColor="var(--color)"
                      stopOpacity=".3"
                    />
                    <stop offset="1" stopColor="var(--color)" stopOpacity="0" />
                  </linearGradient>
                  <path fill={`url(#${id}-${i})`} d={path(l, true)} />
                  <path className="chart-line" d={path(l)} />
                </g>
              ))}
              {hovered !== undefined && hovered >= start && (
                <line x1={x(at)} x2={x(at)} y1={0} y2={HEIGHT} />
              )}
            </svg>
          </div>
          <Group justify="space-between" mt={4} className="number">
            {[start, (start + end) / 2, end].map((time) => (
              <Text key={time} size="xs" c="dimmed">
                {hours > 24
                  ? new Date(time * 1000).toLocaleDateString([], {
                      day: "numeric",
                      month: "short",
                    })
                  : clock(time)}
              </Text>
            ))}
          </Group>
        </>
      )}
    </figure>
  );
}

const clock = (time: number) =>
  new Date(time * 1000).toLocaleTimeString([], { timeStyle: "short" });

const color = (index: number) =>
  ({ "--color": COLORS[index % COLORS.length] }) as CSSProperties;
