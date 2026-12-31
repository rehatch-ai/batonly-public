/// <reference types="vitest/config" />
import { defineConfig } from "vite";
import { svelte } from "@sveltejs/vite-plugin-svelte";
import { target } from "./deploy/targets.mjs";
import { termsPagePlugin } from "./scripts/terms.mjs";
import { sharePagePlugin } from "./scripts/share.mjs";

// Node's, without pulling in its type package for one variable.
declare const process: { env: Record<string, string | undefined> };

// The friend's page: static files only (design note part one, N7 and N13).
// Four pages: index.html, the page itself, and the three pages of terms/
// (C75): terms.html (the friend's terms), beta-terms.html (the Beta Terms) and
// privacy.html (the Privacy notice), each filled in from its text file at
// build time (scripts/terms.mjs) and served by the host without .html.
// FRIEND_PAGE_TARGET picks the address the build is for (deploy/targets.mjs);
// scripts/build.mjs sets it and writes dist/<target>/.
export default defineConfig(({ mode }) => {
  const name = process.env.FRIEND_PAGE_TARGET ?? "test";
  const t = target(name);
  return {
    plugins: [svelte(), termsPagePlugin(), sharePagePlugin(t.origin)],
    clearScreen: false,
    base: "/",
    // Compiled into the page, so the relay address cannot come from anywhere
    // else (C31 reads it from src/lib/target.ts).
    define: {
      __BATONLY_TARGET__: JSON.stringify({ name, origin: t.origin, relay: t.relay, fileStore: t.fileStore }),
    },
    server: { host: "127.0.0.1", port: 1430, strictPort: true },
    build: {
      target: "es2022",
      outDir: `dist/${name}`,
      emptyOutDir: true,
      sourcemap: false,
      // Never a data: URL: img-src and font-src allow 'self' only.
      assetsInlineLimit: 0,
      // Vite's preload helper would add a polyfill; every promised browser
      // has module preload.
      modulePreload: { polyfill: false },
      // No CSS in a <style> element: style-src is 'self' only.
      cssCodeSplit: false,
      rolldownOptions: {
        input: { index: "index.html", terms: "terms.html", "beta-terms": "beta-terms.html", privacy: "privacy.html" },
      },
    },
    resolve: mode === "test" ? { conditions: ["browser"] } : undefined,
    test: {
      include: ["src/**/*.test.ts", "deploy/**/*.test.ts", "scripts/**/*.test.ts"],
    },
  };
});
