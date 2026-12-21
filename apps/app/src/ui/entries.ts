/* What runx does at once, with no run to answer: every command the person can give from here and every screen, each
   found by typing where they talk to runx. */
import { useApp, useCore } from "../store/app.js";
import { uri } from "../runx/views.js";
import { loopHref } from "./runs.js";

/** One thing runx does at once. `tool` is what it runs or reads, which typing finds it by too; `hint` is what's drawn
    beside it: what kind of thing it is, a command or what it opens, never a tool's name or an address. */
export type Entry = { readonly label: string; readonly tool: string; readonly hint: string; readonly go: () => void };

export function useEntries(): Entry[] {
  const { ui, commands, linked, fixtures } = useApp(), { loops, skills } = useCore();
  const list: Entry[] = [];
  for (const loop of loops) {
    const at = { workspace: loop.workspace, loop: loop.name };
    if (loop.can.includes("run_now")) list.push({ label: `Run ${loop.name} now`, tool: "loop_run_now", hint: "command", go: () => void commands.run("loop_run_now", at) });
    if (loop.can.includes("stop")) list.push({ label: `Stop ${loop.name}`, tool: "loop_stop", hint: "command", go: () => void commands.run("loop_stop", at) });
    if (loop.can.includes("start")) list.push({ label: `Start ${loop.name}`, tool: "loop_start", hint: "command", go: () => void commands.run("loop_start", at) });
    list.push({ label: `Open ${loop.name}`, tool: uri.loop(loop.workspace, loop.name), hint: "loop", go: () => { location.hash = loopHref(loop.workspace, loop.name); } });
  }
  list.push({ label: "New loop", tool: "loop_new", hint: "command", go: () => { ui.sheet.value = { mode: "new" }; } });
  for (const skill of skills?.skills ?? []) if (skill.template) list.push({ label: `New loop from ${skill.name}`, tool: "loop_new", hint: "command", go: () => { ui.sheet.value = { mode: "new", skill: skill.calls, workspace: skill.workspace }; } });
  list.push({ label: "Find a skill in the registry", tool: "runx://registry", hint: "registry", go: () => { ui.skills.tab.value = "registry"; location.hash = "#skills"; } });
  for (const [id, label] of [["today", "Today"], ["loops", "Loops"], ["skills", "Skills"], ["memory", "Memory"], ["settings", "Settings"]]) list.push({ label, tool: `runx://${id}`, hint: "screen", go: () => { location.hash = `#${id}`; } });
  if (linked) list.push({ label: linked.signIn ? "Sign out" : "Unlink this browser", tool: "link", hint: "command", go: linked.unlink });
  else if (fixtures) {
    list.push({ label: "Link runx", tool: "link", hint: "command", go: fixtures.link });
    for (const key of fixtures.order) if (key !== fixtures.current) list.push({ label: `Fixture: ${fixtures.labels[key]}`, tool: `fixture ${key}`, hint: "development", go: () => fixtures.pick(key) });
  }
  // In development a linked runx can be put aside for the fixtures, by their address.
  if (import.meta.env.DEV && !fixtures) list.push({ label: "Fixtures", tool: "fixture", hint: "development", go: () => { location.search = "?fixture"; } });
  return list;
}

/** The entries the words typed find, the closest first: each word in an entry's name, or in what it runs. */
export function found(entries: readonly Entry[], typed: string, most = 5): Entry[] {
  const words = typed.toLowerCase().split(/\s+/).filter(Boolean);
  return words.length ? entries.filter((entry) => words.every((w) => entry.label.toLowerCase().includes(w) || entry.tool.includes(w))).slice(0, most) : [];
}
