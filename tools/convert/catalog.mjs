#!/usr/bin/env node
// "catalog" is no word of runx's (plans/0.12/contracts/surface.md, "The
// words"): the registry publishes skills and connectors, search finds skills
// where they are, and each thing the word stood for has its own name. This
// program renames it out of a repository from three tables beside it, and
// fails a repository that still says it.
//
//   node tools/convert/catalog.mjs apply <repo> <root> [--write] [--list]
//   node tools/convert/catalog.mjs check <repo> <root> [--list]
//
// catalog-names.tsv renames whole names: each row is a repository, the files
// it applies in (`*` for every file, a folder ending in `/`, or one file), the
// exact name, what it becomes, and why. A file's own row wins over its
// folder's, and a folder's over `*`. A path segment whose stem a `*` row
// renames moves with it, and catalog-moves.tsv moves any other path: a
// pattern of the paths, and what each becomes.
//
// catalog-keeps.tsv is what may still say the word, each with its reason: a
// pattern of paths, and the text on a line that keeps it, or nothing to keep
// the whole file. The rename never touches what a keep holds, and the check
// reads everything else. History, applied migrations, signed data and
// generated files aren't read, by words.mjs's one definition of each: the
// first three can't truthfully change, and a generated file is as clean as
// the sources its generator reads.

import { execFileSync } from "node:child_process";
import { existsSync, mkdirSync, readFileSync, readdirSync, renameSync, rmdirSync, writeFileSync } from "node:fs";
import path from "node:path";
import { GENERATED, HISTORY, LOCKFILE, SIGNED, SOURCE } from "./words.mjs";

// The tables beside this program, or, for its tests, the folder RUNX_CATALOG_TABLES names.
const HERE = process.env.RUNX_CATALOG_TABLES ? new URL(`file://${path.resolve(process.env.RUNX_CATALOG_TABLES)}/`) : new URL(".", import.meta.url);
const TOKEN = /[A-Za-z_$][A-Za-z0-9_$-]*[A-Za-z0-9]|[A-Za-z]/g;
const WORD = /catalog/gi;
// Never read: this program's own tables and the converter, which hold the
// word as their rules, scafld's records, vendored copies and installed packages.
const NOT_OURS = /^tools\/convert\/|(^|\/)\.scafld\/|(^|\/)vendor\/|(^|\/)node_modules\//;

function table(name, columns) {
  const lines = readFileSync(new URL(name, HERE), "utf8").split("\n").filter((line) => line && !line.startsWith("#"));
  if (lines[0] !== columns.join("\t")) throw new Error(`${name}'s header isn't ${columns.join(", ")}`);
  return lines.slice(1).map((line, index) => {
    const values = line.split("\t");
    const row = Object.fromEntries(columns.map((column, at) => [column, values[at] ?? ""]));
    if (!row.why) throw new Error(`${name} line ${index + 2} gives no reason`);
    return row;
  });
}

function names(repo) {
  const rows = table("catalog-names.tsv", ["repo", "files", "name", "becomes", "why"]).filter((row) => row.repo === repo);
  for (const row of rows) {
    if (!new RegExp(`^(?:${TOKEN.source})$`).test(row.name)) throw new Error(`catalog-names.tsv: ${row.name} isn't one name`);
    if (row.becomes === row.name) throw new Error(`catalog-names.tsv: ${row.name} becomes itself; a name that stays is a keep`);
  }
  return rows;
}

/** Each move: a pattern of the paths it moves, and what each becomes, as `String.replace` writes it. */
function moves(repo) {
  return table("catalog-moves.tsv", ["repo", "from", "to", "why"])
    .filter((row) => row.repo === repo)
    .map((row) => ({ ...row, from: new RegExp(row.from) }));
}

function keeps(repo) {
  return table("catalog-keeps.tsv", ["repo", "paths", "text", "why"])
    .filter((row) => row.repo === repo)
    .map((row) => ({ ...row, paths: new RegExp(row.paths), text: row.text ? new RegExp(row.text, "g") : undefined }));
}

function tracked(root) {
  const listed = execFileSync("git", ["-C", root, "ls-files", "--cached", "--others", "--exclude-standard"], { encoding: "utf8", maxBuffer: 1 << 28 });
  return [...new Set(listed.split("\n").filter(Boolean))].filter((file) => !NOT_OURS.test(file) && existsSync(path.join(root, file)));
}

// Beyond the rename's sources: what else a person or a build reads as text,
// such as a Dockerfile, a Worker's config, robots.txt or an example env file.
const TEXT = /(^|\/)(Dockerfile[^/]*|\.env\.example)$|\.(jsonc|txt|html|svg|xml|toml|py|cfg|ini|conf)$/;

/** The files read: sources and other text, but not lockfiles, history or generated files. */
function sources(root) {
  return tracked(root).filter((file) => (SOURCE.test(file) || TEXT.test(file)) && !LOCKFILE.test(path.basename(file)) && !HISTORY.test(file) && !GENERATED.test(file));
}

function read(root, file) {
  const text = readFileSync(path.join(root, file), "utf8");
  return file.endsWith(".json") && SIGNED.test(text) ? undefined : text;
}

/** Each span of `text` a keep holds, or the whole text when a keep holds the file. */
function kept(rules, file, text) {
  const spans = [];
  for (const rule of rules.filter((one) => one.paths.test(file))) {
    if (!rule.text) return [[0, text.length]];
    for (const match of text.matchAll(rule.text)) spans.push([match.index, match.index + match[0].length]);
  }
  return spans;
}

/** The name map that applies in one file: its own rows over its folder's, and those over `*`. */
function renamesIn(rows, file) {
  const map = new Map();
  const rank = (row) => (row.files === "*" ? 0 : row.files.endsWith("/") ? row.files.length : Number.MAX_SAFE_INTEGER);
  for (const row of [...rows].sort((a, b) => rank(a) - rank(b))) {
    if (row.files === "*" || (row.files.endsWith("/") ? file.startsWith(row.files) : file === row.files)) map.set(row.name, row.becomes);
  }
  return map;
}

/** Where each path moves: a catalog-moves.tsv row, else each segment whose stem a `*` row renames. */
function destinations(root, repo, rows) {
  const everywhere = new Map(rows.filter((row) => row.files === "*").map((row) => [row.name, row.becomes]));
  const explicit = moves(repo);
  const whole = keeps(repo).filter((rule) => !rule.text);
  const out = new Map();
  for (const file of tracked(root)) {
    if (HISTORY.test(file) || whole.some((rule) => rule.paths.test(file))) continue;
    const move = explicit.find((row) => row.from.test(file));
    const start = move ? file.replace(move.from, move.to) : file;
    const target = start
      .split("/")
      .map((part) => {
        const dot = part.indexOf(".");
        const stem = dot > 0 ? part.slice(0, dot) : part;
        const to = everywhere.get(stem);
        return to === undefined ? part : to + (dot > 0 ? part.slice(dot) : "");
      })
      .join("/");
    if (target !== file) out.set(file, target);
  }
  return out;
}

function apply(repo, root, write, list) {
  const rows = names(repo);
  const rules = keeps(repo);
  let files = 0;
  let replaced = 0;
  for (const file of sources(root)) {
    const text = read(root, file);
    if (text === undefined) continue;
    const map = renamesIn(rows, file);
    if (map.size === 0) continue;
    const spans = kept(rules, file, text);
    let count = 0;
    const out = text.replace(TOKEN, (token, at) => {
      const to = map.get(token);
      if (to === undefined || spans.some(([from, end]) => at >= from && at < end)) return token;
      count += 1;
      return to;
    });
    if (count === 0) continue;
    files += 1;
    replaced += count;
    if (list) process.stdout.write(`${count}\t${file}\n`);
    if (write) writeFileSync(path.join(root, file), out);
  }
  const moved = destinations(root, repo, rows);
  const taken = [...moved.values()].filter((target) => existsSync(path.join(root, target)) && !moved.has(target));
  if (taken.length > 0) {
    process.stdout.write(`refused ${repo}: ${taken.length} paths would move onto files that exist\n`);
    for (const target of taken.slice(0, 20)) process.stdout.write(`  ${target}\n`);
    return 1;
  }
  for (const [from, to] of moved) {
    if (list) process.stdout.write(`move\t${from}\t${to}\n`);
    if (!write) continue;
    mkdirSync(path.dirname(path.join(root, to)), { recursive: true });
    renameSync(path.join(root, from), path.join(root, to));
    for (let dir = path.dirname(from); dir !== "."; dir = path.dirname(dir)) {
      const full = path.join(root, dir);
      if (!existsSync(full) || readdirSync(full).length > 0) break;
      rmdirSync(full);
    }
  }
  process.stdout.write(`${repo}: ${replaced} names in ${files} files, ${moved.size} paths moved${write ? "" : " (dry run)"}\n`);
  return 0;
}

function check(repo, root, list) {
  // Every table is read, so a row the rename would refuse fails the check too.
  names(repo);
  moves(repo);
  const rules = keeps(repo);
  let uses = 0;
  const stale = new Set();
  for (const file of sources(root)) {
    const text = read(root, file);
    if (text === undefined) continue;
    const spans = kept(rules, file, text);
    for (const match of text.matchAll(WORD)) {
      if (spans.some(([from, end]) => match.index >= from && match.index < end)) continue;
      uses += 1;
      stale.add(file);
      if (!list) continue;
      const line = text.slice(0, match.index).split("\n").length;
      process.stdout.write(`${file}:${line}\t${text.split("\n")[line - 1].trim().slice(0, 160)}\n`);
    }
  }
  const paths = new Set();
  for (const file of tracked(root).filter((one) => !HISTORY.test(one))) {
    const parts = file.split("/");
    parts.forEach((part, index) => {
      const one = parts.slice(0, index + 1).join("/") + (index < parts.length - 1 ? "/" : "");
      if (/catalog/i.test(part) && !rules.some((rule) => !rule.text && rule.paths.test(one))) paths.add(one);
    });
  }
  if (list) for (const one of [...paths].sort()) process.stdout.write(`${one}\tpath\n`);
  const total = uses + paths.size;
  process.stdout.write(`${total === 0 ? "clean" : "stale"}: ${uses} uses of catalog in ${stale.size} files, and ${paths.size} paths that say it\n`);
  return total === 0 ? 0 : 1;
}

function main([command, repo, root, ...rest]) {
  if (!["apply", "check"].includes(command) || !repo || !root) {
    process.stderr.write("usage: catalog.mjs apply <repo> <root> [--write] [--list] | check <repo> <root> [--list]\n");
    return 2;
  }
  return command === "apply" ? apply(repo, root, rest.includes("--write"), rest.includes("--list")) : check(repo, root, rest.includes("--list"));
}

process.exitCode = main(process.argv.slice(2));
