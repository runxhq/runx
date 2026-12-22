/* Talk to runx: the workspace's conversation. What the person says here is a message to the loop runx names as its
   conversation, each answered by a run of it, and the thread is that loop's messages with their answers: nothing of
   it is kept here. What runx does at once, a command or a place, is found by the same words, so there is one box to
   say anything to runx. */
import { useRef } from "preact/hooks";

import { useApp, useCore, useView } from "../../store/app.js";
import { useEntries, type Entry } from "../../ui/entries.js";
import { Icon } from "../../ui/icons.js";
import { Seg } from "../../ui/kit.js";
import { TALK } from "../../ui/labels.js";
import { laneOf, monthAt, useMonth } from "../../ui/schedule.js";
import { LoopTile } from "../../ui/tiles.js";
import { uri, type LoopView, type RunView } from "../../runx/views.js";
import { SetupConnections } from "../../forms/SetupConnections.js";
import { Composer, StopReply } from "./Composer.js";
import { useFollow } from "./follow.js";
import { answeringRun, Thread } from "./Thread.js";

export function Talk() {
  const { ui, now, moves } = useApp(), { loopsDocs, loops, settings, served, unread, wsName } = useCore(), month = useMonth(), commands = useEntries();
  const docs = loopsDocs ?? [], doc = docs.find((served) => served.workspace === ui.talk.workspace.value) ?? docs[0];
  const workspace = doc?.workspace ?? "", conversation = doc?.conversation.name;
  const { data: view } = useView<LoopView>(conversation ? uri.loop(workspace, conversation) : null);
  // What it still needs set up, asked in the thread where what's said waits for it: once it's done, a run takes it.
  const plan = view?.setup?.requirements.length ? view.setup : undefined;
  const messages = (conversation ? laneOf(month, workspace, conversation)?.messages : undefined) ?? [];
  // A loop's name after @ says the words about that loop: runx answers about it, or the loop itself where it answers.
  const here = loops.filter((loop) => loop.workspace === workspace);
  // The run they were looking at goes with what they say next, and so does its loop, unless they say it's about
  // another.
  const run = ui.talk.run.value ?? undefined;
  const { data: ran } = useView<RunView>(run ? uri.run(workspace, run) : null);
  const about = here.find((loop) => loop.name === (ui.talk.about.value ?? ran?.wake?.loop))?.name;
  const destination = about ? doc?.loops.find((loop) => loop.name === about) : doc?.conversation;
  const entries: Entry[] = [...here.filter((loop) => loop.can.includes("message")).map((loop): Entry => ({ label: `@${loop.name}`, tool: `about ${loop.name}`, hint: "say it about this loop", go: () => { ui.talk.about.value = loop.name; } })), ...commands];
  const answering = answeringRun(messages, doc?.conversation.live?.run);
  const sending = ui.talk.sending.value?.workspace === workspace ? ui.talk.sending.value : null;
  // A subscription can deliver the saved message before the command's reads finish.
  // Keep showing updates to existing turns, then reveal new turns as the sending row goes away.
  const shown = sending ? messages.filter((message) => sending.shown.has(message.id)) : messages;
  const drawn = messages.length > 0 || !!sending || !!plan;
  const follow = useFollow(workspace);
  // A reply that landed while they were elsewhere in the thread is named on the way back to its end.
  const replied = shown.filter((message) => message.answer?.as === "replied").length, seen = useRef(replied);
  if (!follow.left || !follow.below) seen.current = replied;
  if (!served) return <section class="page talk" aria-label={TALK}>{unread.loops && <p class="unread">{unread.loops}</p>}</section>;
  return <section class={`page talk${drawn ? "" : " none"}`} aria-label={TALK} onKeyDown={follow.onKeyDown}>
    <div class="t-scroll" ref={follow.scroll} onScroll={follow.onScroll} onClickCapture={follow.onClickCapture}>{drawn ? <Thread workspace={workspace} lanes={month?.lanes ?? []} messages={shown} sending={sending}
      asks={conversation && plan ? <SetupConnections workspace={workspace} requirements={plan.requirements} subject={{ kind: "loop", loop: conversation, revision: plan.revision }} who={TALK} /> : null} /> : null}</div>
    <footer class="t-foot">
      {docs.length > 1 ? <div class="t-workspaces" role="group" aria-label="Workspace">
        <Seg<string> options={docs.map((served) => [served.workspace, wsName(served.workspace)] as const)} value={workspace}
          pick={(id) => { ui.talk.workspace.value = id; ui.talk.about.value = null; ui.talk.run.value = null; }} />
      </div> : null}
      {follow.below && drawn ? <button type="button" class={`t-latest${replied > seen.current ? " new" : ""}`} onClick={follow.toEnd}><Icon name="up" />{replied > seen.current ? "New reply" : "Latest"}</button> : null}
      {conversation && destination?.can.includes("message") ? <>
        <Composer key={workspace} workspace={workspace} loop={about ?? conversation} run={run} placeholder={TALK} entries={entries} answering={answering} focus
          over={about || run ? <>
            {run ? <button type="button" class="t-about" title={`Say it without run ${run}`} onClick={() => { ui.talk.run.value = null; }}><Icon name="run" />{ran ? `${ran.run.skill}#${ran.run.method}` : run}<Icon name="cross" /></button> : null}
            {about ? <button type="button" class="t-about" title="Say it to runx itself" onClick={() => { ui.talk.about.value = null; ui.talk.run.value = null; }}><LoopTile workspace={workspace} name={about} />{about}<Icon name="cross" /></button> : null}
          </> : null}
          leave={() => { location.hash = ui.talk.from.peek() || "#today"; }} sent={() => { ui.talk.about.value = null; ui.talk.run.value = null; }}
          shownIn={monthAt(now.value)} saying={(text) => {
            ui.talk.sending.value = text === null ? null : {
              workspace, text, ...(about ? { about } : {}), at: moves.peek() ? Date.now() : now.peek(),
              shown: new Set(messages.map((message) => message.id)),
            };
            if (text !== null) follow.toEnd();
          }} />
        <p class="c-hint"><span><kbd>↵</kbd>send</span><span><kbd>⇧↵</kbd>new line</span><span><kbd>@</kbd>a loop</span><span><kbd>esc</kbd>back</span></p>
      </> : conversation ? <p class="t-none">This conversation cannot receive new messages. {answering ? <StopReply workspace={workspace} answering={answering} /> : null} {about ? <button type="button" onClick={() => { ui.talk.about.value = null; ui.talk.run.value = null; }}>Return to runx</button> : null}</p> : <p class="t-none">{`runx${settings ? ` ${settings.runx.version}` : ""} serves no conversation yet.`}</p>}
    </footer>
  </section>;
}
