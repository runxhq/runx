/* What the Skills screen and a new loop's sheet share: which of a workspace's skills a loop can call, a skill's row
   in a list, the search over that list, the registry searched as the person types, and installing from it. */
import type { ComponentChildren, JSX } from "preact";
import { useEffect, useRef, useState } from "preact/hooks";

import { useApp, useTool } from "../store/app.js";
import { uri, type RegistrySkill, type RegistryView, type SettingsView, type Skill, type SkillsView } from "../runx/views.js";
import type { Looks } from "../forms/Form.js";
import { problems, type Schema } from "../forms/schema.js";
import { Icon } from "./icons.js";
import { Seg, Tile } from "./kit.js";

export const runMethods = (skill: Skill) => skill.methods.filter((method) => method.launches?.includes("run") ?? true);
export const loopMethods = (skill: Skill) => skill.methods.filter((method) => method.launches?.includes("loop") ?? method.step_outputs?.includes("loop"));

type Method = Skill["methods"][number];

/**
 * Use declared and connected provider choices at the method's own input
 * paths. A configuration's `stated` schema, with its cross-field rules,
 * describes the inputs in place of the method's.
 */
export function setupInputs(
  method: Method | undefined,
  settings: SettingsView | undefined,
  workspace: string,
  base?: Schema,
  stated?: Schema,
): { schema: Schema; looks: Looks; defaults: Record<string, unknown> } {
  const schema = method ? { ...base, ...(stated ?? method.input_schema), type: "object" as const } : base ?? { type: "object" as const };
  const looks: Record<string, Looks[string]> = {};
  const profile = settings?.workspaces.find((item) => item.id === workspace)?.profile;
  let defaults = inputDefaults(schema, profile, looks) ?? {};
  for (const [path, allowed] of Object.entries(method?.connector_choices ?? {})) {
    const names = allowed.map((name) => {
      const held = (settings?.connections ?? []).filter((connection) => connection.workspace === workspace && connection.connector === name);
      const bound = held.find((connection) => connection.selected) ?? (held.length === 1 ? held[0] : undefined);
      // A connection its provider ended serves nothing until it's connected again.
      return { name, account: bound?.account, available: !!bound && !bound.ended, ended: !!bound?.ended };
    });
    const segments = path.split(".");
    const pointer = `/inputs/${segments.map((part) => part.replaceAll("~", "~0").replaceAll("/", "~1")).join("/")}`;
    const available = names.filter((item) => item.available);
    if (available.length === 1) {
      const [leaf, ...parents] = [...segments].reverse();
      const suggested = parents.reduce<Record<string, unknown>>((value, key) => ({ [key]: value }), { [leaf]: available[0].name });
      defaults = mergeInputs(suggested, defaults);
    }
    looks[pointer] = { render: ({ value, set, invalid }) => <select aria-label="Connection" aria-invalid={invalid || undefined} value={String(value ?? "")} onChange={(event) => set(event.currentTarget.value || undefined)}>
      <option value="">Choose a connection</option>
      {names.map(({ name, account, available: connected, ended }) => <option key={name} value={name}>
        {name}{ended ? " · ended, connect it again" : account ? ` · ${account}` : connected ? "" : " · setup required"}
      </option>)}
    </select> };
  }
  return { schema, looks, defaults };
}

type Profile = SettingsView["workspaces"][number]["profile"];

function record(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

/** Preserve a template's supplied values while filling the fields it left open. */
export function mergeInputs(defaults: Record<string, unknown>, supplied: Record<string, unknown>): Record<string, unknown> {
  return Object.fromEntries([...new Set([...Object.keys(defaults), ...Object.keys(supplied)])].map((key) => {
    const suggested = Object.hasOwn(defaults, key) ? defaults[key] : undefined;
    const chosen = Object.hasOwn(supplied, key) ? supplied[key] : undefined;
    return [key, record(suggested) && record(chosen) ? mergeInputs(suggested, chosen) : chosen === undefined ? suggested : chosen];
  }));
}

/** Resolve only the profile fields explicitly requested by this input schema. */
function inputDefaults(schema: Schema, profile: Profile, looks: Record<string, Looks[string]>, parent = "/inputs"): Record<string, unknown> | undefined {
  const entries = Object.entries(schema.properties ?? {}).flatMap(([key, child]) => {
    const pointer = `${parent}/${key.replaceAll("~", "~0").replaceAll("/", "~1")}`;
    const from = child["x-runx-profile"];
    const suggested = from?.split(".").reduce<unknown>((value, part) => record(value) && Object.hasOwn(value, part) ? value[part] : undefined, profile);
    if (typeof suggested === "string" && !problems(child, suggested).size) {
      looks[pointer] = { hint: "From your workspace profile" };
      return [[key, suggested]];
    }
    const value = child.default !== undefined ? child.default : inputDefaults(child, profile, looks, pointer);
    return value === undefined ? [] : [[key, value]];
  });
  return entries.length ? Object.fromEntries(entries) : undefined;
}
/** The package the loop actually calls in this workspace. */
export function loopSkill(skills: readonly Skill[], workspace: string, calls?: string) {
  const ref = calls?.split("#", 1)[0];
  return skills.find((skill) => skill.calls === ref && inWorkspace(skill, workspace));
}
export const isLoopAction = (method: Skill["methods"][number]) => method.launches?.includes("loop_action") ?? true;

export const defaultMethod = (skill: Skill) => skill.methods.find((method) => method.name === skill.default_method);
/** Whether a workspace can call a skill: its own, and every one runx bundles. */
export const inWorkspace = (skill: Skill, workspace: string) => !skill.workspace || skill.workspace === workspace;

/** What was typed, as the words a skill must all carry. */
export const wordsOf = (typed: string) => typed.trim().toLowerCase().split(/\s+/u).filter(Boolean);
export const carries = (skill: Skill, words: readonly string[]) => { const text = `${skill.name} ${skill.description ?? ""} ${skill.package}`.toLowerCase(); return words.every((word) => text.includes(word)); };

/** A value once it has stood still a moment: a search of the registry waits for the person to stop typing. */
export function useSettled<T>(value: T, ms = 260): T {
  const [settled, setSettled] = useState(value);
  useEffect(() => { const timer = setTimeout(() => setSettled(value), ms); return () => clearTimeout(timer); }, [value, ms]);
  return settled;
}

/** The registry searched for `query`, a page at a time, held while drawn; `null` asks it nothing. Its skills as it
    lists them, where it is, whether a page is still being read, why one couldn't be, and the press for the next page
    when there's more. */
export function useRegistry(query: string | null) {
  const { views } = useApp();
  const [paged, setPaged] = useState<{ readonly query: string | null; readonly cursors: readonly string[] }>({ query, cursors: [] });
  const cursors = paged.query === query ? paged.cursors : [];
  const addresses = query === null ? [] : [undefined, ...cursors].map((cursor) => uri.registry(query, cursor));
  const held = addresses.join("\n");
  useEffect(() => { const releases = addresses.map((address) => views.hold(address)); return () => { for (const release of releases) release(); }; }, [views, held]);
  const pages = addresses.map((address) => views.view<RegistryView>(address)), docs = pages.map((page) => page.docs.value?.[0]);
  const error = pages.map((page) => page.error.value).find(Boolean), next = docs.at(-1)?.next;
  return {
    skills: docs.flatMap((doc) => doc?.skills ?? []),
    at: docs[0]?.registry,
    reading: addresses.length > 0 && !docs.at(-1) && !error,
    error,
    more: next ? () => setPaged({ query, cursors: cursors.includes(next) ? cursors : [...cursors, next] }) : undefined,
  };
}

/** A skill's row in a list: its tile, its name and what marks it, what it does in a line, and what's said at its end.
    A link when it has an address, else a press. */
export function SkillRow({ name, title, tag, mark, src, says, on, href, pick, children }: {
  readonly name: string; readonly title?: string; readonly tag?: ComponentChildren; readonly mark?: string; readonly src?: string; readonly says?: string; readonly on: boolean;
  readonly href?: string; readonly pick?: () => void; readonly children?: ComponentChildren;
}) {
  // Its tile is drawn from its name wherever it's drawn, so a skill keeps one tile, whatever title the registry gives it.
  const tile = <Tile name={name} mark={mark} src={src} cls="md" />, words = <span class="rm"><b class={title ? undefined : "nm"}>{title ?? name}{tag}</b>{says ? <em>{says}</em> : null}</span>;
  return href
    ? <a class={`row ${on ? "on" : ""}`} href={href} aria-current={on ? "true" : undefined} onClick={pick}>{tile}{words}{children}</a>
    : <button type="button" class={`row ${on ? "on" : ""}`} aria-pressed={on} onClick={pick}>{tile}{words}{children}</button>;
}

/** Which of a skill's methods: side by side while they fit a line, else a list to choose from. */
export function MethodChoice({ methods, value, pick }: { readonly methods: Skill["methods"]; readonly value: string; readonly pick: (name: string) => void }) {
  return methods.length <= 4 ? <Seg<string> options={methods.map((method) => [method.name, method.name] as const)} value={value} pick={pick} />
    : <select aria-label="Method" value={value} onChange={(event) => pick(event.currentTarget.value)}><option value="" disabled>Choose a method</option>{methods.map((method) => <option key={method.name} value={method.name}>{method.name}</option>)}</select>;
}

/** The search over a list of skills: what's typed, a press that clears it, and its keys handed to the list under it. */
export function SkillSearch({ value, said, label, focus, keys }: {
  readonly value: string; readonly said: (typed: string) => void; readonly label: string; readonly focus?: boolean; readonly keys?: (event: JSX.TargetedKeyboardEvent<HTMLInputElement>) => void;
}) {
  const box = useRef<HTMLInputElement>(null);
  return <label class="find2">
    <Icon name="search" />
    <input ref={box} type="search" aria-label={label} placeholder={label} value={value} autoFocus={focus} autocomplete="off" spellcheck={false}
      onInput={(event) => said(event.currentTarget.value)}
      onKeyDown={(event) => { if (event.key === "Escape" && value) { event.preventDefault(); event.stopPropagation(); said(""); } else keys?.(event); }} />
    {value ? <button type="button" class="clear" aria-label="Clear the search" onClick={() => { said(""); box.current?.focus(); }}><Icon name="cross" /></button> : null}
  </label>;
}

/** Installing a registry skill into a workspace: whether it's under way, why runx refused it, and the press that does
    it, which says what runx did and hands on the skill as the workspace now holds it. */
export function useInstall(skill: RegistrySkill, workspace: string, installed: (held: Skill) => void, version = skill.version) {
  const { commands, views } = useApp(), served = !!useTool("skill_install");
  const [busy, setBusy] = useState(false), [refused, setRefused] = useState<string>();
  const install = async () => {
    if (busy || !workspace) return;
    setBusy(true); setRefused(undefined);
    try {
      const done = await commands.attempt("skill_install", { workspace, skill: skill.package, version });
      await views.read(uri.skills());
      const read = views.view<SkillsView>(uri.skills());
      const held = read.docs.peek()?.[0]?.skills.find((entry) => entry.package === skill.package && entry.workspace === workspace && entry.version === version);
      if (!held) { setRefused(read.error.peek() ?? `${done.said}. runx doesn't list it in this workspace yet.`); return; }
      commands.toast([done.said]);
      installed(held);
    } catch (error) { setRefused(error instanceof Error ? error.message : String(error)); } finally { setBusy(false); }
  };
  return { install, busy, refused, can: served && !!workspace };
}
