import { test as base, expect } from "playwright/test";
import { type State, serve } from "./server";

export { expect };

/** A page with a server of its own. Anything that goes wrong in it fails the test. */
export const test = base.extend<{ server: State }>({
  server: [
    async ({ page }, use) => {
      const problems: string[] = [];
      page.on("pageerror", (error) => problems.push(String(error)));
      page.on("console", (message) => {
        // Mostly warnings of React and requests the server does not know.
        if (message.type() === "error") problems.push(message.text());
      });
      await use(await serve(page));
      expect(problems).toEqual([]);
    },
    { auto: true },
  ],
});
