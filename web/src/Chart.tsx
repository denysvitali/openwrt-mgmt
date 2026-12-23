import {
  Group,
  SegmentedControl,
  SimpleGrid,
  Text,
  Title,
} from "@mantine/core";
import {
  type CSSProperties,
  type PointerEvent,
  type ReactNode,
  useId,
  useState,
} from "react";
import type { Metrics, Series } from "../gen/openwrt_mgmt/portal/v1/portal_pb";
import { ErrorNotice, Section, useLoad } from "./ui";

const RANGES = [
  [1, "Hour"],
  [24, "Day"],
  [24 * 7, "Week"],
  [24 * 30, "Month"],
] as const;

export type Line = { label: string; points: Map<number, number> };

const COLORS = ["#1f80ff", "#a259ff", "#f5a524", "#17c3b2"];
const WIDTH = 600;
const HEIGHT = 120;

/** Charts of the same time range, which can be changed. */
export function Measurements({
  title,
  about,
  load,
  subject,
  loadedAt,
  cols = { base: 1, md: 2 },
  children,
}: {
  title: string;
  about?: string;
  load: (hours: number) => Promise<Metrics>;
  /** What is loaded. Loads again if it changes. */
  subject: string | bigint;
  loadedAt?: Date;
  cols?: number | { base: number; md: number };
  children: (data: Metrics, time: { step: number; hours: number }) => ReactNode;
}) {
  const [hours, setHours] = useState<number>(24);
  // Routers send once a minute.
  const minute = Math.floor((loadedAt?.getTime() ?? 0) / 60_000);
  const { data, error } = useLoad(() => load(hours), [subject, hours, minute]);
  return (
    <Section
      title={title}
      about={about}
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
        <SimpleGrid cols={cols} spacing="xl" verticalSpacing="lg">
          {children(data, { step: data.step, hours })}
        </SimpleGrid>
      )}
    </Section>
  );
}

export const named = (data: Metrics, name: string) =>
  data.series.filter((s) => s.name === name);
export const line = (s: Series, label: string): Line => ({
  label,
  points: new Map(s.at.map((at, i) => [Number(at), s.value[i] ?? 0])),
});

export const add = (a: number, b: number) => a + b;

/** One line from several, for example the clients of all Wi-Fi networks. */
export function combined(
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

/** One line from two, where both have a value. */
export function merged(
  [a]: Line[],
  [b]: Line[],
  label: string,
  merge: (a: number, b: number) => number,
): Line[] {
  if (!a || !b) return [];
  const points = [...a.points].flatMap(([at, value]) => {
    const other = b.points.get(at);
    const result = other === undefined ? Number.NaN : merge(value, other);
    return Number.isFinite(result) ? [[at, result] as const] : [];
  });
  return points.length ? [{ label, points: new Map(points) }] : [];
}

/** How much of one the other is, at most all of it. */
export const share = (part: Line[], whole: Line[], label: string) =>
  merged(part, whole, label, (a, b) => Math.min(a / b, 1));

/** The next number whose half is short to write too. */
function scale(value: number) {
  if (value <= 0) return 1;
  const unit = 10 ** Math.floor(Math.log10(value));
  const steps = [1, 1.2, 1.6, 2, 2.4, 3, 4, 5, 6, 8];
  return unit * (steps.find((s) => s * unit >= value) ?? 10);
}

export function Chart({
  title,
  lines: all,
  step,
  hours,
  about,
  max = 0,
  min = 0,
  format,
  children,
}: {
  title: string;
  /** What it means, for those who do not know. */
  about?: string;
  lines: Line[];
  step: number;
  hours: number;
  /** The scale goes at least up to here. */
  max?: number;
  /** Where the scale starts. If it is below 0, it ends at `max`. */
  min?: number;
  format: (value: number) => string;
  children?: ReactNode;
}) {
  const id = useId();
  const [hovered, setHovered] = useState<number>();
  // A counter has no rate until the second measurement.
  const lines = all.filter((l) => l.points.size > 0);
  const values = lines.flatMap((l) => [...l.points.values()]);
  const top = min < 0 ? max : scale(Math.max(max, ...values));
  const now = Date.now() / 1000;
  const end = Math.floor(now / step) * step;
  const start = end - hours * 3600;
  const x = (at: number) => ((at - start) / (end - start)) * WIDTH;
  const y = (value: number) => {
    const part = (value - min) / (top - min);
    return HEIGHT * (1 - Math.min(Math.max(part, 0), 1));
  };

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
      {about && (
        <Text size="xs" c="dimmed" mb={4}>
          {about}
        </Text>
      )}
      {lines.length === 0 ? (
        <Text c="dimmed" size="sm">
          No data
        </Text>
      ) : (
        <>
          <Group gap="0 md" mb={6}>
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
                {format(min + (top - min) * part)}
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
