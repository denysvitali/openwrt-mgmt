import { type PointerEvent, useState } from "react";
import type { Metrics, Series } from "../gen/openwrt_mgmt/portal/v1/portal_pb";
import * as api from "./api";
import "./Charts.css";
import { bitRate, percent } from "./format";
import { ErrorNotice, useLoad } from "./ui";

const RANGES = [
  [1, "1 hour"],
  [24, "1 day"],
  [24 * 7, "7 days"],
  [24 * 30, "30 days"],
] as const;

type Line = { label: string; points: Map<number, number> };

const WIDTH = 600;
const HEIGHT = 120;

export function Charts({
  device,
  uplink,
  loadedAt,
}: {
  device: bigint;
  uplink: string;
  loadedAt?: Date;
}) {
  const [hours, setHours] = useState<number>(24);
  const [chosen, setChosen] = useState("");
  // Routers send once a minute.
  const minute = Math.floor((loadedAt?.getTime() ?? 0) / 60_000);
  const { data, error } = useLoad(
    () => api.metrics(device, hours),
    [device, hours, minute],
  );
  const io = named(data, "system.network.io");
  const interfaces = [...new Set(io.map(interfaceOf))];
  const wanted = chosen || uplink;
  const shown = interfaces.includes(wanted) ? wanted : (interfaces[0] ?? "");
  const direction = (name: string, label: string) =>
    io
      .filter(
        (s) =>
          interfaceOf(s) === shown &&
          s.attributes["network.io.direction"] === name,
      )
      .map((s) => line(s, label));
  const temperatures = named(data, "hw.temperature");

  return (
    <section className="card detail-section">
      <header>
        <h2>Measurements</h2>
        <fieldset className="charts-ranges">
          <legend className="visually-hidden">Time range</legend>
          {RANGES.map(([value, label]) => (
            <button
              key={value}
              type="button"
              aria-pressed={value === hours}
              onClick={() => setHours(value)}
            >
              {label}
            </button>
          ))}
        </fieldset>
      </header>
      {error && <ErrorNotice>{error}</ErrorNotice>}
      {data?.series.length === 0 && (
        <p className="muted">Nothing was measured in this time.</p>
      )}
      {data && data.series.length > 0 && (
        <div className="charts">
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
            lines={[
              ...direction("receive", "Received"),
              ...direction("transmit", "Sent"),
            ]}
            step={data.step}
            hours={hours}
            format={bitRate}
          >
            <select
              className="input"
              aria-label="Network interface"
              value={shown}
              onChange={(e) => setChosen(e.target.value)}
            >
              {interfaces.map((name) => (
                <option key={name} value={name}>
                  {name === uplink ? `${name} (internet)` : name}
                </option>
              ))}
            </select>
          </Chart>
          <Chart
            title="Wi-Fi clients"
            lines={total(named(data, "wifi.clients"), "Clients")}
            step={data.step}
            hours={hours}
            max={4}
            format={(n) => String(Math.round(n * 10) / 10)}
          />
          {temperatures.length > 0 && (
            <Chart
              title="Temperature"
              lines={temperatures.map((s) =>
                line(s, s.attributes["hw.name"] || "Sensor"),
              )}
              step={data.step}
              hours={hours}
              max={60}
              format={(n) => `${Math.round(n)} °C`}
            />
          )}
        </div>
      )}
    </section>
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

/** Adds up, for example the clients of all Wi-Fi networks. */
function total(series: Series[], label: string): Line[] {
  const points = new Map<number, number>();
  for (const s of series)
    for (const [at, value] of line(s, "").points)
      points.set(at, (points.get(at) ?? 0) + value);
  const sorted = [...points].sort(([a], [b]) => a - b);
  return points.size ? [{ label, points: new Map(sorted) }] : [];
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
  const [hovered, setHovered] = useState<number>();
  // A counter has no rate until the second measurement.
  const lines = all.filter((l) => l.points.size > 0);
  const values = lines.flatMap((l) => [...l.points.values()]);
  const top = Math.max(max, ...values) || 1;
  const now = Date.now() / 1000;
  const end = Math.floor(now / step) * step;
  const start = end - hours * 3600;
  const x = (at: number) => ((at - start) / (end - start)) * WIDTH;
  const y = (value: number) => HEIGHT - (value / top) * (HEIGHT - 4);

  function path({ points }: Line) {
    let previous = Number.NEGATIVE_INFINITY;
    let out = "";
    for (const [at, value] of points) {
      if (at < start) continue;
      // No line across the time the router was away.
      const pen = at - previous > step * 2.5 ? "M" : "L";
      // Makes a single point visible.
      const dot = pen === "M" ? "h0.01" : "";
      out += `${pen}${x(at).toFixed(1)} ${y(value).toFixed(1)}${dot}`;
      previous = at;
    }
    return out;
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
      <figcaption>
        <h3>{title}</h3>
        {children}
      </figcaption>
      {lines.length === 0 ? (
        <p className="muted">No data</p>
      ) : (
        <>
          <p className="chart-values">
            {lines.map(({ label, points }) => {
              const value = points.get(at);
              return (
                <span key={label}>
                  {label}{" "}
                  <strong>{value === undefined ? "–" : format(value)}</strong>
                </span>
              );
            })}
            <span className="muted">
              {new Date(at * 1000).toLocaleString(
                [],
                hours > 24
                  ? { dateStyle: "short", timeStyle: "short" }
                  : { timeStyle: "short" },
              )}
            </span>
          </p>
          <div className="chart-plot">
            <span className="muted">{format(top)}</span>
            <svg
              viewBox={`0 0 ${WIDTH} ${HEIGHT}`}
              preserveAspectRatio="none"
              role="img"
              aria-label={`${title}, last ${hours} hours, at most ${format(Math.max(...values))}`}
              onPointerMove={hover}
              onPointerDown={hover}
              onPointerLeave={() => setHovered(undefined)}
            >
              {lines.map((l) => (
                <path key={l.label} d={path(l)} />
              ))}
              {hovered !== undefined && hovered >= start && (
                <line x1={x(at)} x2={x(at)} y1={0} y2={HEIGHT} />
              )}
            </svg>
          </div>
        </>
      )}
    </figure>
  );
}
