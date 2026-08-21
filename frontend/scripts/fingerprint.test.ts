import { expect, test } from "bun:test";
import { mkdtemp, readFile, stat, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import path from "node:path";
import { createHash } from "node:crypto";

test("hash-renames main.css and removes the original", async () => {
  const dir = await mkdtemp(path.join(tmpdir(), "fp-"));
  await writeFile(path.join(dir, "main.css"), "body{color:red}");
  const proc = Bun.spawnSync([
    process.execPath,
    "run",
    path.resolve(import.meta.dir, "../scripts/fingerprint.ts"),
    "--dir",
    dir,
  ]);
  expect(proc.exitCode).toBe(0);
  const h = createHash("sha256").update("body{color:red}").digest("hex").slice(0, 12);
  expect(await readFile(path.join(dir, `main-${h}.css`), "utf8")).toBe("body{color:red}");
  await expect(stat(path.join(dir, "main.css"))).rejects.toBeTruthy();
});
