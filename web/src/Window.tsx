import { create } from "@bufbuild/protobuf";
import {
  Button,
  Checkbox,
  Group,
  NativeSelect,
  Text,
  TextInput,
} from "@mantine/core";
import { useState } from "react";
import {
  type Site,
  type Window,
  WindowSchema,
} from "../gen/openwrt_mgmt/portal/v1/portal_pb";
import type { Hours } from "../gen/openwrt_mgmt/settings/v1/settings_pb";
import type { Act } from "./App";
import * as api from "./api";
import { dateTime } from "./format";
import { ZONES } from "./router/timezone";
import { Facts, FormDialog, Section } from "./ui";

const DAYS = [
  "Monday",
  "Tuesday",
  "Wednesday",
  "Thursday",
  "Friday",
  "Saturday",
  "Sunday",
];
const LENGTHS = [30, 60, 120, 180, 240, 360, 480, 720];
const DAY = 24 * 60;

const pad = (n: number) => String(n).padStart(2, "0");
const clock = (minutes: number) =>
  `${pad(Math.floor(minutes / 60))}:${pad(minutes % 60)}`;
const length = (minutes: number) =>
  minutes < 60 ? `${minutes} minutes` : `${minutes / 60} h`;

const daysOf = (days: number[]) =>
  days.length === 7
    ? "Every day"
    : days.map((d) => DAYS[d - 1]?.slice(0, 3)).join(", ");

/** When a device is paused, for example "Mon, Tue 21:00 to 06:00". */
export const hoursOf = ({ days, start, end }: Hours) =>
  `${daysOf(days)} ${start === 0 && end === 0 ? "all day" : `${clock(start)} to ${clock(end)}`}`;

const zoneName = (zone: string) => zone.replaceAll("_", " ");

/** Some days of the week, from 1 for Monday. */
export function Days({
  label,
  days,
  onChange,
}: {
  label: string;
  days: number[];
  onChange: (days: number[]) => void;
}) {
  return (
    <Checkbox.Group
      label={label}
      value={days.map(String)}
      onChange={(chosen) => onChange(chosen.map(Number).sort((a, b) => a - b))}
    >
      <Group gap="xs" mt={6}>
        {DAYS.map((name, i) => (
          <Checkbox key={name} value={String(i + 1)} label={name} w={120} />
        ))}
      </Group>
    </Checkbox.Group>
  );
}

/** A time of the day, in minutes after midnight. */
export function Time({
  label,
  value,
  onChange,
}: {
  label: string;
  value: number;
  onChange: (minutes: number) => void;
}) {
  return (
    <TextInput
      type="time"
      label={label}
      required
      value={clock(value)}
      onChange={(e) => {
        const [hours, rest] = e.target.value.split(":").map(Number);
        if (hours !== undefined && rest !== undefined)
          onChange(hours * 60 + rest);
      }}
    />
  );
}

/** When the routers of a site may change by themselves. */
export function WindowSection({ site, act }: { site: Site; act: Act }) {
  const [editing, setEditing] = useState(false);
  const { window, windowOpens } = site;
  return (
    <Section
      title="Window for changes"
      about="Agents only update by themselves while it is open, and you can apply changes for it."
      action={
        <Button
          variant="default"
          className="edits"
          onClick={() => setEditing(true)}
        >
          {window ? "Edit window" : "Set a window"}
        </Button>
      }
    >
      {window ? (
        <Facts
          facts={[
            ["Days", daysOf(window.days)],
            [
              "Time",
              `${clock(window.start)} to ${clock((window.start + window.minutes) % DAY)}, ${zoneName(window.zone)}`,
            ],
            ["Opens", opens(windowOpens)],
          ]}
        />
      ) : (
        <Text c="dimmed" size="sm">
          There is none, so agents update at any time.
        </Text>
      )}
      {editing && (
        <WindowDialog site={site} act={act} onClose={() => setEditing(false)} />
      )}
    </Section>
  );
}

/** Of Unix time, in the time zone of whoever looks. */
export function opens(at?: bigint) {
  if (at === undefined) return "Never, the server does not know its time zone";
  return Number(at) * 1000 <= Date.now()
    ? "It is open now"
    : `${dateTime(at)}, your time`;
}

function WindowDialog({
  site,
  act,
  onClose,
}: {
  site: Site;
  act: Act;
  onClose: () => void;
}) {
  const own = Intl.DateTimeFormat().resolvedOptions().timeZone;
  const [window, setWindow] = useState(
    () =>
      site.window ??
      create(WindowSchema, {
        days: [1, 2, 3, 4, 5, 6, 7],
        start: 120,
        minutes: 120,
        zone: own || "UTC",
      }),
  );
  const { days, start, minutes, zone } = window;
  const change = (values: Partial<Window>) =>
    setWindow({ ...window, ...values });
  const zones = ZONES.includes(zone) ? ZONES : [zone, ...ZONES];
  const lengths = LENGTHS.includes(minutes) ? LENGTHS : [minutes, ...LENGTHS];
  return (
    <FormDialog
      title="Window for changes"
      act={act}
      action={() => api.saveWindow(site.id, window)}
      onClose={onClose}
      onSaved={onClose}
      remove={site.window && { action: () => api.removeWindow(site.id) }}
    >
      <Days
        label="Opens on"
        days={days}
        onChange={(days) => change({ days })}
      />
      <Time label="At" value={start} onChange={(start) => change({ start })} />
      <NativeSelect
        label="For"
        description="An update or a change that has started by then still ends."
        value={minutes}
        onChange={(e) => change({ minutes: Number(e.target.value) })}
        data={lengths.map((m) => ({ value: String(m), label: length(m) }))}
      />
      <NativeSelect
        label="Time zone"
        value={zone}
        onChange={(e) => change({ zone: e.target.value })}
        data={zones.map((value) => ({ value, label: zoneName(value) }))}
      />
    </FormDialog>
  );
}
