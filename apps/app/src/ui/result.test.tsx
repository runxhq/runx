import { signal } from "@preact/signals";
import { render } from "preact-render-to-string";
import { describe, expect, it } from "vitest";

import { AppContext, RunxContext, type App, type Runx } from "../store/app.js";
import { glanceOf, isWords, labelOf, partsOf, ResultReader, tableOf } from "./result.js";

/** A result as the reader draws it, in a workspace whose one loop is outreach. */
function drawn(value: unknown, how: { readonly asCame?: boolean; readonly anchored?: boolean; readonly workspace?: string } = {}) {
  const app = { now: signal(Date.parse("2026-11-30T03:00:00Z")) } as unknown as App;
  const runx = { loopAt: (_workspace: string, name: string) => (name === "outreach" ? {} : undefined), hrefOf: (workspace: string, name: string) => `#loop/${workspace}/${name}` } as unknown as Runx;
  return render(<AppContext.Provider value={app}><RunxContext.Provider value={runx}><ResultReader value={value} workspace="ws_1" {...how} /></RunxContext.Provider></AppContext.Provider>);
}
const DIGEST = `sha256:${"4c1d".repeat(16)}`;

describe("a result read by its shape", () => {
  it("tells words from a name, an id or a path, and labels a field by its name", () => {
    expect(isWords("Run it once a week.")).toBe(true);
    expect(["reflect/cause/ab33", "sha256:4c1d", "2026-11-29", "failed_step", "", 3, null].some(isWords)).toBe(false);
    // Long text in a script that writes no spaces is words too.
    expect(isWords("毎晩その日の実行を読み、うまくいかなかったことを一つずつ確かめる。")).toBe(true);
    expect(labelOf("read_to_end")).toBe("Read to end");
    expect(labelOf("failed_step|agent|a query is <n> bytes")).toBe("failed_step|agent|a query is <n> bytes");
  });

  it("says a closed row by its item's fields in the order recorded, as runx's own line of a result does", () => {
    // Its fields in their order, whatever each holds: no text is put before another, and a list is how many it holds.
    expect(glanceOf({ verdict: "Rejected", file: "Quarterly report.md", findings: [1, 2], note: "" })).toEqual({ says: [["verdict", "Rejected"], ["file", "Quarterly report.md"], ["findings", { count: 2 }]] });
    // After its own come those of each item it holds directly, so a check says whether it was met; never deeper.
    expect(glanceOf({ check: "support_answers", finding: { met: true, summary: "Every thread was answered.", cites: { run: "run_a_1" } } }))
      .toEqual({ says: [["check", "support_answers"], ["met", true], ["summary", "Every thread was answered."]] });
    expect(glanceOf({ reader: "nightly", mark: { version: 2, reported: { headline: "An earlier night's headline." } } })).toEqual({ says: [["reader", "nightly"], ["version", 2]] });
    // An item that holds a change says what it adds and takes, and its fields still in their own order.
    expect(glanceOf({ subject: "outreach/openings", proposal: { title: "Open with a fact", rationale: "You declined three.", files: [{ path: "loops/outreach.yaml", diff: "@@ -1,1 +1,2 @@\n-a\n+b\n+c" }] } }))
      .toEqual({ diff: { add: 2, del: 1 }, says: [["subject", "outreach/openings"], ["title", "Open with a fact"], ["rationale", "You declined three."], ["files", { count: 1 }]] });
    // A plain value among a list's items says itself, and a list how many it holds, none included.
    expect(glanceOf("a line")).toEqual({ says: [["", "a line"]] });
    expect(glanceOf([3, 4])).toEqual({ says: [["", { count: 2 }]] });
    expect(glanceOf([])).toEqual({ says: [["", { count: 0 }]] });
    expect(glanceOf({})).toEqual({ says: [] });
  });

  it("reads files as a change only where each reads as one, and never trips on one that doesn't", () => {
    // A file with no diff beside one with its diff is still part of the change.
    expect(glanceOf({ files: [{ path: "a", diff: "@@ -0,0 +1,1 @@\n+a" }, { path: "b", diff: null }] }).diff).toEqual({ add: 1, del: 0 });
    // A diff that isn't text makes it an item's list like any other, drawn as one.
    const odd = { files: [{ path: "a", diff: "@@ -0,0 +1,1 @@\n+a" }, { path: "b", diff: 7 }] };
    expect(glanceOf(odd)).toEqual({ says: [["files", { count: 2 }]] });
    expect(drawn(odd)).toContain("<th>Path</th><th>Diff</th>");
    // A change of very many files draws its first, and says how many there are.
    const many = drawn({ files: Array.from({ length: 101 }, (_, n) => ({ path: `f${n}`, diff: "@@ -0,0 +1,1 @@\n+a" })) });
    expect(many.split('class="fn"').length - 1).toBe(100);
    expect(many).toContain("Show 1 more of 101");
  });

  it("leaves nothing out: every field keeps its name, what's empty is named, and what a changed file carries is read", () => {
    const both = drawn({ findings: [], note: "All done" });
    expect(both).toContain("All done");
    expect(both).toContain("Nothing in Findings");
    expect(drawn({})).toContain(">Nothing<");
    expect(drawn([])).toContain(">Nothing<");
    // A result that holds one thing reads as it under its name, never without it.
    expect(drawn({ stderr: "it failed" })).toContain("<h4>Stderr</h4>");
    expect(drawn({ report: { headline: "All quiet." } })).toContain("<h4>Report</h4>");
    expect(drawn({ rows: [{ a: 1 }, { a: 2 }] })).toContain("<span>Rows</span><b>2</b>");
    // A list among a list's items says how many it holds, none included.
    expect(drawn([[], [1]])).toContain('<span class="rd-says"><span><i>0</i></span></span>');
    const changed = drawn({ title: "Add a logo", files: [{ path: "logo.png", diff: "Binary files a/logo.png and b/logo.png differ", before_digest: null, after_digest: DIGEST }, { path: "a.txt", diff: "@@ -0,0 +1,1 @@\n+a" }] });
    expect(changed).toContain("Binary files a/logo.png and b/logo.png differ");
    expect(changed).toContain("After digest");
    expect(changed).toContain(`title="${DIGEST}"`);
    expect(changed).toContain("Nothing in Before digest");
    // A title that isn't text isn't the card's to draw: it stays a field of the item.
    expect(drawn({ title: 42, files: [{ path: "a.txt", diff: "@@ -0,0 +1,1 @@\n+a" }] })).toContain("<dt>Title</dt>");
  });

  it("keeps a row's head one button: an address in it is read there, and followed from the item once it's open", () => {
    const closed = drawn({ cited: [{ source: "runx://runs/ws_2/run_b", notes: ["more info"] }, { source: "runx://loops/outreach", notes: ["and this"] }] });
    expect(closed).toContain("runx://runs/ws_2/run_b");
    expect(closed).not.toContain("<a ");
    // Read as an item's own, an address leads to what it names, in the workspace it names.
    const open = drawn({ source: "runx://runs/ws_2/run_b", loop: "runx://loops/ws_2/outreach", gone: "runx://loops/billing" });
    expect(open).toContain('href="#run/ws_2/run_b"');
    expect(open).toContain('href="#loop/ws_2/outreach"');
    expect(open).not.toContain("billing\"");
  });

  it("draws the first of a long list, and says how many there are", () => {
    const long = drawn({ items: Array(64000).fill(0) });
    expect(long.split("<li").length - 1).toBe(100);
    expect(long).toContain("Show 100 more of 64000");
  });

  it("sets what came as it came: every name and value exactly as recorded, and nothing a link", () => {
    const exact = drawn({ expected_version: 2, package_digest: DIGEST, ok: true, at: "2026-11-30T02:00:00Z", from: "runx://runs/ws_2/run_b" }, { asCame: true, workspace: "" });
    for (const whole of ["expected_version", "package_digest", DIGEST, "true", "2026-11-30T02:00:00Z", "runx://runs/ws_2/run_b"]) expect(exact).toContain(whole);
    expect(exact).not.toContain("<a ");
    // What wraps a value keeps its name, and a value that holds nothing is written as what it is: no two approvals
    // that differ read the same.
    expect(drawn({ recipients: [{ email: "a@example.org" }] }, { asCame: true })).toContain("<span>recipients</span><b>1</b>");
    const empties = [null, "", [], {}].map((v) => drawn({ binding: { v } }, { asCame: true }));
    expect(new Set(empties).size).toBe(4);
    for (const [index, literal] of ["null", "&quot;&quot;", "[]", "{}"].entries()) expect(empties[index]).toContain(`<code>${literal}</code>`);
    // Text a call returned keeps its lines and its indentation, at length and in a list.
    expect(drawn({ stderr: "failed:\n    detail" }, { asCame: true })).toContain('<pre class="rd-text">failed:\n    detail</pre>');
    expect(drawn({ lines: ["first\n    second", "third line"] }, { asCame: true })).toContain('<span class="rd-came">first\n    second</span>');
  });

  it("reads a few plain items of the same few fields as a table, and nothing wider, wordier or lone", () => {
    const days = [[null, { at: "2026-10-30", value: 1 }], [null, { at: "2026-10-31", value: 2 }]] as const;
    expect(tableOf(days)).toMatchObject({ keyed: false, columns: ["at", "value"] });
    expect(tableOf([["mrr", { count: 3, first: "2026-11-28" }], ["seats", { count: 1, last: "2026-11-29" }]])).toMatchObject({ keyed: true, columns: ["count", "first", "last"] });
    expect(tableOf([days[0]])).toBeNull();
    expect(tableOf([[null, { a: 1, b: 2, c: 3, d: 4, e: 5, f: 6, g: 7 }], [null, { a: 1 }]])).toBeNull();
    expect(tableOf([[null, { at: "x", holds: ["y"] }], [null, { at: "z" }]])).toBeNull();
    expect(tableOf([[null, { text: "w".repeat(81) }], [null, { text: "short" }]])).toBeNull();
    // A field an item doesn't have is an empty cell, whatever its name: never something every object answers to.
    expect(drawn([{ x: 1 }, { constructor: "named" }])).not.toContain("native code");
  });

  it("lists the parts a result holds, each by its name, how many and an id of its own", () => {
    expect(partsOf({ said: "Done.", as_of: "2026-11-29", window: { runs: 41 }, findings: [{}, {}], unread: [] })).toEqual([
      { name: "window", label: "Window", count: null, id: "result-window" },
      { name: "findings", label: "Findings", count: 2, id: "result-findings" },
    ]);
    expect(partsOf("Done.")).toEqual([]);
    // Names that would read as one id each keep their own, whatever order they come in.
    for (const names of [["a b", "a-b"], ["a-b-2", "a b", "a-b"]]) expect(new Set(partsOf(Object.fromEntries(names.map((name) => [name, [1]]))).map((part) => part.id)).size).toBe(names.length);
  });
});
