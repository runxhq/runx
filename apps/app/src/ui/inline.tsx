/* What runx says carries at most `code` and **bold** in a line, and at length paragraphs, lists and fenced commands as
   well: drawn as such wherever its words are, a row, the window, a run's page or a reply, never as markup of the
   app's own. */
import type { ComponentChildren } from "preact";

const MARKS = /(`[^`\n]+`|\*\*[^*\n]+\*\*)/;

/** A line of runx's words, its `code` and **bold** drawn, and `code` within **bold** too. */
export const inline = (text: string): ComponentChildren[] => text.split(MARKS).map((part) => (part.length > 2 && part.startsWith("`") && part.endsWith("`") ? <code>{part.slice(1, -1)}</code>
  : part.length > 4 && part.startsWith("**") && part.endsWith("**") ? <b>{inline(part.slice(2, -2))}</b> : part));

/** What runx said at length, a reply or what its model wrote: paragraphs, lists, **bold** and `code`, which is all it
    carries, and a command set apart between ``` fences. Never markup of its own. A fence closes at a line of backticks
    alone, so one a model closed with fewer still ends. */
export function Said({ text }: { readonly text: string }) {
  // Lines gather into paragraphs, and lines that start as a list's do into lists; a blank line ends either.
  const blocks: ({ readonly list?: "ul" | "ol"; readonly code?: true; readonly lines: string[] })[] = [];
  let fenced = false;
  for (const line of text.trim().split("\n")) {
    if (fenced) { if (/^\s*`+\s*$/.test(line)) fenced = false; else blocks.at(-1)!.lines.push(line); continue; }
    if (/^\s*```/.test(line)) { fenced = true; blocks.push({ code: true, lines: [] }); continue; }
    const item = /^\s*(?:([-*])|\d+[.)])\s+(.*)$/.exec(line), list = item ? (item[1] ? "ul" : "ol") : undefined, last = blocks.at(-1);
    if (!line.trim()) blocks.push({ lines: [] });
    else if (last && !last.code && last.list === list && (list || last.lines.length || !blocks.at(-2))) last.lines.push(item ? item[2] : line);
    else blocks.push({ list, lines: [item ? item[2] : line] });
  }
  return <div class="t-says">{blocks.filter((block) => block.lines.length).map((block) => {
    if (block.code) return <pre><code>{block.lines.join("\n")}</code></pre>;
    if (block.list) { const items = block.lines.map((line) => <li>{inline(line)}</li>); return block.list === "ul" ? <ul>{items}</ul> : <ol>{items}</ol>; }
    return <p>{block.lines.flatMap((line, i) => (i ? [<br />, ...inline(line)] : inline(line)))}</p>;
  })}</div>;
}

/** The same words where only text goes, such as a title: the marks left out. */
export const plain = (text: string): string => text.replace(/`([^`\n]+)`|\*\*([^*\n]+)\*\*/g, (_, code: string | undefined, bold: string | undefined) => code ?? (bold === undefined ? "" : plain(bold)));
