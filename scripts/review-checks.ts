// Produce the shared asynchronous review report for a committed website revision.
import { execFileSync, spawnSync } from "node:child_process";
import { closeSync, mkdirSync, mkdtempSync, openSync, readFileSync, renameSync, writeFileSync, writeSync } from "node:fs";
import { dirname, join, relative, resolve } from "node:path";
import { parseArgs } from "node:util";

const ROOT = resolve(import.meta.dir, "..");
const { values } = parseArgs({
  options: {
    subject: { type: "string" },
    base: { type: "string" },
    output: { type: "string" },
    selection: { type: "string" },
    "image-smoke": { type: "boolean", default: false },
  },
});
if (!values.subject?.trim() || !values.base?.trim() || !values.output?.trim()) {
  console.error("usage: bun scripts/review-checks.ts --subject <id> --base <git-ref> --output <report.json> [--selection <selection.json>] [--image-smoke]");
  process.exit(2);
}

function git(...args: string[]): string {
  return execFileSync("git", args, { cwd: ROOT, encoding: "utf8" }).trim();
}

const base = git("rev-parse", "--verify", "--end-of-options", `${values.base}^{commit}`);
const head = git("rev-parse", "HEAD");
const clean = () => git("status", "--porcelain", "--untracked-files=normal") === "";
if (!clean()) {
  console.error("Review checks require a clean checkout so evidence belongs to the reported HEAD.");
  process.exit(2);
}

const identity = { version: 1, project: "phosmachina", subject: values.subject, base, head };
const questions = [
  {
    id: "frontend-tests",
    profile: "frontend",
    question: "Does the frontend test suite pass, including the CSS fingerprint test?",
    context: "frontend-test-v1",
  },
  {
    id: "image-asset-checker",
    profile: "image-smoke",
    question: "Does the asset checker fetch both HTML-referenced entries and reject missing, invalid or failed assets?",
    context: "image-assets-v1",
  },
  {
    id: "image-smoke",
    profile: "image-smoke",
    question: "Does a freshly built image boot and serve generated media and both fingerprinted frontend entries?",
    context: "image-smoke-v1",
  },
] as const;
type Question = (typeof questions)[number];
type Run = {
  status: "verified" | "findings" | "unverified";
  evidence: string;
  detail: string;
};
type Check = Question & Run;

function hasKeys(value: unknown, keys: string[]): value is Record<string, unknown> {
  return value !== null && typeof value === "object" && !Array.isArray(value) &&
    Object.keys(value).length === keys.length && keys.every(key => Object.hasOwn(value, key));
}

// Verify the entire selection before creating any evidence or running any check.
function selectQuestions(file: string | undefined): readonly Question[] {
  if (file === undefined) return questions;
  const selection: unknown = JSON.parse(readFileSync(file, "utf8"));
  if (!hasKeys(selection, [...Object.keys(identity), "checks"]) ||
      Object.entries(identity).some(([key, value]) => selection[key] !== value) ||
      !Array.isArray(selection.checks)) {
    throw new Error("selection envelope must match the report version, project, subject, base and head");
  }
  if (selection.checks.length < 1 || selection.checks.length > 128) {
    throw new Error("selection must contain between 1 and 128 checks");
  }
  const ids = new Set<string>();
  return selection.checks.map(candidate => {
    if (!hasKeys(candidate, ["id", "profile", "question", "context"])) {
      throw new Error("each selected check must contain only id, profile, question and context");
    }
    const known = questions.find(question => question.id === candidate.id &&
      question.profile === candidate.profile && question.question === candidate.question &&
      question.context === candidate.context);
    if (!known || ids.has(known.id)) {
      throw new Error(`unknown, altered or duplicate check in selection: ${String(candidate.id)}`);
    }
    ids.add(known.id);
    return known;
  });
}

let selected: readonly Question[];
try {
  selected = selectQuestions(values.selection);
} catch (error) {
  console.error(`Invalid review selection: ${error instanceof Error ? error.message : error}`);
  process.exit(2);
}

const output = resolve(values.output);
mkdirSync(dirname(output), { recursive: true });
const evidenceDir = mkdtempSync(join(dirname(output), "review-evidence-"));
const bun = process.execPath;
const env = { ...process.env, PATH: `${dirname(bun)}:${process.env.PATH ?? ""}`, NO_COLOR: "1" };

function run(id: string, command: string[], cwd = ROOT, extraEnv = {}): Run {
  const log = join(evidenceDir, `${id}.log`);
  const evidence = relative(dirname(output), log);
  const fd = openSync(log, "w");
  try {
    writeSync(fd, `$ ${JSON.stringify(command)} (cwd: ${relative(ROOT, cwd) || "."})\n`);
    const result = spawnSync(command[0], command.slice(1), {
      cwd,
      env: { ...env, ...extraEnv },
      stdio: ["ignore", fd, fd],
    });
    if (result.error || result.signal) {
      writeSync(fd, `\n${result.error?.message ?? `Terminated by ${result.signal}`}\n`);
      return { status: "unverified", evidence, detail: "The command could not complete. See the log." };
    }
    writeSync(fd, `\nExit code: ${result.status}\n`);
    return result.status === 0
      ? { status: "verified", evidence, detail: "Command passed." }
      : { status: "findings", evidence, detail: `Command exited with status ${result.status}. See the log.` };
  } finally {
    closeSync(fd);
  }
}

function checkFrontend(): Run {
  const result = run("frontend-tests", [bun, "run", "test"], join(ROOT, "frontend"));
  if (result.status === "verified") {
    const log = readFileSync(join(dirname(output), result.evidence), "utf8");
    const fingerprint = log.split(/\r?\n\r?\n/).find(block => block.startsWith("scripts/fingerprint.test.ts:"));
    if (fingerprint?.split(/\r?\n/).some(line => line.startsWith("(pass) "))) {
      result.detail = "Frontend suite passed and its Bun output includes a passing CSS fingerprint test.";
    } else {
      result.status = "findings";
      result.detail = "Frontend suite passed but its output omits a passing result from the CSS fingerprint test file.";
    }
  }
  return result;
}

function checkImageAssets(): Run {
  const result = run("image-asset-checker", [bun, "test", "scripts/check-image-assets.test.ts"]);
  if (result.status === "verified") {
    result.detail = "HTML extraction and HTTP-response checks passed using injected HTTP responses. The container smoke test is reported separately.";
  }
  return result;
}

function checkImageSmoke(): Run {
  // Only the explicit CLI flag can start Docker. Selection files just filter checks.
  if (!values["image-smoke"]) {
    return {
      status: "unverified",
      evidence: "scripts/image-smoke.sh (not run)",
      detail: "Docker image build and smoke test were skipped. Use --image-smoke in an isolated Docker job.",
    };
  }
  const image = `phosmachina-review:${head.slice(0, 12)}-${crypto.randomUUID()}`;
  const build = run("image-build", ["docker", "build", "-t", image, "."]);
  if (build.status !== "verified") {
    return { ...build, status: "unverified", detail: "Image build did not complete successfully. The smoke test could not run. See the build log." };
  }
  try {
    const smoke = run("image-smoke", ["bash", "scripts/image-smoke.sh"], ROOT, {
      BUN: bun,
      PHOS_SMOKE_IMAGE: image,
    });
    smoke.evidence = `${build.evidence}; ${smoke.evidence}`;
    if (smoke.status === "verified") {
      smoke.detail = "Fresh image build and container smoke test passed (health, media, hashed JS and CSS).";
    }
    return smoke;
  } finally {
    const cleanup = run("image-cleanup", ["docker", "image", "rm", image]);
    if (cleanup.status !== "verified") {
      console.error(`Image cleanup incomplete. See ${cleanup.evidence}`);
    }
  }
}

const runners: Record<Question["id"], () => Run> = {
  "frontend-tests": checkFrontend,
  "image-asset-checker": checkImageAssets,
  "image-smoke": checkImageSmoke,
};
const checks: Check[] = selected.map(question => ({ ...question, ...runners[question.id]() }));

// Refuse to attribute passing or failing checks to a revision that changed mid-run.
const checkoutChanged = git("rev-parse", "HEAD") !== head || !clean();
if (checkoutChanged) {
  for (const check of checks) {
    check.status = "unverified";
    check.detail = "Checkout changed during checks. Results cannot be attributed to the reported HEAD.";
  }
}
const report = { ...identity, checks };
const temporary = join(evidenceDir, "report.json.tmp");
writeFileSync(temporary, JSON.stringify(report, null, 2) + "\n");
renameSync(temporary, output);
console.log(output);
for (const check of checks) console.log(`${check.id}: ${check.status} (${check.evidence})`);
process.exitCode = checkoutChanged || checks.some(check => check.status !== "verified" &&
  (check.id !== "image-smoke" || values["image-smoke"] || check.status === "findings")) ? 1 : 0;
