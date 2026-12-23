/** Minutes east of UTC. */
function offsetAt(zone: string, time: number) {
  const format = new Intl.DateTimeFormat("en-US", {
    timeZone: zone,
    timeZoneName: "longOffset",
  });
  const name = format
    .formatToParts(time)
    .find((p) => p.type === "timeZoneName")?.value;
  const [, sign, hours, minutes] = /([+-])(\d+):(\d+)/.exec(name ?? "") ?? [];
  if (!sign) return 0;
  return (sign === "-" ? -1 : 1) * (Number(hours) * 60 + Number(minutes));
}

const HOUR = 3_600_000;
const pad = (n: number) => String(n).padStart(2, "0");

function clock(minutes: number) {
  const size = Math.abs(minutes);
  const rest = size % 60 ? `:${pad(size % 60)}` : "";
  return `${minutes < 0 ? "-" : ""}${Math.floor(size / 60)}${rest}`;
}

/** For example <+02>. */
function abbreviation(offset: number) {
  const size = Math.abs(offset);
  const minutes = size % 60 ? pad(size % 60) : "";
  return `<${offset < 0 ? "-" : "+"}${pad(Math.floor(size / 60))}${minutes}>`;
}

/**
 * The rules of a time zone the way small systems write them, such as
 * <+01>-1<+02>,M3.5.0,M10.5.0/3. Browsers only tell the offset at some point in
 * time, so this looks for the changes of the current year.
 */
export function posix(zone: string, year = new Date().getUTCFullYear()) {
  const changes: { rule: string; before: number; after: number }[] = [];
  const end = Date.UTC(year + 1, 0, 1);
  let before = offsetAt(zone, Date.UTC(year, 0, 1));
  for (let day = Date.UTC(year, 0, 1); day < end; day += 24 * HOUR) {
    if (offsetAt(zone, day + 24 * HOUR) === before) continue;
    let time = day;
    while (offsetAt(zone, time + HOUR / 2) === before) time += HOUR / 2;
    time += HOUR / 2;
    const after = offsetAt(zone, time);
    // The rule is in the time that was valid until then.
    const local = new Date(time + before * 60_000);
    const date = local.getUTCDate();
    const last = new Date(Date.UTC(year, local.getUTCMonth() + 1, 0));
    const week = date + 7 > last.getUTCDate() ? 5 : Math.ceil(date / 7);
    const minutes = local.getUTCHours() * 60 + local.getUTCMinutes();
    const at = minutes === 120 ? "" : `/${clock(minutes)}`;
    const rule = `M${local.getUTCMonth() + 1}.${week}.${local.getUTCDay()}${at}`;
    changes.push({ rule, before, after });
    before = after;
  }
  const start = changes.find((c) => c.after > c.before);
  const stop = changes.find((c) => c.after < c.before);
  // The sign is the other way around there: hours to add to get to UTC.
  if (changes.length !== 2 || !start || !stop)
    return `${abbreviation(before)}${clock(-before || 0)}`;
  const [standard, summer] = [start.before, start.after];
  const own = summer === standard + 60 ? "" : clock(-summer || 0);
  return `${abbreviation(standard)}${clock(-standard || 0)}${abbreviation(summer)}${own},${start.rule},${stop.rule}`;
}

export const ZONES = ["UTC", ...Intl.supportedValuesOf("timeZone")];
