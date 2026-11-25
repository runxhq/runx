import type { ReadinessContract, SetupRequirementContract, WaitedRequestContract } from "@runxhq/contracts";
import { useEffect, useRef, useState } from "preact/hooks";

import type { ConnectionResult, LoopRef, SetupAction, SetupSubject } from "../runx/source.js";
import { draftValue, forgetDrafts, readDraft, writeDraft } from "./setupDrafts.js";
import { useApp, useCore, useTool } from "../store/app.js";
import { Btn, Confirm } from "../ui/kit.js";
import { Icon } from "../ui/icons.js";
import { loopHref } from "../ui/runs.js";
import { inWorkspace } from "../ui/skills.js";
import { Control, useForm } from "./Form.js";
import type { Schema } from "./schema.js";

type Requirement = NonNullable<ReadinessContract["setup"]>;
type AccessCheck = { setup: Requirement; operations: string[] };
type ConfirmedConnection = { connector: string; credential: boolean };
type ConnectionDraft = {
  readonly name: string;
  readonly keyEntry: boolean;
  readonly useStored: boolean;
  readonly entryOpened: boolean;
  readonly parameters: Readonly<Record<string, unknown>>;
};
type PendingConnection = Extract<ConnectionResult, { status: "pending" }>;
const words = (id: string) => id.replace(/[\/_.-]+/g, " ").replace(/\b\p{L}/gu, (letter) => letter.toUpperCase());
const progressOf = ({ binding, uses, skill_scope, target, scopes }: AccessCheck["setup"]) =>
  JSON.stringify([binding.connector, skill_scope, uses?.length ? uses : [target, scopes]]);

function authorizationLink(value?: string | null): string | undefined {
  if (!value) return undefined;
  try {
    const url = new URL(value);
    if (url.protocol === "https:" && !url.username && !url.password) return url.href;
  } catch { /* Connect did not return a navigable URL. */ }
  return undefined;
}

/** The browser's current entry can reopen setup after a reload. The host still supplies the plan. */
export function rememberLoopSetup(at: LoopRef, open = true) {
  if (location.hash !== loopHref(at.workspace, at.loop)) return;
  history.replaceState({ ...history.state, runxSetup: open ? at : null }, "");
}
export function resumeLoopSetup(at: LoopRef): boolean {
  const saved = history.state?.runxSetup;
  return saved?.workspace === at.workspace && saved?.loop === at.loop;
}

export function useLoopSetup() {
  const { commands } = useApp();
  const served = useTool("setup_inspect");
  return served ? async (at: LoopRef) => {
    const done = await commands.attempt("setup_inspect", at);
    if (!done.setup_revision) throw new Error("Runx did not identify the loop revision.");
    return { revision: done.setup_revision, requirements: done.setup ?? [] };
  } : undefined;
}

export function SetupWait({ workspace, run, waited }: {
  readonly workspace: string;
  readonly run: string;
  readonly waited: WaitedRequestContract;
}) {
  const { commands, draftScope } = useApp();
  const retry = !!useTool("setup_retry");
  const canClose = !!useTool("answer");
  if (waited.request.kind !== "setup") return null;
  const wait = { run, request_digest: waited.request_digest };
  return <>
    <SetupConnections key={wait.request_digest} workspace={workspace} requirements={waited.request.requirements} subject={{ kind: "run", ...wait }} />
    <div class="setup-buttons">
      <Btn disabled={!retry} onClick={() => void commands.run("setup_retry", { workspace, ...wait })}>Continue run</Btn>
      {canClose ? <Confirm label="Stop setup" ask="Close this run" says="Completed work stays in the run’s record." act={async () => {
        await commands.attempt("answer", { workspace, run, answers: { close: { outcome: "declined" } } });
        forgetDrafts(draftScope, ["setup-run", workspace, wait]);
      }} /> : null}
    </div>
  </>;
}

export function SetupConnections({ workspace, requirements, subject, verified }: {
  readonly workspace: string;
  readonly requirements: readonly SetupRequirementContract[];
  readonly subject?: SetupSubject;
  readonly verified?: () => void;
}) {
  const { draftScope } = useApp();
  const namespace = subject?.kind === "loop"
    ? ["setup", workspace, subject.loop, subject.revision]
    : ["setup-run", workspace, subject && { run: subject.run, request_digest: subject.request_digest }];
  const progressKey = [...namespace, "confirmed"];
  const groups = new Map<string, AccessCheck>();
  const [picked, pick] = useState<string>();
  const [applying, setApplying] = useState(false);
  const [saved, setSaved] = useState<ReadonlyMap<string, string>>(() => new Map());
  const [drafts] = useState(() => new Map<string, ConnectionDraft>());
  const [confirmed, setConfirmed] = useState<ReadonlyMap<string, ConfirmedConnection>>(() =>
    new Map(Object.entries(readDraft<Record<string, ConfirmedConnection>>(draftScope, progressKey) ?? {})));
  for (const row of requirements) {
    if (row.kind !== "connector" || !row.readiness.setup) continue;
    const { setup, operation } = row.readiness;
    const key = JSON.stringify(setup);
    const group = groups.get(key) ?? { setup, operations: [] };
    if (!group.operations.includes(operation)) group.operations.push(operation);
    groups.set(key, group);
  }
  const slots = new Map<string, (AccessCheck & { key: string })[]>();
  for (const [key, group] of groups) {
    const { binding, uses, skill_scope, pinned, parameters } = group.setup;
    const slot = uses?.length ? JSON.stringify([binding, uses, skill_scope, pinned, parameters]) : key;
    const checks = slots.get(slot) ?? [];
    checks.push({ key, ...group });
    slots.set(slot, checks);
  }
  const active = picked && slots.has(picked) ? picked : slots.keys().next().value;
  const checks = active ? slots.get(active) ?? [] : [];
  const group = checks[0];
  const outstanding = new Set([...groups.values()].map(({ setup }) => progressOf(setup)));
  const completed = [...confirmed].filter(([key]) => !outstanding.has(key));
  const showProgress = slots.size + completed.length > 1;
  const connectors = [...slots.values()].map((items) => items[0].setup.binding.connector);
  const useKey = group ? [group.setup.binding, group.setup.target, group.setup.scopes, group.setup.uses, group.setup.skill_scope] : [];
  const draftKey = [...namespace, "connection", ...useKey];
  return requirements.length ? <section aria-label="Setup required" class="conn-setup">
    {group ? <div class={`setup-grid${showProgress ? "" : " single"}`}>
      {showProgress ? <aside class="setup-rail" aria-label="Connection progress">
        <h3>Connections</h3>
        {completed.map(([key, item]) => <div key={key} class="setup-rail-complete">
          <span class="setup-rail-icon"><Icon name="check" /></span>
          <span><strong>{words(item.connector)}</strong><small>{item.credential ? "Credential attached" : "Connected"}</small></span>
        </div>)}
        {[...slots].map(([key, items]) => <button key={key} type="button" aria-pressed={key === active} disabled={applying} onClick={() => pick(key)}>
          <span class="setup-rail-icon"><Icon name="key" /></span>
          <span><strong>{words(items[0].setup.binding.connector)}</strong>{connectors.indexOf(items[0].setup.binding.connector) !== connectors.lastIndexOf(items[0].setup.binding.connector)
            ? <small>{items[0].setup.target ?? items[0].operations.map(words).join(", ")}</small> : null}</span>
          <Icon name="chevron" />
        </button>)}
      </aside> : null}
      <Connection key={group.key} workspace={workspace} setup={group.setup} checks={checks} subject={subject}
        draft={drafts.get(group.key) ?? readDraft<ConnectionDraft>(draftScope, draftKey)} savedName={active ? saved.get(active) : undefined}
        sessionKey={[...namespace, "authorization", ...useKey]}
        keepDraft={(draft) => {
          drafts.set(group.key, draft);
          writeDraft(draftScope, draftKey, { ...draft, entryOpened: false });
        }} busyChanged={setApplying}
        verified={(name) => {
          if (active) {
            setConfirmed((prior) => {
              const next = new Map(prior).set(progressOf(group.setup), { connector: group.setup.binding.connector, credential: name !== undefined });
              writeDraft(draftScope, progressKey, Object.fromEntries(next));
              return next;
            });
            drafts.delete(group.key);
            writeDraft(draftScope, draftKey, undefined);
            if (name) setSaved((prior) => new Map(prior).set(active, name));
          }
          verified?.();
        }} />
    </div> : null}
    {requirements.map((requirement) => {
      if (requirement.kind === "skill_record") return <SkillRecord key={`${requirement.skill}/${requirement.method}/${requirement.key}`} requirement={requirement} workspace={workspace} />;
      if (requirement.kind === "model") return <div class="sf" key="model">
        <span class="sl2">Unattended model</span><p class="sh2">{requirement.guidance}</p>
      </div>;
      if (requirement.kind === "workspace_file") return <div class="sf" key={`${requirement.skill}/${requirement.method}/${requirement.input}`}>
        <code class="sl2">{requirement.path}</code><p class="sh2">{requirement.guidance}</p>
      </div>;
      if (requirement.kind === "environment") return <div class="sf" key={`${requirement.skill}/${requirement.method}`}>
        <span class="sl2">Runx host environment</span><p class="sh2">Set {requirement.variables.join(", ")} on the Runx host.</p>
      </div>;
      return null;
    })}
  </section> : null;
}

function SkillRecord({ requirement, workspace }: {
  readonly requirement: Extract<SetupRequirementContract, { kind: "skill_record" }>;
  readonly workspace: string;
}) {
  const { ui } = useApp(), { skills } = useCore();
  const { configure, key, guidance } = requirement;
  const skill = skills?.skills.find((skill) => skill.package_digest === configure.package_digest && inWorkspace(skill, workspace));
  const configuration = { digest: configure.package_digest, schema: configure.input_schema as Schema | undefined };
  const open = () => {
    if (configure.loop_name) {
      ui.sheet.value = { mode: "action", workspace, loop: configure.loop_name, method: configure.method, inputs: configure.inputs, configuration };
    } else if (skill) {
      ui.sheet.value = { mode: "run", workspace, skill: skill.calls, method: configure.method, inputs: configure.inputs, configuration };
    }
  };
  return <div class="sf"><code class="sl2">{key}</code><div class="fc">
    <p class="sh2">{guidance}</p>
    {(skill || configure.loop_name) ? <Btn onClick={open}>Configure</Btn> : null}
  </div></div>;
}

function Connection({ workspace, setup, checks, subject, draft, savedName, sessionKey, keepDraft, busyChanged, verified }: {
  readonly workspace: string;
  readonly setup: Requirement;
  readonly checks: readonly (AccessCheck & { key: string })[];
  readonly subject?: SetupSubject;
  readonly draft?: ConnectionDraft;
  readonly savedName?: string;
  readonly sessionKey: readonly unknown[];
  readonly keepDraft: (draft: ConnectionDraft) => void;
  readonly busyChanged: (value: boolean) => void;
  readonly verified: (storedName?: string) => void;
}) {
  const { commands, draftScope } = useApp();
  const applyTool = useTool("setup_apply");
  const ready = !!applyTool && !!subject;
  const [pending, setPending] = useState<PendingConnection | undefined>(() => {
    const session_id = readDraft<string>(draftScope, sessionKey);
    return session_id ? { status: "pending", session_id } : undefined;
  });
  const restoreSession = useRef(Boolean(pending));
  const [waitingForProvider, setWaitingForProvider] = useState(Boolean(pending));
  const [connected, setConnected] = useState<"account" | "credential">();
  const [busy, setBusy] = useState(false);
  const [checking, setChecking] = useState(false);
  const inFlight = useRef(false);
  const mounted = useRef(true);
  useEffect(() => () => { mounted.current = false; }, []);
  const [failure, setFailure] = useState("");
  const [keyEntry, showKeyEntry] = useState(draft?.keyEntry ?? Boolean(savedName));
  const [entryOpened, setEntryOpened] = useState(draft?.entryOpened ?? false);
  const [useStored, setUseStored] = useState(draft?.useStored ?? Boolean(savedName));
  const [secret, setSecret] = useState(draft?.name ?? savedName ?? "");
  const parameters = useForm(setup.parameters as Schema ?? { type: "object" }, draft?.parameters ?? {}, {},
    (value: Readonly<Record<string, unknown>>) => remember({}, value));
  const remember = (change: Partial<ConnectionDraft>, values = parameters.value) => {
    const safe = draftValue(setup.parameters as Schema, values) as Record<string, unknown> | undefined;
    keepDraft({ name: secret, keyEntry, useStored, entryOpened, parameters: safe ?? {}, ...change });
  };
  const apply = (action: SetupAction) => setup.parameters && (action.kind === "confirm_local_session" || action.kind === "bind_secret")
    ? parameters.submit((values) => run(action, values)) : run(action);
  const run = async (action: SetupAction, values?: Readonly<Record<string, unknown>>, background = false) => {
    if (inFlight.current || !subject) return;
    inFlight.current = true;
    busyChanged(true);
    if (background) setChecking(true);
    else setBusy(true);
    setFailure("");
    try {
      // Another tab may already have opened authorization for this exact use.
      const prior = action.kind === "begin_connect" ? readDraft<string>(draftScope, sessionKey) : undefined;
      if (prior) action = { kind: "finish_connect", session_id: prior };
      const done = await commands.attempt("setup_apply", {
        workspace,
        subject,
        binding: setup.binding,
        uses: setup.uses ?? [],
        ...(setup.skill_scope ? { skill_scope: setup.skill_scope } : {}),
        scopes: setup.scopes,
        ...(setup.target ? { target: setup.target } : {}),
        ...(values ? { parameters: values } : {}),
        action,
      });
      if (done.connection?.status === "pending") {
        writeDraft(draftScope, sessionKey, done.connection.session_id);
        if (mounted.current) {
          setPending(done.connection);
          if (!authorizationLink(done.connection.authorization_url)) setWaitingForProvider(true);
        }
      } else if (done.connection?.status === "selected") {
        writeDraft(draftScope, sessionKey, undefined);
        if (mounted.current) {
          setPending(undefined);
          setWaitingForProvider(false);
          setConnected(action.kind === "bind_secret" ? "credential" : "account");
          verified(action.kind === "bind_secret" ? action.secret : undefined);
        }
      } else if (done.connection?.status === "ended") {
        writeDraft(draftScope, sessionKey, undefined);
        if (mounted.current) {
          setPending(undefined);
          setWaitingForProvider(false);
          setFailure({ cancelled: "Authorization was cancelled. Connect again when you’re ready.",
            expired: "The authorization link expired. Connect again for a new link.",
            failed: "Runx couldn’t verify the connection. Review the permissions and connect again." }[done.connection.reason]);
        }
      } else if (done.connection?.status === "entry_opened") {
        if (mounted.current) { setEntryOpened(true); remember({ entryOpened: true }); }
      } else {
        if (mounted.current) setFailure("Runx did not confirm the connection.");
      }
    } catch (error) {
      if (mounted.current) setFailure(error instanceof Error ? error.message : String(error));
    } finally {
      inFlight.current = false;
      busyChanged(false);
      if (mounted.current) {
        if (background) setChecking(false);
        else setBusy(false);
      }
    }
  };
  const session = pending?.session_id;
  const pollAfter = Math.max(3_000, pending?.poll_after_ms ?? 3_000);
  useEffect(() => {
    if (!session || !ready || !waitingForProvider) return;
    const check = () => {
      if (document.visibilityState === "visible") void run({ kind: "finish_connect", session_id: session }, undefined, true);
    };
    if (restoreSession.current) {
      restoreSession.current = false;
      check();
    }
    const timer = failure ? undefined : window.setInterval(check, pollAfter);
    document.addEventListener("visibilitychange", check);
    window.addEventListener("focus", check);
    return () => {
      window.clearInterval(timer);
      document.removeEventListener("visibilitychange", check);
      window.removeEventListener("focus", check);
    };
  }, [session, ready, waitingForProvider, pollAfter, failure]);
  const credential = setup.choices.flatMap((choice) => "credential" in choice && choice.credential ? [choice.credential] : [])[0];
  const provider = words(setup.binding.connector);
  const useLabel = credential === "api_key" ? "Use an API key" : "Use a stored credential";
  const local = setup.choices.find((choice) => choice.kind === "bind_credential");
  const actions = applyTool?.properties?.action;
  const scopedChecks = (actions?.anyOf ?? actions?.oneOf)?.some((choice) => choice.properties?.kind?.const === "bind_secret" && !!choice.properties.checks)
    ? checks.slice(1).filter(({ setup: requirement }) => requirement.reason === setup.reason && requirement.choices.some((choice) => choice.kind === "bind_credential" && choice.credential === local?.credential))
      .map(({ setup: { scopes, target } }) => ({ scopes, target: target ?? null }))
    : [];
  const authorize = setup.choices.find((choice) => choice.kind === "begin_connect");
  const providerUrl = authorizationLink(pending?.authorization_url);
  if (connected) return <div class="setup-action">
    <header><span class="setup-action-icon"><Icon name="check" /></span><h3 role="status">{connected === "credential" ? "Stored credential attached" : `${provider} connected`}</h3></header>
  </div>;
  return <div class="setup-action">
    <header><span class="setup-action-icon"><Icon name="key" /></span><h3>{pending ? "Authorize" : setup.pinned ? "Reconnect" : "Connect"} {provider}</h3></header>
    {failure ? <p role="alert" class="setup-error">{failure}</p> : null}
    {!pending ? setup.pinned ? <p>Restore access to <strong>{setup.pinned.account ?? setup.pinned.principal}</strong> to continue.</p>
      : keyEntry && local ? <p>Choose the credential this {subject?.kind === "loop" ? "loop" : "run"} will use. Review the access it needs below.</p>
        : <p>Choose the account this {subject?.kind === "loop" ? "loop" : "run"} will use.</p> : null}
    {pending ? <div class="setup-authorization">
      <div class="setup-authorization-status" role="status">
        {busy || !providerUrl || waitingForProvider ? <strong>{busy || !providerUrl ? "Checking connection…" : "Waiting for authorization"}</strong> : null}
        <p>{waitingForProvider ? "Runx checks your connection automatically. You can also check it here." : "Sign in and review the requested access in a new tab."}</p>
      </div>
      <div class="setup-buttons">
        {providerUrl ? <a class="btn ink" href={providerUrl} target="_blank" rel="noreferrer" onClick={() => setWaitingForProvider(true)}>
          {waitingForProvider ? `Open ${provider} again` : `Open ${provider}`} <Icon name="arrow" />
        </a> : null}
        {waitingForProvider ? <Btn disabled={!ready || busy || checking} onClick={() => void run({ kind: "finish_connect", session_id: pending.session_id })}>Check connection</Btn> : null}
      </div>
      <button type="button" class="setup-text-button" disabled={busy || checking} onClick={() => {
        if (inFlight.current) return;
        setPending(undefined);
        setWaitingForProvider(false);
        setFailure("");
      }}>Back to connection choices</button>
    </div> : <>
      {setup.instances?.map((instance) => <Btn key={instance.instance_id} cls="setup-account" disabled={!ready || busy} onClick={() => void run({ kind: "select_instance", instance_id: instance.instance_id })}><Icon name="key" />Use {instance.account ?? instance.principal}<Icon name="chevron" /></Btn>)}
      {setup.parameters ? <Control form={parameters} pointer="" /> : null}
      <div class="setup-buttons">
        {authorize && !authorize.credential ? <Btn cls="ink" disabled={!ready || busy} onClick={() => void apply({ kind: "begin_connect" })}>{busy ? "Preparing sign-in…" : readDraft(draftScope, sessionKey) ? "Resume authorization" : "Connect account"} <Icon name="arrow" /></Btn> : null}
        {credential && !keyEntry ? <Btn cls={authorize && !authorize.credential ? "" : "ink"} disabled={!ready || busy} onClick={() => { showKeyEntry(true); remember({ keyEntry: true }); }}>{useLabel}</Btn> : null}
        {setup.choices.some((choice) => choice.kind === "confirm_local_session") ? <Btn cls="ink" disabled={!ready || busy} onClick={() => void apply({ kind: "confirm_local_session" })}>Use local session</Btn> : null}
        {setup.choices.map((choice) => choice.kind === "restore_hosted_grant" ? <Btn key={choice.grant_id} cls="ink" disabled={!ready || busy} onClick={() => void apply({ kind: "select_hosted_grant", grant_id: choice.grant_id })}>Check connection</Btn> : null)}
      </div>
      {credential && keyEntry ? <div class="setup-key-entry">
        <p>{useStored ? "Enter the name you saved on your Runx host." : "Give the credential a name, then enter the secret on your Runx host."}</p>
        <label>Stored secret name <input autoComplete="off" spellcheck={false} value={secret} onInput={(event) => {
          const name = event.currentTarget.value;
          setSecret(name); remember({ name });
        }} /></label>
        {entryOpened ? <p role="status">Finish the secure prompt on your host, then attach the credential here.</p> : null}
        <div class="setup-buttons">
          {!entryOpened && !useStored ? <Btn cls="ink" disabled={!ready || busy || !secret.trim()} onClick={() => void run({ kind: "open_secure_entry", credential, secret: secret.trim() })}>Enter secret on host</Btn>
            : local ? <Btn cls="ink" disabled={!ready || busy || !secret.trim()} onClick={() => void apply({ kind: "bind_secret", credential: local.credential, secret: secret.trim(), ...(scopedChecks.length ? { checks: scopedChecks } : {}) })}>Attach credential</Btn>
              : authorize?.credential ? <Btn cls="ink" disabled={!ready || busy || !secret.trim()} onClick={() => void apply({ kind: "begin_connect", secret: secret.trim() })}>Use for hosted connection</Btn> : null}
        </div>
        {!entryOpened ? <button type="button" class="setup-text-button" disabled={busy} onClick={() => { setUseStored(!useStored); remember({ useStored: !useStored }); }}>{useStored ? "Enter a new credential" : "Use a credential already on this host"}</button>
          : <button type="button" class="setup-text-button" disabled={!ready || busy || !secret.trim()} onClick={() => void run({ kind: "open_secure_entry", credential, secret: secret.trim() })}>Reopen secure prompt</button>}
        {local && authorize?.credential && (useStored || entryOpened) ? <button type="button" class="setup-text-button" disabled={!ready || busy || !secret.trim()} onClick={() => void apply({ kind: "begin_connect", secret: secret.trim() })}>Use for hosted connection</button> : null}
      </div> : null}
    </>}
    <details class="setup-permissions"><summary>Review permissions</summary>
      {checks.map((check) => <dl key={check.key}>
        <dt>Operations</dt><dd>{check.operations.map(words).join(", ")}</dd>
        <dt>Scopes</dt><dd>{check.setup.scopes.join(", ")}</dd>
        {check.setup.target ? <><dt>Resource</dt><dd>{check.setup.target}</dd></> : null}
      </dl>)}
    </details>
    {!ready ? <p class="setup-note">This action needs a connected Runx host.</p> : null}
    {parameters.foot ? <p role="alert" class="setup-error">{parameters.foot}</p> : null}
  </div>;
}
