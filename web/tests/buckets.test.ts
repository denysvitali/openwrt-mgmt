import assert from "node:assert/strict";
import { test } from "node:test";
import { buckets, summary } from "../src/buckets.ts";

const noon = new Date(2026, 5, 15, 12, 30).getTime() / 1000;

test("a time range has few parts without gaps", () => {
  for (const [hours, most] of [
    [1, 13],
    [24, 25],
    [24 * 7, 29],
    [24 * 30, 31],
  ] as const) {
    const start = noon - hours * 3600;
    const all = buckets(start, noon, hours);
    assert.ok(all.length <= most && all.length > most / 2, `${all.length}`);
    assert.equal(all[0]?.to, noon + 1);
    assert.equal(all.at(-1)?.from, start);
    for (const [i, { from }] of all.slice(0, -1).entries())
      assert.equal(from, all[i + 1]?.to);
  }
});

test("a part is summed up with its highest value", () => {
  const points = new Map([
    [10, 1],
    [20, 3],
    [30, 100],
  ]);
  const part = { from: 10, to: 30 };
  assert.deepEqual(summary(points, new Map([[10, 9]]), part), {
    average: 2,
    least: 1,
    most: 9,
  });
  assert.equal(summary(points, undefined, { from: 31, to: 40 }), undefined);
});
