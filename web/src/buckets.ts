/** A part of the time range, in Unix time. */
export type Bucket = { from: number; to: number };

/** Where the part with this time starts, in local time. */
function startOf(at: number, hours: number) {
  const time = new Date(at * 1000);
  if (hours > 24 * 7) time.setHours(0, 0, 0, 0);
  else if (hours > 24)
    time.setHours(time.getHours() - (time.getHours() % 6), 0, 0, 0);
  else if (hours > 1) time.setMinutes(0, 0, 0);
  else time.setMinutes(time.getMinutes() - (time.getMinutes() % 5), 0, 0);
  return time.getTime() / 1000;
}

/** Few enough to read all of them, the newest first. */
export function buckets(start: number, end: number, hours: number): Bucket[] {
  const all: Bucket[] = [];
  let to = end + 1;
  while (to > start) {
    const from = startOf(to - 1, hours);
    all.push({ from: Math.max(from, start), to });
    to = from;
  }
  return all;
}

/** Of the values in it, or undefined if there are none. */
export function summary(
  points: Map<number, number>,
  highest: Map<number, number> | undefined,
  { from, to }: Bucket,
) {
  let sum = 0;
  let count = 0;
  let least = Number.POSITIVE_INFINITY;
  let most = Number.NEGATIVE_INFINITY;
  for (const [at, value] of points) {
    if (at < from || at >= to) continue;
    sum += value;
    count += 1;
    least = Math.min(least, value);
    most = Math.max(most, value, highest?.get(at) ?? value);
  }
  return count > 0 ? { average: sum / count, least, most } : undefined;
}
