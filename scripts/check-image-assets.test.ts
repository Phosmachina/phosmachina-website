import { expect, test } from "bun:test";
import { checkImageAssets } from "./check-image-assets";

const pageUrl = "http://127.0.0.1:3998/fr/blog/picpost";
const css = `<link href='/static/main-deadbeef.css?build=42' rel='stylesheet'>`;
const js = `<script defer src="/static/main-04weq6mg.js" type="module"></script>`;
const cssUrl = "http://127.0.0.1:3998/static/main-deadbeef.css?build=42";
const jsUrl = "http://127.0.0.1:3998/static/main-04weq6mg.js";

function asset(url: URL): Response {
  return new Response("asset", {
    headers: { "content-type": url.pathname.endsWith(".css") ? "text/css; charset=utf-8" : "text/javascript" },
  });
}

test("fetches both exact HTML entry URLs, including their query strings", async () => {
  const requested: string[] = [];
  const urls = await checkImageAssets(css + js, pageUrl, async (url, options) => {
    requested.push(url.href);
    expect(options.redirect).toBe("error");
    return asset(url);
  });
  expect(requested).toEqual([cssUrl, jsUrl]);
  expect(urls.map(url => url.href)).toEqual(requested);
});

const invalidReferences: [string, string, RegExp][] = [
  ["missing stylesheet", js, /expected one CSS entry/],
  ["missing module script", css, /expected one JS entry/],
  ["stylesheet only in comment", `<!-- ${css} -->${js}`, /expected one CSS entry/],
  ["script filename only in body text", `${css}<p>main-04weq6mg.js</p>`, /expected one JS entry/],
  ["unfingerprinted stylesheet", css.replace("main-deadbeef", "main") + js, /invalid hashed CSS/],
  ["unfingerprinted JS", css + js.replace("main-04weq6mg", "main"), /invalid hashed JS/],
  ["empty JS hash", css + js.replace("main-04weq6mg", "main-"), /invalid hashed JS/],
  ["wrong CSS directory", css.replace("/static/", "/broken/") + js, /invalid hashed CSS/],
  ["wrong JS directory", css + js.replace("/static/", "/broken/"), /invalid hashed JS/],
  ["foreign JS origin", css + js.replace("/static/", "https://example.invalid/static/"), /invalid hashed JS/],
  ["ambiguous stylesheet", css + css + js, /expected one CSS entry/],
];

test.each(invalidReferences)("rejects %s before attempting HTTP requests", async (_name, html, message) => {
  let requests = 0;
  await expect(checkImageAssets(html, pageUrl, async url => {
    requests++;
    return asset(url);
  })).rejects.toThrow(message);
  expect(requests).toBe(0);
});

test.each([cssUrl, jsUrl])("rejects an asset that returns 404: %s", async missing => {
  const requested: string[] = [];
  await expect(checkImageAssets(css + js, pageUrl, async url => {
    requested.push(url.href);
    return url.href === missing ? new Response("not found", { status: 404 }) : asset(url);
  })).rejects.toThrow(`${missing}: HTTP 404`);
  expect(requested).toContain(missing);
});

test("rejects a 200 HTML fallback at the JS URL", async () => {
  await expect(checkImageAssets(css + js, pageUrl, async url =>
    url.href === jsUrl ? new Response("<html></html>", {
      headers: { "content-type": "text/html" },
    }) : asset(url),
  )).rejects.toThrow(`${jsUrl}: unexpected content type text/html`);
});

test("rejects an empty stylesheet", async () => {
  await expect(checkImageAssets(css + js, pageUrl, async url =>
    url.href === cssUrl ? new Response("", { headers: { "content-type": "text/css" } }) : asset(url),
  )).rejects.toThrow(`${cssUrl}: empty asset`);
});
