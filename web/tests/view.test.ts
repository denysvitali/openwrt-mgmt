import assert from "node:assert/strict";
import { test } from "node:test";
import { parse } from "../src/view.ts";

test("links lead to a view, an item, its part and an organization", () => {
  assert.equal(parse("#clients")?.page, "clients");
  assert.equal(parse("#blueprints/7")?.id, 7n);
  assert.equal(parse("#activity")?.page, "activity");
  assert.equal(parse("#sites/1")?.tab, "");
  assert.equal(parse("#sites/1/wifi")?.tab, "wifi");
  const view = parse("#routers/12/history?org=Bob+%26+S%C3%B6hne");
  assert.equal(view?.path, "#routers/12/history");
  assert.equal(view?.id, 12n);
  assert.equal(view?.tab, "history");
  assert.equal(view?.params.get("org"), "Bob & Söhne");
});

test("anything else is not a view", () => {
  for (const hash of [
    "",
    "#",
    "#admin",
    "#routers/x",
    "#routers/1/2",
    "routers",
    "//evil.example/#routers",
    "https://evil.example/#routers/1",
    "javascript:alert(1)#routers",
    "?login=failed#routers",
  ])
    assert.equal(parse(hash), undefined, hash);
});
