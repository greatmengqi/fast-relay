import { defineConfig } from "vite";
import react from "@vitejs/plugin-react";
import tailwindcss from "@tailwindcss/vite";

const directorTarget = process.env.FAST_RELAY_DEV_DIRECTOR ?? "http://127.0.0.1:19480";

export default defineConfig({
  base: "/ui/",
  plugins: [react(), tailwindcss()],
  build: {
    outDir: "dist",
    emptyOutDir: true,
    sourcemap: false,
  },
  server: {
    port: 5173,
    strictPort: true,
    proxy: {
      "/v1": directorTarget,
      "/metrics": directorTarget,
      "/healthz": directorTarget,
      "/.well-known": directorTarget,
    },
  },
});
