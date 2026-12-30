import { describe, expect, it } from "vitest";
import { PAIR_REDIRECT, SITE_REDIRECTS, TARGETS, redirectPaths, target } from "./targets.mjs";

describe("the page's addresses", () => {
  it("serve the real page at pair.batonly.ai, its own origin (N7)", () => {
    expect(TARGETS.production.origin).toBe("https://pair.batonly.ai");
    expect(TARGETS.production.relay).toBe("wss://relay.batonly.ai");
  });

  it("never use the real address, or any batonly.ai name, as the test address", () => {
    const host = new URL(TARGETS.test.origin).hostname;
    expect(host).not.toBe("pair.batonly.ai");
    expect(host === "batonly.ai" || host.endsWith(".batonly.ai")).toBe(false);
    expect(TARGETS.test.relay).not.toBe(TARGETS.production.relay);
    expect(TARGETS.test.pagesProject).toBeTruthy();
    // Two projects: the release (C42) never uploads to the test project, nor the test deploy to the real one.
    expect(TARGETS.production.pagesProject).toMatch(/^[a-z0-9-]+$/);
    expect(TARGETS.production.pagesProject).not.toBe(TARGETS.test.pagesProject);
  });

  it("are plain https origins, with wss for the relay", () => {
    for (const t of Object.values(TARGETS) as { origin: string; relay: string; fileStore: string }[]) {
      expect(new URL(t.origin).origin).toBe(t.origin);
      expect(t.origin.startsWith("https://")).toBe(true);
      expect(new URL(t.fileStore).origin).toBe(t.fileStore);
      expect(t.fileStore.startsWith("https://")).toBe(true);
      expect(t.relay.startsWith("wss://")).toBe(true);
    }
  });

  it("redirect batonly.ai/pair with a plain 302, no query or fragment in Location", () => {
    expect(PAIR_REDIRECT.status).toBe(302);
    const to = new URL(PAIR_REDIRECT.to);
    expect(to.origin).toBe(TARGETS.production.origin);
    expect(to.pathname).toBe("/");
    expect(to.search).toBe("");
    expect(to.hash).toBe("");
    expect(PAIR_REDIRECT.to.includes("?") || PAIR_REDIRECT.to.includes("#")).toBe(false);
  });

  it("redirect only batonly.ai/pair to the page, leaving terms, beta-terms and privacy to the main site (C42)", () => {
    expect(SITE_REDIRECTS.map((r: { from: string; to: string; status: number }) => [r.from, r.to, r.status])).toEqual([
      ["https://batonly.ai/pair", "https://pair.batonly.ai/", 302],
    ]);
    expect(SITE_REDIRECTS.map((r: { name: string }) => r.name)).toEqual(["pair"]);
    expect(PAIR_REDIRECT).toBe(SITE_REDIRECTS[0]);
  });

  it("answer at the old site's forms of each address too", () => {
    expect(redirectPaths(PAIR_REDIRECT)).toEqual(["/pair", "/pair/", "/pair.html"]);
  });

  it("refuse an unknown target", () => {
    expect(() => target("staging")).toThrow(/unknown target/);
  });
});
