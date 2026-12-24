import { Button, Text } from "@mantine/core";
import { IconDownload } from "@tabler/icons-react";
import type { DailyTotal } from "../gen/openwrt_mgmt/portal/v1/portal_pb";
import * as api from "./api";
import { availability, bytes } from "./format";
import { type Column, ErrorNotice, List, Section, useLoad } from "./ui";

/** Days, or a month of them. */
interface Total {
  name: string;
  received?: number;
  sent?: number;
  known: number;
  away: number;
}

const add = (a: number | undefined, b: bigint | undefined) =>
  b === undefined ? a : (a ?? 0) + Number(b);

/** The newest first. */
function byMonth(days: DailyTotal[]) {
  const months = new Map<string, Total>();
  for (const day of days) {
    const name = day.day.slice(0, 7);
    const month = months.get(name) ?? { name, known: 0, away: 0 };
    months.set(name, {
      name,
      received: add(month.received, day.receivedBytes),
      sent: add(month.sent, day.sentBytes),
      known: month.known + Number(day.knownSecs),
      away: month.away + Number(day.awaySecs),
    });
  }
  return [...months.values()].reverse();
}

/** Of a month such as 2026-12. */
const monthName = (month: string) =>
  new Date(`${month}-15T12:00:00Z`).toLocaleDateString([], {
    month: "long",
    year: "numeric",
  });

const share = ({ known, away }: { known: number; away: number }) =>
  known > 0 ? Math.max(0, 1 - away / known) : undefined;

/** Only numbers, so a spreadsheet cannot take anything for a formula. */
function csv(days: DailyTotal[]) {
  const rows = days.map((d) => [
    d.day,
    d.receivedBytes ?? "",
    d.sentBytes ?? "",
    share({ known: Number(d.knownSecs), away: Number(d.awaySecs) })?.toFixed(
      5,
    ) ?? "",
  ]);
  const head = ["day", "downloaded_bytes", "uploaded_bytes", "online_share"];
  return [head, ...rows].map((row) => `${row.join(",")}\r\n`).join("");
}

function save(name: string, text: string) {
  const link = document.createElement("a");
  link.href = URL.createObjectURL(new Blob([text], { type: "text/csv" }));
  link.download = name;
  link.click();
  // Safari still needs it for a moment.
  setTimeout(() => URL.revokeObjectURL(link.href), 10_000);
}

/** What went over the line in each month, and how often it worked. */
export function Months({
  of,
  name,
  many,
}: {
  /** What `api.daily` takes. */
  of: string;
  /** For the file. */
  name: string;
  /** It is about several routers. */
  many?: boolean;
}) {
  const { data, error } = useLoad(() => api.daily(of), [of]);
  const months = byMonth(data?.days ?? []);
  const traffic: Column<Total>[] = [
    {
      title: "Downloaded",
      cell: (m) => m.received !== undefined && bytes(m.received),
    },
    { title: "Uploaded", cell: (m) => m.sent !== undefined && bytes(m.sent) },
    {
      title: "Total",
      cell: (m) =>
        m.received !== undefined && bytes(m.received + (m.sent ?? 0)),
    },
  ];
  const hasLine = months.some((m) => m.received !== undefined);
  return (
    <Section
      title="Months"
      about={`${hasLine ? "Data over the line to the internet, as the router counts it, and how" : "How"} much of the time ${many ? "the routers were" : "it was"} online. Kept for a year, with days in UTC.`}
      action={
        months.length > 0 && (
          <Button
            variant="default"
            leftSection={<IconDownload size={18} />}
            onClick={() => save(`${name} days.csv`, csv(data?.days ?? []))}
          >
            Days as CSV
          </Button>
        )
      }
    >
      {error && <ErrorNotice>{error}</ErrorNotice>}
      {data && months.length === 0 && (
        <Text c="dimmed">Nothing yet. Look again in an hour.</Text>
      )}
      <List
        items={months}
        id={(m) => m.name}
        title="Month"
        name={(m) => monthName(m.name)}
        columns={[
          ...(hasLine ? traffic : []),
          {
            title: "Online",
            cell: (m) => {
              const online = share(m);
              return online === undefined ? "Unknown" : availability(online);
            },
          },
        ]}
      />
    </Section>
  );
}
