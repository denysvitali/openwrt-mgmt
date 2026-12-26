import assert from "node:assert/strict";
import { test } from "node:test";
import { foldUpdates } from "../src/updates.ts";

test("updates of a router on one day become one", () => {
  const UPDATED = 1;
  const event = (
    kind: number,
    deviceId: bigint,
    at: bigint,
    detail: string,
  ) => ({
    kind,
    deviceId,
    at,
    detail,
  });
  const events = [
    event(UPDATED, 1n, 29n, "1.3 → 1.4"),
    event(UPDATED, 2n, 28n, "1.3 → 1.4"),
    event(2, 1n, 27n, "Something else"),
    event(UPDATED, 1n, 26n, "1.2 → 1.3"),
    event(UPDATED, 1n, 25n, "1.1 → 1.2"),
    event(UPDATED, 1n, 15n, "1.0 → 1.1"),
  ];
  const day = (e: { at: bigint }) => String(e.at / 10n);
  const folded = foldUpdates(events, UPDATED, day);
  assert.deepEqual(
    folded.map((e) => `${e.at} ${e.detail}`),
    [
      "29 1.1 → 1.4, in 3 steps",
      "28 1.3 → 1.4",
      "27 Something else",
      "15 1.0 → 1.1",
    ],
  );
  // The older ones come later, when someone wants more.
  assert.equal(
    foldUpdates(events.slice(0, 4), UPDATED, day)[0]?.detail,
    "1.2 → 1.4, in 2 steps",
  );
});
