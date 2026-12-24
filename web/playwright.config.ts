import { defineConfig } from "playwright/test";

const desktop = { width: 1280, height: 800 };
const phone = { width: 375, height: 700 };

/** Looks at the portal as it is built, with a server from `tests/browser/server.ts`. */
export default defineConfig({
  testDir: "tests/browser",
  outputDir: "node_modules/.cache/browser",
  reporter: "list",
  forbidOnly: !!process.env.CI,
  timeout: 30_000,
  expect: { timeout: 10_000 },
  use: {
    baseURL: "http://localhost:4173",
    screenshot: "only-on-failure",
  },
  projects: [
    { name: "desktop", use: { viewport: desktop } },
    {
      name: "phone",
      use: {
        // Which is what iPhones have.
        browserName: "webkit",
        viewport: phone,
        isMobile: true,
        hasTouch: true,
        colorScheme: "dark",
      },
    },
  ],
  webServer: {
    command: "npx vite preview --port 4173 --strictPort",
    url: "http://localhost:4173",
    // Otherwise it leaves a lock behind.
    gracefulShutdown: { signal: "SIGTERM", timeout: 2000 },
  },
});
