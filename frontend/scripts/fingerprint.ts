// Hash-rename the CSS entry after the sass build so the production bundle
// is fully content-addressed (JS entries get their hash from bun's
// --entry-naming; sass has no such flag). Watch mode never runs this.
// Usage: bun run scripts/fingerprint.ts [--dir <dist/static>]
import { createHash } from "node:crypto";
import { readFile, rm, writeFile } from "node:fs/promises";
import path from "node:path";

const dir = process.argv.includes("--dir")
  ? path.resolve(process.argv[process.argv.indexOf("--dir") + 1]!)
  : path.resolve(import.meta.dir, "../dist/static");
const css = await readFile(path.join(dir, "main.css"));
if (css.length === 0) process.exit(0);
const h = createHash("sha256").update(css).digest("hex").slice(0, 12);
await writeFile(path.join(dir, `main-${h}.css`), css);
await rm(path.join(dir, "main.css"));
console.log(`main-${h}.css`);
