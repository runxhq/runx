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
// pattern of the paths, and what each becomes. run.yaml's two keys that said
// the word are rewritten wherever a file writes them: a skill's block becomes
// `visibility`, `category` and `tags` at the top, and a load rule's key
// becomes `registry`.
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

// The two run.yaml keys that said the word (surface.md, "The words"): a
// skill's `catalog:` block, whose fields are `visibility`, `category` and
// `tags` at the top of run.yaml, and a load rule's `catalog:`, which is
// `registry:`. Each is rewritten wherever a file writes run.yaml: as YAML, in
// a string whose lines are escaped, or a load rule as JSON.
const LISTED = /^(?:visibility|category|tags)$/;
const KEY_LINE = /^([ \t]*)catalog:[ \t]*(?:#.*)?$/;
const FLOW_LINE = /^([ \t]*)catalog:[ \t]*\{(.*)\}[ \t]*(,?)[ \t]*$/;

/** A line's indent, and the key it starts with, if any. */
function shape(line) {
  const indent = line.length - line.trimStart().length;
  const key = /^["']?([A-Za-z_][\w-]*)["']?\s*:/.exec(line.trimStart())?.[1];
  return { indent, key, blank: line.trim() === "", comment: line.trimStart().startsWith("#") };
}

/** A flow mapping's entries, split at its top-level commas. */
function entries(inner) {
  const out = [];
  let depth = 0;
  let quote = "";
  let start = 0;
  for (let at = 0; at < inner.length; at += 1) {
    const char = inner[at];
    if (quote) {
      if (char === quote && inner[at - 1] !== "\\") quote = "";
    } else if (char === '"' || char === "'") quote = char;
    else if ("[{".includes(char)) depth += 1;
    else if ("]}".includes(char)) depth -= 1;
    else if (char === "," && depth === 0) {
      out.push(inner.slice(start, at).trim());
      start = at + 1;
    }
  }
  out.push(inner.slice(start).trim());
  return out.filter(Boolean);
}

/**
 * The lines of one run.yaml text with each `catalog:` block's fields moved
 * up to the block's own indent; `held(index)` says a line a keep holds.
 */
function unblock(lines, held) {
  const out = [];
  let count = 0;
  for (let index = 0; index < lines.length; index += 1) {
    const line = lines[index];
    const flow = held(index) ? null : FLOW_LINE.exec(line);
    if (flow) {
      const fields = entries(flow[2]);
      if (fields.length > 0 && fields.every((field) => LISTED.test(shape(field).key ?? ""))) {
        out.push(...fields.map((field) => `${flow[1]}${field}${flow[3]}`));
        count += 1;
        continue;
      }
    }
    const block = held(index) ? null : KEY_LINE.exec(line);
    if (!block) {
      out.push(line);
      continue;
    }
    const indent = block[1].length;
    let end = index + 1;
    let child;
    while (end < lines.length) {
      const next = shape(lines[end]);
      if (!next.blank && next.indent <= indent) break;
      if (!next.blank && !next.comment) child ??= next;
      end += 1;
    }
    while (end > index + 1 && shape(lines[end - 1]).blank) end -= 1;
    const children = lines.slice(index + 1, end);
    const at = children.filter((one) => !shape(one).blank).map((one) => shape(one).indent);
    const step = Math.min(...at) - indent;
    const fields = children.filter((one) => !shape(one).blank && !shape(one).comment && shape(one).indent === indent + step);
    // A sequence's items may sit at its key's own indent.
    const listed = (one) => LISTED.test(shape(one).key ?? "") || one.trimStart().startsWith("- ");
    if (!child || !LISTED.test(child.key ?? "") || !(step > 0) || !fields.every(listed)) {
      out.push(line);
      continue;
    }
    out.push(...children.map((one) => (shape(one).blank ? one : one.slice(step))));
    count += 1;
    index = end - 1;
  }
  return { lines: out, count };
}

/** `text` with the two keys rewritten, outside what `spansOf` keeps. */
function rewriteKeys(text, spansOf) {
  let count = 0;
  const outside = (spans, at) => !spans.some(([from, end]) => at >= from && at < end);
  // A load rule's key, flow or block, YAML or JSON.
  let spans = spansOf(text);
  text = text.replace(/(["']?)catalog\1(\s*:\s*\{\s*["']?trust["']?\s*:|:(?:[ \t]*\n|\\n)(?:[ \t]|\\n)*trust:)/g, (whole, quote, rest, at) => {
    if (!outside(spans, at)) return whole;
    count += 1;
    return `${quote}registry${quote}${rest}`;
  });
  // A skill's block, in YAML lines.
  spans = spansOf(text);
  const starts = [];
  let offset = 0;
  for (const line of text.split("\n")) {
    starts.push(offset);
    offset += line.length + 1;
  }
  const yaml = unblock(text.split("\n"), (index) => !outside(spans, starts[index]));
  count += yaml.count;
  text = yaml.lines.join("\n");
  // And in a string whose lines are escaped: the run.yaml a test or a
  // fixture writes. A string that opens with the key starts its first line.
  spans = spansOf(text);
  offset = 0;
  const escaped = text.split("\n").map((line) => {
    const at = offset;
    offset += line.length + 1;
    if (!/catalog:/.test(line) || !line.includes("\\n") || !outside(spans, at)) return line;
    const parts = line.split("\\n");
    const opened = /^(.*")([ \t]*catalog:.*)$/.exec(parts[0]);
    if (opened) parts.splice(0, 1, opened[1], opened[2]);
    const done = unblock(parts, () => false);
    if (done.count === 0) return line;
    count += done.count;
    if (opened) done.lines.splice(0, 2, done.lines[0] + done.lines[1]);
    return done.lines.join("\\n");
  });
  // And in a list of quoted lines, one per run.yaml line, that a test joins.
  const quoted = /^(\s*)(["'`])(.*)\2(,?)\s*$/;
  const lines = escaped;
  spans = spansOf(lines.join("\n"));
  const lineStarts = [];
  offset = 0;
  for (const line of lines) {
    lineStarts.push(offset);
    offset += line.length + 1;
  }
  const out = [];
  for (let index = 0; index < lines.length; ) {
    const first = outside(spans, lineStarts[index]) ? quoted.exec(lines[index]) : null;
    if (!first) {
      out.push(lines[index]);
      index += 1;
      continue;
    }
    let end = index;
    while (end < lines.length && quoted.exec(lines[end])?.[2] === first[2]) end += 1;
    const inner = lines.slice(index, end).map((line) => quoted.exec(line)[3]);
    const done = unblock(inner, () => false);
    if (done.count === 0) out.push(...lines.slice(index, end));
    else {
      count += done.count;
      out.push(...done.lines.map((line) => `${first[1]}${first[2]}${line}${first[2]}${first[4]}`));
    }
    index = end;
  }
  // And a block written inline, inside a mapping on one line.
  text = out.join("\n");
  spans = spansOf(text);
  text = text.replace(/(["']?)catalog\1\s*:\s*\{([^{}\n]*)\}/g, (whole, quote, inner, at) => {
    const fields = entries(inner);
    if (!outside(spans, at) || fields.length === 0 || !fields.every((field) => LISTED.test(shape(field).key ?? ""))) return whole;
    count += 1;
    return fields.join(", ");
  });
  return { text, count };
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
    // The keys first, so a row renaming the word in a file never takes a key.
    const keyed = rewriteKeys(text, (now) => kept(rules, file, now));
    let count = keyed.count;
    const spans = kept(rules, file, keyed.text);
    const out = map.size === 0 ? keyed.text : keyed.text.replace(TOKEN, (token, at) => {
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
