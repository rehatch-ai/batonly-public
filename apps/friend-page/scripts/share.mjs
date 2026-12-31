// The link preview shown when an invite link is pasted into a chat app (marketing, 30 Dec). Static tags on the page
// the link opens: no owner name, no task and no secret part of the link can reach them. The picture is the approved
// share picture, served from the page's own origin.

export const SHARE_TITLE = "You're invited to use a friend's AI agent";
export const SHARE_TEXT = 'Pick a task. Their agent does it on their computer, and the result comes back to you.';
export const SHARE_PICTURE = '/share-picture.png';
export const SHARE_PICTURE_ALT = 'Batonly. Let a friend use your AI agent, without handing over your files.';

/** Put the page's own origin into its static share tags (never a link's query or fragment). */
export function fillShareTags(html, origin) {
  return html.replaceAll('__BATONLY_ORIGIN__', origin);
}

/** Vite: fill the origin of this build's target into index.html only. */
export function sharePagePlugin(origin) {
  return {
    name: 'batonly-share-preview',
    transformIndexHtml: {
      order: 'pre',
      handler(page, ctx) {
        if (!/(?:^|[\\/])index\.html$/.test(ctx.filename)) return page;
        return fillShareTags(page, origin);
      },
    },
  };
}
