/* What runx says carries at most `code` and **bold** in a line, as a reply does: drawn as such wherever its words
   are, never as markup of the app's own. */
import type { ComponentChildren } from "preact";

const MARKS = /(`[^`\n]+`|\*\*[^*\n]+\*\*)/;

/** A line of runx's words, its `code` and **bold** drawn. */
export const inline = (text: string): ComponentChildren[] => text.split(MARKS).map((part) => (part.length > 2 && part.startsWith("`") && part.endsWith("`") ? <code>{part.slice(1, -1)}</code>
  : part.length > 4 && part.startsWith("**") && part.endsWith("**") ? <b>{part.slice(2, -2)}</b> : part));

/** The same words where only text goes, such as a title: the marks left out. */
export const plain = (text: string) => text.replace(/`([^`\n]+)`|\*\*([^*\n]+)\*\*/g, (_, code: string | undefined, bold: string | undefined) => code ?? bold ?? "");
