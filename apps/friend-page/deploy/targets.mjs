// Note: the friend page workflows named here are not in this repository.
// Where the friend's page is served, and what it may talk to. The ONE place
// these addresses are written (design note part one, N7): the build, the
// headers, the checks and the deploy workflow all read them from here.
//
// `production` is the real address (pair.batonly.ai), released by hand with
// .github/workflows/friend-page-release.yml (C42, #1443;
// docs/dev/friend-page-release.md). `test` is the test address, a
// Cloudflare Pages project's own pages.dev name; it must never be the real
// address, and a test (deploy/targets.test.ts) fails if it is.
//
// The relay and the file store are the hosted relay's (N12). The test address
// talks to the staging relay, whose files are served by the relay itself
// (memory backend, public_url in the staging relay's relay.toml, kept in the private relay-operations repository).
// Production files are signed S3 links to the bucket in the production relay's
// relay.toml (private relay-operations repository; virtual-hosted style).

/** @typedef {{ origin: string, relay: string, fileStore: string, pagesProject: string }} Target */

/** @type {Readonly<Record<"test" | "production", Readonly<Target>>>} */
export const TARGETS = Object.freeze({
  test: Object.freeze({
    origin: "https://batonly-friend-page-test.pages.dev",
    relay: "wss://staging-relay.batonly.ai:2096",
    fileStore: "https://staging-relay.batonly.ai:2096",
    // The Cloudflare Pages project the test deploy uploads to.
    pagesProject: "batonly-friend-page-test",
  }),
  production: Object.freeze({
    origin: "https://pair.batonly.ai",
    relay: "wss://relay.batonly.ai",
    fileStore: "https://batonly-relay-prod-files-05bdef58.s3.ca-west-1.amazonaws.com",
    // The Cloudflare Pages project the release uploads to, with
    // pair.batonly.ai as its one custom domain (C42). Made by hand on Sam's
    // account (docs/dev/friend-page-release.md); never the test project.
    pagesProject: "batonly-friend-page",
  }),
});

// The link people share stays https://batonly.ai/pair#<payload>. That address
// answers with a plain 302 to the page's own address: no script, and no query
// or fragment in Location (the browser carries the fragment over by itself).
// The texts and the app name batonly.ai/terms, /beta-terms and /privacy; the
// same zone redirect, in the same step, sends each to the page's own copy
// (Steerer, 15 Dec). Each also answers at its old forms on the main site
// (`/pair/`, `/pair.html`), so batonly-site's old pages are never reached.
// C42: deploy/redirect-rules.mjs writes the zone rule from this list, and
// `deploy/check-live.mjs redirect` checks every address of it.

/** @typedef {{ name: string, from: string, to: string, status: 302 }} Redirect */

/** @type {readonly Readonly<Redirect>[]} */
export const SITE_REDIRECTS = Object.freeze(
  /** @type {const} */ ([
    ["pair", "/"],
    ["terms", "/terms"],
    ["beta-terms", "/beta-terms"],
    ["privacy", "/privacy"],
  ]).map(([name, path]) =>
    Object.freeze({ name, from: `https://batonly.ai/${name}`, to: `${TARGETS.production.origin}${path}`, status: /** @type {302} */ (302) }),
  ),
);

/** The invite link's address (the first of SITE_REDIRECTS). */
export const PAIR_REDIRECT = /** @type {Readonly<Redirect>} */ (SITE_REDIRECTS[0]);

/**
 * Every address on the main site that one redirect answers at: its own, with
 * a trailing slash, and with .html (the old site's file).
 * @param {Readonly<Redirect>} r
 */
export function redirectPaths(r) {
  const path = new URL(r.from).pathname;
  return [path, `${path}/`, `${path}.html`];
}

/**
 * The custom target (Tess's real-machine tests, item 852): a page for a relay
 * of the tester's own, named by the build environment and nothing else.
 * Only `FRIEND_PAGE_TARGET=custom` reads it, so a default, test or production
 * build never does; the release and test deploy workflows refuse to run with
 * any of these variables set.
 *
 *   FRIEND_PAGE_RELAY   wss://<host name>[:port] or wss://<host name>[:port]/v1/ws
 *   FRIEND_PAGE_ORIGIN  https://<host name>[:port], where the page is served
 *
 * A host name is a real DNS name (letters, digits and hyphens, at least one
 * dot), never an IP address, never a batonly.ai name; no user, query,
 * fragment or other path, and each value written exactly as the browser
 * writes it (lowercase, no trailing slash). The page's own relay check
 * (src/relay/allowed.mjs) and the content policy's connect-src
 * (deploy/headers.mjs) both come from FRIEND_PAGE_RELAY; the file store is
 * the relay's own host over https (the relay serves its files itself, as
 * staging's does).
 */
export const CUSTOM = Object.freeze({ name: "custom", relay: "FRIEND_PAGE_RELAY", origin: "FRIEND_PAGE_ORIGIN" });

const HOST_NAME = /^(?=.{1,253}$)(?:[a-z0-9](?:[a-z0-9-]{0,61}[a-z0-9])?\.)+[a-z](?:[a-z0-9-]{0,61}[a-z0-9])?$/;

/**
 * @param {string} what the variable's name, for the error
 * @param {string | undefined} value
 * @param {"wss:" | "https:"} scheme
 * @param {readonly string[]} paths the paths allowed ("" for none)
 */
function customAddress(what, value, scheme, paths) {
  const fail = (/** @type {string} */ why) => {
    throw new Error(`${what}=${JSON.stringify(value ?? "")}: ${why} (FRIEND_PAGE_TARGET=custom, the relay-operations runbook, private repository)`);
  };
  if (value === undefined || value === "") fail("not set");
  const text = /** @type {string} */ (value);
  let u;
  try {
    u = new URL(text);
  } catch {
    return fail("not an address");
  }
  if (u.protocol !== scheme) fail(`must start with ${scheme}//`);
  if (u.username || u.password || text.includes("@")) fail("must not hold a user or password");
  if (u.search || u.hash || text.includes("?") || text.includes("#")) fail("must not hold a query or fragment");
  const host = u.hostname;
  if (/^[0-9.]+$/.test(host) || host.startsWith("[")) fail("must name a host, not an IP address");
  if (!HOST_NAME.test(host)) fail("must name a real host name (letters, digits, hyphens, with a dot)");
  if (host === "batonly.ai" || host.endsWith(".batonly.ai")) fail("must not be a batonly.ai name: the custom target is for a tester's own host");
  if (u.port === "0") fail("port 0 is not a port");
  const path = u.pathname === "/" ? "" : u.pathname;
  if (!paths.includes(path)) fail(paths.length > 1 ? `the only path allowed is ${paths.filter(Boolean).join(", ")}` : "must have no path");
  const exact = `${scheme}//${u.host}${path}`;
  if (text !== exact) fail(`write it exactly as ${exact}`);
  return { host: u.host, exact };
}

/**
 * @param {Record<string, string | undefined>} env
 * @returns {Readonly<Target>}
 */
export function customTarget(env) {
  const relay = customAddress(CUSTOM.relay, env[CUSTOM.relay], "wss:", ["", "/v1/ws"]);
  const origin = customAddress(CUSTOM.origin, env[CUSTOM.origin], "https:", [""]);
  return Object.freeze({ origin: origin.exact, relay: relay.exact, fileStore: `https://${relay.host}`, pagesProject: "" });
}

/**
 * @param {string} name test, production, or custom (which reads `env`)
 * @param {Record<string, string | undefined>} [env] only read for custom
 */
export function target(name, env = globalThis.process?.env ?? {}) {
  if (name === CUSTOM.name) return customTarget(env);
  if (name !== "test" && name !== "production") {
    throw new Error(`unknown target ${JSON.stringify(name)}: use test or production (or custom, for a tester's own relay)`);
  }
  return TARGETS[name];
}
