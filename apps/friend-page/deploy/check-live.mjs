// Checks a deployed friend's page against its build, over the network:
//
//   node deploy/check-live.mjs page <test|production> <SHA256SUMS> [origin]
//     Fetches the page and every file the build lists (the terms pages
//     without .html: /terms, /beta-terms, /privacy). Each must answer 200
//     with exactly the page's headers (deploy/headers.mjs), no Set-Cookie and
//     no Access-Control-Allow-Origin, and bytes whose SHA-256 is the build's.
//     `origin` defaults to the target's own (deploy/targets.mjs); pass a
//     deployment's own pages.dev address to check it before it is promoted.
//
//   node deploy/check-live.mjs redirect
//     Every address of SITE_REDIRECTS (deploy/targets.mjs; /pair only), at
//     each of its forms (/pair, /pair/, /pair.html), must answer 302 with
//     Location exactly https://pair.batonly.ai/ (no query, no fragment), no
//     Set-Cookie, and no script in its body (any other body is accepted:
//     Cloudflare does not document one); the old site's /pair.js must not be
//     served; and the main site's home page must set no cookie for
//     Domain=batonly.ai, one that would reach the page's address (N7). It also
//     checks the production page's own origin (pair.batonly.ai): `/` and the
//     terms pages carry the production headers and no cookie or CORS header,
//     and an unknown path serves nothing outside the build. C42.
//
// Uses Node's fetch, no other code. It reads nothing secret and sends nothing
// but plain GET requests.

import { createHash } from "node:crypto";
import { readFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import { FORBIDDEN_HEADERS, pageHeaders } from "./headers.mjs";
import { SITE_REDIRECTS, redirectPaths, target } from "./targets.mjs";

/**
 * @param {Headers} got
 * @param {[string, string][]} want
 * @param {string} where
 */
export function headerProblems(got, want, where) {
  /** @type {string[]} */
  const out = [];
  for (const [k, v] of want) {
    const value = got.get(k);
    if (value === null) out.push(`${where}: ${k} is missing`);
    else if (value !== v) out.push(`${where}: ${k} is ${JSON.stringify(value)}, expected ${JSON.stringify(v)}`);
  }
  for (const k of FORBIDDEN_HEADERS) {
    if (got.has(k)) out.push(`${where}: sends ${k}`);
  }
  return out;
}

/**
 * @param {string} sums the SHA256SUMS text of the build
 * @returns {[string, string][]} [path, sha256] for every served file
 */
export function servedFiles(sums) {
  return sums
    .split("\n")
    .filter((l) => l.trim() !== "")
    .map((l) => {
      const m = /^([0-9a-f]{64}) {2}(.+)$/.exec(l);
      if (!m) throw new Error(`not a SHA256SUMS line: ${l}`);
      return /** @type {[string, string]} */ ([m[2], m[1]]);
    })
    // `_headers` is read by the host, never served.
    .filter(([p]) => p !== "_headers");
}

/**
 * The address a file of the build is fetched at, as a friend opens it: the
 * page at "/", another page without its .html (terms.html at /terms, the
 * address of the "Terms" link, C75; the host answers /terms.html with a
 * redirect there), any other file at its own path.
 * @param {string} path
 */
export function servedPath(path) {
  if (path === "index.html") return "/";
  if (!path.includes("/") && path.endsWith(".html")) return `/${path.slice(0, -".html".length)}`;
  return `/${path}`;
}

/**
 * @param {"test" | "production" | "custom"} name
 * @param {string} sums
 * @param {string} origin
 */
export async function checkPage(name, sums, origin) {
  /** @type {string[]} */
  const problems = [];
  const want = pageHeaders(name);
  const files = servedFiles(sums);
  if (!files.some(([p]) => p === "index.html")) problems.push("the build lists no index.html");
  for (const [path, hash] of files) {
    const url = `${origin}${servedPath(path)}`;
    const res = await fetch(url, { redirect: "manual", cache: "no-store" });
    if (res.status !== 200) {
      problems.push(`${url}: answered ${res.status}`);
      continue;
    }
    problems.push(...headerProblems(res.headers, want, url));
    const got = createHash("sha256").update(Buffer.from(await res.arrayBuffer())).digest("hex");
    if (got !== hash) problems.push(`${url}: its bytes are not the build's (sha256 ${got}, expected ${hash})`);
  }
  // Nothing but the build: a path the build does not have is not found.
  const stray = await fetch(`${origin}/no-such-file-${Date.now()}.js`, { redirect: "manual" });
  if (stray.status === 200) {
    const body = Buffer.from(await stray.arrayBuffer());
    const index = files.find(([p]) => p === "index.html")?.[1];
    // Cloudflare Pages answers an unknown path with the page itself; that is
    // the build's own file, so it is allowed, with the same headers.
    if (createHash("sha256").update(body).digest("hex") !== index) problems.push(`${origin}: an unknown path serves something outside the build`);
    problems.push(...headerProblems(stray.headers, want, `${origin} (unknown path)`));
  }
  return problems;
}

/**
 * A Set-Cookie that reaches every name under the site's domain (N7: the page's
 * address would get it too).
 * @param {Headers} headers
 * @param {string} domain
 */
export function domainCookies(headers, domain) {
  return headers.getSetCookie().filter((c) =>
    c
      .split(";")
      .slice(1)
      .some((a) => {
        const [k, v] = a.split("=").map((x) => x.trim().toLowerCase());
        return k === "domain" && (v ?? "").replace(/^\./, "") === domain;
      }),
  );
}

/**
 * The live production page's own origin (N7): its pages must carry the
 * production headers, send no cookie or CORS header, and an unknown path must
 * not serve a file outside the build (Cloudflare Pages may answer with the
 * build's index.html; the same bytes are allowed). Run after publishing.
 * @param {string} [origin] pair.batonly.ai, another only in tests
 */
export async function checkPairOrigin(origin = target("production").origin) {
  /** @type {string[]} */
  const problems = [];
  const base = origin.replace(/\/$/, "");
  const want = pageHeaders("production");
  const get = async (/** @type {string} */ path) => {
    const url = `${base}${path}`;
    const res = await fetch(url, { redirect: "manual", cache: "no-store" });
    return { res, body: Buffer.from(await res.arrayBuffer()), url };
  };
  const root = await get("/");
  if (root.res.status !== 200) problems.push(`${root.url}: answered ${root.res.status}`);
  problems.push(...headerProblems(root.res.headers, want, root.url));
  const indexHash = createHash("sha256").update(root.body).digest("hex");
  for (const path of ["/terms", "/beta-terms", "/privacy"]) {
    const page = await get(path);
    if (page.res.status !== 200) problems.push(`${page.url}: answered ${page.res.status}`);
    problems.push(...headerProblems(page.res.headers, want, page.url));
  }
  const stray = await get(`/no-such-file-${Date.now()}.js`);
  if (stray.res.status === 200) {
    if (createHash("sha256").update(stray.body).digest("hex") !== indexHash) {
      problems.push(`${base}: an unknown path serves something outside the build`);
    }
    problems.push(...headerProblems(stray.res.headers, want, `${base} (unknown path)`));
  } else if (stray.res.status !== 404) {
    problems.push(`${stray.url}: answered ${stray.res.status}, expected 404 or 200`);
  }
  return problems;
}

/**
 * @param {string} [site] the main site's origin; another only in tests
 * @param {string} [pageOrigin] the production page's origin; another only in tests
 */
export async function checkRedirect(site = "https://batonly.ai", pageOrigin = target("production").origin) {
  /** @type {string[]} */
  const problems = [];
  for (const r of SITE_REDIRECTS) {
    for (const path of redirectPaths(r)) {
      const url = `${site}${path}`;
      const res = await fetch(url, { redirect: "manual", cache: "no-store" });
      if (res.status !== r.status) problems.push(`${url}: answered ${res.status}, expected ${r.status}`);
      const location = res.headers.get("location");
      if (location !== r.to) problems.push(`${url}: Location is ${JSON.stringify(location)}, expected ${JSON.stringify(r.to)}`);
      if (res.headers.has("set-cookie")) problems.push(`${url}: sends Set-Cookie`);
      // Any body is accepted: Cloudflare documents a Single Redirect's status
      // code and Location only, not its body (https://developers.cloudflare.com/rules/url-forwarding/single-redirects/settings/),
      // and a browser never shows the body of a 302 it follows. A script in it is refused.
      const body = Buffer.from(await res.arrayBuffer()).toString("latin1");
      if (/<script\b|\bon[a-z]+\s*=|javascript:/i.test(body)) problems.push(`${url}: its body holds a script`);
    }
  }
  // The old site's script that handed the link to the app (batonly-site's pair.js).
  const old = await fetch(`${site}/pair.js`, { redirect: "manual", cache: "no-store" });
  if (old.status === 200) problems.push(`${site}/pair.js: the old pair page's script is still served`);
  await old.arrayBuffer();
  const home = await fetch(`${site}/`, { redirect: "manual", cache: "no-store" });
  await home.arrayBuffer();
  for (const c of domainCookies(home.headers, new URL(site).hostname)) {
    problems.push(`${site}/: sets a cookie for the whole domain, which reaches the page's address: ${c.split("=")[0]}`);
  }
  problems.push(...(await checkPairOrigin(pageOrigin)));
  return problems;
}

if (process.argv[1] === fileURLToPath(import.meta.url)) {
  const [mode, name, sumsPath, origin] = process.argv.slice(2);
  /** @type {string[]} */
  let problems;
  let what;
  if (mode === "page" && name && sumsPath) {
    const t = target(name);
    const base = (origin ?? t.origin).replace(/\/$/, "");
    if (!base.startsWith("https://")) throw new Error(`not an https address: ${base}`);
    problems = await checkPage(/** @type {"test" | "production" | "custom"} */ (name), readFileSync(sumsPath, "utf8"), base);
    what = `${base} serves exactly the ${name} build, with its headers`;
  } else if (mode === "redirect") {
    problems = await checkRedirect();
    what = `${SITE_REDIRECTS.map((r) => r.from).join(", ")} are plain redirects to the page's address`;
  } else {
    console.error("usage: check-live.mjs page <test|production|custom> <SHA256SUMS> [origin] | check-live.mjs redirect");
    process.exit(2);
  }
  if (problems.length) {
    for (const p of problems) console.error(`error: ${p}`);
    process.exit(1);
  }
  console.log(`ok: ${what}`);
}
