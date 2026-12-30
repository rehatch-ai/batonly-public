// The zone redirect on batonly.ai (C42, #1443), written from SITE_REDIRECTS in
// deploy/targets.mjs: one Cloudflare Single Redirect rule for /pair, a static
// 302 to the page's own address that drops the query string. The browser keeps
// the link's fragment over the redirect by itself, and it never reaches
// Cloudflare. The rule sits in front of the main site's Pages project
// (batonly-site), so its old /pair page is never reached at /pair; the main
// site keeps serving its own /terms, /beta-terms and /privacy pages (30 Dec
// decision).
//
//   node deploy/redirect-rules.mjs
//     prints the rules as the body of a PUT to the zone's
//     http_request_dynamic_redirect phase entry point (Cloudflare's Rulesets
//     API). Put on Sam's account by whoever Steerer names
//     (docs/dev/friend-page-release.md, "Go-live"); a PUT replaces every rule
//     of that phase, so any other redirect rule of the zone is added to it
//     first. Then `node deploy/check-live.mjs redirect` checks it.
//
// Reads nothing secret and sends nothing.

import { fileURLToPath } from "node:url";
import { SITE_REDIRECTS, redirectPaths } from "./targets.mjs";

/** @param {string} s */
const quote = (s) => {
  if (!/^[a-z0-9./-]+$/.test(s)) throw new Error(`not a plain address: ${s}`);
  return `"${s}"`;
};

export function redirectRules() {
  return {
    rules: SITE_REDIRECTS.map((r) => {
      const host = new URL(r.from).hostname;
      return {
        ref: `batonly_friend_page_${r.name.replace(/-/g, "_")}`,
        description: `C42: ${r.from} to ${r.to} (apps/friend-page/deploy/targets.mjs)`,
        // The bare name and www: the link names the bare one; www must not
        // reach the old site's pages either.
        expression: `(http.host in {${quote(host)} ${quote(`www.${host}`)}} and http.request.uri.path in {${redirectPaths(r).map(quote).join(" ")}})`,
        action: "redirect",
        action_parameters: {
          from_value: {
            status_code: r.status,
            target_url: { value: r.to },
            preserve_query_string: false,
          },
        },
      };
    }),
  };
}

if (process.argv[1] === fileURLToPath(import.meta.url)) {
  process.stdout.write(`${JSON.stringify(redirectRules(), null, 2)}\n`);
}
