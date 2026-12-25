import {
  ActionIcon,
  Group,
  SegmentedControl,
  SimpleGrid,
  type SimpleGridProps,
  Text,
  Title,
  VisuallyHidden,
} from "@mantine/core";
import { useLocalStorage } from "@mantine/hooks";
import { IconTable } from "@tabler/icons-react";
import {
  type CSSProperties,
  type KeyboardEvent,
  type PointerEvent,
  type ReactNode,
  useId,
  useState,
} from "react";
import type {
  Event,
  Metrics,
  Outage,
  Series,
} from "../gen/openwrt_mgmt/portal/v1/portal_pb";
import { EventKind } from "../gen/openwrt_mgmt/portal/v1/portal_pb";
import * as api from "./api";
import { summary } from "./buckets";
import { ChartTable } from "./ChartTable";
import { WHAT } from "./Events";
import { availability } from "./format";
import { ErrorNotice, Section, useLoad } from "./ui";

const RANGES = [
  [1, "Hour"],
  [24, "Day"],
  [24 * 7, "Week"],
  [24 * 30, "Month"],
] as const;

/** What all charts of a group have in common. */
export type Time = {
  /** Seconds between two values. */
  step: number;
  hours: number;
  /** What is pointed at in any of them, in Unix time. */
  hovered?: number;
  setHovered: (at?: number) => void;
  /** Numbers in place of lines. */
  asTables: boolean;
  /** When the router was away. */
  outages: Outage[];
  /** What may be the reason for a change in the measurements. */
  events: Event[];
};

export type Line = {
  label: string;
  points: Map<number, number>;
  /** The highest values, where the points are averages. Drawn as a band. */
  highest?: Map<number, number>;
};

const MARKED = [
  EventKind.CONFIG_WORKS,
  EventKind.CONFIG_FAILED,
  EventKind.UPDATED,
  EventKind.RESTARTED,
  EventKind.NEW_ADDRESS,
  EventKind.SCANNED,
];

/** Of the lines, which are also told apart without their colors. */
const DASHES = [undefined, "7 4", "1.5 4", "9 4 1.5 4"];
const WIDTH = 600;
const HEIGHT = 120;

/** Charts next to each other, with their parts in line. */
export const Charts = ({
  title,
  cols = { base: 1, md: 2 },
  children,
}: {
  title?: string;
  cols?: SimpleGridProps["cols"];
  children: ReactNode;
}) => (
  <div>
    {title && (
      <Title order={3} size="sm" c="dimmed" mb="xs">
        {title}
      </Title>
    )}
    <SimpleGrid cols={cols} spacing="xl" verticalSpacing={0}>
      {children}
    </SimpleGrid>
  </div>
);

/** `Charts` of the same time range, which can be changed. */
export function Measurements({
  title,
  load,
  router,
  subject,
  loadedAt,
  children,
}: {
  title: string;
  load: (hours: number) => Promise<Metrics>;
  /** Whose outages and events to show in the charts. */
  router?: bigint;
  /** What is loaded. Loads again if it changes. */
  subject: string | bigint;
  loadedAt?: Date;
  children: (data: Metrics, time: Time) => ReactNode;
}) {
  const [hovered, setHovered] = useState<number>();
  const [hours, setHours] = useState<number>(24);
  const [asTables, setAsTables] = useLocalStorage({
    key: "charts-as-tables",
    defaultValue: false,
    getInitialValueInEffect: false,
  });
  // Routers send once a minute.
  const minute = Math.floor((loadedAt?.getTime() ?? 0) / 60_000);
  const { data, error } = useLoad(() => load(hours), [subject, hours, minute]);
  const { data: away } = useLoad(
    async () =>
      router === undefined
        ? undefined
        : api.outages(`devices/${router}`, hours),
    [router, hours, minute],
  );
  const { data: happened } = useLoad(
    async () =>
      router === undefined ? undefined : api.events(`devices/${router}`),
    [router, minute],
  );
  const events = (happened?.events ?? []).filter((e) =>
    MARKED.includes(e.kind),
  );
  const outages = away?.outages ?? [];
  const online = away?.availability[0]?.share;
  const start = Date.now() / 1000 - hours * 3600;
  const about = [
    outages.length > 0 &&
      online !== undefined &&
      `Online ${availability(online)} of the time.`,
    outages.length > 0 &&
      online !== undefined &&
      !asTables &&
      "It was away where the charts are gray.",
    !asTables &&
      events.some((e) => Number(e.at) >= start) &&
      "Upright lines are changes, updates and restarts.",
  ].filter(Boolean);
  return (
    <Section
      title={title}
      about={about.join(" ")}
      action={
        <Group gap="xs" wrap="nowrap">
          <ActionIcon
            variant={asTables ? "light" : "subtle"}
            color={asTables ? "brand" : "gray"}
            size={30}
            aria-label="Show as tables"
            title="Show as tables"
            aria-pressed={asTables}
            onClick={() => setAsTables(!asTables)}
          >
            <IconTable size={18} />
          </ActionIcon>
          <SegmentedControl
            size="xs"
            aria-label="Time range"
            value={String(hours)}
            onChange={(value) => {
              setHours(Number(value));
              setHovered(undefined);
            }}
            data={RANGES.map(([value, label]) => ({
              value: String(value),
              label,
            }))}
          />
        </Group>
      }
    >
      {error && <ErrorNotice>{error}</ErrorNotice>}
      {data?.series.length === 0 && (
        <Text c="dimmed">Nothing was measured in this time.</Text>
      )}
      {data &&
        data.series.length > 0 &&
        children(data, {
          step: data.step,
          hours,
          hovered,
          setHovered,
          asTables,
          outages,
          events,
        })}
    </Section>
  );
}

export const named = (data: Metrics, name: string) =>
  data.series.filter((s) => s.name === name);
export const line = (s: Series, label: string): Line => ({
  label,
  points: new Map(s.at.map((at, i) => [Number(at), s.value[i] ?? 0])),
});

/** Also shows what was too short to be seen in the average. */
export const withHighest = (s: Series, label: string): Line => ({
  ...line(s, label),
  highest: new Map(s.highest.map((value, i) => [Number(s.at[i]), value])),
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

/** Round numbers for the scale, at most four steps apart. */
function ticks(min: number, max: number) {
  const least = (max - min) / 4;
  const unit = 10 ** Math.floor(Math.log10(least));
  // 0.1 + 0.2 is more than 0.3.
  const size =
    unit * ([1, 2, 5].find((s) => s * unit >= least * 0.999_999) ?? 10);
  const first = Math.ceil(min / size);
  const count = Math.ceil((max / size) * 0.999_999) - first + 1;
  return Array.from({ length: count }, (_, i) => (first + i) * size);
}

/** Full hours or days in local time, where the clock may change in between. */
function timeTicks(start: number, end: number, hours: number) {
  const time = new Date(end * 1000);
  if (hours === 1)
    time.setMinutes(time.getMinutes() - (time.getMinutes() % 15), 0);
  else if (hours === 24)
    time.setHours(time.getHours() - (time.getHours() % 6), 0, 0);
  else time.setHours(0, 0, 0);
  const times: number[] = [];
  while (time.getTime() / 1000 >= start) {
    times.unshift(time.getTime() / 1000);
    if (hours === 1) time.setMinutes(time.getMinutes() - 15);
    else if (hours === 24) time.setHours(time.getHours() - 6);
    else time.setDate(time.getDate() - (hours > 24 * 7 ? 7 : 2));
  }
  return times;
}

export function Chart({
  title,
  lines: all,
  step,
  hours,
  hovered,
  setHovered,
  asTables,
  outages,
  events,
  about,
  max = 0,
  min = 0,
  unit = 1,
  format,
  children,
}: {
  title: string;
  /** What it means, for those who do not know. */
  about?: string;
  lines: Line[];
  /** The scale goes at least up to here. */
  max?: number;
  /** Where the scale starts. If it is below 0, it ends around `max`. */
  min?: number;
  /** What one of the unit shown is, so that the scale has round numbers. */
  unit?: number;
  format: (value: number) => string;
  children?: ReactNode;
} & Time) {
  const id = useId();
  // A counter has no rate until the second measurement.
  const lines = all.filter((l) => l.points.size > 0);
  const values = lines.flatMap((l) => [
    ...l.points.values(),
    ...(l.highest?.values() ?? []),
  ]);
  const highest = min < 0 ? max : Math.max(max, ...values) || unit;
  const marks = ticks(min / unit, highest / unit).map((n) => n * unit);
  const top = marks.at(-1) ?? highest;
  const now = Date.now() / 1000;
  const end = Math.floor(now / step) * step;
  const start = end - hours * 3600;
  const part = (at: number) => (at - start) / (end - start);
  const x = (at: number) => part(at) * WIDTH;
  const y = (value: number) => {
    const height = (value - min) / (top - min);
    return HEIGHT * (1 - Math.min(Math.max(height, 0), 1));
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

  /** From the average up to the highest value, for each time without a gap. */
  function band({ points, highest }: Line) {
    let previous = Number.NEGATIVE_INFINITY;
    let above = "";
    let below = "";
    let out = "";
    for (const [at, value] of points) {
      if (at < start) continue;
      if (at - previous > step * 2.5 && above) {
        out += `M${above}${below}Z`;
        above = below = "";
      }
      const left = x(at).toFixed(1);
      above += `${above && "L"}${left} ${y(highest?.get(at) ?? value).toFixed(1)}`;
      below = `L${left} ${y(value).toFixed(1)}${below}`;
      previous = at;
    }
    return above && `${out}M${above}${below}Z`;
  }

  const times = [...new Set(lines.flatMap((l) => [...l.points.keys()]))]
    .filter((at) => at >= start && at <= end)
    .sort((a, b) => a - b);
  const first = times[0] ?? end;
  const last = times.at(-1) ?? end;

  function hover(event: PointerEvent<HTMLElement>) {
    const box = event.currentTarget.getBoundingClientRect();
    const at = start + ((event.clientX - box.left) / box.width) * (end - start);
    // Where nothing was measured, the closest value says more than none.
    setHovered(
      times.reduce(
        (best, t) => (Math.abs(t - at) < Math.abs(best - at) ? t : best),
        last,
      ),
    );
  }

  /** The arrow keys go through the values. */
  function move(event: KeyboardEvent) {
    const i = times.indexOf(hovered ?? last);
    const far = Math.ceil(times.length / 12);
    const next = {
      ArrowLeft: i - 1,
      ArrowDown: i - 1,
      ArrowRight: i + 1,
      ArrowUp: i + 1,
      PageDown: i - far,
      PageUp: i + far,
      Home: 0,
      End: times.length - 1,
    }[event.key];
    if (event.key === "Escape" && hovered !== undefined) {
      setHovered(undefined);
      // It would close the dialog the chart is in.
      event.stopPropagation();
    }
    if (next === undefined) return;
    event.preventDefault();
    setHovered(times[Math.min(Math.max(next, 0), times.length - 1)]);
  }

  const at = hovered ?? last;
  // Without pointing at it, the values are from now, unless they stopped.
  const isDated =
    at >= start && (hovered !== undefined || end - last > 3 * step);
  // The values are not always from the very moment.
  const near = Math.max(2 * step, (end - start) / 100);
  const happened = [
    ...new Set(
      events
        .filter((e) => Math.abs(Number(e.at) - at) < near)
        .map((e) => WHAT[e.kind]),
    ),
  ].join(", ");
  // By the time of the values, which is longer with a date.
  const isCovered = (time: number) =>
    isDated &&
    Math.abs(part(time) - part(at)) < (hours > 24 || happened ? 0.4 : 0.15);
  const shown = lines.map(({ label, points, highest }) => {
    const value = points.get(at);
    const text = value === undefined ? "–" : format(value);
    const most = format(highest?.get(at) ?? value ?? 0);
    return {
      label,
      text,
      most: value !== undefined && most !== text ? ` up to ${most}` : "",
    };
  });
  // What a look at the lines tells.
  const outline = lines
    .map(({ label, points, highest }) => {
      const all = summary(points, highest, { from: start, to: end + 1 });
      return (
        all &&
        `${label}: ${format(all.average)} on average, from ${format(all.least)} to ${format(all.most)}`
      );
    })
    .filter(Boolean)
    .join(". ");
  const moment = `${hours > 24 ? `${day(at)}, ` : ""}${clock(at)}${happened && ` · ${happened}`}`;
  return (
    <figure className="chart" aria-labelledby={`${id}-title`}>
      <figcaption>
        <Group justify="space-between" mih={30} wrap="nowrap">
          <Title order={3} size="sm" id={`${id}-title`}>
            {title}
          </Title>
          {children}
        </Group>
        {about && (
          <Text size="xs" c="dimmed">
            {about}
          </Text>
        )}
      </figcaption>
      {times.length === 0 ? (
        <Text className="chart-none" c="dimmed" size="sm">
          No data
        </Text>
      ) : asTables ? (
        // Safari's keyboard does not get into what scrolls otherwise.
        <section
          className="chart-table"
          aria-label={`${title}, values`}
          // biome-ignore lint/a11y/noNoninteractiveTabindex: see above
          tabIndex={0}
        >
          <ChartTable
            {...{ lines, start, end, hours, outages, events, format }}
          />
        </section>
      ) : (
        <>
          <Group
            gap="0 var(--mantine-spacing-md)"
            style={{ alignContent: "flex-start" }}
            className="number"
          >
            {shown.map(({ label, text, most }, i) => (
              <Text key={label} size="sm" style={color(i)}>
                <svg
                  className="chart-key"
                  viewBox="0 0 18 8"
                  aria-hidden="true"
                >
                  <path className="chart-line" d="M1 4H17" />
                </svg>
                {label} <strong>{text}</strong>
                {most}
              </Text>
            ))}
          </Group>
          <div className="chart-plot">
            {marks.map((mark) => (
              <span
                key={mark}
                className="chart-mark"
                style={{ top: `${(y(mark) / HEIGHT) * 100}%` }}
              >
                <span>{format(mark)}</span>
              </span>
            ))}
            {timeTicks(start, end, hours).map((time) => (
              <span
                key={time}
                className="chart-time"
                style={{ left: `${part(time) * 100}%` }}
              >
                {!isCovered(time) && (
                  <span>
                    {hours > 24
                      ? day(time)
                      : hours > 1
                        ? hour(time)
                        : clock(time)}
                  </span>
                )}
              </span>
            ))}
            {part(first) > 0.3 && (
              <span
                className="chart-before"
                style={{ left: `${part(first) * 50}%` }}
              >
                No data
              </span>
            )}
            <div
              className="chart-area"
              role="slider"
              tabIndex={0}
              aria-label={title}
              aria-describedby={`${id}-outline`}
              aria-valuemin={first}
              aria-valuemax={last}
              aria-valuenow={at}
              aria-valuetext={`${moment}: ${shown.map((s) => `${s.label} ${s.text}${s.most}`).join(", ")}`}
              onKeyDown={move}
              onPointerMove={hover}
              onPointerDown={(event) => {
                // So that a tap somewhere else ends it.
                event.currentTarget.focus({
                  preventScroll: true,
                  focusVisible: false,
                });
                hover(event);
              }}
              onPointerLeave={(event) => {
                // A finger covers the values, so they stay once it is gone.
                if (event.pointerType !== "touch") setHovered(undefined);
              }}
              onBlur={() => setHovered(undefined)}
            >
              <svg
                viewBox={`0 0 ${WIDTH} ${HEIGHT}`}
                preserveAspectRatio="none"
                aria-hidden="true"
              >
                {outages.map(({ startedAt, endedAt }) => {
                  const from = x(Math.max(Number(startedAt), start));
                  const to = x(Math.min(Number(endedAt ?? end), end));
                  // Short ones stay visible in a month.
                  return (
                    <rect
                      key={startedAt}
                      className="chart-outage"
                      x={from}
                      width={Math.max(to - from, 1.5)}
                      height={HEIGHT}
                    />
                  );
                })}
                {lines.map((l, i) => (
                  <g key={l.label} style={color(i)}>
                    <linearGradient id={`${id}-${i}`} x2="0" y2="1">
                      <stop
                        offset="0"
                        stopColor="var(--color)"
                        stopOpacity=".3"
                      />
                      <stop
                        offset="1"
                        stopColor="var(--color)"
                        stopOpacity="0"
                      />
                    </linearGradient>
                    {/* Several on top of each other only make mud. */}
                    {lines.length === 1 && (
                      <path fill={`url(#${id}-${i})`} d={path(l, true)} />
                    )}
                    {(l.highest?.size ?? 0) > 0 && (
                      <path className="chart-band" d={band(l)} />
                    )}
                    <path className="chart-line" d={path(l)} />
                  </g>
                ))}
                {events
                  .filter((e) => Number(e.at) >= start)
                  .map((e) => (
                    <line
                      key={e.id}
                      className="chart-event"
                      x1={x(Number(e.at))}
                      x2={x(Number(e.at))}
                      y1={0}
                      y2={HEIGHT}
                    />
                  ))}
                {isDated && <line x1={x(at)} x2={x(at)} y1={0} y2={HEIGHT} />}
              </svg>
            </div>
            <VisuallyHidden id={`${id}-outline`}>{outline}</VisuallyHidden>
            {isDated && (
              <span
                className="chart-at"
                style={{
                  left: `${part(at) * 100}%`,
                  // Stays inside at both ends.
                  transform: `translateX(-${part(at) * 100}%)`,
                }}
              >
                {moment}
              </span>
            )}
          </div>
        </>
      )}
    </figure>
  );
}

const clock = (time: number) =>
  new Date(time * 1000).toLocaleTimeString([], { timeStyle: "short" });

const hour = (time: number) =>
  new Date(time * 1000).toLocaleTimeString([], { hour: "numeric" });

const day = (time: number) =>
  new Date(time * 1000).toLocaleDateString([], {
    day: "numeric",
    month: "short",
  });

const color = (index: number) =>
  ({
    "--color": `var(--chart-${(index % DASHES.length) + 1})`,
    "--dash": DASHES[index % DASHES.length],
  }) as CSSProperties;
