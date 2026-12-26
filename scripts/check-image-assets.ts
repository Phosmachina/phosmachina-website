// Check the production entry references in a smoke-test page. The image is
// deliberately started without STATIC_ORIGIN, so both entries are same-origin.
export async function checkImageAssets(
  html: string,
  pageUrl: string,
  request: (url: URL, options: RequestInit) => Promise<Response> = fetch,
): Promise<URL[]> {
  const css: string[] = [];
  const js: string[] = [];
  new HTMLRewriter()
    .on('link[rel="stylesheet"][href]', {
      element(element) { css.push(element.getAttribute("href")!); },
    })
    .on('script[type="module"][src]', {
      element(element) { js.push(element.getAttribute("src")!); },
    })
    .transform(html);

  const page = new URL(pageUrl);
  const entries = [
    { kind: "CSS", references: css, path: /^\/static\/main-[0-9a-f]+\.css$/, mime: /^text\/css$/i },
    { kind: "JS", references: js, path: /^\/static\/main-[0-9a-z]+\.js$/, mime: /^(text|application)\/javascript$/i },
  ];
  const urls = entries.map(({ kind, references, path }) => {
    if (references.length !== 1) {
      throw new Error(`expected one ${kind} entry reference, found ${references.length}`);
    }
    const url = new URL(references[0], page);
    if (url.origin !== page.origin || !path.test(url.pathname)) {
      throw new Error(`invalid hashed ${kind} entry URL: ${url.href}`);
    }
    return url;
  });

  for (const [index, url] of urls.entries()) {
    const response = await request(url, {
      redirect: "error",
      signal: AbortSignal.timeout(10_000),
    });
    if (response.status !== 200) {
      throw new Error(`${url.href}: HTTP ${response.status}`);
    }
    const contentType = response.headers.get("content-type")?.split(";")[0].trim() ?? "";
    if (!entries[index].mime.test(contentType)) {
      throw new Error(`${url.href}: unexpected content type ${contentType}`);
    }
    if ((await response.arrayBuffer()).byteLength === 0) {
      throw new Error(`${url.href}: empty asset`);
    }
  }
  return urls;
}

if (import.meta.main) {
  const [file, pageUrl] = process.argv.slice(2);
  if (!file || !pageUrl) {
    console.error("usage: bun scripts/check-image-assets.ts <page.html> <page-url>");
    process.exit(2);
  }
  try {
    const urls = await checkImageAssets(await Bun.file(file).text(), pageUrl);
    for (const url of urls) console.log(`ok: hashed asset served: ${url.href}`);
  } catch (error) {
    console.error(`SMOKE FAIL: ${error instanceof Error ? error.message : error}`);
    process.exit(1);
  }
}
