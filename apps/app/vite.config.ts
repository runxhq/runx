import { execFileSync } from "node:child_process";

import preact from "@preact/preset-vite";
import { defineConfig, type Plugin } from "vite";

/** In development the worker is served from src/, which may only control src/: this lets it control the app. */
const workerScope: Plugin = {
  name: "runx-worker-scope",
  configureServer(server) {
    server.middlewares.use((request, response, next) => { if (request.url?.startsWith("/app/src/sw.ts")) response.setHeader("Service-Worker-Allowed", "/app/"); next(); });
  },
};

/** What names this build: the commit it's built from, else the time, so each build's service worker keeps its own files. */
function buildId() {
  try { return execFileSync("git", ["rev-parse", "--short=12", "HEAD"], { encoding: "utf8" }).trim(); } catch { return String(Date.now()); }
}

// The runx app: static files served from runx's origin under /app/. It reads a
// person's runx through its views and steers it through its commands, over
// MCP; it holds nothing of its own. Its service worker builds to /app/sw.js,
// unhashed, as a worker's address must stay put.
export default defineConfig({
  base: "/app/",
  // The worker is no page: Preact's debug hooks and hot reload stay out of it.
  plugins: [preact({ exclude: [/(^|\/)sw\.ts$/] }), workerScope],
  define: { __BUILD__: JSON.stringify(process.env.RUNX_BUILD ?? buildId()) },
  // In development the relay is the local API, reached through the app's own
  // origin as it is in production.
  server: { port: 47881, proxy: { "/link": { target: process.env.RUNX_RELAY ?? "http://localhost:47882" } } },
  build: {
    outDir: "dist",
    emptyOutDir: true,
    rollupOptions: {
      input: { index: "index.html", sw: "src/sw.ts" },
      output: { entryFileNames: (chunk) => (chunk.name === "sw" ? "sw.js" : "assets/[name]-[hash].js") },
    },
  },
});
