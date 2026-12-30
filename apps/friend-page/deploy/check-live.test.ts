import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { afterEach, beforeEach, describe, expect, it } from "vitest";
import { createServer } from "node:http";
import type { AddressInfo } from "node:net";
import { checkPage, checkRedirect, domainCookies, servedFiles } from "./check-live.mjs";
import { cloudflareHeadersFile } from "./headers.mjs";
import { sha256sums } from "../scripts/build.mjs";
import { serveDist } from "../tests/serve.mjs";
import { SITE_REDIRECTS, redirectPaths } from "./targets.mjs";

let dir = "";
let sums = "";
beforeEach(() => {
  dir = mkdtempSync(join(tmpdir(), "friend-page-live-"));
  mkdirSync(join(dir, "assets"));
  writeFileSync(join(dir, "index.html"), "<!doctype html><p>page</p>");
  writeFileSync(join(dir, "assets", "index-a.js"), "console.log(1)");
  writeFileSync(join(dir, "_headers"), cloudflareHeadersFile("test"));
  sums = sha256sums(dir);
});
afterEach(() => rmSync(dir, { recursive: true, force: true }));

async function check(extraHeaders: [string, string][] = []) {
  const server = await serveDist(dir, { https: false, extraHeaders });
  try {
    return (await checkPage("test", sums, server.origin)) as string[];
  } finally {
    await server.close();
  }
}

describe("the live check of a deployed page", () => {
  it("lists every served file of the build, not _headers", () => {
    expect(servedFiles(sums).map(([p]: [string, string]) => p)).toEqual(["assets/index-a.js", "index.html"]);
  });

  it("passes a host that serves the build with its headers", async () => {
    expect(await check()).toEqual([]);
  });

  it("fails when a served file is not the build's", async () => {
    writeFileSync(join(dir, "assets", "index-a.js"), "console.log(2)");
    expect((await check()).join("\n")).toMatch(/assets\/index-a\.js: its bytes are not the build's/);
  });

  it("fails when a file of the build is missing", async () => {
    rmSync(join(dir, "assets", "index-a.js"));
    expect((await check()).join("\n")).toMatch(/answered 404/);
  });

  it("fails on a missing or changed header", async () => {
    writeFileSync(join(dir, "_headers"), cloudflareHeadersFile("test").replace(/^ {2}Referrer-Policy:.*\n/m, ""));
    expect((await check()).join("\n")).toMatch(/Referrer-Policy is missing/);
    writeFileSync(join(dir, "_headers"), cloudflareHeadersFile("production"));
    expect((await check()).join("\n")).toMatch(/Content-Security-Policy is/);
  });

  it("fails on a cookie or an open CORS header from the host", async () => {
    expect((await check([["Set-Cookie", "__cf_bm=x"]])).join("\n")).toMatch(/sends set-cookie/);
    expect((await check([["Access-Control-Allow-Origin", "*"]])).join("\n")).toMatch(/sends access-control-allow-origin/);
  });

  it("refuses a malformed SHA256SUMS", () => {
    expect(() => servedFiles("abc  index.html\n")).toThrow(/not a SHA256SUMS line/);
  });
});

type Answer = { status: number; headers?: Record<string, string | string[]>; body?: string };

/** A stand-in main site: every redirect address answers as the zone rule does, unless `change` says otherwise. */
async function site(change: (path: string, a: Answer) => Answer = (_p, a) => a) {
  const server = createServer((req, res) => {
    const path = new URL(req.url ?? "/", "http://x").pathname;
    const r = SITE_REDIRECTS.find((x: { from: string }) => redirectPaths(x).includes(path));
    const a = change(path, r ? { status: 302, headers: { location: r.to } } : { status: path === "/" ? 200 : 404, body: "site" });
    res.writeHead(a.status, a.headers ?? {});
    res.end(a.body ?? "");
  });
  await new Promise<void>((done) => server.listen(0, "127.0.0.1", done));
  const origin = `http://127.0.0.1:${(server.address() as AddressInfo).port}`;
  try {
    return ((await checkRedirect(origin)) as string[]).join("\n");
  } finally {
    await new Promise((done) => server.close(done));
  }
}

describe("the live check of the batonly.ai redirect (C42)", () => {
  it("passes a site that redirects /pair, in every form", async () => {
    expect(await site()).toBe("");
  });

  it("fails when /pair is not redirected, or goes elsewhere", async () => {
    expect(await site((p, a) => (p === "/pair.html" ? { status: 200, body: "old pair page" } : a))).toMatch(
      /\/pair\.html: answered 200, expected 302/,
    );
    expect(
      await site((p, a) => (p === "/pair/" ? { status: 302, headers: { location: "https://pair.batonly.ai/elsewhere" } } : a)),
    ).toMatch(/\/pair\/: Location is "https:\/\/pair\.batonly\.ai\/elsewhere", expected "https:\/\/pair\.batonly\.ai\/"/);
  });

  it("accepts a plain body, as Cloudflare may send one", async () => {
    const page = "<html><head><title>302 Found</title></head><body><center><h1>302 Found</h1></center></body></html>";
    expect(await site((p, a) => (p.startsWith("/pair") ? { ...a, body: page } : a))).toBe("");
  });

  it("fails on a script in the body, a cookie, or a query kept in Location", async () => {
    for (const body of ["<script></script>", "<SCRIPT src=x>", '<body onload="x()">', '<a href="javascript:x()">']) {
      expect(await site((p, a) => (p === "/pair" ? { ...a, body } : a))).toMatch(/\/pair: its body holds a script/);
    }
    expect(await site((p, a) => (p === "/pair" ? { ...a, headers: { ...a.headers, "set-cookie": "x=1" } } : a))).toMatch(
      /\/pair: sends Set-Cookie/,
    );
    expect(
      await site((p, a) => (p === "/pair/" ? { status: 302, headers: { location: "https://pair.batonly.ai/?x" } } : a)),
    ).toMatch(/\/pair\/: Location is/);
  });

  it("fails while the old site's pair.js is served", async () => {
    expect(await site((p, a) => (p === "/pair.js" ? { status: 200, body: "location.href='batonly://'" } : a))).toMatch(
      /pair\.js: the old pair page's script is still served/,
    );
  });

  it("fails when the main site sets a cookie for the whole domain", async () => {
    expect(
      await site((p, a) => (p === "/" ? { ...a, headers: { "set-cookie": ["__cf_bm=x; Domain=.127.0.0.1; Path=/", "y=1"] } } : a)),
    ).toMatch(/sets a cookie for the whole domain, which reaches the page's address: __cf_bm/);
  });

  it("reads a cookie's Domain with or without its dot, in any case", () => {
    const h = new Headers();
    h.append("set-cookie", "a=1; Path=/; domain=Batonly.ai");
    h.append("set-cookie", "b=1; Domain=.batonly.ai");
    h.append("set-cookie", "c=1; Domain=pair.batonly.ai");
    h.append("set-cookie", "d=1");
    expect(domainCookies(h, "batonly.ai").map((c: string) => c[0])).toEqual(["a", "b"]);
  });
});
