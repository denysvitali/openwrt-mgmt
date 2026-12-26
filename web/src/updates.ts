/** What this looks at of an event. */
type Update = {
  kind: number;
  deviceId?: bigint;
  at: bigint;
  /** Such as "1.2.3 → 1.2.4". */
  detail: string;
};

/**
 * Makes one of all updates that a router got on the same day, in place of the last one.
 * The newest come first, and so they stay.
 */
export function foldUpdates<T extends Update>(
  events: T[],
  updated: number,
  dayOf: (event: T) => string,
): T[] {
  const same = new Map<string, T[]>();
  const key = (e: T) => `${e.deviceId} ${dayOf(e)}`;
  for (const event of events) {
    if (event.kind !== updated) continue;
    same.set(key(event), [...(same.get(key(event)) ?? []), event]);
  }
  return events.flatMap((event) => {
    const all = event.kind === updated ? (same.get(key(event)) ?? []) : [];
    if (all.length < 2) return [event];
    if (all[0] !== event) return [];
    const from = all.at(-1)?.detail.split(" → ")[0];
    const to = event.detail.split(" → ")[1];
    if (!from || !to) return [event];
    return [{ ...event, detail: `${from} → ${to}, in ${all.length} steps` }];
  });
}
