/* Talk to runx: the workspace's conversation. What the person says here is a message to the loop runx names as its
   conversation, each answered by a run of it, and the thread is that loop's messages with their answers: nothing of
   it is kept here. What runx does at once, a command or a place, is found by the same words, so there is one box to
   say anything to runx. */
import { useEffect, useRef } from "preact/hooks";

import { useApp, useCore, useView } from "../../store/app.js";
import { useEntries, type Entry } from "../../ui/entries.js";
import { Icon } from "../../ui/icons.js";
import { Btn, Seg, Unread } from "../../ui/kit.js";
import { TALK } from "../../ui/labels.js";
import { laneOf, useMonth } from "../../ui/schedule.js";
import { LoopTile } from "../../ui/tiles.js";
import { uri, type LoopView } from "../../runx/views.js";
import { SetupConnections } from "../../forms/SetupConnections.js";
import { Composer } from "./Composer.js";
import { Thread } from "./Thread.js";

export function Talk() {
  const { ui, commands: actions } = useApp(), { loopsDocs, loops, settings, served, unread, wsName } = useCore(), month = useMonth(), commands = useEntries(), scroll = useRef<HTMLDivElement>(null);
  const docs = loopsDocs ?? [], doc = docs.find((served) => served.workspace === ui.talk.workspace.value) ?? docs[0];
  const workspace = doc?.workspace ?? "", conversation = doc?.conversation;
  const { data: view } = useView<LoopView>(conversation ? uri.loop(workspace, conversation) : null);
  const plan = view?.setup;
  const messages = (conversation ? laneOf(month, workspace, conversation)?.messages : undefined) ?? [];
  // A loop's name after @ says the words about that loop: runx answers about it, or the loop itself where it answers.
  const here = loops.filter((loop) => loop.workspace === workspace);
  const about = here.find((loop) => loop.name === ui.talk.about.value)?.name;
  const entries: Entry[] = [...here.map((loop): Entry => ({ label: `@${loop.name}`, tool: `about ${loop.name}`, hint: "say it about this loop", go: () => { ui.talk.about.value = loop.name; } })), ...commands];
  const answering = [...messages].reverse().find((message) => message.answer?.as === "answering")?.answer?.run;
  // The newest turn stays in sight as the thread grows and as an answer lands.
  const stands = messages.map((message) => message.answer?.as ?? "-").join("");
  useEffect(() => { const el = scroll.current; if (el) el.scrollTop = el.scrollHeight; }, [stands, workspace]);
  if (!served) return <Unread title={TALK} error={unread.loops} cls="talk" />;
  return <section class={`page talk${messages.length ? "" : " none"}`}>
    <header class="ph">
      <h1>{TALK}</h1>
      {docs.length > 1 ? <div class="scope"><Seg<string> options={docs.map((served) => [served.workspace, wsName(served.workspace)] as const)} value={workspace} pick={(id) => { ui.talk.workspace.value = id; ui.talk.about.value = null; }} /></div> : null}
    </header>
    {conversation && plan ? <section class="pad">
      <SetupConnections workspace={workspace} requirements={plan.requirements} subject={{ kind: "loop", loop: conversation, revision: plan.revision }} />
      <Btn onClick={() => void actions.run("loop_start", { workspace, loop: conversation, expected_revision: plan.revision })}>Start conversation</Btn>
    </section> : null}
    <div class="t-scroll" ref={scroll}>{messages.length ? <Thread workspace={workspace} lanes={month?.lanes ?? []} messages={messages} /> : null}</div>
    <footer class="t-foot">
      {conversation ? <>
        <Composer key={workspace} workspace={workspace} loop={about ?? conversation} placeholder={TALK} entries={entries} answering={answering} focus
          over={about ? <button type="button" class="t-about" title="Say it to runx itself" onClick={() => { ui.talk.about.value = null; }}><LoopTile workspace={workspace} name={about} />{about}<Icon name="cross" /></button> : null}
          leave={() => { location.hash = ui.talk.from.peek() || "#today"; }} sent={() => { ui.talk.about.value = null; }} />
        <p class="c-hint"><span><kbd>↵</kbd>send</span><span><kbd>⇧↵</kbd>new line</span><span><kbd>@</kbd>a loop</span><span><kbd>esc</kbd>back</span></p>
      </> : <p class="t-none">{`runx${settings ? ` ${settings.runx.version}` : ""} serves no conversation yet.`}</p>}
    </footer>
  </section>;
}
