import { useState } from "preact/hooks";
import type { SetupRequirementContract } from "@runxhq/contracts";
import { SetupConnections } from "../forms/SetupConnections.js";
import type { LoopRef } from "../runx/source.js";
import { useCore } from "../store/app.js";
import { Icon } from "../ui/icons.js";
import { Btn } from "../ui/kit.js";
import { LoopTile } from "../ui/tiles.js";
import { Modal, SheetFoot, SheetHead } from "./Modal.js";

/** A loop's setup, as every sheet is drawn: what the loop does, then each thing it needs before it can start, and the
    start itself once nothing is left. */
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
  const { loopAt } = useCore();
  const [discarding, confirmDiscard] = useState(false);
  const brief = loopAt(at.workspace, at.loop)?.brief;
  const ready = Boolean(revision && !requirements.length && !error);
  const left = requirements.length;
  return <Modal label={`Set up ${at.loop}`} close={close} busy={reviewing} cls="setup-sheet">
    <SheetHead title="Set up" code={at.loop} tile={<LoopTile workspace={at.workspace} name={at.loop} cls="md" />} close={close} busy={reviewing} />
    <div class="sform setup-body" aria-busy={reviewing}>
      {brief ? <p class="setup-lede">{brief}</p> : null}
      {left ? <SetupConnections key={JSON.stringify([at.workspace, at.loop, revision])} workspace={at.workspace} requirements={requirements}
        subject={revision ? { kind: "loop", loop: at.loop, revision } : undefined} verified={check} />
        : ready ? <div class="setup-ready"><span><Icon name="check" /></span><div><h3 role="status">{start ? `${at.loop} is ready to start` : "Setup is complete"}</h3>
          <p>{start ? "Everything it needs is connected. Starting it turns on its wakes." : "Everything it needs is connected."}</p></div></div>
          : !error ? <p role="status" class="setup-note">Checking what it needs…</p> : null}
      {error ? <p class="setup-error" role="alert">{error}</p> : null}
    </div>
    {discarding
      ? <SheetFoot alert said="Remove this draft loop and the accounts chosen for it? Stored credentials stay on the host.">
        <Btn disabled={reviewing} onClick={() => confirmDiscard(false)}>Keep it</Btn>
        <Btn cls="bad" disabled={reviewing} onClick={discard}>Discard draft</Btn>
      </SheetFoot>
      : <SheetFoot aside={discard ? <Btn cls="quiet" disabled={reviewing} onClick={() => confirmDiscard(true)}>Discard setup</Btn> : undefined}
        said={reviewing && left ? "Checking again…" : undefined}>
        <Btn onClick={close} disabled={reviewing}>{start && !ready ? "Finish later" : start ? "Not now" : "Done"}</Btn>
        {error && check ? <Btn disabled={reviewing} onClick={check}>Check again</Btn> : null}
        {start ? <Btn cls="go" disabled={!ready || reviewing} onClick={start}><Icon name="run" />Start loop</Btn> : null}
      </SheetFoot>}
  </Modal>;
}
