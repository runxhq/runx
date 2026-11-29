/* New loop and Edit: round 9 sends both to the palette's box and draws no
   form, so the form is that box, grown. A new loop first asks which skill it
   runs, as the palette asks what to say to runx: those the workspace holds, found
   by typing, and for a search the registry's, installed on the way. Its fields
   are runx's loop_new and loop_edit arguments, each drawn and checked from
   their schema, with the method's inputs drawn from what its skill declares;
   the layout is the sheet's own. Every error sits on its field, runx's included. */
import { useEffect, useState } from "preact/hooks";

import type { SetupRequirementContract } from "@runxhq/contracts";
import { rememberLoopSetup, useLoopSetup } from "../forms/SetupConnections.js";
import { Field, useForm, type FieldProps, type Looks } from "../forms/Form.js";
import { draftValue, forgetDrafts, forgetLoopDrafts, readDraft, writeDraft } from "../forms/setupDrafts.js";
import { useApp, useCore, useTool, useView } from "../store/app.js";
import type { SheetOpen } from "../store/ui.js";
import { answered, type FileTrigger, type LoopRef } from "../runx/source.js";
import { uri, type LoopView, type RegistrySkill, type Skill } from "../runx/views.js";
import { Icon } from "../ui/icons.js";
import { Btn, Chip, Facts, Seg, Tile, Toggle } from "../ui/kit.js";
import { goalFacts } from "../ui/goal.js";
import { MATURITY, TIER } from "../ui/labels.js";
import { loopHref, skillOf } from "../ui/runs.js";
import { carries, defaultMethod, inWorkspace, loopMethods, mergeInputs, MethodChoice, setupInputs, SkillRow, useInstall, useRegistry, useSettled, wordsOf } from "../ui/skills.js";
import { SkillTile } from "../ui/tiles.js";
import { Modal, SheetClose } from "./Modal.js";
import { SetupDialog } from "./SetupDialog.js";

export function LoopSheet() {
  const { ui } = useApp(), open = ui.sheet.value;
  if (!open || (open.mode !== "new" && open.mode !== "edit")) return null;
  return <Sheet key={JSON.stringify(open)} open={open} close={() => { ui.sheet.value = null; }} />;
}

type LoopOpen = Extract<SheetOpen, { mode: "new" | "edit" }>;
const zone = () => Intl.DateTimeFormat().resolvedOptions().timeZone || "UTC";
/** The sheet's values as the person fills them; on submit the schema has checked each, so its wakes are runx's triggers. */
type Values = { workspace: string; loop: string; calls?: string; revision?: string; brief: string; inputs: Record<string, unknown>; on: unknown[]; authority?: string; per_day_usd?: number };
export const newLoopDraft = ["new-loop"];
export type NewLoopDraft = { workspace: string; skill: string; packageDigest: string; method: string; values: Partial<Values> };
/** The package's recurring entry, when it identifies one. */
function firstOf(skill?: Skill) {
  if (!skill) return "";
  const methods = loopMethods(skill);
  const templated = skill.template?.calls?.split("#")[1];
  return methods.find((method) => method.name === templated)?.name
    ?? methods.find((method) => method.name === defaultMethod(skill)?.name)?.name
    ?? (methods.length === 1 ? methods[0].name : "");
}

function Sheet({ open, close }: { readonly open: LoopOpen; readonly close: () => void }) {
  const { commands, draftScope } = useApp(), { skills, settings, loops, loopAt } = useCore();
  const edit = open.mode === "edit" ? open : null;
  const view = useView<LoopView>(edit ? uri.loop(edit.workspace, edit.loop) : null).data, written = view?.written;
  const calls = edit ? written?.calls ?? view?.file?.calls ?? view?.summary.calls ?? "" : "";
  const served = settings?.workspaces ?? [];
  const [resumed] = useState(() => {
    const saved = readDraft<NewLoopDraft>(draftScope, newLoopDraft);
    return open.mode === "new" && saved && (!open.skill || open.skill === saved.skill)
      && (!open.workspace || open.workspace === saved.workspace) ? saved : undefined;
  });
  const [workspace, setWorkspace] = useState(open.workspace ?? resumed?.workspace ?? served[0]?.id ?? loops[0]?.workspace ?? "");
  const given = open.mode === "new" ? skills?.skills.find((s) => s.calls === (open.skill ?? resumed?.skill) && inWorkspace(s, workspace)) : undefined;
  const fromDraft = (picked?: Skill) => picked && resumed && picked.package_digest === resumed.packageDigest
    && loopMethods(picked).some((candidate) => candidate.name === resumed.method) ? resumed : undefined;
  const [skill, setSkill] = useState<Skill | undefined>(given), [method, setMethod] = useState(() => fromDraft(given)?.method ?? firstOf(given));
  const [starting, setStarting] = useState<{ at: LoopRef; revision?: string; setup: readonly SetupRequirementContract[] }>();
  const [removing, setRemoving] = useState(false), [read, setRead] = useState<typeof written>(), [changing, setChanging] = useState(false);
  const [draftSaved, setDraftSaved] = useState<boolean>();
  const candidates = edit ? skills?.skills.filter((entry) => inWorkspace(entry, edit.workspace)) ?? [] : [];
  const chosen = edit ? candidates.find((entry) => entry.calls === calls.split("#")[0]) ?? candidates.find((entry) => entry.name === skillOf(calls)) : skill;
  const methods = skill ? loopMethods(skill) : [];
  const declared = edit ? chosen?.methods.find((m) => m.name === calls.split("#")[1]) : methods.find((m) => m.name === method);
  const tool = useTool(edit ? "loop_edit" : "loop_new");
  const canSetAuthority = !!edit && !!tool?.properties?.authority;
  const canSetSpend = !!edit && !!tool?.properties?.per_day_usd;
  const authorities = served.find((item) => item.id === edit?.workspace)?.available_authorities ?? [];
  const setup = setupInputs(declared, settings, edit?.workspace ?? skill?.workspace ?? workspace, tool?.properties?.inputs);
  const schema = tool && { ...tool, properties: { ...tool.properties, inputs: setup.schema } };
  const looks: Looks = {
    "/workspace": served.length > 1 && !edit && !skill?.workspace ? { label: "Workspace", render: ({ value }) => <Seg<string> options={served.map((w) => [w.id, w.name] as const)} value={String(value ?? "")} pick={(id) => {
      if (!skill || id === workspace) return;
      setWorkspace(id);
      setMethod(firstOf(skill));
      form.reset(from(skill, id));
    }} /> } : { hidden: true },
    "/calls": { hidden: true }, "/revision": { hidden: true },
    "/loop": edit ? { hidden: true } : { label: "Name", placeholder: "lowercase, digits and hyphens", cls: "mono" },
    "/brief": { label: "Brief", widget: "textarea", rows: 3, placeholder: "What it's for, in a sentence or two: it's given to every run." },
    "/inputs": { label: "Configuration", layout: "pairs" },
    "/on": { label: "Wakes", layout: "rows", add: "Add a wake", hint: "It also wakes on your messages, and when you run it now.",
      branches: { every: "Every", at: "At a time", feed: "A feed", webhook: "A webhook", cron: "A cron" } },
    "/on/*/every": { render: (field) => <Every {...field} /> },
    "/on/*/at": { cls: "" }, "/on/*/tz": { start: zone(), cls: "tz" }, "/on/*/feed": { placeholder: "connector/feed, such as gmail/inbox", cls: "grow" },
    "/on/*/webhook": { placeholder: "its name", cls: "grow" }, "/on/*/delivery": { placeholder: "delivery header, such as X-GitHub-Delivery", cls: "grow" }, "/on/*/cron": { placeholder: "0 9 * * 1-5", cls: "grow" },
    "/authority": { label: "Authority", render: ({ value, set, invalid }) => <select aria-label="Authority" aria-invalid={invalid || undefined} value={String(value ?? "")} onChange={(event) => set(event.currentTarget.value)}>
      <option value="">Workspace default</option>
      {typeof value === "string" && value && !authorities.includes(value) ? <option value={value}>{value} · unavailable</option> : null}
      {authorities.map((name) => <option key={name} value={name}>{name}</option>)}
    </select> },
    "/per_day_usd": { label: "Spending", hint: "On, each run is held to what's left of its daily limit, at its model's price. Off, nothing meters its runs.",
      render: (field) => <DailyLimit {...field} /> },
    ...setup.looks,
  };
  const blank: Values = { workspace, loop: "", brief: "", inputs: {}, on: [] };
  /** A new loop's values from a skill, in a workspace: its method, and the loop it ships when it ships one. */
  const from = (picked: Skill, into: string, restore = false): Values => {
    const template = picked.template, workspace = picked.workspace ?? into;
    const draft = restore ? fromDraft(picked) : undefined;
    const entry = draft?.method ?? firstOf(picked);
    const selected = loopMethods(picked).find((candidate) => candidate.name === entry);
    const defaults = setupInputs(selected, settings, workspace).defaults;
    return { workspace, loop: draft?.values.loop ?? (loopAt(workspace, picked.name) ? "" : picked.name),
      calls: entry ? `${picked.calls}#${entry}` : "", brief: draft?.values.brief ?? template?.brief ?? "",
      inputs: mergeInputs(mergeInputs(defaults, template?.inputs ?? {}), draft?.values.inputs ?? {}),
      on: draft?.values.on ?? [...(template?.on ?? [])] };
  };
  const editDraft = edit && read ? ["loop-edit", edit.workspace, edit.loop, read.revision] : undefined;
  const keepDraft = (next: Values) => {
    if (!schema) return;
    const values = draftValue(schema, next) as Partial<Values>;
    if (editDraft) setDraftSaved(writeDraft(draftScope, editDraft, values));
    else if (skill && method) setDraftSaved(writeDraft<NewLoopDraft>(draftScope, newLoopDraft, {
      workspace: next.workspace, skill: skill.calls, packageDigest: skill.package_digest, method, values,
    }));
  };
  const form = useForm<Values>(schema ?? { type: "object" }, edit ? { ...blank, workspace: edit.workspace, loop: edit.loop } : given ? from(given, blank.workspace, true) : blank, looks, keepDraft);

  const pick = (picked: Skill) => { setSkill(picked); setMethod(firstOf(picked)); form.reset(from(picked, workspace)); };
  const selectMethod = (name: string) => {
    if (!skill || method === name) return;
    setMethod(name);
    const selected = methods.find((candidate) => candidate.name === name);
    form.reset({ ...form.value, calls: `${skill.calls}#${name}`, inputs: setupInputs(selected, settings, form.value.workspace).defaults });
  };
  // A sheet opened from a skill starts on it once runx has served it, unless the person has since asked for another.
  useEffect(() => {
    if (given && !skill && !changing) {
      setSkill(given); setMethod(fromDraft(given)?.method ?? firstOf(given)); form.reset(from(given, workspace, true));
    }
  }, [given]);
  const fromFile = () => {
    if (!edit || !written) return;
    const draft = readDraft<Partial<Values>>(draftScope, ["loop-edit", edit.workspace, edit.loop, written.revision]);
    form.reset({ ...blank, workspace: edit.workspace, loop: edit.loop, revision: written.revision,
      brief: written.brief ?? "", inputs: { ...(written.inputs ?? {}) }, on: [...(written.on ?? [])],
      ...(canSetAuthority ? { authority: written.authority ?? "" } : {}),
      ...(canSetSpend ? { per_day_usd: written.per_day_usd ?? 0 } : {}),
      ...draft,
      ...(draft?.inputs ? { inputs: mergeInputs(written.inputs ?? {}, draft.inputs) } : {}),
    });
    setRead(written);
  };
  const hasEdits = draftSaved === true || (editDraft ? !!readDraft(draftScope, editDraft) : !!resumed);
  const discardEdits = () => {
    if (editDraft) writeDraft(draftScope, editDraft, undefined);
    else if (!edit) writeDraft(draftScope, newLoopDraft, undefined);
    close();
  };
  useEffect(() => { if (edit && written && tool && !read) fromFile(); }, [written, tool]);
  useEffect(() => {
    const key = (event: KeyboardEvent) => {
      if (!(event.metaKey || event.ctrlKey) || event.key !== "Enter") return;
      event.preventDefault();
      if (starting || form.busy) return;
      void (edit ? save() : make(true));
    };
    document.addEventListener("keydown", key, true);
    return () => document.removeEventListener("keydown", key, true);
  });

  const inspectSetup = useLoopSetup();
  const inspect = async (at: LoopRef) => {
    const result = await inspectSetup?.(at);
    if (!result) return undefined;
    const plan = { at, revision: result.revision, setup: result.requirements };
    setStarting(plan);
    return plan;
  };
  const activate = async (at: LoopRef, expected_revision?: string) => {
    const done = await commands.attempt("loop_start", { ...at, ...(expected_revision ? { expected_revision } : {}) });
    if (done.setup?.length) { setStarting({ at, revision: done.setup_revision, setup: done.setup }); return; }
    rememberLoopSetup(at, false);
    close(); location.hash = loopHref(at.workspace, at.loop); commands.toast(answered(done));
  };
  const make = (start: boolean) => form.submit(async (v) => {
    if (!declared) return;
    const at = { workspace: v.workspace, loop: v.loop }, inputs = v.inputs;
    // A loop that calls what its skill's own loop calls starts as that loop, with its goal, end and commands.
    const shipped = skill?.template?.calls && v.calls === skill.template.calls ? skill.calls : undefined;
    const made = await commands.attempt("loop_new", { ...at, ...(shipped ? { from: shipped } : { calls: v.calls ?? "" }), brief: v.brief.trim(), ...(Object.keys(inputs).length ? { inputs } : {}), on: v.on as FileTrigger[] });
    writeDraft(draftScope, newLoopDraft, undefined);
    if (start) {
      location.hash = loopHref(at.workspace, at.loop);
      rememberLoopSetup(at);
      setStarting({ at, setup: [] });
      const plan = await inspect(at);
      if (made.setup_revision && plan && plan.revision !== made.setup_revision)
        throw new Error("This loop changed after it was saved. Check setup for the latest draft.");
      if (made.setup_revision && !plan?.setup.length)
        await activate(at, made.setup_revision);
      else if (!plan) {
        rememberLoopSetup(at, false);
        close(); location.hash = loopHref(at.workspace, at.loop); commands.toast(answered(made));
      }
    } else {
      close(); location.hash = loopHref(at.workspace, at.loop); commands.toast(answered(made));
    }
  });
  const save = () => form.submit(async (v) => {
    if (!edit || !read) return;
    const same = (a: unknown, b: unknown) => JSON.stringify(a ?? null) === JSON.stringify(b ?? null), was = read.inputs ?? {};
    // An edit gives only the inputs that change, each whole, and one taken away as null; the rest stand.
    const inputs = Object.fromEntries([...Object.entries(v.inputs).filter(([key, value]) => !same(value, was[key])),
      ...Object.keys(was).filter((key) => !(key in v.inputs)).map((key) => [key, null] as const)]);
    const spend = v.per_day_usd ?? 0, authority = v.authority ?? "";
    const changes = {
      ...(v.brief.trim() !== (read.brief ?? "") ? { brief: v.brief.trim() } : {}),
      ...(Object.keys(inputs).length ? { inputs } : {}),
      ...(!same(v.on, read.on ?? []) ? { on: v.on as FileTrigger[] } : {}),
      ...(canSetAuthority && authority !== (read.authority ?? "") ? { authority } : {}),
      ...(canSetSpend && spend !== (read.per_day_usd ?? 0) ? { per_day_usd: spend } : {}),
    };
    const done = Object.keys(changes).length ? await commands.attempt("loop_edit", { workspace: edit.workspace, loop: edit.loop, revision: read.revision, ...changes }) : { said: "nothing changed" };
    if (editDraft) writeDraft(draftScope, editDraft, undefined);
    close(); commands.toast(answered(done));
  });
  const remove = () => form.submit(async () => {
    if (!edit) return;
    const done = await commands.attempt("loop_remove", { workspace: edit.workspace, loop: edit.loop, expected_revision: read?.revision });
    forgetLoopDrafts(draftScope, edit.workspace, edit.loop);
    close(); commands.toast(answered(done)); location.hash = "#loops";
  });

  const head = (title: string, code?: string, tile?: preact.ComponentChildren, after?: preact.ComponentChildren) => <div class="pin">{tile}<b class="ttl">{title}</b>{code !== undefined ? <code>{code}</code> : null}{after}<SheetClose onClick={close} disabled={form.busy} /></div>;
  const foot = form.foot ? <span class="said">{form.foot}{edit && written && form.foot.includes("changed since") ? <button type="button" class="again" onClick={fromFile}>Read it again</button> : null}</span> : <span class="said" />;
  if (starting) return <SetupDialog at={starting.at} revision={starting.revision} requirements={starting.setup} reviewing={form.busy} error={form.foot || undefined}
    close={() => { rememberLoopSetup(starting.at, false); close(); location.hash = loopHref(starting.at.workspace, starting.at.loop); }}
    start={() => { if (starting.revision) void form.perform(() => activate(starting.at, starting.revision)); }}
    check={inspectSetup ? () => void form.perform(async () => { await inspect(starting.at); }) : undefined}
    discard={starting.revision ? () => void form.perform(async () => {
      const done = await commands.attempt("loop_remove", { ...starting.at, expected_revision: starting.revision, draft_only: true });
      forgetDrafts(draftScope, ["setup", starting.at.workspace, starting.at.loop]);
      close(); location.hash = "#loops"; commands.toast(answered(done));
    }) : undefined} />;
  let body: preact.ComponentChildren;
  if (edit && !view) body = [head(`Edit ${edit.loop}`), <p class="dim pad">…</p>];
  else if (edit && !written) body = [head(`Edit ${edit.loop}`), <div class="sform"><p class="dim">runx serves no file for this loop: it keeps only its record.</p></div>];
  else if (!edit && !skill) body = <Picker workspace={workspace} setWorkspace={setWorkspace} pick={pick} close={close} />;
  else if (!schema) body = [head(edit ? `Edit ${edit.loop}` : "New loop"), <p class="dim pad">{`runx serves no ${edit ? "loop_edit" : "loop_new"}`}</p>];
  else if (edit && !read) body = [head(`Edit ${edit.loop}`), <p class="dim pad">…</p>];
  else body = [
    head(edit ? `Edit ${edit.loop}` : "New loop", edit ? calls : String(form.value.calls ?? ""), <SkillTile name={chosen?.name ?? skillOf(calls)} cls="md" />,
      !edit ? <button type="button" class="change" onClick={() => { setChanging(true); setSkill(undefined); }}>Change</button> : null),
    <div class="sform">
      {!edit && methods.length > 1 ? <div class="sf"><span class="sl2">Method</span><div class="fc"><MethodChoice methods={methods} value={method} pick={selectMethod} />{declared?.purpose ? <em class="sh2">{declared.purpose}</em> : null}</div></div> : null}
      <Field form={form} pointer="/workspace" />
      <Field form={form} pointer="/loop" />
      {edit ? <div class="sf"><span class="sl2">Calls</span><div class="fc"><code class="ro">{calls}</code><em class="sh2">To call another skill, make a new loop.</em></div></div> : null}
      <Field form={form} pointer="/brief" />
      {!edit && skill?.template?.calls && form.value.calls === skill.template.calls && (skill.template.goal || skill.template.ends || skill.template.gives?.length)
        ? <div class="sf"><span class="sl2">Its skill's loop</span><div class="fc"><Facts rows={goalFacts(skill.template.goal, skill.template.ends, skill.template.gives)} /></div></div> : null}
      {Object.keys(form.schema.properties?.inputs?.properties ?? {}).length || Object.keys(form.value.inputs ?? {}).length ? <Field form={form} pointer="/inputs" /> : null}
      <Field form={form} pointer="/on" />
      {canSetAuthority ? <Field form={form} pointer="/authority" /> : null}
      {canSetSpend ? <Field form={form} pointer="/per_day_usd" /> : null}
      {canSetAuthority || canSetSpend ? <p class="sh2">Start the saved revision to apply authority and spending changes.</p> : null}
      {removing && edit ? <Confirm name={edit.loop} remove={() => void remove()} keep={() => setRemoving(false)} /> : null}
    </div>,
    <footer class="shfoot">
      {edit && !removing ? <Btn cls="quiet" onClick={() => setRemoving(true)}>Remove loop</Btn> : null}
      {hasEdits && !removing ? <Btn cls="quiet" disabled={form.busy} onClick={discardEdits}>Discard edits</Btn> : null}
      {form.foot ? foot : draftSaved === false ? <span class="said" role="alert">Draft couldn’t be saved on this device</span>
        : <span class="said note" role="status">{draftSaved === true ? "Draft saved on this device" : ""}</span>}
      {edit ? <Btn cls="go" kbd="⌘↵" disabled={form.busy} onClick={() => void save()}>Save</Btn> : [<Btn disabled={form.busy || !declared} onClick={() => void make(false)}>Make</Btn>, <Btn cls="go" kbd="⌘↵" disabled={form.busy || !declared} onClick={() => void make(true)}>Make and start</Btn>]}
    </footer>,
  ];
  return <Modal label={edit ? "Edit loop" : "New loop"} close={close} busy={form.busy}>{body}</Modal>;
}

/** Which skill a new loop runs, asked as the palette asks: those the workspace holds that a loop can call, found by
    typing and walked by the arrow keys; and for a search, what the registry holds more of, installed on the way. */
function Picker({ workspace, setWorkspace, pick, close }: { readonly workspace: string; readonly setWorkspace: (id: string) => void; readonly pick: (skill: Skill) => void; readonly close: () => void }) {
  const { skills, settings, publisherOf } = useCore(), served = settings?.workspaces ?? [];
  const [typed, setTyped] = useState(""), [at, setAt] = useState(0), [found, setFound] = useState<RegistrySkill>();
  const words = wordsOf(typed), asked = useSettled(typed.trim()), settled = asked === typed.trim(), registry = useRegistry(asked ? asked : null);
  const held = (skills?.skills ?? []).filter((skill) => inWorkspace(skill, workspace)), known = new Set(held.map((skill) => skill.package));
  const shown = held.filter((skill) => loopMethods(skill).length && carries(skill, words));
  const listed = words.length && settled ? registry.skills.filter((skill) => !known.has(skill.package)) : [], reading = words.length > 0 && (!settled || registry.reading);
  if (found) return <Install key={`${workspace}/${found.package}`} skill={found} workspace={workspace} back={() => setFound(undefined)} close={close} pick={pick} />;
  const rows = [...shown.map((skill) => () => pick(skill)), ...listed.map((skill) => () => setFound(skill))], on = Math.min(at, rows.length - 1);
  return <>
    <div class="pin"><img src={`${import.meta.env.BASE_URL}runx.svg`} alt="" />
      <input class="find" value={typed} aria-label="Which skill does it run?" placeholder="Which skill does it run?" autocomplete="off" spellcheck={false} autoFocus
        onInput={(event) => { setTyped(event.currentTarget.value); setAt(0); }}
        onKeyDown={(event) => {
          if (event.key === "ArrowDown") { setAt(Math.min(on + 1, rows.length - 1)); event.preventDefault(); }
          else if (event.key === "ArrowUp") { setAt(Math.max(on - 1, 0)); event.preventDefault(); }
          else if (event.key === "Enter" && rows[on]) { event.preventDefault(); rows[on](); }
        }} />
      <SheetClose onClick={close} /></div>
    {served.length > 1 ? <div class="pscope"><span>Workspace</span><Seg<string> options={served.map((item) => [item.id, item.name] as const)} value={workspace} pick={(id) => { setWorkspace(id); setAt(0); }} /></div> : null}
    <div class="picks">
      {shown.map((skill, i) => <SkillRow key={skill.calls} name={skill.name} tag={skill.template ? <Chip text="Template" /> : null} mark={skill.mark} says={skill.description} on={i === on} pick={() => pick(skill)}>
        <span class="rr"><em>{publisherOf(skill)}</em></span></SkillRow>)}
      {skills && !shown.length ? <p class="quiet">{!words.length ? "No skill here runs as a loop yet." : reading || registry.error || listed.length ? "Nothing installed matches." : "Nothing matches, installed or in the registry."}</p> : null}
      {reading || (words.length && (registry.error || listed.length)) ? <>
        <h3 class="sh">Registry{listed.length ? <b>{listed.length}</b> : null}</h3>
        {listed.map((skill, i) => <SkillRow key={skill.package} name={skill.name} title={skill.title} src={skill.mark_url} says={skill.description} on={shown.length + i === on} pick={() => setFound(skill)}>
          <span class="rr"><em>{skill.publisher.slug}</em></span></SkillRow>)}
        {registry.error ? <p class="quiet bad">{registry.error}</p> : reading ? <p class="quiet">Reading the registry…</p> : null}
        {registry.more && !reading ? <button type="button" class="more" onClick={registry.more}>More</button> : null}
      </> : null}
    </div>
  </>;
}

/** A registry skill, installed into the workspace before its loop is made: what it is, and the press. Installed, it
    goes on to the loop's form; one with no method a loop can call says so, and the person picks another. */
function Install({ skill, workspace, back, close, pick }: { readonly skill: RegistrySkill; readonly workspace: string; readonly back: () => void; readonly close: () => void; readonly pick: (skill: Skill) => void }) {
  const { wsName } = useCore(), [held, setHeld] = useState<Skill>();
  const act = useInstall(skill, workspace, (installed) => { if (loopMethods(installed).length) pick(installed); else setHeld(installed); });
  return <>
    <div class="pin"><Tile name={skill.name} src={skill.mark_url} cls="md" /><b class="ttl">New loop</b><code>{skill.package}</code><SheetClose onClick={close} disabled={act.busy} /></div>
    <div class="sform pinst">
      <h2>{skill.title ?? skill.name}</h2>
      <div class="meta"><span>{skill.publisher.name}</span><span>{skill.version}</span><Chip text={TIER[skill.tier] ?? skill.tier} cls={skill.tier} />{skill.maturity ? <Chip text={MATURITY[skill.maturity] ?? skill.maturity} /> : null}</div>
      {skill.description ? <p>{skill.description}</p> : null}
    </div>
    <footer class="shfoot">
      {held ? <span class="said note" role="status">{`${held.name} is in ${wsName(workspace)} now. None of its methods runs as a loop.`}</span> : <span class="said" role="alert">{act.refused}</span>}
      <Btn disabled={act.busy} onClick={back}>{held ? "Pick another" : "Back"}</Btn>
      {held ? null : <Btn cls="ink" disabled={act.busy || !act.can} onClick={() => void act.install()}><Icon name="plus" />{act.busy ? "Installing…" : `Install in ${wsName(workspace)}`}</Btn>}
    </footer>
  </>;
}

const UNITS: readonly (readonly [string, string])[] = [["m", "minutes"], ["h", "hours"], ["d", "days"], ["s", "seconds"]];
/** How often, drawn as a number and its unit, as the sheet was designed; what it writes is the file's `30m`, checked by runx's schema. */
function Every({ value, set, invalid }: FieldProps) {
  const [, n = "1", unit = "d"] = /^(\d*)([smhd]?)$/.exec(String(value ?? "")) ?? [];
  return <>
    <input class="n" type="number" min="1" step="1" value={n} aria-label="How often" aria-invalid={invalid || undefined} onInput={(e) => set(`${(e.target as HTMLInputElement).value}${unit || "d"}`)} />
    <select aria-label="Time unit" value={unit || "d"} onChange={(e) => set(`${n}${(e.target as HTMLSelectElement).value}`)}>{UNITS.map(([u, label]) => <option value={u}>{label}</option>)}</select>
  </>;
}

/** A loop's daily spending limit, as its switch: on, an amount above $0 meters its runs, each held to what's left of it
    at its model's price; off is a limit of zero, which meters nothing. */
function DailyLimit({ value, set, invalid }: FieldProps) {
  const on = value !== 0;
  return <div class="daily-limit">
    <Toggle on={on} label="Meter its spending" onClick={() => set(on ? 0 : 1)} />
    {on ? <><span class="money-in"><i>$</i><input type="number" min="0" step="any" aria-label="Its daily limit in US dollars" aria-invalid={invalid || undefined}
      value={value == null ? "" : String(value)} onInput={(event) => { const text = event.currentTarget.value; set(text === "" ? undefined : Number(text)); }} /></span><span>a day</span></>
      : <span class="sh2">Not metered</span>}
  </div>;
}

function Confirm({ name, remove, keep }: { readonly name: string; readonly remove: () => void; readonly keep: () => void }) {
  return <div class="confirm"><b>{`Remove ${name}?`}</b><span>It stops and its file goes. Its runs and their receipts stay.</span><Btn cls="bad" onClick={remove}>Remove</Btn><Btn onClick={keep}>Keep it</Btn></div>;
}
