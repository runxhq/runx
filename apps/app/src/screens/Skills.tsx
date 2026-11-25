/* Skills: what a workspace can call, each with its methods and the loops that call it, run or made a loop from its
   page; and the registry runx installs from, searched live. One search finds both. A registry skill installs into
   the workspace, and one installed there can be removed once no loop calls it. Every refusal is runx's. */
import type { ComponentChildren, JSX } from "preact";
import { useState } from "preact/hooks";

import { useApp, useCore, useTool } from "../store/app.js";
import { answered } from "../runx/source.js";
import { uri, type RegistrySkill, type Skill } from "../runx/views.js";
import { Icon } from "../ui/icons.js";
import { Block, Btn, Chip, Confirm, Facts, Seg, StateDot, Tile, Unread } from "../ui/kit.js";
import { MATURITY, TIER } from "../ui/labels.js";
import { History } from "../ui/marks.js";
import { loopHref, skillHref } from "../ui/runs.js";
import { laneOf, useMonth } from "../ui/schedule.js";
import { LoopName } from "../ui/tiles.js";
import { carries, defaultMethod, inWorkspace, loopMethods, runMethods, SkillRow, SkillSearch, useInstall, useRegistry, useSettled, wordsOf } from "../ui/skills.js";

export type SkillsTab = "here" | "registry";
const isHeld = (row: Skill | RegistrySkill): row is Skill => "calls" in row;

export function Skills({ pkg, installRef }: { readonly pkg?: string; readonly installRef?: string }) {
  const { ui } = useApp(), { skills: view, settings, loopsDocs, wsName, unread } = useCore();
  const [installPackage, installVersion] = installRef?.split("@", 2) ?? [];
  const tab = ui.skills.tab.value, typed = ui.skills.q.value, words = wordsOf(typed), asked = useSettled(typed.trim());
  // The registry is read on its own tab, and for a search of what's installed, which it may hold more of.
  const registry = useRegistry(installPackage ? installPackage.replace("/", " ") : tab === "registry" || asked ? asked : null);
  /** The registry skill the person picked, as the registry listed it. */
  const [found, setFound] = useState<RegistrySkill>();
  if (!view && unread.skills) return <Unread title="Skills" error={unread.skills} cls="skills" />;

  const workspaces = settings?.workspaces ?? loopsDocs?.map((doc) => ({ id: doc.workspace, name: wsName(doc.workspace) })) ?? [];
  const [namedPackage, namedVersion] = pkg?.split("@", 2) ?? [];
  const named = view?.skills.filter((skill) => skill.package === namedPackage && (!namedVersion || skill.version === namedVersion)) ?? [];
  const chosen = workspaces.find((served) => served.id === ui.skills.workspace.value)?.id;
  // The workspace looked at: the person's choice, unless the address names a skill another one holds.
  const workspace = chosen && (!named.length || named.some((skill) => inWorkspace(skill, chosen))) ? chosen : named[0]?.workspace ?? workspaces[0]?.id ?? "";
  const held = view?.skills.filter((skill) => inWorkspace(skill, workspace)) ?? [], holds = (name: string) => held.find((skill) => skill.package === name);
  const shown = held.filter((skill) => carries(skill, words)), own = shown.filter((skill) => skill.workspace), bundled = shown.filter((skill) => !skill.workspace);
  const broken = words.length ? [] : view?.broken?.filter((pack) => pack.workspace === workspace) ?? [];
  // What the registry adds to the list: all of it on its tab, and for a search of what's installed, what isn't held.
  const settled = asked === typed.trim(), reading = !settled || registry.reading;
  const listed = tab === "registry" ? registry.skills : words.length && settled ? registry.skills.filter((skill) => !holds(skill.package)) : [];

  // What's open beside the list: the registry skill picked, as the workspace holds it once it does; else, of what's
  // installed, the one the address names or the first. On its tab the registry's first stands until another is picked.
  const lead = installRef ? registry.skills.find((skill) => skill.package === installPackage) : tab === "registry" ? found ?? listed[0] : found;
  const rows: readonly (Skill | RegistrySkill)[] = tab === "here" ? [...own, ...bundled, ...listed] : listed;
  const installed = lead ? held.find((skill) => skill.package === lead.package && (!installVersion || skill.version === installVersion)) : undefined;
  const current = lead ? installed : named.find((skill) => inWorkspace(skill, workspace)) ?? (!installRef && tab === "here" ? rows.find(isHeld) : undefined);
  const on = (row: Skill | RegistrySkill) => (isHeld(row) ? row === current : row.package === lead?.package);
  const open = (row: Skill | RegistrySkill) => { if (isHeld(row)) { setFound(undefined); location.replace(skillHref(row.package)); } else setFound(row); };
  /** The arrow keys walk the list from its search, what's beside it following. */
  const keys = (event: JSX.TargetedKeyboardEvent<HTMLInputElement>) => {
    if (event.key !== "ArrowDown" && event.key !== "ArrowUp") return;
    event.preventDefault();
    const to = rows[Math.max(0, Math.min(rows.length - 1, rows.findIndex(on) + (event.key === "ArrowDown" ? 1 : -1)))];
    if (!to || on(to)) return;
    open(to);
    requestAnimationFrame(() => document.querySelector(".skills .mlist .row.on")?.scrollIntoView({ block: "nearest" }));
  };
  const leave = () => { setFound(undefined); if (pkg || installRef) location.hash = "#skills"; };
  const back = <button type="button" class="back" aria-label="All skills" onClick={leave}><Icon name="arrow" /></button>;

  const group = (label: string, list: readonly Skill[]) => (list.length ? <section aria-label={label}><h3 class="sh">{label}<b>{list.length}</b></h3>
    {list.map((skill) => <SkillRow key={skill.calls} name={skill.name} mark={skill.mark} says={skill.description} on={skill === current} href={skillHref(skill.package)} pick={() => setFound(undefined)}>
      {skill.loops?.length ? <i class="n" title={skill.loops.length === 1 ? "1 loop calls it" : `${skill.loops.length} loops call it`}><Icon name="loops" />{skill.loops.length}</i> : null}
    </SkillRow>)}</section> : null);
  const fromRegistry = <>
    {listed.map((skill) => <SkillRow key={skill.package} name={skill.name} title={skill.title} src={skill.mark_url} says={skill.description} on={skill.package === lead?.package} pick={() => setFound(skill)}>
      {holds(skill.package) ? <i class="ok" title={`In ${wsName(workspace)}`}><Icon name="check" /></i> : null}
    </SkillRow>)}
    {registry.error ? <p class="quiet bad">{registry.error}</p> : reading ? <p class="quiet">Reading the registry…</p>
      : tab === "registry" && !listed.length ? <p class="quiet">{words.length ? "Nothing in the registry matches." : "The registry lists nothing."}</p> : null}
    {registry.more && !reading ? <button type="button" class="more" onClick={registry.more}>More</button> : null}
  </>;

  return <section class={`page skills ${installRef ? "install " : ""}${installRef || found || (tab === "here" && named.length) ? "open" : ""}`}>
    <header class="ph">{installRef ? <a class="install-crumb" href="#skills"><Icon name="arrow" />Skills</a> : <h1>Skills</h1>}
      {!installRef ? <Seg<SkillsTab> options={[["here", "Installed", view ? held.length : undefined], ["registry", "Registry"]]} value={tab} pick={(value) => { ui.skills.tab.value = value; setFound(undefined); }} /> : null}
      {!installRef && workspaces.length > 1 ? <div class="scope"><Seg<string> options={workspaces.map((served) => [served.id, served.name] as const)} value={workspace}
        pick={(id) => { ui.skills.workspace.value = id; setFound(undefined); if (pkg) location.hash = "#skills"; }} /></div> : null}
    </header>
    <div class="split">
      <div class="mlist" hidden={!!installRef}>
        <div class="finder"><SkillSearch value={typed} said={(next) => { ui.skills.q.value = next; }} label={tab === "registry" ? "Search the registry" : "Search skills"} keys={keys} /></div>
        {tab === "registry" ? <section aria-label="Registry">{fromRegistry}</section> : <>
          {group(`In ${wsName(workspace)}`, own)}
          {group("Comes with runx", bundled)}
          {view && !shown.length ? <p class="quiet">{!words.length ? "No skills yet." : reading || registry.error || listed.length ? "Nothing installed matches." : "Nothing matches, installed or in the registry."}</p> : null}
          {words.length && (reading || registry.error || listed.length) ? <section aria-label="Registry"><h3 class="sh">Registry{listed.length ? <b>{listed.length}</b> : null}</h3>{fromRegistry}</section> : null}
          {broken.length ? <section aria-label="Doesn't load"><h3 class="sh bad">Doesn't load<b>{broken.length}</b></h3>
            {broken.map((pack) => <div class="broken" key={pack.path}><span class="ri"><Icon name="failing" /></span><span><b><code>{pack.path}</code></b><em>{pack.why}</em></span></div>)}</section> : null}
        </>}
      </div>
      {current ? <Held key={`${workspace}/${current.calls}`} skill={current} workspace={workspace} back={back} gone={leave} />
        : lead ? <Listed key={`${workspace}/${lead.package}/${installVersion ?? ""}`} skill={lead} workspace={workspace} registry={registry.at} back={back}
          review={installRef ? { version: installVersion, workspaces, choose: (id) => { ui.skills.workspace.value = id; }, installed: (held) => { location.replace(skillHref(installVersion ? `${held.package}@${installVersion}` : held.package)); } } : undefined} />
        : installRef ? <article class="mdetail">{back}<p role="status" class="quiet">{registry.error ?? (registry.reading ? "Reading the registry…" : "The registry did not return this skill.")}</p></article>
        : <article class="mdetail none" />}
    </div>
  </section>;
}

/** A skill the workspace can call: what it is, its methods and what each takes, and the loops that call it. */
function Held({ skill, workspace, back, gone }: { readonly skill: Skill; readonly workspace: string; readonly back: ComponentChildren; readonly gone: () => void }) {
  const { ui, commands, views } = useApp(), { loopAt, wsName } = useCore(), month = useMonth();
  const runs = !!useTool("skill_run") && runMethods(skill).length > 0, loops = loopMethods(skill).length > 0;
  const first = defaultMethod(skill), entries = skill.methods.filter((method) => method.launches?.length !== 0);
  const methods = first && entries.includes(first) ? [first, ...entries.filter((method) => method !== first)] : entries;
  const callers = skill.loops ?? [];
  // A workspace's skill from the registry is its own install: the person may remove it.
  const removable = !!skill.workspace && !skill.package.startsWith("project:") && !skill.package.startsWith("runx/");
  // What its page leads with: a new loop when it ships one to start from, else a run of it.
  const leads = loops && (skill.template || !runs) ? "loop" : "run";
  return <article class="mdetail">{back}
    <div class="sk"><Tile name={skill.name} mark={skill.mark} cls="xxl" /><div><h2 class="nm">{skill.name}</h2>
      <div class="meta"><code>{skill.package}</code>{skill.version ? <span>{skill.version}</span> : null}{skill.tier ? <Chip text={TIER[skill.tier]} cls={skill.tier} /> : null}{skill.workspace ? <span>{`in ${wsName(skill.workspace)}`}</span> : null}</div></div>
      {runs || loops ? <div class="skacts">
        {runs ? <Btn cls={leads === "run" ? "ink" : ""} onClick={() => { ui.sheet.value = { mode: "run", skill: skill.calls, workspace }; }}><Icon name="run" />Run</Btn> : null}
        {loops ? <Btn cls={leads === "loop" ? "ink" : ""} onClick={() => { ui.sheet.value = { mode: "new", skill: skill.calls, workspace }; }}><Icon name="plus" />Set up loop</Btn> : null}
      </div> : null}
    </div>
    {skill.description ? <p class="says">{skill.description}</p> : null}
    {methods.length ? <section class="blk" aria-label="Methods"><h3>Methods</h3><div class="methods">{methods.map((method) => <div class="method" key={method.name}>
      <header><code>{method.name}</code>{methods.length > 1 && method === first ? <Chip text="Default" /> : null}
        <span class="flags">{method.pauses ? <Chip text="Can pause for you" cls="you" /> : null}{method.spends ? <Chip text="Can spend" cls="late" /> : null}</span></header>
      {method.purpose ? <p>{method.purpose}</p> : null}
      {method.inputs.length ? <dl class="ins">{method.inputs.map((input) => [<dt><code>{input.name}</code></dt>, <dd>{input.description ?? ""}</dd>, <dd class="ty">{input.required ? input.type : `${input.type} · optional`}</dd>])}</dl> : null}
    </div>)}</div></section> : null}
    {callers.length ? <Block label="Loops that call it"><div class="uses">{callers.map((caller) => {
      const loop = loopAt(caller.workspace, caller.loop);
      return <a href={loopHref(caller.workspace, caller.loop)} key={`${caller.workspace}/${caller.loop}`}><StateDot loop={loop} /><LoopName workspace={caller.workspace} name={caller.loop} /><code>{loop?.calls ?? wsName(caller.workspace)}</code><em>{(loop?.wakes_on ?? []).join(" · ")}</em><History lane={laneOf(month, caller.workspace, caller.loop)} /></a>;
    })}</div></Block> : null}
    {removable ? <footer class="skfoot"><span>{`Installed in ${wsName(skill.workspace!)} from the registry`}</span>
      <Confirm label="Remove" ask={`Remove from ${wsName(skill.workspace!)}`} act={async () => {
        const done = await commands.attempt("skill_remove", { workspace: skill.workspace!, skill: skill.package });
        await views.read(uri.skills());
        commands.toast(answered(done));
        gone();
      }} /></footer> : null}
  </article>;
}

/** A skill the registry lists that the workspace doesn't hold: what it is, who publishes it, and the press that installs it. */
function Listed({ skill, workspace, registry, back, review }: {
  readonly skill: RegistrySkill; readonly workspace: string; readonly registry?: string; readonly back: ComponentChildren;
  readonly review?: { readonly version?: string; readonly workspaces: readonly { id: string; name: string }[]; readonly choose: (id: string) => void; readonly installed: (held: Skill) => void };
}) {
  const { wsName } = useCore(), act = useInstall(skill, workspace, (held) => review?.installed(held), review?.version);
  const elsewhere = skill.installed?.filter((at) => at.workspace !== workspace) ?? [];
  const install = <Btn cls="ink" disabled={act.busy || !act.can} onClick={() => void act.install()}>{act.busy ? "Installing…" : `Install in ${wsName(workspace)}`}<Icon name="arrow" /></Btn>;
  if (review) return <article class="mdetail install-content">
    <div class="install-intro">
      <Tile name={skill.name} src={skill.mark_url} cls="xxl" />
      <h1>{skill.title ?? skill.name}</h1>
      <p class="install-byline">By {skill.publisher.name}{skill.publisher.verified ? <Icon name="check" /> : null}</p>
      {skill.description ? <p class="install-description">{skill.description}</p> : null}
    </div>
    <section class="install-review" aria-label="Review installation">
      <h2>Review installation</h2>
      <dl>
        <div><dt>Workspace</dt><dd>{review.workspaces.length > 1 ? <select aria-label="Installation workspace" value={workspace} onChange={(event) => review.choose(event.currentTarget.value)}>
          {review.workspaces.map((option) => <option key={option.id} value={option.id}>{option.name}</option>)}
        </select> : workspace ? wsName(workspace) : "Choose a workspace"}</dd></div>
        <div><dt>Version</dt><dd><code>{review.version ?? skill.version}</code></dd></div>
        <div><dt>Package</dt><dd><code>{skill.package}</code></dd></div>
      </dl>
      {review.version && review.version !== skill.version ? <p class="quiet">You opened version {review.version}. The registry lists {skill.version} as current.</p> : null}
      {act.refused ? <p class="setup-error" role="alert">{act.refused}</p> : null}
      <footer>{install}</footer>
    </section>
  </article>;
  return <article class="mdetail">{back}
    <div class="sk"><Tile name={skill.name} src={skill.mark_url} cls="xxl" /><div><h2 class={skill.title ? undefined : "nm"}>{skill.title ?? skill.name}</h2>
      <div class="meta"><code>{skill.package}</code><span>{skill.version}</span><Chip text={TIER[skill.tier] ?? skill.tier} cls={skill.tier} />{skill.maturity ? <Chip text={MATURITY[skill.maturity] ?? skill.maturity} /> : null}</div></div>
      <div class="skacts">{install}</div>
    </div>
    {act.refused ? <p class="ferr skerr" role="alert">{act.refused}</p> : null}
    {skill.description ? <p class="says">{skill.description}</p> : null}
    <Block label="Published by"><Facts rows={[["Publisher", skill.publisher.name], ["Handle", <code>{`@${skill.publisher.slug}`}</code>], registry && ["Registry", <code>{registry.replace(/^https?:\/\//, "")}</code>],
      elsewhere.length > 0 && ["Installed in", elsewhere.map((at) => `${wsName(at.workspace)} · ${at.version}`).join(", ")]]} /></Block>
  </article>;
}
