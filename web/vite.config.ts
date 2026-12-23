import { readdirSync, readFileSync, writeFileSync } from "node:fs";
import { gzipSync } from "node:zlib";
import react from "@vitejs/plugin-react";
import { defineConfig } from "vite";

export default defineConfig({
  plugins: [
    react(),
    {
      // The server only has the compressed files.
      name: "compress",
      closeBundle() {
        for (const name of readdirSync("dist").filter(
          (n) => !n.endsWith(".gz"),
        ))
          writeFileSync(
            `dist/${name}.gz`,
            gzipSync(readFileSync(`dist/${name}`), { level: 9 }),
          );
      },
    },
  ],
  build: {
    // The server includes these files by name.
    rolldownOptions: {
      output: {
        entryFileNames: "app.js",
        assetFileNames: "app[extname]",
        codeSplitting: false,
      },
    },
  },
  server: {
    proxy: {
      "/api": {
        target: "http://127.0.0.1:8080",
        // The server only accepts requests from its PUBLIC_URL.
        headers: { origin: process.env.PUBLIC_URL ?? "https://localhost" },
      },
    },
  },
});
