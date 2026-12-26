import { afterAll, beforeAll, expect, test } from "bun:test";
import { execFileSync } from "node:child_process";
import { copyFileSync, existsSync, mkdirSync, mkdtempSync, readFileSync, readdirSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";

const work = mkdtempSync(join(tmpdir(), "phos-review-selection-"));
const repo = join(work, "repository");
const frontend = {
  id: "frontend-tests",
  profile: "frontend",
  question: "Does the frontend test suite pass, including the CSS fingerprint test?",
  context: "frontend-test-v1",
};
const assets = {
  id: "image-asset-checker",
  profile: "image-smoke",
  question: "Does the asset checker fetch both HTML-referenced entries and reject missing, invalid or failed assets?",
  context: "image-assets-v1",
};
const smoke = {
  id: "image-smoke",
  profile: "image-smoke",
  question: "Does a freshly built image boot and serve generated media and both fingerprinted frontend entries?",
  context: "image-smoke-v1",
};
let head: string;

beforeAll(() => {
  mkdirSync(join(repo, "scripts"), { recursive: true });
  for (const file of ["review-checks.ts", "check-image-assets.ts", "check-image-assets.test.ts"]) {
    copyFileSync(join(import.meta.dir, file), join(repo, "scripts", file));
  }
  const git = (...args: string[]) => execFileSync("git", args, { cwd: repo, encoding: "utf8" }).trim();
  git("init", "-q");
  git("add", ".");
  git("-c", "user.name=Review fixture", "-c", "user.email=fixture@example.invalid", "-c", "commit.gpgsign=false", "commit", "-qm", "fixture");
  head = git("rev-parse", "HEAD");
});
afterAll(() => rmSync(work, { recursive: true, force: true }));

function selection() {
  return { version: 1, project: "phosmachina", subject: "local-test", base: head, head, checks: [smoke] };
}

function run(candidate: unknown) {
  const dir = mkdtempSync(join(work, "run-"));
  const input = join(dir, "selection.json");
  const output = join(dir, "artifacts", "report.json");
  writeFileSync(input, JSON.stringify(candidate));
  const result = Bun.spawnSync([
    process.execPath, "scripts/review-checks.ts", "--subject", "local-test", "--base", head,
    "--selection", input, "--output", output,
  ], { cwd: repo, stdout: "pipe", stderr: "pipe" });
  return { result, output, artifacts: join(dir, "artifacts") };
}

test("an image-only selection reports unverified without launching any check command", () => {
  const { result, output, artifacts } = run(selection());
  expect(result.exitCode).toBe(0);
  const report = JSON.parse(readFileSync(output, "utf8"));
  expect(report.checks).toEqual([{
    ...smoke,
    status: "unverified",
    evidence: "scripts/image-smoke.sh (not run)",
    detail: "Docker image build and smoke test were skipped. Use --image-smoke in an isolated Docker job.",
  }]);
  const evidence = readdirSync(artifacts).find(file => file.startsWith("review-evidence-"))!;
  expect(readdirSync(join(artifacts, evidence))).toEqual([]);
});

test("an asset-only selection runs and reports only the asset checker", () => {
  const { result, output, artifacts } = run({ ...selection(), checks: [assets] });
  expect(result.exitCode).toBe(0);
  const report = JSON.parse(readFileSync(output, "utf8"));
  expect(report.checks).toHaveLength(1);
  expect(report.checks[0]).toMatchObject({ ...assets, status: "verified" });
  const evidence = readdirSync(artifacts).find(file => file.startsWith("review-evidence-"))!;
  expect(readdirSync(join(artifacts, evidence))).toEqual(["image-asset-checker.log"]);
});

const mismatches: [string, () => unknown][] = [
  ["empty check list", () => ({ ...selection(), checks: [] })],
  ["more than 128 checks", () => ({ ...selection(), checks: Array(129).fill(smoke) })],
  ["version", () => ({ ...selection(), version: 2 })],
  ["project", () => ({ ...selection(), project: "other" })],
  ["subject", () => ({ ...selection(), subject: "pr-42" })],
  ["base", () => ({ ...selection(), base: "0".repeat(40) })],
  ["head", () => ({ ...selection(), head: "0".repeat(40) })],
  ["id", () => ({ ...selection(), checks: [{ ...smoke, id: "unknown" }] })],
  ["profile", () => ({ ...selection(), checks: [{ ...smoke, profile: "other" }] })],
  ["question", () => ({ ...selection(), checks: [{ ...smoke, question: "Different question?" }] })],
  ["context", () => ({ ...selection(), checks: [{ ...smoke, context: "diff-v1" }] })],
  ["invalid later check", () => ({ ...selection(), checks: [frontend, { ...smoke, context: "diff-v1" }] })],
  ["duplicate check", () => ({ ...selection(), checks: [smoke, smoke] })],
  ["result field", () => ({ ...selection(), checks: [{ ...smoke, status: "verified" }] })],
  ["Docker option in selection", () => ({ ...selection(), "image-smoke": true })],
];

test.each(mismatches)("rejects mismatched %s before running checks", (_name, candidate) => {
  const { result, artifacts } = run(candidate());
  expect(result.exitCode).toBe(2);
  expect(result.stderr.toString()).toContain("Invalid review selection");
  expect(existsSync(artifacts)).toBe(false);
});
