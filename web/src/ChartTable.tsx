import type { Event, Outage } from "../gen/openwrt_mgmt/portal/v1/portal_pb";
import { type Bucket, buckets, summary } from "./buckets";
import type { Line } from "./Chart";
import { WHAT } from "./Events";
import { dateTime, day, time } from "./format";
import { List } from "./ui";

/** The values of a chart, for those who cannot see lines or want numbers. */
export function ChartTable({
  lines,
  start,
  end,
  hours,
  outages,
  events,
  format,
}: {
  lines: Line[];
  start: number;
  end: number;
  hours: number;
  outages: Outage[];
  events: Event[];
  format: (value: number) => string;
}) {
  const what = ({ from, to }: Bucket) =>
    [
      ...new Set([
        ...outages
          .filter(
            (o) => Number(o.startedAt) < to && Number(o.endedAt ?? to) >= from,
          )
          .map(() => "Away"),
        ...events
          .filter((e) => Number(e.at) >= from && Number(e.at) < to)
          .map((e) => WHAT[e.kind]),
      ]),
    ].join(", ");
  const rows = buckets(start, end, hours).map((b) => ({ ...b, what: what(b) }));
  const name = ({ from }: Bucket) =>
    hours > 24 * 7
      ? day(BigInt(Math.floor(from)))
      : hours > 24
        ? dateTime(from)
        : time(from);
  return (
    <List
      items={rows}
      id={(b) => b.from}
      title="From"
      name={name}
      columns={[
        ...lines.map(({ label, points, highest }) => ({
          title: label,
          cell: (b: Bucket) => {
            const values = summary(points, highest, b);
            if (!values) return "–";
            const average = format(values.average);
            const most = format(values.most);
            return average === most ? average : `${average}, up to ${most}`;
          },
        })),
        ...(rows.some((b) => b.what)
          ? [
              {
                title: "What happened",
                plain: true,
                cell: (b: { what: string }) => b.what,
              },
            ]
          : []),
      ]}
    />
  );
}
