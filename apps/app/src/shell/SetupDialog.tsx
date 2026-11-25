import { useState } from "preact/hooks";
import type { SetupRequirementContract } from "@runxhq/contracts";
import { SetupConnections } from "../forms/SetupConnections.js";
import type { LoopRef } from "../runx/source.js";
import { useCore } from "../store/app.js";
import { Icon } from "../ui/icons.js";
import { Btn } from "../ui/kit.js";
import { Modal, SheetClose } from "./Modal.js";

export function SetupDialog({ at, revision, requirements, reviewing, error, close, start, check, discard }: {
  readonly at: LoopRef;
  readonly revision?: string;
  readonly requirements: readonly SetupRequirementContract[];
  readonly reviewing?: boolean;
  readonly error?: string;
  readonly close: () => void;
  readonly start?: () => void;
  readonly check?: () => void;
  readonly discard?: () => void;
}) {
  const { wsName } = useCore();
  const [discarding, confirmDiscard] = useState(false);
  const name = at.loop.replace(/-/g, " ").replace(/^./u, (letter) => letter.toUpperCase());
  const ready = Boolean(revision && !requirements.length && !error);
  return <Modal label={`Set up ${name}`} close={close} busy={reviewing} cls="setup-dialog">
    <div class="setup-hero">
      <div class="setup-hero-top"><h2>Set up {name}</h2><SheetClose onClick={close} disabled={reviewing} /></div>
      <p>{wsName(at.workspace)} workspace</p>
    </div>
    <div class="setup-dialog-body" aria-busy={reviewing}>
      {requirements.length ? <SetupConnections key={JSON.stringify([at.workspace, at.loop, revision])} workspace={at.workspace} requirements={requirements}
        subject={revision ? { kind: "loop", loop: at.loop, revision } : undefined} verified={check} />
        : ready ? <div class="setup-ready"><span><Icon name="check" /></span><div><h3 role="status">{start ? `Ready to start ${at.loop}.` : "Setup is complete."}</h3><p>{start ? "Start the loop to enable its configured triggers." : "The declared connections and configuration are in place."}</p></div></div>
          : !error ? <p role="status" class="setup-note">Checking setup…</p> : null}
      {error ? <p class="setup-error" role="alert">{error}</p> : null}
      {reviewing && requirements.length ? <p class="setup-note" role="status">Checking the remaining requirements…</p> : null}
    </div>
    <footer class="setup-dialog-footer">
      {discard && !discarding ? <Btn cls="quiet" disabled={reviewing} onClick={() => confirmDiscard(true)}>Discard setup</Btn> : null}
      {discarding ? <>
        <span role="status" class="said">Remove this draft loop and its account choices? Shared credentials stay in the workspace.</span>
        <Btn disabled={reviewing} onClick={() => confirmDiscard(false)}>Keep setup</Btn>
        <Btn cls="bad" disabled={reviewing} onClick={discard}>Discard draft</Btn>
      </> : <>
      <Btn onClick={close} disabled={reviewing}>{start ? "Finish later" : "Done"}</Btn>
      {error && check ? <Btn cls="ink" disabled={reviewing} onClick={check}>Check again</Btn> : null}
      {start ? <Btn cls={ready ? "go" : ""} disabled={!ready || reviewing} onClick={start}><Icon name="run" />Start loop</Btn> : null}
      </>}
    </footer>
  </Modal>;
}
