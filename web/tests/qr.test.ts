import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { test } from "node:test";
import { qr } from "../src/qr.ts";

/** Codes that a scanner has read. Their versions are 1, 5, 11 and 20. */
const KNOWN: [number, string][] = [
  [10, "1fb2b9fdf2c74ec5"],
  [100, "b7e60bc533df5cb5"],
  [300, "bc1ccb304767dd76"],
  [858, "f2d8d3fa455640b1"],
];

test("codes stay as a scanner has read them", () => {
  for (const [length, hash] of KNOWN) {
    const rows = qr("wireguard ".repeat(86).slice(0, length));
    const text = rows.map((r) => r.map(Number).join("")).join("\n");
    const found = createHash("sha256").update(text).digest("hex").slice(0, 16);
    assert.equal(found, hash, `${length}, ${(rows.length - 17) / 4}`);
  }
  assert.throws(() => qr("x".repeat(859)));
});
