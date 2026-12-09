import { defineConfig } from "vite";

const API_TARGET = process.env.CORTEXENV_API_URL ?? "http://127.0.0.1:8080";

// The CortexEnv API currently sends no CORS headers, so a browser page
// served from another origin cannot call it directly. In development Vite
// proxies the API paths to the local server (same-origin from the page's
// point of view). A production deployment must serve this built frontend
// from the same origin as the API (see web/README.md), or put both behind
// one reverse proxy.
export default defineConfig({
  server: {
    port: 5173,
    proxy: {
      "/health": API_TARGET,
      "/metrics": API_TARGET,
      "/v1": { target: API_TARGET, ws: true },
    },
  },
  preview: {
    port: 4173,
    // Bind IPv4 explicitly: `localhost` resolves to ::1 first in this
    // VM, so a bare preview is unreachable on 127.0.0.1 (E2E baseURL).
    host: "127.0.0.1",
    proxy: {
      "/health": API_TARGET,
      "/metrics": API_TARGET,
      "/v1": { target: API_TARGET, ws: true },
    },
  },
  build: {
    outDir: "dist",
    sourcemap: true,
  },
  // Vitest reads this config too: Playwright specs live under
  // tests/e2e/ and are run by `playwright test`, never by vitest.
  test: {
    exclude: [
      "**/node_modules/**",
      "**/dist/**",
      "**/tests/e2e/**",
      "**/{karma,rollup,webpack,vite,vitest,jest,ava,babel,nyc,cypress,tsup,build}.config.*",
    ],
  },
});
