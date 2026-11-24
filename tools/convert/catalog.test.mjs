import assert from "node:assert/strict";
import { execFileSync, spawnSync } from "node:child_process";
import { existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import path from "node:path";
import { test } from "node:test";

const CATALOG = new URL("./catalog.mjs", import.meta.url).pathname;

/** A folder of the given files, removed when the test ends; a git work tree when `git` is set. */
function folder(t, files, git = false) {
  const root = mkdtempSync(path.join(tmpdir(), "runx-catalog-"));
  t.after(() => rmSync(root, { recursive: true, force: true }));
  if (git) execFileSync("git", ["init", "--quiet", root]);
  for (const [file, text] of Object.entries(files)) {
    mkdirSync(path.dirname(path.join(root, file)), { recursive: true });
    writeFileSync(path.join(root, file), text);
  }
  return root;
}

/** The three tables, each with its header, holding the given rows. */
function tables(t, { names = [], moves = [], keeps = [] }) {
  const table = (header, rows) => `${[header, ...rows].join("\n")}\n`;
  return folder(t, {
    "catalog-names.tsv": table("repo\tfiles\tname\tbecomes\twhy", names),
    "catalog-moves.tsv": table("repo\tfrom\tto\twhy", moves),
    "catalog-keeps.tsv": table("repo\tpaths\ttext\twhy", keeps),
  });
}

function run(tablesAt, ...args) {
  const ran = spawnSync(process.execPath, [CATALOG, ...args], { encoding: "utf8", env: { ...process.env, RUNX_CATALOG_TABLES: tablesAt } });
  return { status: ran.status, out: ran.stdout + ran.stderr };
}

const read = (root, file) => readFileSync(path.join(root, file), "utf8");

test("apply renames whole names, a file's own row over every file's, and never inside a keep", (t) => {
  const root = folder(t, {
    "src/tools.rs": "use crate::tool_catalogs::search;\nlet catalog = list();\n",
    "src/other.rs": "let catalog = list(); // tool_catalogs_extra stays: it is another name\n",
    "skill/run.yaml": "catalog:\n  visibility: public\n",
  }, true);
  const at = tables(t, {
    names: ["oss\t*\ttool_catalogs\ttools\tthe tools", "oss\tsrc/tools.rs\tcatalog\tlisted\tthat file's listing", "oss\t*\tcatalog\tregistry\tevery other file"],
    keeps: ["oss\t.\tcatalog:(?=\\s*\\n\\s*visibility)\tstep 7's key"],
  });
  assert.equal(run(at, "apply", "oss", root, "--write").status, 0);
  assert.equal(read(root, "src/tools.rs"), "use crate::tools::search;\nlet listed = list();\n");
  assert.equal(read(root, "src/other.rs"), "let registry = list(); // tool_catalogs_extra stays: it is another name\n");
  assert.equal(read(root, "skill/run.yaml"), "catalog:\n  visibility: public\n");
});

test("apply moves each segment a row renames and each path a move names, and refuses to land on a file", (t) => {
  const root = folder(t, {
    "src/tool_catalogs/search.rs": "// search\n",
    "skills/a/references/catalog.md": "---\n---\n",
  }, true);
  const at = tables(t, {
    names: ["oss\t*\ttool_catalogs\ttools\tthe tools"],
    moves: ["oss\t(^|/)references/catalog\\.md$\t$1references/presentation.md\tthe presentation"],
  });
  assert.equal(run(at, "apply", "oss", root, "--write").status, 0);
  assert.ok(existsSync(path.join(root, "src/tools/search.rs")));
  assert.ok(!existsSync(path.join(root, "src/tool_catalogs")));
  assert.ok(existsSync(path.join(root, "skills/a/references/presentation.md")));

  const taken = folder(t, { "a/catalog.md": "", "a/presentation.md": "" }, true);
  const refused = run(tables(t, { moves: ["oss\t^a/catalog\\.md$\ta/presentation.md\tthe presentation"] }), "apply", "oss", taken, "--write");
  assert.equal(refused.status, 1);
  assert.match(refused.out, /would move onto files that exist/);
  assert.ok(existsSync(path.join(taken, "a/catalog.md")));
});

test("check fails on the word and on a path that says it, but not where a keep holds it or in history", (t) => {
  const root = folder(t, {
    "docs/guide.md": "Browse the catalog.\n",
    "src/catalog_view.ts": "export {};\n",
    "skill/run.yaml": "catalog:\n  visibility: public\n",
    "release/notes/0.11.0.md": "The catalog grew.\n",
  }, true);
  const at = tables(t, { keeps: ["oss\t.\tcatalog:(?=\\s*\\n\\s*visibility)\tstep 7's key"] });
  const stale = run(at, "check", "oss", root, "--list");
  assert.equal(stale.status, 1);
  assert.match(stale.out, /docs\/guide\.md:1\tBrowse the catalog\./);
  assert.match(stale.out, /src\/catalog_view\.ts\tpath/);
  assert.doesNotMatch(stale.out, /run\.yaml|release\/notes/);
  assert.match(stale.out, /stale: 1 uses of catalog in 1 files, and 1 paths that say it/);

  const kept = tables(t, { keeps: ["oss\t.\tcatalog:(?=\\s*\\n\\s*visibility)\tstep 7's key", "oss\t^docs/guide\\.md$\t\ta guide kept whole", "oss\t^src/catalog_view\\.ts$\t\ta file kept whole"] });
  const clean = run(kept, "check", "oss", root);
  assert.equal(clean.status, 0, clean.out);
  assert.match(clean.out, /^clean: 0 uses/);
});

test("a row with no reason, or a name that becomes itself, is refused", (t) => {
  const root = folder(t, { "a.md": "x\n" }, true);
  assert.match(run(tables(t, { names: ["oss\t*\tcatalog\tregistry\t"] }), "check", "oss", root).out, /gives no reason/);
  assert.match(run(tables(t, { names: ["oss\t*\tcatalog\tcatalog\tsame"] }), "apply", "oss", root).out, /becomes itself/);
});
