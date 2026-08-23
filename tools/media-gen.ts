// media-gen — bun + sharp variant generator (spec §6, decision 20).
// Pure file transformer: JSON manifest on stdin → variant files on disk →
// JSON report on stdout. Never touches Postgres; Rust owns rows and URLs.
// Bulk mode: `bun media-gen.ts --content DIR --media-root DIR` discovers the
// manifest by walking the content tree (used by `just media-build`).
import { createHash } from "node:crypto";
import { mkdir, readdir, rename, rm, stat } from "node:fs/promises";
import path from "node:path";
import sharp from "sharp";

export const WIDTHS = [480, 960, 1600, 2400];
export const FORMATS = ["webp", "avif"] as const;
export const RASTER_EXT = new Set(["jpg", "jpeg", "png", "webp", "avif"]);
export const QUALITY: Record<(typeof FORMATS)[number], number> = { webp: 80, avif: 50 };

export interface Manifest {
  mediaRoot: string;
  widths: number[];
  jobs: Job[];
}
export interface Job {
  kind: string;
  slug: string;
  dir: string;
  images: string[];
}
export interface Report {
  units: UnitMedia[];
}
export interface UnitMedia {
  kind: string;
  slug: string;
  images: ImageMedia[];
}
export interface ImageMedia {
  relpath: string;
  hash: string;
  variants: VariantOut[];
  error: string | null;
}
export interface VariantOut {
  width: number;
  format: string;
  relpath: string;
}

async function exists(p: string): Promise<boolean> {
  try {
    await stat(p);
    return true;
  } catch {
    return false;
  }
}

/// Cache hit = final name exists AND is non-empty. A zero-byte file is
/// treated as absent: the Rust spawner SIGKILLs this process on timeout, and
/// a kill mid-encode can leave a truncated (or empty) file that would
/// otherwise be served with immutable caching forever.
async function isCached(p: string): Promise<boolean> {
  try {
    return (await stat(p)).size > 0;
  } catch {
    return false;
  }
}

async function sha256(file: string): Promise<string> {
  return createHash("sha256").update(Buffer.from(await Bun.file(file).arrayBuffer())).digest("hex");
}

// Kill-leftover litter from atomic writes (final-name orphans are the Rust
// side's business). Missing dir = nothing to sweep.
async function sweepTmp(dir: string): Promise<void> {
  let names: string[];
  try {
    names = await readdir(dir);
  } catch {
    return;
  }
  for (const name of names) {
    if (name.includes(".tmp-")) {
      await rm(path.join(dir, name), { force: true }).catch(() => {});
    }
  }
}

async function transform(job: Job, mediaRoot: string, widths: number[]): Promise<UnitMedia> {
  await sweepTmp(path.join(mediaRoot, job.kind, job.slug));
  const images: ImageMedia[] = [];
  for (const rel of [...job.images].sort()) {
    const src = path.join(job.dir, rel);
    try {
      const hash = await sha256(src);
      const srcWidth = (await sharp(src).metadata()).width ?? 0;
      const outDir = path.join(mediaRoot, job.kind, job.slug);
      await mkdir(outDir, { recursive: true });
      const variants: VariantOut[] = [];
      for (const width of widths) {
        if (width > srcWidth) continue; // never upscale
        for (const format of FORMATS) {
          const name = `${hash}-${width}.${format}`;
          const out = path.join(outDir, name);
          if (!(await isCached(out))) {
            // Atomic write: encode to a temp name, rename into the final
            // one — a SIGKILL mid-encode must never leave a truncated file
            // under the hash-cache key.
            const tmp = `${out}.tmp-${process.pid}`;
            await sharp(src)
              .resize({ width, withoutEnlargement: true })
              .toFormat(format, { quality: QUALITY[format] })
              .toFile(tmp);
            await rename(tmp, out);
          }
          variants.push({ width, format, relpath: `${job.kind}/${job.slug}/${name}` });
        }
      }
      images.push({ relpath: rel, hash, variants, error: null });
    } catch (e) {
      images.push({ relpath: rel, hash: "", variants: [], error: String(e) });
    }
  }
  return { kind: job.kind, slug: job.slug, images };
}

export async function run(manifest: Manifest): Promise<Report> {
  const units: UnitMedia[] = [];
  for (const job of [...manifest.jobs].sort((a, b) =>
    `${a.kind}/${a.slug}`.localeCompare(`${b.kind}/${b.slug}`),
  )) {
    units.push(await transform(job, manifest.mediaRoot, manifest.widths));
  }
  return { units };
}

async function discoverJobs(contentDir: string): Promise<Job[]> {
  const jobs: Job[] = [];
  for (const kind of ["blog", "docs", "art"]) {
    const kindDir = path.join(contentDir, kind);
    if (!(await exists(kindDir))) continue;
    for (const entry of await readdir(kindDir, { withFileTypes: true })) {
      if (!entry.isDirectory()) continue;
      const dir = path.join(kindDir, entry.name);
      const images: string[] = [];
      const walk = async (rel: string) => {
        for (const e of await readdir(path.join(dir, rel), { withFileTypes: true })) {
          if (e.isDirectory()) await walk(path.join(rel, e.name));
          else if (RASTER_EXT.has(e.name.split(".").pop()?.toLowerCase() ?? "")) {
            images.push(path.join(rel, e.name));
          }
        }
      };
      await walk("");
      if (images.length > 0) jobs.push({ kind, slug: entry.name, dir, images });
    }
  }
  return jobs;
}

async function main() {
  const args = process.argv.slice(2);
  if (args.includes("--content")) {
    const contentDir = args[args.indexOf("--content") + 1];
    const mediaRoot = args.includes("--media-root")
      ? args[args.indexOf("--media-root") + 1]
      : "media";
    const report = await run({ mediaRoot, widths: WIDTHS, jobs: await discoverJobs(contentDir) });
    console.log(JSON.stringify(report));
    return;
  }
  const manifest: Manifest = JSON.parse(await Bun.stdin.text());
  console.log(JSON.stringify(await run(manifest)));
}

if (import.meta.main) await main();
