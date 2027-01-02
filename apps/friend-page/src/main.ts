import { mount } from "svelte";
import App from "./App.svelte";
import "./app.css";
// The page's own stylesheets, after app.css and in this order (as tests/narrow and tests/devices link them). The build
// puts them in its one stylesheet, a file of the page's own (style-src 'self'); scripts/check-dist.mjs fails a build
// that leaves a class of any stylesheet in src/ out of it.
import "./list/list.css";
import "./key/forget.css";
import "./card/card.css";
import "./glove/glove.css";
import "./hands/hands.css";
import "./result/result.css";
import { browserFits } from "./devices/browser-check.mjs";

const root = document.getElementById("app");
if (!root) throw new Error("the page has no #app element");
// First: a browser older than the page promises (N8) gets index.html's one sentence and nothing else: no page, no
// connection, nothing that could use up the link (C41, src/devices/browser-check.mjs). Keep this before anything the
// page draws or opens.
if (await browserFits(document)) mount(App, { target: root });
