import type { ReadinessContract, SetupRequirementContract, WaitedRequestContract } from "@runxhq/contracts";
import { useEffect, useRef, useState } from "preact/hooks";

import type { ConnectionResult, LoopRef, SetupAction, SetupSubject } from "../runx/source.js";
import { draftValue, forgetDrafts, readDraft, writeDraft } from "./setupDrafts.js";
import { useApp, useCore, useTool } from "../store/app.js";
import { Btn, Confirm } from "../ui/kit.js";
import { Icon } from "../ui/icons.js";
import { ConnectorMark, ConnectorRow, ConnectorStack, costOf, useConnector } from "../ui/connector.js";
import { uri, type LoopView, type SlotSetup } from "../runx/views.js";
import { accountWords, operationWords } from "../ui/labels.js";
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
    if (!done.setup_revision) throw new Error("runx did not identify the loop revision.");
    return { revision: done.setup_revision, requirements: done.setup ?? [] };
  } : undefined;
}

export function SetupWait({ workspace, run, waited, who }: {
  readonly workspace: string;
  readonly run: string;
  readonly waited: WaitedRequestContract;
  /** The loop the run is of, by the name the person knows it. */
  readonly who?: string;
}) {
  const { commands, draftScope } = useApp();
  const retry = !!useTool("setup_retry");
  const canClose = !!useTool("answer");
  if (waited.request.kind !== "setup") return null;
  const wait = { run, request_digest: waited.request_digest };
  // Connecting one of a slot's connectors takes the run on by itself, so there's nothing to continue by hand.
  const slotted = waited.request.requirements.some((row) => row.kind === "slot");
  return <>
    {/* Each connection attached takes the run on at once: it checks again, and asks for whatever it still needs. */}
    <SetupConnections key={wait.request_digest} workspace={workspace} requirements={waited.request.requirements} subject={{ kind: "run", ...wait }} who={who}
      verified={retry ? () => void commands.run("setup_retry", { workspace, ...wait }) : undefined}
      continues={retry ? () => void commands.run("setup_retry", { workspace, ...wait }) : undefined} />
    <div class="setup-buttons">
      {slotted ? null : <Btn disabled={!retry} onClick={() => void commands.run("setup_retry", { workspace, ...wait })}>Continue run</Btn>}
      {canClose ? <Confirm label="Stop setup" ask="Close this run" says="Completed work stays in the run’s record." act={async () => {
        await commands.attempt("answer", { workspace, run, answers: { close: { outcome: "declined" } } });
        forgetDrafts(draftScope, ["setup-run", workspace, wait]);
      }} /> : null}
    </div>
  </>;
}

type SetupProps = {
  readonly workspace: string;
  readonly requirements: readonly SetupRequirementContract[];
  readonly subject?: SetupSubject;
  readonly verified?: () => void;
  readonly who?: string;
  /** Takes the waiting run on, once connecting one of a slot's connectors has answered what it waited on. */
  readonly continues?: () => void;
};

/** What a setup asks for: a slot none of whose connectors can serve, answered by connecting any one of them (§7.2.5),
    or each connection and file the run or loop needs. */
export function SetupConnections(props: SetupProps) {
  const slot = props.requirements.find((row): row is SlotSetup => row.kind === "slot");
  return slot
    ? <section aria-label="Setup required" class="conn-setup"><SlotChoice workspace={props.workspace} slot={slot} subject={props.subject} who={props.who} verified={() => { if (props.verified) props.verified(); else props.continues?.(); }} /></section>
    : <ConnectorSetups {...props} />;
}

/** What each connection still needs, in a word or two beside its name. */
const NEEDS: Record<Requirement["reason"], string> = {
  missing_instance: "Not connected", missing_scopes: "Needs more access", stale_binding: "Connector changed",
  revoked_instance: "Revoked", unusable_credential: "Can't read its key", ambiguous_credential: "Two keys set",
};
/** What one connection reaches for the loop or run: each operation it's asked for, in words, once. */
const reaches = (checks: readonly AccessCheck[]) => [...new Set(checks.flatMap((check) => check.operations).map(operationWords))].join(", ");
/** Why a connection is asked for, in one sentence, by what runx found. */
function why(setup: Requirement, provider: string, subject: "loop" | "run"): string {
  const held = setup.pinned ? accountWords(setup.pinned).name : undefined;
  switch (setup.reason) {
    case "missing_scopes": return `The ${provider} connection in use doesn't reach everything this ${subject} needs. Choose one that does.`;
    case "stale_binding": return `${provider}'s connector changed since this ${subject} was connected. Choose its connection again.`;
    case "revoked_instance": return `The ${provider} connection this ${subject} used${held ? `, ${held},` : ""} was revoked. Choose another.`;
    case "unusable_credential": return `runx can't read ${held ?? `the ${provider} key`} on the host. Attach it again.`;
    case "ambiguous_credential": return `More than one ${provider} key is set on the host. Choose the one this ${subject} uses.`;
    default: return `Choose how this ${subject} reaches ${provider}.`;
  }
}
function ConnectorName({ name }: { readonly name: string }) {
  return <b>{useConnector(name).title}</b>;
}

function ConnectorSetups({ workspace, requirements, subject, verified, who }: SetupProps) {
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
  const connectors = [...slots.values()].map((items) => items[0].setup.binding.connector);
  const useKey = group ? [group.setup.binding, group.setup.target, group.setup.scopes, group.setup.uses, group.setup.skill_scope] : [];
  const draftKey = [...namespace, "connection", ...useKey];
  // A priced connector connected for a run is connected with what its loop may spend a day, or the run would pass it
  // over at a limit of nothing.
  const needed = group ? requirements.find((row): row is Extract<SetupRequirementContract, { kind: "connector" }> => row.kind === "connector" && JSON.stringify(row.readiness.setup) === group.key) : undefined;
  const priced = !!needed?.readiness.cost?.usd_micro && subject?.kind === "run";
  const [perDay, setPerDay] = useState(DEFAULT_PER_DAY_USD);
  const limit = limitOf(perDay);
  return requirements.length ? <section aria-label="Setup required" class="conn-setup">
    {group || completed.length ? <ol class="conns">
      {completed.map(([key, item]) => <li key={key} class="conn done">
        <div class="conn-row"><ConnectorMark name={item.connector} cls="md" />
          <span class="conn-name"><ConnectorName name={item.connector} /><small>{item.credential ? "Key attached" : "Connected"}</small></span>
          <span class="conn-state good"><Icon name="check" /></span></div>
      </li>)}
      {[...slots].map(([key, items]) => {
        const open = key === active, setup = items[0].setup;
        return <li key={key} class={`conn${open ? " open" : ""}`}>
          <button type="button" class="conn-row" aria-expanded={open} disabled={applying || open} onClick={() => pick(key)}>
            <ConnectorMark name={setup.binding.connector} cls="md" />
            <span class="conn-name"><ConnectorName name={setup.binding.connector} /><small>{reaches(items)}{setup.target && connectors.indexOf(setup.binding.connector) !== connectors.lastIndexOf(setup.binding.connector) ? ` · ${setup.target}` : ""}</small></span>
            <span class="conn-state">{NEEDS[setup.reason]}</span>
          </button>
          {open ? <div class="conn-body"><Connection key={group!.key} workspace={workspace} setup={group!.setup} checks={checks} subject={subject}
            perDayUsd={priced && "ok" in limit ? limit.ok : undefined} held={priced && "error" in limit ? limit.error : undefined}
            spend={priced ? <SlotSpend connector={group!.setup.binding.connector} operation={checks[0].operations[0]} who={who} perDay={perDay} setPerDay={setPerDay} /> : undefined}
            draft={drafts.get(group!.key) ?? readDraft<ConnectionDraft>(draftScope, draftKey)} savedName={active ? saved.get(active) : undefined}
            sessionKey={[...namespace, "authorization", ...useKey]}
            keepDraft={(draft) => {
              drafts.set(group!.key, draft);
              writeDraft(draftScope, draftKey, { ...draft, entryOpened: false });
            }} busyChanged={setApplying}
            verified={(name) => {
              if (active) {
                setConfirmed((prior) => {
                  const next = new Map(prior).set(progressOf(group!.setup), { connector: group!.setup.binding.connector, credential: name !== undefined });
                  writeDraft(draftScope, progressKey, Object.fromEntries(next));
                  return next;
                });
                drafts.delete(group!.key);
                writeDraft(draftScope, draftKey, undefined);
                if (name) setSaved((prior) => new Map(prior).set(active, name));
              }
              verified?.();
            }} /></div> : null}
        </li>;
      })}
    </ol> : null}
    {requirements.map((requirement) => {
      if (requirement.kind === "skill_record") return <SkillRecord key={`${requirement.skill}/${requirement.method}/${requirement.key}`} requirement={requirement} workspace={workspace} />;
      if (requirement.kind === "model") return <div class="sf" key="model"><span class="sl2">Model</span><p class="sh2">{requirement.guidance}</p></div>;
      if (requirement.kind === "workspace_file") return <div class="sf" key={`${requirement.skill}/${requirement.method}/${requirement.input}`}>
        <code class="sl2">{requirement.path}</code><p class="sh2">{requirement.guidance}</p>
      </div>;
      if (requirement.kind === "environment") return <div class="sf" key={`${requirement.skill}/${requirement.method}`}>
        <span class="sl2">runx host environment</span><p class="sh2">Set {requirement.variables.join(", ")} on the runx host.</p>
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

function Connection({ workspace, setup, checks, subject, draft, savedName, sessionKey, keepDraft, busyChanged, verified, bare = false, perDayUsd, spend, held }: {
  /** Why nothing can be connected yet, such as a daily limit that doesn't read: every action waits on it. */
  readonly held?: string;
  /** What the loop may spend a day on a priced connector, set as it's connected: drawn under its heading. */
  readonly spend?: preact.ComponentChildren;
  /** Drawn under a row that already names the connector, as a slot's choice does: no heading of its own. */
  readonly bare?: boolean;
  /** The daily limit the person gave for a priced slot connector, saved with the connection. */
  readonly perDayUsd?: number;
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
  const ready = !!applyTool && !!subject && !held;
  const [pending, setPending] = useState<PendingConnection | undefined>(() => {
    const session_id = readDraft<string>(draftScope, sessionKey);
    return session_id ? { status: "pending", session_id } : undefined;
  });
  const restoreSession = useRef(Boolean(pending));
  const [manual, setManual] = useState(!navigator.locks);
  const [waitingForProvider, setWaitingForProvider] = useState(Boolean(pending));
  const [connected, setConnected] = useState<"account" | "credential">();
  const [busy, setBusy] = useState(false);
  const [checking, setChecking] = useState(false);
  const inFlight = useRef(false);
  const mounted = useRef(true);
  useEffect(() => () => { mounted.current = false; }, []);
  const [failure, setFailure] = useState("");
  // Under a choice's row, a connector a key is the only way into opens its entry at once.
  const onlyKey = !setup.instances?.length && !setup.stored?.length && setup.choices.every((choice) => choice.kind === "bind_credential");
  const [keyEntry, showKeyEntry] = useState(draft?.keyEntry ?? (Boolean(savedName) || onlyKey));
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
      // Serialize the entire read, claim, command and potential re-arm.
      // A tab that lost the race must not queue another automatic attempt.
      const submit = async () => {
        const prior = readDraft<string>(draftScope, sessionKey);
        if (prior && (action.kind === "begin_connect" || action.kind === "connect")) {
          action = { kind: "finish_connect", session_id: prior };
        }
        if (action.kind === "finish_connect") {
          if (prior !== action.session_id && (!manual || prior || background)) {
            if (mounted.current) setFailure("This authorization changed in another tab. Reload to check its status.");
            return;
          }
          // Remove the durable reference before sending, even on a manual
          // retry. Only a confirmed pending reply can re-arm polling.
          if (prior && !writeDraft(draftScope, sessionKey, undefined)) {
            if (mounted.current) setManual(true);
            if (background) return;
            throw new Error("Allow browser storage to resume this authorization safely.");
          }
          if (mounted.current) setManual(true);
        }
        const done = await commands.attempt("setup_apply", {
          workspace,
          subject,
          binding: setup.binding,
          uses: setup.uses ?? [],
          ...(setup.skill_scope ? { skill_scope: setup.skill_scope } : {}),
          scopes: setup.scopes,
          ...(setup.target ? { target: setup.target } : {}),
          ...(values ? { parameters: values } : {}),
          ...(perDayUsd != null && Number.isFinite(perDayUsd) ? { per_day_usd: perDayUsd } : {}),
          action,
        });
        if (done.connection?.status === "pending") {
          const saved = writeDraft(draftScope, sessionKey, done.connection.session_id);
          if (mounted.current) setManual(!saved || !navigator.locks);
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
            setFailure({ expired: "The authorization link expired. Connect again for a new link.",
              failed: "runx couldn’t verify the connection. Review the permissions and connect again." }[done.connection.reason]);
          }
        } else if (done.connection?.status === "entry_opened") {
          if (mounted.current) { setEntryOpened(true); remember({ entryOpened: true }); }
        } else {
          if (mounted.current) setFailure("runx did not confirm the connection.");
        }
      };
      if (navigator.locks) {
        await navigator.locks.request(JSON.stringify(["setup", draftScope, sessionKey]), { ifAvailable: true }, async (lock) => {
          if (lock) await submit();
          else if (!background && mounted.current) setFailure("This connection is being checked in another tab.");
        });
      } else if (!background) await submit();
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
    if (!session || !ready || !waitingForProvider || failure || manual) return;
    const check = () => {
      if (document.visibilityState === "visible" && readDraft<string>(draftScope, sessionKey) === session) {
        void run({ kind: "finish_connect", session_id: session }, undefined, true);
      }
    };
    if (restoreSession.current) {
      restoreSession.current = false;
      check();
    }
    const timer = window.setInterval(check, pollAfter);
    document.addEventListener("visibilitychange", check);
    window.addEventListener("focus", check);
    return () => {
      window.clearInterval(timer);
      document.removeEventListener("visibilitychange", check);
      window.removeEventListener("focus", check);
    };
  }, [session, ready, waitingForProvider, pollAfter, failure, manual]);
  const credential = setup.choices.flatMap((choice) => "credential" in choice && choice.credential ? [choice.credential] : [])[0];
  const provider = useConnector(setup.binding.connector).title;
  const local = setup.choices.find((choice) => choice.kind === "bind_credential");
  // A key the host already holds for this connector is offered by its name, beside any connection that already
  // serves; one a connection reads is offered once, as that connection.
  const offered = new Set(setup.instances?.map((instance) => accountWords(instance).name) ?? []);
  const keys = local ? (setup.stored ?? []).filter((name) => !offered.has(name)) : [];
  const useLabel = setup.instances?.length || keys.length ? "Use another key" : "Use a key";
  // What the person most likely does is drawn darkest: a connection or a key already on the host when there is one.
  const lead = setup.instances?.length || keys.length ? "" : "ink";
  const actions = applyTool?.properties?.action;
  const scopedChecks = (actions?.anyOf ?? actions?.oneOf)?.some((choice) => choice.properties?.kind?.const === "bind_secret" && !!choice.properties.checks)
    ? checks.slice(1).filter(({ setup: requirement }) => requirement.reason === setup.reason && requirement.choices.some((choice) => choice.kind === "bind_credential" && choice.credential === local?.credential))
      .map(({ setup: { scopes, target } }) => ({ scopes, target: target ?? null }))
    : [];
  const authorize = setup.choices.find((choice) => choice.kind === "begin_connect");
  // A connection this runx holds is made the same way, in the provider's own page.
  const connects = setup.choices.some((choice) => choice.kind === "connect");
  const providerUrl = authorizationLink(pending?.authorization_url);
  if (connected) return <div class="setup-action"><p class="conn-done" role="status"><Icon name="check" />{connected === "credential" ? "Key attached" : `${provider} connected`}</p></div>;
  return <div class="setup-action">
    {bare || pending ? null : <p class="conn-why">{why(setup, provider, subject?.kind === "run" ? "run" : "loop")}</p>}
    {pending ? null : spend}
    {failure ? <p role="alert" class="setup-error">{failure}</p> : null}
    {pending ? <div class="setup-authorization">
      <div class="setup-authorization-status" role="status">
        {busy || !providerUrl || waitingForProvider ? <strong>{busy || checking ? "Checking connection…" : "Waiting for authorization"}</strong> : null}
        <p>{failure ? "Check your connection before trying again." : waitingForProvider && manual ? "Automatic checks are unavailable. After authorizing, select Check connection." : waitingForProvider ? "runx checks your connection automatically. You can also check it here." : "Sign in and review the requested access in a new tab."}</p>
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
      {setup.instances?.length || keys.length ? <div class="choices">{setup.instances?.map((instance) => {
        const who = accountWords(instance);
        return <button type="button" key={instance.instance_id} class="choice" disabled={!ready || busy} onClick={() => void run({ kind: "select_instance", instance_id: instance.instance_id })}>
          <Icon name="key" /><span><b>{who.name}</b><small>{who.kind}</small></span><span class="choice-go">Use</span>
        </button>;
      })}{local ? keys.map((name) => <button type="button" key={name} class="choice" disabled={!ready || busy}
        onClick={() => void apply({ kind: "bind_secret", credential: local.credential, secret: name, ...(scopedChecks.length ? { checks: scopedChecks } : {}) })}>
        <Icon name="key" /><span><b>{name}</b><small>Key stored on the runx host</small></span><span class="choice-go">Use</span>
      </button>) : null}</div> : null}
      {setup.parameters ? <Control form={parameters} pointer="" /> : null}
      <div class="setup-buttons">
        {connects || (authorize && !authorize.credential) ? <Btn cls={lead} disabled={!ready || busy} onClick={() => void apply(connects ? { kind: "connect" } : { kind: "begin_connect" })}>{busy ? "Preparing sign-in…" : readDraft(draftScope, sessionKey) ? "Resume authorization" : `Connect ${provider}`} <Icon name="arrow" /></Btn> : null}
        {credential && !keyEntry ? <Btn cls={connects || (authorize && !authorize.credential) ? "" : lead} disabled={!ready || busy} onClick={() => { showKeyEntry(true); remember({ keyEntry: true }); }}>{useLabel}</Btn> : null}
        {setup.choices.some((choice) => choice.kind === "confirm_local_session") ? <Btn cls={lead} disabled={!ready || busy} onClick={() => void apply({ kind: "confirm_local_session" })}>Use local session</Btn> : null}
        {setup.choices.map((choice) => choice.kind === "restore_hosted_grant" ? <Btn key={choice.grant_id} cls="ink" disabled={!ready || busy} onClick={() => void apply({ kind: "select_hosted_grant", grant_id: choice.grant_id })}>Check connection</Btn> : null)}
      </div>
      {credential && keyEntry ? <div class="setup-key-entry">
        <p>{useStored ? "The name the key is stored under on the runx host." : "Name the key, then type it into the secure prompt on the runx host. It never passes through this browser."}</p>
        <label>Key name <input autoComplete="off" spellcheck={false} value={secret} onInput={(event) => {
          const name = event.currentTarget.value;
          setSecret(name); remember({ name });
        }} /></label>
        {entryOpened ? <p role="status">Type the key into the prompt on the runx host, then use it here.</p> : null}
        <div class="setup-buttons">
          {!entryOpened && !useStored ? <Btn cls="ink" disabled={!ready || busy || !secret.trim()} onClick={() => void run({ kind: "open_secure_entry", credential, secret: secret.trim() })}>Open the secure prompt</Btn>
            : local ? <Btn cls="ink" disabled={!ready || busy || !secret.trim()} onClick={() => void apply({ kind: "bind_secret", credential: local.credential, secret: secret.trim(), ...(scopedChecks.length ? { checks: scopedChecks } : {}) })}>Use this key</Btn>
              : authorize?.credential ? <Btn cls="ink" disabled={!ready || busy || !secret.trim()} onClick={() => void apply({ kind: "begin_connect", secret: secret.trim() })}>Use for hosted connection</Btn> : null}
        </div>
        {!entryOpened ? <button type="button" class="setup-text-button" disabled={busy} onClick={() => { setUseStored(!useStored); remember({ useStored: !useStored }); }}>{useStored ? "Store a new key instead" : "Use a key already on the host"}</button>
          : <button type="button" class="setup-text-button" disabled={!ready || busy || !secret.trim()} onClick={() => void run({ kind: "open_secure_entry", credential, secret: secret.trim() })}>Reopen secure prompt</button>}
        {local && authorize?.credential && (useStored || entryOpened) ? <button type="button" class="setup-text-button" disabled={!ready || busy || !secret.trim()} onClick={() => void apply({ kind: "begin_connect", secret: secret.trim() })}>Use for hosted connection</button> : null}
      </div> : null}
    </>}
    <p class="conn-access"><span>Access</span>{[...new Set(checks.flatMap((check) => check.setup.scopes))].map((scope) => <code key={scope}>{scope}</code>)}
      {[...new Set(checks.flatMap((check) => check.setup.target ? [check.setup.target] : []))].map((target) => <span key={target} class="conn-on">on <code>{target}</code></span>)}</p>
    {!applyTool || !subject ? <p class="setup-note">This action needs a connected runx host.</p> : null}
    {parameters.foot ? <p role="alert" class="setup-error">{parameters.foot}</p> : null}
  </div>;
}

/** A slot none of whose connectors can serve: each that could, free ones first, with what it takes, costs and reaches,
    and the person connects any one. A connector that needs nothing but this machine is used at a press; one that needs
    a key or an account opens its own connection in place, and one that charges sets what the loop may spend a day. */
function SlotChoice({ workspace, slot, subject, who, verified }: {
  readonly workspace: string;
  readonly slot: SlotSetup;
  readonly subject?: SetupSubject;
  readonly who?: string;
  readonly verified?: () => void;
}) {
  const { commands } = useApp(), core = useCore();
  const ready = !!useTool("setup_apply") && !!subject;
  const [chosen, choose] = useState<string>();
  const [more, showMore] = useState(false);
  const [done, setDone] = useState<string>();
  const [busy, setBusy] = useState(false);
  const [perDay, setPerDay] = useState(slot.money_limit_micro_usd ? (slot.money_limit_micro_usd / 1_000_000).toFixed(2) : DEFAULT_PER_DAY_USD);
  const limit = limitOf(perDay);
  const [failure, setFailure] = useState("");
  // A choice costs nothing when its quote is zero; one that states no price isn't free.
  const free = (choice: ReadinessContract) => choice.cost?.usd_micro === 0;
  // Free ones first, each kept in the order runx tries them; one connecting can't make serve, after them.
  const order = [...slot.choices].sort((a, b) => Number(!a.setup) - Number(!b.setup) || Number(!free(a)) - Number(!free(b)));
  const nameOf = (choice: ReadinessContract) => choice.setup?.binding.connector ?? choice.connector ?? choice.requirement;
  const names = order.map(nameOf);
  const unit = slot.operation.split(".")[0];
  const fold = order.length > 4 && !more;
  const shown = fold ? order.slice(0, 3) : order;
  const picked = order.find((choice) => nameOf(choice) === chosen)?.setup;
  const pickedFree = order.some((choice) => nameOf(choice) === chosen && free(choice));
  const use = async (setup: Requirement) => {
    if (!subject) return;
    setBusy(true);
    setFailure("");
    try {
      const parameters = schemaDefaults(setup.parameters as Schema | undefined);
      await commands.attempt("setup_apply", { workspace, subject, binding: setup.binding, uses: setup.uses ?? [], scopes: setup.scopes, ...(parameters && Object.keys(parameters).length ? { parameters } : {}), action: { kind: "confirm_local_session" } });
      setDone(setup.binding.connector);
      verified?.();
    } catch (error) {
      setFailure(error instanceof Error ? error.message : String(error));
    } finally { setBusy(false); }
  };
  if (done) return <div class="slot-choice">
    <ConnectorRow name={done} operation={slot.operation} cls="on" note={`Connected. runx uses it for ${slot.slot} from now on.`}><span class="setup-done"><Icon name="check" /></span></ConnectorRow>
  </div>;
  return <div class="slot-choice">
    <header>
      <ConnectorStack names={names} />
      <div>
        <h3>Connect one for {slot.slot}</h3>
        <p>{order.length === 1 ? `This connector can serve this ${unit}.` : order.length === 2 ? `Either can serve this ${unit}.` : `Any of these ${order.length} can serve this ${unit}.`} Connect one, and runx uses it from then on.</p>
      </div>
    </header>
    {picked ? <div class="slot-picked">
      <ConnectorRow name={picked.binding.connector} operation={slot.operation} cls="on">
        <button type="button" class="setup-text-button" onClick={() => choose(undefined)}>Change</button>
      </ConnectorRow>
      {pickedFree ? null : <SlotSpend connector={picked.binding.connector} operation={slot.operation} who={who} perDay={perDay} setPerDay={setPerDay} />}
      <Connection bare workspace={workspace} setup={picked} checks={[{ key: chosen!, setup: picked, operations: [slot.operation] }]} subject={subject}
        perDayUsd={!pickedFree && "ok" in limit ? limit.ok : undefined} held={!pickedFree && "error" in limit ? limit.error : undefined}
        sessionKey={["slot", workspace, slot.slot, picked.binding.connector]} keepDraft={() => undefined} busyChanged={() => undefined}
        verified={() => { setDone(picked.binding.connector); verified?.(); }} />
    </div> : <>
      <ul class="slot-list">{shown.map((choice) => {
        const connector = nameOf(choice), setup = choice.setup;
        // A session on this machine whose parameters its schema defaults is used at a press; anything else opens its own
        // connection, its parameters asked there.
        const atPress = !!setup && setup.choices.every((way) => way.kind === "confirm_local_session") && !setup.instances?.length
          && (!setup.parameters || schemaDefaults(setup.parameters as Schema) !== undefined);
        const why = choice.reasons.find((reason) => reason.outcome === "fail")?.detail;
        return <li key={connector}><ConnectorRow name={connector} operation={slot.operation} note={setup ? undefined : why}>
          {!setup ? null : atPress ? <Btn cls="ink" disabled={!ready || busy} onClick={() => void use(setup)}>Use</Btn>
            : <Btn disabled={!ready || busy} onClick={() => choose(connector)}>Connect</Btn>}
        </ConnectorRow></li>;
      })}
        {fold ? <li class="more"><button type="button" class="slot-more" onClick={() => showMore(true)}>
          <ConnectorStack names={order.slice(3).map(nameOf)} /><span>{`${order.length - 3} more ways to ${unit}`}</span><Icon name="chevron" />
        </button></li> : null}
      </ul>
    </>}
    {failure ? <p role="alert" class="setup-error">{failure}</p> : null}
    {!ready ? <p class="setup-note">This action needs a connected runx host.</p> : null}
  </div>;
}

/** The daily limit a priced connector connected for a run starts at, as Kam approved it (skill-composition §7,
    piece 4): one place, for every card that asks for one. */
const DEFAULT_PER_DAY_USD = "1.00";

/** A daily limit as the person typed it: a comma decimal reads as a point. Blank, not a number, zero or less is refused
    in place, and nothing is connected until it reads. */
export function limitOf(text: string): { readonly ok: number } | { readonly error: string } {
  const value = Number(text.trim().replace(",", "."));
  if (!text.trim() || !Number.isFinite(value)) return { error: "Give the limit in dollars, such as 1.50." };
  if (value <= 0) return { error: "Give a limit above $0: at $0 a day this connector would never be used." };
  return { ok: value };
}

/** The values a parameters schema defaults, by name; undefined when one it requires has no default, so the person gives
    it. */
function schemaDefaults(schema: Schema | undefined): Record<string, unknown> | undefined {
  if (!schema) return {};
  const properties = (schema.properties ?? {}) as Record<string, { default?: unknown }>;
  const values: Record<string, unknown> = {};
  for (const [name, property] of Object.entries(properties)) if (property.default !== undefined) values[name] = property.default;
  return ((schema.required ?? []) as readonly string[]).every((name) => name in values) ? values : undefined;
}

/** What a loop may spend a day on a connector that charges: its money limit, set as it's connected (§7.5, call 3). */
function SlotSpend({ connector, operation, who, perDay, setPerDay }: {
  readonly connector: string;
  readonly operation: string;
  readonly who?: string;
  readonly perDay: string;
  readonly setPerDay: (value: string) => void;
}) {
  const card = useConnector(connector), quote = card.costs?.[operation] ?? 0, unit = operation.split(".")[0];
  const limit = limitOf(perDay), calls = quote && "ok" in limit ? Math.floor((limit.ok * 1_000_000) / quote) : 0;
  return <SpendLimit who={who} perDay={perDay} setPerDay={setPerDay}>
    {calls ? `About ${calls.toLocaleString()} ${unit === "search" ? "searches" : `${unit}s`} a day at ${costOf(card, operation).words}. ` : ""}{card.title} bills your account; runx stops at this limit.
  </SpendLimit>;
}

/** What a loop may spend a day, typed in dollars, and under it what that limit is for; a limit that doesn't read says
    why in its place. */
function SpendLimit({ who, perDay, setPerDay, children, action }: {
  readonly who?: string;
  readonly perDay: string;
  readonly setPerDay: (value: string) => void;
  readonly children: preact.ComponentChildren;
  /** What sets it, where setting it is its own act. */
  readonly action?: preact.ComponentChildren;
}) {
  const limit = limitOf(perDay);
  return <div class={`slot-spend${"error" in limit ? " bad" : ""}`}>
    <label><span>{who ?? "This loop"} may spend up to</span>
      <span class="limit-in"><span class="money-in"><i>$</i><input inputMode="decimal" aria-invalid={"error" in limit} value={perDay} onInput={(event) => setPerDay(event.currentTarget.value)} /></span>
      <span>a day</span></span>
      {action}
    </label>
    {"error" in limit ? <p role="alert">{limit.error}</p> : <p>{children}</p>}
  </div>;
}
