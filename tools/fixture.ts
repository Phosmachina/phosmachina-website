// Tiny helper: solid PNG fixture for tests and e2e scripts.
// Usage: bun tools/fixture.ts <out.png> <width> <height>
import sharp from "sharp";

const [out, w, h] = process.argv.slice(2);
if (!out || !w || !h) {
  console.error("usage: bun tools/fixture.ts <out.png> <width> <height>");
  process.exit(2);
}
await sharp({
  create: { width: Number(w), height: Number(h), channels: 3, background: { r: 12, g: 34, b: 56 } },
})
  .png()
  .toFile(out);
