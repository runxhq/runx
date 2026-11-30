/* Files changed, each with its diff: the one drawing of a change, for a request that asks to make it and for a result
   that holds one. */
import type { ComponentChildren } from "preact";
import { useState } from "preact/hooks";

/** What a long list draws at first, and each time more of it is asked for: a result or a change may hold thousands
    of items, and a page that drew them all at once would stand still. */
const SHOWN = 100;
export function useShown<T>(all: readonly T[]): readonly [readonly T[], ComponentChildren] {
  const [shown, setShown] = useState(SHOWN), left = all.length - shown;
  return [all.slice(0, shown), left > 0 ? <button type="button" class="rd-more" onClick={() => setShown(shown + SHOWN)}>{`Show ${Math.min(SHOWN, left)} more of ${all.length}`}</button> : null];
}

/** A change's diff, as hunks of lines with their signs, and its counts: from its lines, else its headers. A diff
    with no hunk in it says something else, that a binary file differs: `said` is its lines, as they are. */
export function diffLines(diff = "") {
  const hunks: { at: string; lines: [string, string][] }[] = [];
  for (const line of diff.split("\n")) {
    if (line.startsWith("@@")) hunks.push({ at: line, lines: [] });
    else if (hunks.length && line) hunks.at(-1)!.lines.push([line[0], line.slice(1)]);
  }
  const header = /^@@ -\d+(?:,(\d+))? \+\d+(?:,(\d+))? @@/;
  const counted = hunks.flatMap((hunk) => hunk.lines);
  const add = counted.length ? counted.filter(([s]) => s === "+").length : hunks.reduce((n, hunk) => n + Number(header.exec(hunk.at)?.[2] ?? 0), 0);
  const del = counted.length ? counted.filter(([s]) => s === "-").length : hunks.reduce((n, hunk) => n + Number(header.exec(hunk.at)?.[1] ?? 0), 0);
  return { hunks: hunks.filter((hunk) => hunk.lines.length), add, del, said: hunks.length ? [] : diff.split("\n").filter((line) => line.trim()) };
}

/** A change as its card: what it's called and where it lands, each file with what it adds and takes, then each
    file's lines. One of very many files draws its first, and more as they're asked for. */
export function ChangeCard({ title, where, files }: { readonly title?: string; readonly where?: ComponentChildren; readonly files: readonly { readonly path: string; readonly diff?: string | null }[] }) {
  const [shown, more] = useShown(files), read = shown.map((file) => ({ path: file.path, ...diffLines(file.diff ?? "") }));
  return <div class="code">
    {title || where ? <header><b>{title}</b><div>{where}</div></header> : null}
    <ul class="files">{read.map((f) => <li><code>{f.path}</code><span class="add">{`+${f.add}`}</span><span class="del">{`−${f.del}`}</span></li>)}</ul>
    {read.filter((f) => f.hunks.length || f.said.length).map((f) => <div class="file"><div class="fn">{f.path}</div>
      {f.hunks.map((hunk) => [<div class="at">{hunk.at}</div>, hunk.lines.map(([sign, line]) => <div class={`ln ${sign === "+" ? "add" : sign === "-" ? "del" : ""}`}><i>{sign}</i>{line}</div>)])}
      {f.said.map((line) => <div class="ln">{line}</div>)}
    </div>)}
    {more ? <div class="file more">{more}</div> : null}
  </div>;
}
