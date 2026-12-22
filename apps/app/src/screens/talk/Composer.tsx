/* The composer: the one box wherever the person tells runx something, whether runx itself or one of its loops. It is
   the message command's form with its text drawn as a box that grows with what's typed: Enter sends, Shift+Enter
   starts a line. Ordinary text sends even when it matches a command. The arrows select commands, and a typed @ opens
   loop selection. While a run answers, the send button stops that run. */
import type { ComponentChildren } from "preact";
import { useEffect, useRef, useState } from "preact/hooks";

import { Control, useForm, type FieldProps } from "../../forms/Form.js";
import type { Schema } from "../../forms/schema.js";
import { useApp, useCore, useTool } from "../../store/app.js";
import { found, type Entry } from "../../ui/entries.js";
import { Icon } from "../../ui/icons.js";
import { modelFor, modelState } from "../Settings.js";

type Props = {
  readonly workspace: string;
  /** The loop the words go to: the workspace's conversation, or a loop of its own. */
  readonly loop: string;
  /** The run the person is looking at as they say the words, which goes with them. */
  readonly run?: string;
  readonly placeholder: string;
  /** What's over the words: the loop they're about. */
  readonly over?: ComponentChildren;
  /** Who answers, where the box's place doesn't say. */
  readonly who?: ComponentChildren;
  /** What runx does at once that the words typed may find. */
  readonly entries?: readonly Entry[];
  /** The run answering now, which the send button stops while nothing is typed. */
  readonly answering?: string;
  readonly focus?: boolean;
  /** Esc, with nothing typed. */
  readonly leave?: () => void;
  /** Once runx has taken what was said: what was said with it, such as the loop it was about, goes with it. */
  readonly sent?: () => void;
  /** The words on their way to runx, and null once it has them or has refused them. A screen that draws what's said
      draws these in its place meanwhile, so the box is clear for the next thing at once; refused, they're back in the
      box with why. */
  readonly saying?: (words: string | null) => void;
  /** The view that draws what's said: the words are sent once it holds them, whatever else is still being read. */
  readonly shownIn: string;
};

/** The box, once runx serves the message command it's the form of: there's no telling runx anything before. */
export function Composer(props: Props) {
  const tool = useTool("loop_message");
  return tool ? <Box {...props} tool={tool} /> : null;
}

export function StopReply({ workspace, answering, busy }: { workspace: string; answering: string; busy?: boolean }) {
  const { commands } = useApp();
  return <button type="button" class="c-send stop" aria-label="Stop the run answering" disabled={busy}
    onClick={() => { void commands.run("run_close", { workspace, run: answering }); }}><i /></button>;
}

function Box({ workspace, loop, run, placeholder, over, who, entries = [], answering, focus, leave, sent, saying, shownIn, tool }: Props & { readonly tool: Schema }) {
  const { commands, now } = useApp(), { settings } = useCore(), box = useRef<HTMLTextAreaElement>(null), [at, setAt] = useState<number | null>(null);
  const blank = { workspace, loop, ...(run ? { run } : {}), text: "" };
  // The box is the form's own text field, drawn as this form draws it.
  const form = useForm(tool, blank, { "/workspace": { hidden: true }, "/loop": { hidden: true }, "/run": { hidden: true }, "/text": { render: (field) => words(field) } });
  const text = String(form.value.text ?? ""), typed = text.trim(), offers = found(entries, typed);
  const pick = Math.min(at ?? (typed.startsWith("@") ? 0 : offers.length), offers.length);
  const clear = () => { form.reset(blank); setAt(null); };
  // What's sent is done once the screen holds it: the words leave the box as runx's own record of them is drawn.
  const send = () => {
    if (typed) void form.submit(async () => {
      saying?.(typed);
      // A screen that draws the words says they were sent by drawing them: elsewhere the toast says so.
      try { const done = await commands.attempt("loop_message", { workspace, loop, ...(run ? { run } : {}), text: typed }, shownIn); if (!saying) commands.toast([done.said]); clear(); sent?.(); }
      finally { saying?.(null); }
    });
  };
  // While its screen draws the words on their way, the box is already clear of them.
  const away = !!saying && form.busy;
  const act = (entry: Entry) => { clear(); entry.go(); };
  const key = (event: KeyboardEvent) => {
    if (event.isComposing) return;
    if (event.key === "Enter" && !event.shiftKey) { event.preventDefault(); if (offers[pick] && !(event.metaKey || event.ctrlKey)) act(offers[pick]); else send(); }
    else if (offers.length && !event.shiftKey && (event.key === "ArrowDown" || event.key === "ArrowUp")) {
      event.preventDefault();
      const count = offers.length + 1, direction = event.key === "ArrowDown" ? 1 : -1;
      setAt((pick + direction + count) % count);
    }
    else if (event.key === "Escape") { if (text) clear(); else leave?.(); }
  };
  // The box is as tall as its words by layout alone: they're drawn again unseen in the same cell, and the cell fits
  // both. Nothing measures it, so nothing around it moves while the person types but the line they add.
  const words = ({ value, set, invalid }: FieldProps) => { const shown = away ? "" : String(value ?? ""); return <div class="c-grow" data-words={shown}>
    <textarea ref={box} class="c-text" rows={1} value={shown} readOnly={away} placeholder={placeholder} aria-label={placeholder} aria-invalid={invalid || undefined}
      autocomplete="off" enterkeyhint="send" onKeyDown={key} onInput={(event) => { set((event.target as HTMLTextAreaElement).value); setAt(null); }} /></div>; };
  // It takes the focus where its screen is for telling.
  useEffect(() => { if (focus) box.current?.focus({ preventScroll: true }); }, [focus, loop]);
  // The conversation is worked on the model chosen for Talk to runx, else the default.
  const model = modelFor(settings, "runx/agent", "converse"), state = model && modelState(model, now.value), error = form.error("/text") ?? form.foot;
  return <div class={`composer${error ? " invalid" : ""}`}>
    {offers.length ? <div class="c-menu" role="listbox">
      {offers.map((entry, i) => <button type="button" role="option" aria-selected={i === pick} class={i === pick ? "on" : ""} onMouseDown={(event) => { event.preventDefault(); act(entry); }}><span>{entry.label}</span><code>{entry.hint}</code>{i === pick ? <kbd>↵</kbd> : null}</button>)}
      <button type="button" role="option" aria-selected={pick === offers.length} class={`as-words${pick === offers.length ? " on" : ""}`} onMouseDown={(event) => { event.preventDefault(); send(); }}><Icon name="command" /><span>{`Send “${typed}”`}</span><kbd>{pick === offers.length ? "↵" : "⌘↵"}</kbd></button>
    </div> : null}
    {over ? <div class="c-over">{over}</div> : null}
    <Control form={form} pointer="/text" />
    <div class="c-row">
      {who ? <span class="c-who">{who}</span> : null}
      {model && state ? <a class={`c-model${state.bad ? " bad" : ""}`} href={state.run ?? "#settings"} title={state.long}><i class={`dot ${state.dot}`} />{model.model}</a> : null}
      {answering && !typed ? <StopReply workspace={workspace} answering={answering} busy={form.busy} />
        : <button type="button" class={`c-send${typed ? "" : " idle"}`} aria-label="Send" disabled={form.busy || !typed} onClick={send}><Icon name="up" /></button>}
    </div>
    {error ? <em class="ferr" role="alert">{error}</em> : null}
  </div>;
}
