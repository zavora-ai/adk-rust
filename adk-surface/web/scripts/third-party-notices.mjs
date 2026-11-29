// Writes ../THIRD-PARTY-NOTICES.md for the web bundle the crate ships in assets/web: every package
// in the production dependency closure of package.json, as resolved in package-lock.json, with its
// license text read from node_modules. `--check` exits 1 when the committed file is out of date.
// Run `npm ci` first; the script adds no dependencies of its own.
import { existsSync, readdirSync, readFileSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { fileURLToPath } from "node:url";

const web = fileURLToPath(new URL("..", import.meta.url));
const target = join(web, "..", "THIRD-PARTY-NOTICES.md");
const check = process.argv.includes("--check");

const ALLOWED = new Set([
  "0BSD",
  "Apache-2.0",
  "BlueOak-1.0.0",
  "BSD-2-Clause",
  "BSD-3-Clause",
  "CC0-1.0",
  "ISC",
  "MIT",
  "OFL-1.1",
  "Python-2.0",
  "Unlicense",
]);
// Build tools whose own code `vite build` writes into the bundle, with what it writes.
const BUILD_RUNTIME = new Map([["vite", "module-preload polyfill and preload helper"]]);
const LICENSE_FILE = /^(licen[cs]e|copying)([.-].*)?$/i;
const COPYRIGHT_LINE = /^\s*(copyright\b|\(c\)|©)/i;
// Vite's LICENSE.md appends the licenses of its own bundled build dependencies, which never reach
// the web bundle.
const APPENDIX = /^# Licenses of bundled dependencies/m;

const problems = [];
const lock = JSON.parse(readFileSync(join(web, "package-lock.json"), "utf8"));
const packages = lock.packages ?? {};

// Node's lookup: the nearest node_modules/<name> from the requiring package up to the root.
function resolve(from, name) {
  let base = from;
  for (;;) {
    const key = base ? `${base}/node_modules/${name}` : `node_modules/${name}`;
    if (packages[key]) return key;
    if (!base) return null;
    const nested = base.lastIndexOf("/node_modules/");
    base = nested === -1 ? "" : base.slice(0, nested);
  }
}

function requires(entry) {
  const optionalPeers = entry.peerDependenciesMeta ?? {};
  const required = Object.keys(entry.dependencies ?? {}).map((name) => [name, false]);
  for (const name of Object.keys(entry.optionalDependencies ?? {})) required.push([name, true]);
  // An optional peer is installed only when something else requires it.
  for (const name of Object.keys(entry.peerDependencies ?? {})) {
    if (!optionalPeers[name]?.optional) required.push([name, false]);
  }
  return required;
}

const closure = new Set();
const queue = [""];
while (queue.length) {
  const from = queue.shift();
  for (const [name, optional] of requires(packages[from])) {
    const key = resolve(from, name);
    if (key === null) {
      if (!optional) problems.push(`${name}, required by ${from || "package.json"}, is not in package-lock.json`);
      continue;
    }
    if (!closure.has(key)) {
      closure.add(key);
      queue.push(key);
    }
  }
}
for (const name of BUILD_RUNTIME.keys()) {
  const key = resolve("", name);
  if (key === null) problems.push(`${name} is not in package-lock.json`);
  else closure.add(key);
}

function declaredLicense(manifest) {
  if (typeof manifest.license === "string") return manifest.license;
  if (manifest.license?.type) return manifest.license.type;
  if (Array.isArray(manifest.licenses)) return manifest.licenses.map((entry) => entry.type).join(" OR ");
  return "";
}

// SPDX: one allowed alternative satisfies an OR; every operand of an AND or WITH must be allowed.
function allowed(expression) {
  const ids = expression.replace(/[()]/g, " ").split(/\s+/).filter(Boolean);
  const operands = ids.filter((id) => !["AND", "OR", "WITH"].includes(id));
  if (operands.length === 0) return false;
  if (ids.includes("OR") && !ids.includes("AND") && !ids.includes("WITH")) {
    return operands.some((id) => ALLOWED.has(id));
  }
  return operands.every((id) => ALLOWED.has(id));
}

function readLicenseText(dir) {
  const files = readdirSync(dir).filter((file) => LICENSE_FILE.test(file)).sort();
  const text = files
    .map((file) => readFileSync(join(dir, file), "utf8"))
    .join("\n\n")
    .replace(/\r\n?/g, "\n");
  const appendix = text.search(APPENDIX);
  return (appendix === -1 ? text : text.slice(0, appendix))
    .split("\n")
    .map((line) => line.trimEnd())
    .join("\n")
    .trim();
}

// Splits a license file into the copyright lines that head it and the license body after them.
// Only the head is read: the OFL body has lines that begin "Copyright Holder".
function splitNotice(text) {
  const copyrights = [];
  const lines = text.split("\n");
  let start = 0;
  // Title lines ("MIT License", "(The MIT License)") vary between copies of one license.
  for (; start < lines.length; start += 1) {
    const line = lines[start];
    if (COPYRIGHT_LINE.test(line)) copyrights.push(line.trim());
    else if (line.trim() !== "" && !isTitle(line)) break;
  }
  const body = lines.slice(start);
  const indent = Math.min(...body.filter((line) => line.trim()).map((line) => line.match(/^ */)[0].length));
  const dedented = body.map((line) => line.slice(Math.min(indent, line.length)));
  return { copyrights, body: dedented.join("\n").replace(/\n{3,}/g, "\n\n").trim() };
}

function isTitle(line) {
  return line.trim().length <= 40 && /licen[cs]e/i.test(line);
}

const entries = [];
for (const key of closure) {
  const dir = join(web, key);
  const manifestPath = join(dir, "package.json");
  if (!existsSync(manifestPath)) {
    problems.push(`${key} is not installed; run npm ci in adk-surface/web`);
    continue;
  }
  const manifest = JSON.parse(readFileSync(manifestPath, "utf8"));
  const locked = packages[key].version;
  if (manifest.version !== locked) {
    problems.push(`${key} is ${manifest.version} in node_modules but ${locked} in package-lock.json; run npm ci`);
    continue;
  }
  const license = declaredLicense(manifest);
  if (!license) problems.push(`${manifest.name} ${manifest.version} declares no license`);
  else if (!allowed(license)) problems.push(`${manifest.name} ${manifest.version} declares ${license}, outside the allow-list`);
  const text = readLicenseText(dir);
  if (!text) {
    problems.push(`${manifest.name} ${manifest.version} ships no LICENSE, LICENCE or COPYING file`);
    continue;
  }
  const { copyrights, body } = splitNotice(text);
  entries.push({ name: manifest.name, version: manifest.version, license, copyrights, body });
}

if (problems.length) {
  console.error(`third-party notices: ${problems.length} problem(s)\n${problems.join("\n")}`);
  process.exit(1);
}

const byPackage = (a, b) =>
  a.name.localeCompare(b.name, "en") || a.version.localeCompare(b.version, "en", { numeric: true });
entries.sort(byPackage);

const groups = new Map();
for (const entry of entries) {
  const key = entry.body.replace(/\s+/g, " ").toLowerCase();
  if (!groups.has(key)) groups.set(key, { body: entry.body, entries: [] });
  groups.get(key).entries.push(entry);
}
const ordered = [...groups.values()].map((group) => ({
  ...group,
  heading: [...new Set(group.entries.map((entry) => entry.license))].sort().join(", "),
}));
ordered.sort((a, b) => a.heading.localeCompare(b.heading, "en") || byPackage(a.entries[0], b.entries[0]));

function fenced(text) {
  const longest = Math.max(2, ...(text.match(/^`+/gm) ?? []).map((run) => run.length));
  const fence = "`".repeat(longest + 1);
  return `${fence}text\n${text}\n${fence}`;
}

const lines = [
  "# Third-Party Notices",
  "",
  "The `adk-surface` crate ships the prebuilt web home in `assets/web/`, built from `web/` with Vite.",
  "The bundle contains the third-party code and fonts listed below, each under its own license. The",
  "crate's own source is licensed under Apache-2.0 (`LICENSE`).",
  "",
  "| Item | Value |",
  "|------|-------|",
  "| Covers | The production dependency closure of `web/package.json` as resolved in `web/package-lock.json`, and the build tools whose code the build writes into the bundle |",
  "| Generated by | `npm run notices` in `web/`, which runs `scripts/third-party-notices.mjs` |",
  "| Checked by | `npm run notices:check`, part of `npm run verify`, which fails when this file is out of date |",
  "",
  "> **Note:** This file is generated. Edit `web/scripts/third-party-notices.mjs`, not this file.",
  "",
  "## Packages",
  "",
  "| Package | Version | License | In the bundle as |",
  "|---------|---------|---------|------------------|",
];
for (const entry of entries) {
  const role = BUILD_RUNTIME.get(entry.name) ?? (entry.name.startsWith("@fontsource") ? "font files" : "dependency");
  lines.push(`| \`${entry.name}\` | ${entry.version} | ${entry.license} | ${role} |`);
}
lines.push("", "## License Texts", "");
const headingCount = new Map();
for (const group of ordered) headingCount.set(group.heading, (headingCount.get(group.heading) ?? 0) + 1);
const headingSeen = new Map();
for (const group of ordered) {
  const total = headingCount.get(group.heading);
  const index = (headingSeen.get(group.heading) ?? 0) + 1;
  headingSeen.set(group.heading, index);
  lines.push(`### ${group.heading}${total > 1 ? ` (text ${index} of ${total})` : ""}`, "");
  lines.push(`Applies to ${group.entries.length} package(s), with the copyright lines each one ships:`, "");
  const holders = [];
  for (const entry of group.entries) {
    holders.push(`${entry.name} ${entry.version}`);
    if (entry.copyrights.length === 0) holders.push("  (no copyright line in its license file)");
    for (const line of entry.copyrights) holders.push(`  ${line}`);
  }
  lines.push(fenced(holders.join("\n")), "", fenced(group.body), "");
}
const output = `${lines.join("\n").trimEnd()}\n`;

if (check) {
  const committed = existsSync(target) ? readFileSync(target, "utf8") : "";
  if (committed !== output) {
    console.error("adk-surface/THIRD-PARTY-NOTICES.md is out of date; run npm run notices in adk-surface/web and commit it");
    process.exit(1);
  }
  console.log(`third-party notices ok: ${entries.length} packages, ${ordered.length} license texts`);
} else {
  writeFileSync(target, output);
  console.log(`wrote THIRD-PARTY-NOTICES.md: ${entries.length} packages, ${ordered.length} license texts`);
}
