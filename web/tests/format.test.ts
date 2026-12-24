import assert from "node:assert/strict";
import { test } from "node:test";
import { inMac } from "../src/format.ts";

test("a MAC address is found however it is written", () => {
  const mac = "02:00:00:aa:bb:cc";
  for (const text of [mac, "02-00-00-AA-BB-CC", "0200.00aa.bbcc", "AABBCC"])
    assert.ok(inMac(mac, text), text);
  for (const text of ["", "aa", "1.20", "bb:cc:dd", "aabbcg", "gateway"])
    assert.ok(!inMac(mac, text), text);
});
