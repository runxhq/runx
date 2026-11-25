import { defineConfig } from "@playwright/test";

// The app as a person uses it, in a browser, on its fixtures: each flow presses what they'd press and looks at what
// the screen says after. It runs its own dev server, apart from the one a person works against.
const PORT = 47891;

export default defineConfig({
  testDir: "flows",
  testMatch: "**/*.flow.ts",
  globalSetup: "./flows/warm.ts",
  fullyParallel: true,
  // A few browsers at once: more only contend for the machine a person is also working on.
  workers: 4,
  forbidOnly: !!process.env.CI,
  reporter: process.env.CI ? "line" : "list",
  outputDir: "../../node_modules/.cache/app-flows",
  use: { baseURL: `http://localhost:${PORT}/app/`, viewport: { width: 1440, height: 900 }, trace: "retain-on-failure" },
  webServer: { command: `vite --port ${PORT} --strictPort`, url: `http://localhost:${PORT}/app/`, reuseExistingServer: !process.env.CI },
});
