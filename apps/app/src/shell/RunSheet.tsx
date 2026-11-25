/* A skill run once, from its page: which method, what it takes, and the press. Its fields are the method's own
   inputs, drawn and checked from the schema its skill declares, those it needs first; the run opens on its page. */
import { useEffect, useRef, useState } from "preact/hooks";

import type { SetupRequirementContract } from "@runxhq/contracts";
import { SetupConnections } from "../forms/SetupConnections.js";
import { Control, Field, useForm } from "../forms/Form.js";
import { draftValue, readDraft, writeDraft } from "../forms/setupDrafts.js";
import type { Schema } from "../forms/schema.js";
import type { Args } from "../runx/source.js";
import { uri, type LoopView, type RunView, type Skill } from "../runx/views.js";
import type { SheetOpen } from "../store/ui.js";
import { useApp, useCore, useTool, useView } from "../store/app.js";
import { Icon } from "../ui/icons.js";
import { Btn, Chip, Tile } from "../ui/kit.js";
import { runHref } from "../ui/runs.js";
import { defaultMethod, inWorkspace, isLoopAction, loopSkill, MethodChoice, runMethods, setupInputs } from "../ui/skills.js";
import { Modal, SheetClose } from "./Modal.js";

type Action = Extract<SheetOpen, { mode: "action" }>;
type Values = Args["skill_run"] | Args["loop_run"];

export function RunSheet() {
  const { ui } = useApp(), open = ui.sheet.value;
  const { skills } = useCore();
  const action = open?.mode === "action" ? open : undefined;
  const { data: view } = useView<LoopView>(action ? uri.loop(action.workspace, action.loop) : null);
  const command = useTool(action ? "loop_run" : "skill_run");
  if (!command || (open?.mode !== "run" && open?.mode !== "action")) return null;
  const available = skills?.skills ?? [];
  const calls = view?.file?.calls ?? view?.written?.calls ?? view?.summary.calls;
  const skill = open.mode === "run"
    ? available.find((entry) => entry.calls === open.skill && inWorkspace(entry, open.workspace))
    : calls ? loopSkill(available, open.workspace, calls) : undefined;
  if (!skill) return null;
  if (open.configuration && open.configuration.digest !== skill.package_digest) {
    const close = () => { ui.sheet.value = null; };
    return <Modal label="Configuration changed" close={close}>
      <div class="pin"><b class="ttl">Configuration changed</b><SheetClose onClick={close} /></div>
      <div class="sform"><p role="alert">Reopen setup to see the requirements for the current package.</p></div>
      <footer class="shfoot"><Btn onClick={close}>Close</Btn></footer>
    </Modal>;
  }
  const methods = action ? skill.methods.filter((method) => method.name === action.method && isLoopAction(method)) : runMethods(skill).filter((method) => open.mode !== "run" || !open.method || method.name === open.method);
  if (!methods.length) return null;
  return <Submit key={`${open.workspace}/${skill.package_digest}/${action?.loop ?? ""}/${action?.method ?? (open.mode === "run" ? open.method ?? "" : "")}`}
    skill={skill} methods={methods} action={action} prefilled={open.mode === "run" ? open.inputs : undefined} loopInputs={view?.file?.inputs ?? view?.written?.inputs ?? {}}
    workspace={open.workspace} command={command} configuration={open.configuration} close={() => { ui.sheet.value = null; }} />;
}

function Submit({ skill, workspace, command, methods, action, prefilled, loopInputs, configuration, close }: {
  readonly skill: Skill; readonly workspace: string; readonly command: Schema; readonly methods: Skill["methods"];
  readonly action?: Action; readonly prefilled?: Readonly<Record<string, unknown>>; readonly loopInputs: Readonly<Record<string, unknown>>; readonly close: () => void;
  readonly configuration?: Action["configuration"];
}) {
  const { commands, draftScope } = useApp(), { wsName, settings } = useCore();
  const canContinue = !!useTool("setup_retry");
  const submission = useRef<{ readonly inputs: string; readonly id: string }>();
  const draftKey = ["run-form", workspace, skill.package_digest, action?.loop, methods.map((entry) => entry.name)];
  const [draft] = useState(() => configuration ? undefined
    : readDraft<{ method: string; inputs?: Readonly<Record<string, unknown>>; brief?: string }>(draftScope, draftKey));
  const [draftSaved, setDraftSaved] = useState<boolean>();
  // The method a bare call of the skill selects, or its only one; with neither, the person says which.
  const selected = defaultMethod(skill);
  const [method, setMethod] = useState(() => methods.find((candidate) => candidate.name === draft?.method)
    ?? (selected && methods.includes(selected) ? selected : methods.length === 1 ? methods[0] : undefined));
  const [all, setAll] = useState(!!action || !!configuration || !!draft);
  const [requirements, setRequirements] = useState<readonly SetupRequirementContract[]>([]);
  const [waitingRun, setWaitingRun] = useState<string>();
  const { data: runView } = useView<RunView>(waitingRun ? uri.run(workspace, waitingRun) : null);
  const setup = runView?.waiting.find((waited) => waited.request.kind === "setup");
  const described = method && configuration?.schema ? { ...method, input_schema: configuration.schema } : method;
  const { schema: inputs, defaults, looks } = setupInputs(described, settings, workspace, command.properties?.inputs);
  const takesBrief = !!command.properties?.brief;
  const names = Object.keys(inputs.properties ?? {}), needed = inputs.required?.length ?? 0, optional = names.length - needed;
  const inherited = Object.fromEntries(Object.entries(loopInputs).filter(([key]) => names.includes(key)));
  const form = useForm<Values>({ ...command, properties: { ...command.properties, inputs } }, action ? {
    workspace, loop: action.loop, method: action.method, inputs: { ...inherited, ...action.inputs, ...draft?.inputs },
  } : {
    workspace, skill: skill.calls, method: method?.name ?? "", package_digest: skill.package_digest, submission: crypto.randomUUID(),
    inputs: { ...defaults, ...prefilled, ...draft?.inputs }, ...(draft?.brief ? { brief: draft.brief } : {}),
  }, {
    "/inputs": { layout: "pairs", label: "Inputs", requiredOnly: !all },
    "/brief": { label: "Brief", widget: "textarea", rows: 3, placeholder: "What should Runx know for this run?" },
    ...looks,
  }, (value) => {
    if (!method || configuration || waitingRun) return;
    const brief = "brief" in value ? value.brief : undefined;
    setDraftSaved(writeDraft(draftScope, draftKey, {
      method: method.name, inputs: draftValue(inputs, value.inputs), brief,
    }));
  });
  const choose = (name: string) => {
    if (name === method?.name) return;
    const picked = methods.find((entry) => entry.name === name);
    setMethod(picked); setAll(false); setRequirements([]); setWaitingRun(undefined);
    form.reset({ ...form.value, method: name, inputs: setupInputs(picked, settings, workspace).defaults });
  };
  const run = () => form.submit(async (value) => {
    const start = async () => {
      if ("loop" in value) return commands.attempt("loop_run", value);
      const encoded = JSON.stringify([value.method, value.inputs, value.brief]);
      if (submission.current?.inputs !== encoded) submission.current = { inputs: encoded, id: crypto.randomUUID() };
      return commands.attempt("skill_run", { ...value, submission: submission.current.id });
    };
    const done = await start();
    writeDraft(draftScope, draftKey, undefined);
    if (done.setup?.length) {
      setRequirements(done.setup);
      setWaitingRun(done.run);
      return;
    }
    if (!done.run) throw new Error("runx didn't say which run it started.");
    close(); location.hash = runHref(workspace, done.run);
  });
  const submit = () => {
    if (!waitingRun) return run();
    if (!setup || !canContinue) return;
    return form.perform(async () => {
      await commands.attempt("setup_retry", { workspace, run: waitingRun, request_digest: setup.request_digest });
      close(); location.hash = runHref(workspace, waitingRun);
    });
  };
  useEffect(() => {
    const key = (event: KeyboardEvent) => { if ((event.metaKey || event.ctrlKey) && event.key === "Enter") { event.preventDefault(); if (method) void submit(); } };
    document.addEventListener("keydown", key, true);
    return () => document.removeEventListener("keydown", key, true);
  });
  const flags = method?.pauses || method?.spends ? <span class="flags">{method.pauses ? <Chip text="Can pause for you" cls="you" /> : null}{method.spends ? <Chip text="Can spend" cls="late" /> : null}</span> : null;
  const verb = configuration ? "Configure" : "Run";
  return <Modal label={action ? `${verb} ${action.method} on ${action.loop}` : `${verb} ${skill.name}`} close={close} busy={form.busy}>
    <div class="pin"><Tile name={skill.name} mark={skill.mark} cls="md" /><b class="ttl">{verb}</b><code>{method ? `${action?.loop ?? skill.name}#${method.name}` : skill.name}</code><SheetClose onClick={close} disabled={form.busy} /></div>
    <form onSubmit={(event) => { event.preventDefault(); void submit(); }}>
      <div class="sform">
        {!waitingRun ? <>
        {methods.length > 1 ? <div class="sf"><span class="sl2">Method</span><div class="fc"><div class="what"><MethodChoice methods={methods} value={method?.name ?? ""} pick={choose} />{flags}</div>{method?.purpose ? <em class="sh2">{method.purpose}</em> : null}</div></div>
          : method?.purpose || flags ? <div class="what"><p>{method?.purpose}</p>{flags}</div> : null}
        {takesBrief ? <Field form={form} pointer="/brief" /> : null}
        {names.length ? <Field form={form} pointer="/inputs">
          {all || needed ? <Control form={form} pointer="/inputs" /> : null}
          {optional && !all ? <button type="button" class="plus" onClick={() => setAll(true)}><Icon name="plus" />{optional === 1 ? "1 optional input" : `${optional} optional inputs`}</button> : null}
        </Field> : null}
        </> : null}
        {waitingRun && !setup ? <p class="sh2">Loading setup…</p> : <SetupConnections workspace={workspace}
          requirements={setup?.request.kind === "setup" ? setup.request.requirements : requirements}
          subject={setup && waitingRun ? { kind: "run", run: waitingRun, request_digest: setup.request_digest } : undefined} />}
      </div>
      <footer class="shfoot">
        {form.foot ? <span class="said" role="alert">{form.foot}</span> : <span class="said note" role="status">{draftSaved === true && !waitingRun ? "Draft saved on this device" : draftSaved === false && !waitingRun ? "Draft couldn’t be saved on this device" : `In ${wsName(workspace)}`}</span>}
        {!waitingRun && (draftSaved || draft) ? <Btn cls="quiet" disabled={form.busy} onClick={() => {
          writeDraft(draftScope, draftKey, undefined); close();
        }}>Discard edits</Btn> : null}
        {waitingRun ? <a class="btn" href={runHref(workspace, waitingRun)} onClick={close}>Open run</a> : <Btn disabled={form.busy} onClick={close}>{draftSaved || draft ? "Finish later" : "Cancel"}</Btn>}
        <Btn cls="ink" kbd="⌘↵" disabled={form.busy || !method || (!!waitingRun && (!setup || !canContinue))} type="submit">{waitingRun ? (form.busy ? "Continuing…" : "Continue run") : configuration ? (form.busy ? "Saving…" : "Save configuration") : (form.busy ? "Starting…" : "Run")}</Btn>
      </footer>
    </form>
  </Modal>;
}
