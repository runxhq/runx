import { existsSync, readdirSync, readFileSync } from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { bundledCoreSkills } from "../classify-ci-changes.mjs";

export const workspaceRoot = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "../..");
const skillsRoot = path.join(workspaceRoot, "skills");
const coreSkills = new Set(bundledCoreSkills());
const entryPath = path.join(workspaceRoot, "scripts/check-runtime-architecture-boundaries.mjs");
const moduleRoot = path.join(workspaceRoot, "scripts/runtime-architecture");

export function isArchitectureCheckFile(filePath) {
  return filePath === entryPath || filePath.startsWith(`${moduleRoot}${path.sep}`);
}

export function rustFiles(root) {
  const absoluteRoot = path.join(workspaceRoot, root);
  if (!existsSync(absoluteRoot)) {
    return [];
  }
  return walk(absoluteRoot).filter((filePath) => filePath.endsWith(".rs"));
}

// `source` less what is built only for its tests: each thing `#[cfg(test)]`
// marks, wherever it stands and whatever it is, cut from the mark to its end.
export function productionRustSource(source) {
  let production = "";
  let from = 0;
  for (const item of testItems(source)) {
    production += source.slice(from, item.start);
    from = item.end;
  }
  return production + source.slice(from);
}

// The Rust files under `root` that are built into what runx ships: each one
// but a crate's tests and a module declared under `#[cfg(test)]`, with every
// file beneath it.
export function productionRustFiles(root) {
  const testModules = testModuleFiles();
  return rustFiles(root).filter((filePath) => {
    if (relative(filePath).split(path.sep)[2] === "tests") return false;
    return !testModules.some(({ file, below }) => filePath === file || (below !== undefined && filePath.startsWith(below)));
  });
}

let testModulesFound;

function testModuleFiles() {
  testModulesFound ??= rustFiles("crates").flatMap((filePath) => {
    const source = readFileSync(filePath, "utf8");
    const own = ["mod.rs", "lib.rs", "main.rs"].includes(path.basename(filePath))
      ? path.dirname(filePath)
      : filePath.slice(0, -".rs".length);
    return testItems(source).flatMap((item) => {
      const declared = /^mod\s+([A-Za-z_][A-Za-z0-9_]*)\s*([;{])/u.exec(item.word);
      if (!declared) return [];
      // A module given its file by `#[path]` is that file, named from the
      // declaring file's directory.
      const given = /#\[path\s*=\s*"([^"]+)"\]/u.exec(item.attributes)?.[1];
      if (given !== undefined) return [{ file: path.join(path.dirname(filePath), given), below: undefined }];
      const below = path.join(own, declared[1]);
      // A module declared with `;` is a file of its own; one written in place
      // has only the files of the modules it declares beneath it.
      const file = declared[2] === ";"
        ? [`${below}.rs`, path.join(below, "mod.rs")].find((candidate) => existsSync(candidate))
        : undefined;
      return [{ file, below: `${below}${path.sep}` }];
    });
  });
  return testModulesFound;
}

// Each thing `#[cfg(test)]` marks in `source`: `start` at the mark, `end`
// past the thing it stands on, `attributes`, the others it carries, and
// `word`, the code it begins with. An item
// (a module, a function, an `impl`, a `use`) ends at its `;` or its body's
// closing brace; a variant, a field or a match arm at its comma or where its
// enclosing block closes.
function testItems(source) {
  const code = codeIn(source);
  const items = [];
  for (const mark of source.matchAll(/#\[cfg\(test\)\]/gu)) {
    const start = mark.index;
    if (!code[start] || (items.length > 0 && start < items.at(-1).end)) continue;
    const begins = thingAfter(source, code, start + mark[0].length);
    const word = source.slice(begins, begins + 200).replace(/^pub(?:\([^)]*\))?\s+/u, "");
    const isItem = /^(?:mod|fn|async|unsafe|const|static|impl|use|extern|struct|enum|union|type|trait|macro_rules!)\b/u.test(word);
    const attributes = source.slice(start + mark[0].length, begins);
    items.push({ start, end: endOf(source, code, begins, isItem), attributes, word });
  }
  return items;
}

// Where the thing after an attribute begins: past spaces, comments and the
// other attributes it carries.
function thingAfter(source, code, at) {
  let index = at;
  for (;;) {
    while (index < source.length && (!code[index] || /\s/u.test(source[index]))) index += 1;
    if (source[index] !== "#") return index;
    index += source[index + 1] === "!" ? 2 : 1;
    let depth = 0;
    do {
      if (code[index] && source[index] === "[") depth += 1;
      if (code[index] && source[index] === "]") depth -= 1;
      index += 1;
    } while (depth > 0 && index < source.length);
  }
}

function endOf(source, code, at, isItem) {
  let depth = 0;
  // The generic arguments open: a comma inside `HashMap<K, V>` ends nothing.
  // rustfmt writes a generic `<` against the name it follows, and a
  // comparison with a space either side.
  let generics = 0;
  for (let index = at; index < source.length; index += 1) {
    if (!code[index]) continue;
    const here = source[index];
    const before = source[index - 1] ?? "";
    if ("([{".includes(here)) depth += 1;
    else if (")]}".includes(here)) {
      depth -= 1;
      // The block it stands in closes: it was the last thing there.
      if (depth < 0) return index;
      if (depth === 0 && here === "}") {
        // A match arm's pattern is followed by its body.
        if (isItem || !/^\s*=>/u.test(source.slice(index + 1, index + 40))) return index + 1;
      }
    } else if (here === "<" && /[\p{L}\p{N}_:]/u.test(before)) {
      generics += 1;
    } else if (here === ">" && generics > 0 && before !== "-" && before !== "=") {
      generics -= 1;
    } else if (depth === 0 && (here === ";" || (!isItem && generics === 0 && here === ","))) {
      return index + 1;
    }
  }
  return source.length;
}

// A 1 for each character of `source` that is code, and a 0 for each in a
// comment, a string or a character literal, so a brace or a mark there is
// never read as one.
function codeIn(source) {
  const code = new Uint8Array(source.length);
  const rawString = /(?:br|cr|r)(#*)"/uy;
  const character = /'(?:\\(?:x[0-9a-fA-F]{2}|u\{[0-9a-fA-F]{1,6}\}|[^])|[^\\'\n\r\t])'/uy;
  let index = 0;
  while (index < source.length) {
    if (source.startsWith("//", index)) {
      const end = source.indexOf("\n", index);
      index = end < 0 ? source.length : end;
      continue;
    }
    if (source.startsWith("/*", index)) {
      let depth = 0;
      do {
        if (source.startsWith("/*", index)) {
          depth += 1;
          index += 2;
        } else if (source.startsWith("*/", index)) {
          depth -= 1;
          index += 2;
        } else {
          index += 1;
        }
      } while (depth > 0 && index < source.length);
      continue;
    }
    const here = source[index];
    let raw = null;
    if ((here === "r" || here === "b" || here === "c") && !(index > 0 && /[\p{L}\p{N}_]/u.test(source[index - 1]))) {
      rawString.lastIndex = index;
      raw = rawString.exec(source);
    }
    if (raw) {
      const close = `"${raw[1]}`;
      const end = source.indexOf(close, index + raw[0].length);
      index = end < 0 ? source.length : end + close.length;
      continue;
    }
    if (here === '"') {
      index += 1;
      while (index < source.length && source[index] !== '"') index += source[index] === "\\" ? 2 : 1;
      index += 1;
      continue;
    }
    if (here === "'") {
      character.lastIndex = index;
      const literal = character.exec(source);
      if (literal) {
        index += literal[0].length;
        continue;
      }
    }
    code[index] = 1;
    index += 1;
  }
  return code;
}

export function skillProductionFiles() {
  const skillRoot = path.join(workspaceRoot, "skills");
  if (!existsSync(skillRoot)) return [];
  const extensions = new Set([".js", ".mjs", ".cjs", ".ts"]);
  return walk(skillRoot).filter((filePath) => {
    if (!extensions.has(path.extname(filePath))) return false;
    const segments = filePath.split(path.sep);
    if (segments.some((segment) => ["fixtures", "test", ".runx"].includes(segment))) return false;
    return !/\.(?:test|spec)\.(?:js|mjs|cjs|ts)$/u.test(filePath);
  });
}

export function walk(directory) {
  const entries = readdirSync(directory, { withFileTypes: true });
  const files = [];
  for (const entry of entries) {
    // Only bundled skills belong to the CLI's architecture gate.
    if (directory === skillsRoot && !coreSkills.has(entry.name)) continue;
    if (entry.name === "target") {
      continue;
    }
    const entryPath = path.join(directory, entry.name);
    if (entry.isDirectory()) {
      files.push(...walk(entryPath));
    } else if (entry.isFile()) {
      files.push(entryPath);
    }
  }
  return files;
}

export function countMatches(source, pattern) {
  return [...source.matchAll(pattern)].length;
}

export function splitIdentifierParts(token) {
  return token
    .replace(/([a-z0-9])([A-Z])/gu, "$1_$2")
    .replace(/([A-Z]+)([A-Z][a-z])/gu, "$1_$2")
    .toLowerCase()
    .split(/_+/u)
    .filter(Boolean);
}

export function escapeRegExp(value) {
  return value.replace(/[.*+?^${}()|[\]\\]/gu, "\\$&");
}

export function relative(filePath) {
  return path.relative(workspaceRoot, filePath);
}
