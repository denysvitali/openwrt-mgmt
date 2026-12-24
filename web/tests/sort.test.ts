import assert from "node:assert/strict";
import { test } from "node:test";
import { sorted } from "../src/sort.ts";

test("numbers and addresses sort by value, unknown ones come last", () => {
  const signals = [{ v: -40 }, { v: undefined }, { v: -81 }, { v: 0 }];
  const by = (item: { v?: number | string }) => item.v;
  const values = (items: { v?: number | string }[]) => items.map(by);
  assert.deepEqual(values(sorted(signals, by, false)), [
    -81,
    -40,
    0,
    undefined,
  ]);
  assert.deepEqual(values(sorted(signals, by, true)), [0, -40, -81, undefined]);
  const addresses = ["10.0.0.20", "", "10.0.0.3"].map((v) => ({ v }));
  assert.deepEqual(values(sorted(addresses, by, false)), [
    "10.0.0.3",
    "10.0.0.20",
    "",
  ]);
});

test("equal ones keep their order", () => {
  const items = ["b", "a", "c"].map((name) => ({ name }));
  for (const descending of [false, true])
    assert.deepEqual(
      sorted(items, () => 1, descending),
      items,
    );
});
