// Follow the links emitted by the real server for scripts/e2e.sh's fixtures.
import assert from "node:assert/strict";

const base = new URL(process.argv[2]);

async function read(path: string, type = "text/html") {
  const url = new URL(path, base);
  assert.equal(url.origin, base.origin);
  const response = await fetch(url, { redirect: "error", signal: AbortSignal.timeout(10_000) });
  assert.equal(response.status, 200, url.href);
  assert.equal(response.headers.get("content-type")?.split(";")[0], type, url.href);
  return response.text();
}

function links(html: string, selector: string) {
  const targets: string[] = [];
  new HTMLRewriter().on(selector, {
    element(element) { targets.push(element.getAttribute("href")!); },
  }).transform(html);
  return targets;
}

const posts = {
  fr: { title: "Billet du flux", body: "Contenu français du billet.", other: "en", search: "billet" },
  en: { title: "Feed post", body: "English post body.", other: "fr", search: "post" },
} as const;

for (const lang of ["fr", "en"] as const) {
  const post = posts[lang];
  const home = await read(`/${lang}/`);
  const destinations = links(home, "main li a[href]");
  const [href] = destinations;
  const article = await read(href);
  assert.equal(href, `/${lang}/blog/entry/feed.xml`);
  assert.ok(home.includes(`>${post.title}</a>`));
  assert.ok(article.includes(`<h1>${post.title}</h1>`));
  assert.ok(article.includes(post.body));
  const [translation] = links(article, "article a[rel=alternate][href]");
  const translated = await read(translation);
  assert.equal(translation, `/${post.other}/blog/entry/feed.xml`);
  assert.ok(translated.includes(`<h1>${posts[post.other].title}</h1>`));
  assert.ok(translated.includes(posts[post.other].body));

  // Ordinary slugs keep their URLs, including the French-only post.
  const ordinary = [`/${lang}/blog/bilingue`];
  if (lang === "fr") ordinary.push("/fr/blog/post-fr");
  assert.deepEqual(destinations.slice(1).sort(), ordinary.sort());
  for (const path of destinations.slice(1)) {
    const page = await read(path);
    const bilingual = path.endsWith("/bilingue");
    const title = bilingual ? (lang === "fr" ? "Bilingue FR" : "Bilingual EN") : "Billet image";
    assert.ok(page.includes(`<h1>${title}</h1>`), path);
    assert.ok(page.includes("<picture>"), path);
    assert.deepEqual(links(page, "article a[rel=alternate][href]"),
      bilingual ? [`/${post.other}/blog/bilingue`] : []);
  }

  for (const path of [`/${lang}/blog`, `/${lang}/search?q=${post.search}`]) {
    const html = await read(path);
    assert.ok(links(html, "main li a[href]").includes(href), path);
  }

  const feed = await read(`/${lang}/blog/feed.xml`, "application/atom+xml");
  assert.ok(feed.includes(`<link rel="self" href="${base.origin}/${lang}/blog/feed.xml"/>`));
  assert.ok(feed.includes(`<id>${base.origin}${href}</id>`));
  assert.ok(feed.includes(`<link rel="alternate" href="${base.origin}${href}"/>`));
}
