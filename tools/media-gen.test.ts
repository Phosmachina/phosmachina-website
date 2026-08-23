import { afterAll, expect, test } from "bun:test";
import { mkdir, mkdtemp, readdir, stat } from "node:fs/promises";
import { tmpdir } from "node:os";
import path from "node:path";
import sharp from "sharp";
import { WIDTHS, run } from "./media-gen";

const root = await mkdtemp(path.join(tmpdir(), "mg-"));
afterAll(async () => {
  await Bun.$`rm -rf ${root}`.quiet();
});

async function fixture(rel: string, width: number, height: number) {
  const file = path.join(root, rel);
  await mkdir(path.dirname(file), { recursive: true });
  await sharp({
    create: { width, height, channels: 3, background: { r: 12, g: 34, b: 56 } },
  })
    .png()
    .toFile(file);
  return file;
}

async function exists(p: string) {
  try {
    await stat(p);
    return true;
  } catch {
    return false;
  }
}

test("generates hash-addressed variants for every width and format", async () => {
  // 2400-wide so every WIDTH qualifies (2400 == max width: boundary allowed).
  const src = await fixture("content/blog/hello/assets/pic.png", 2400, 1000);
  const media = path.join(root, "media1");
  const report = await run({
    mediaRoot: media,
    widths: WIDTHS,
    jobs: [
      {
        kind: "blog",
        slug: "hello",
        dir: path.join(root, "content/blog/hello"),
        images: ["assets/pic.png"],
      },
    ],
  });
  const img = report.units[0].images[0];
  expect(img.error).toBeNull();
  expect(img.hash).toMatch(/^[0-9a-f]{64}$/);
  expect(img.variants.length).toBe(8); // 4 widths × 2 formats
  for (const v of img.variants) {
    expect(await exists(path.join(media, v.relpath))).toBe(true);
    expect(v.relpath.startsWith(`blog/hello/${img.hash}-`)).toBe(true);
  }
});

test("never upscales: variants only up to the source width", async () => {
  await fixture("content/blog/tiny/assets/pic.png", 300, 200);
  const report = await run({
    mediaRoot: path.join(root, "media2"),
    widths: WIDTHS,
    jobs: [
      {
        kind: "blog",
        slug: "tiny",
        dir: path.join(root, "content/blog/tiny"),
        images: ["assets/pic.png"],
      },
    ],
  });
  const img = report.units[0].images[0];
  expect(img.variants).toEqual([]); // 300px < smallest width 480
});

test("existing output files are hash-cached: untouched but reported", async () => {
  const media = path.join(root, "media3");
  const job = {
    kind: "blog",
    slug: "cached",
    dir: path.join(root, "content/blog/cached"),
    images: ["assets/pic.png"],
  };
  await fixture("content/blog/cached/assets/pic.png", 1000, 800);
  const r1 = await run({ mediaRoot: media, widths: WIDTHS, jobs: [job] });
  const out = path.join(media, r1.units[0].images[0].variants[0].relpath);
  const before = (await stat(out)).mtimeMs;
  const r2 = await run({ mediaRoot: media, widths: WIDTHS, jobs: [job] });
  expect(r2.units[0].images[0].variants.length).toBe(4); // 480, 960 ≤ 1000, ×2 formats
  expect((await stat(out)).mtimeMs).toBe(before);
  expect(r1.units[0].images[0].hash).toBe(r2.units[0].images[0].hash);
});

test("per-image failure sets error and never aborts the run", async () => {
  await fixture("content/blog/broken/assets/pic.png", 500, 400); // BEFORE run(): the ok image must exist
  const report = await run({
    mediaRoot: path.join(root, "media4"),
    widths: WIDTHS,
    jobs: [
      {
        kind: "blog",
        slug: "broken",
        dir: path.join(root, "content/blog/broken"),
        images: ["gone.png", "assets/pic.png"],
      },
    ],
  });
  const images = report.units[0].images;
  const failed = images.find((i) => i.relpath === "gone.png")!;
  expect(failed.error).toBeTruthy();
  expect(failed.variants).toEqual([]);
  const ok = images.find((i) => i.relpath === "assets/pic.png")!;
  expect(ok.error).toBeNull();
  expect(ok.variants.length).toBe(2);
});

test("zero-byte existing variant is re-encoded, not treated as cached", async () => {
  // Review fix: a SIGKILL mid-encode can leave a zero-length file under the
  // final name; bare existence must not count as a cache hit, or truncated
  // bytes get served with immutable caching forever.
  const media = path.join(root, "media5");
  const job = {
    kind: "blog",
    slug: "zero",
    dir: path.join(root, "content/blog/zero"),
    images: ["assets/pic.png"],
  };
  await fixture("content/blog/zero/assets/pic.png", 600, 400);
  // Learn the hash-addressed relpaths from a throwaway run, then plant a
  // zero-byte file at every final path in the real media root.
  const probe = await run({ mediaRoot: path.join(root, "learn-zero"), widths: WIDTHS, jobs: [job] });
  for (const v of probe.units[0].images[0].variants) {
    const out = path.join(media, v.relpath);
    await mkdir(path.dirname(out), { recursive: true });
    await Bun.write(out, new Uint8Array(0));
  }
  const report = await run({ mediaRoot: media, widths: WIDTHS, jobs: [job] });
  expect(report.units[0].images[0].error).toBeNull();
  for (const v of report.units[0].images[0].variants) {
    expect((await stat(path.join(media, v.relpath))).size).toBeGreaterThan(0);
  }
});

test("successful run leaves no .tmp-* partial files behind", async () => {
  // Atomic writes: encode to <out>.tmp-<pid>, rename into place — nothing
  // matching .tmp- may survive a completed pass.
  const media = path.join(root, "media6");
  await fixture("content/blog/atomic/assets/pic.png", 800, 600);
  await run({
    mediaRoot: media,
    widths: WIDTHS,
    jobs: [
      {
        kind: "blog",
        slug: "atomic",
        dir: path.join(root, "content/blog/atomic"),
        images: ["assets/pic.png"],
      },
    ],
  });
  const leftovers: string[] = [];
  const walk = async (dir: string) => {
    for (const e of await readdir(dir, { withFileTypes: true })) {
      const p = path.join(dir, e.name);
      if (e.isDirectory()) await walk(p);
      else if (e.name.includes(".tmp-")) leftovers.push(p);
    }
  };
  await walk(media);
  expect(leftovers).toEqual([]);
});

test("stale tmp files are swept from the job's media dir", async () => {
  // A SIGKILL between encode and rename leaves {out}.tmp-{pid} litter; a
  // later job pass over the same media dir must sweep it out of the way.
  const media = path.join(root, "media7");
  await fixture("content/blog/sweep/assets/pic.png", 800, 600);
  const dir = path.join(media, "blog", "sweep");
  await mkdir(dir, { recursive: true });
  await Bun.write(path.join(dir, "dead-480.webp.tmp-999"), "partial");
  const report = await run({
    mediaRoot: media,
    widths: WIDTHS,
    jobs: [
      {
        kind: "blog",
        slug: "sweep",
        dir: path.join(root, "content/blog/sweep"),
        images: ["assets/pic.png"],
      },
    ],
  });
  expect(report.units[0].images[0].error).toBeNull();
  expect(await exists(path.join(dir, "dead-480.webp.tmp-999"))).toBe(false);
  for (const v of report.units[0].images[0].variants) {
    expect(await exists(path.join(media, v.relpath))).toBe(true);
  }
});
