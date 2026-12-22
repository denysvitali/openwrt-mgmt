import react from "@vitejs/plugin-react";
import { defineConfig } from "vite";

export default defineConfig({
  plugins: [react()],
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
