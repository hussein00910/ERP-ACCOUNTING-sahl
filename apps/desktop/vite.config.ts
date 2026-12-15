import { defineConfig } from "vitest/config";
import react from "@vitejs/plugin-react";

export default defineConfig({
  plugins: [react()],
  // Tauri serves the built files from its own origin; relative paths keep them loadable.
  base: "./",
  clearScreen: false,
  server: {
    port: 1420,
    strictPort: true,
    // Browser development only: erp-server sends no CORS headers, so the dev
    // page reaches it through this proxy (server address http://localhost:1420/erp).
    // The desktop build talks to the server directly through Tauri's HTTP plugin.
    proxy: {
      "/erp": {
        target: process.env.ERP_DEV_SERVER ?? "http://127.0.0.1:8080",
        rewrite: (path) => path.replace(/^\/erp/, ""),
      },
    },
  },
  test: {
    environment: "jsdom",
    globals: true,
    setupFiles: ["./src/test/setup.ts"],
  },
});
