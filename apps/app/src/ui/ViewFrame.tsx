/* A skill's page, framed. The page lays out what its skill's methods return; runx draws none of it. It runs sandboxed,
   scripts and nothing else, so it reaches no network, no storage and nothing of the app's. The app is its one way
   out: the page asks, by name, for one of its own skill's methods a person can run, the app runs it as the person
   would from Skills, and hands back what the run returned. Given a call's result already, as Talk is, the app hands
   that back for the same method and inputs, so the card shows what the model read. */
import { useEffect, useRef, useState } from "preact/hooks";

import { useApp, useCore, useView } from "../store/app.js";
import { uri, type RunView, type Skill, type SkillPage } from "../runx/views.js";
import { stepCalls } from "./runs.js";
import { runMethods } from "./skills.js";

/** A result the frame already holds: what one call of one method returned. The page's first read of that method is
    answered with it, so a card shows what the model read; the page's own result says which inputs it answers. */
export type Given = { readonly method: string; readonly result: unknown };
type Message = { readonly runx: "result"; readonly result: unknown } | { readonly runx: "error"; readonly message: string };
type Asked = { readonly id: number; readonly run: string };

/** The path of a workspace's own skill, from how a loop calls it. */
export const skillPath = (skill: Skill) => skill.calls.replace(/^\.\//, "");

export function ViewFrame({ workspace, skill, given, fit = true }: { readonly workspace: string; readonly skill: Skill; readonly given?: Given; readonly fit?: boolean }) {
  const { commands, ui } = useApp();
  const page = useView<SkillPage>(uri.view(workspace, skillPath(skill)));
  const frame = useRef<HTMLIFrameElement>(null);
  const [asked, setAsked] = useState<readonly Asked[]>([]);
  const [height, setHeight] = useState<number>();
  const usedGiven = useRef(false);
  const post = (message: Record<string, unknown>) => frame.current?.contentWindow?.postMessage(message, "*");
  const theme = ui.theme.value;
  useEffect(() => { post({ runx: "theme", theme }); }, [theme]);
  useEffect(() => {
    const listen = async (event: MessageEvent) => {
      if (event.source !== frame.current?.contentWindow) return;
      const message = event.data as { runx?: string; id?: number; method?: string; inputs?: unknown; height?: number } | null;
      if (message?.runx === "size" && typeof message.height === "number") { setHeight(Math.ceil(message.height)); return; }
      if (message?.runx !== "run" || typeof message.id !== "number") return;
      const id = message.id, answer = (reply: Message) => post({ ...reply, id });
      const method = runMethods(skill).find((held) => held.name === message.method);
      if (!method) return answer({ runx: "error", message: `${skill.name} has no method ${String(message.method)} a page can run` });
      const inputs = message.inputs && typeof message.inputs === "object" && !Array.isArray(message.inputs) ? (message.inputs as Record<string, unknown>) : {};
      if (given && !usedGiven.current && given.method === method.name) { usedGiven.current = true; return answer({ runx: "result", result: given.result }); }
      try {
        const done = await commands.attempt("skill_run", { workspace, skill: skill.calls, method: method.name, package_digest: skill.package_digest, submission: crypto.randomUUID(), inputs });
        if (done.setup?.length || !done.run) return answer({ runx: "error", message: `${skill.name} needs setting up first: open it in Skills.` });
        const run = done.run;
        setAsked((held) => [...held, { id, run }]);
      } catch (error) {
        answer({ runx: "error", message: error instanceof Error ? error.message : String(error) });
      }
    };
    addEventListener("message", listen);
    return () => removeEventListener("message", listen);
  }, [workspace, skill.package_digest, given]);
  if (!page.data) return <p class="unread">{page.error ? `This view's page couldn't be read: ${page.error}` : "Reading the page…"}</p>;
  return <>
    <iframe ref={frame} class="view-frame" title={skill.name} sandbox="allow-scripts" srcdoc={page.data.page}
      style={fit && height ? { height: `${height}px` } : undefined} onLoad={() => post({ runx: "theme", theme })} />
    {asked.map(({ id, run }) => <Awaited key={id} workspace={workspace} run={run}
      answer={(reply) => { post({ ...reply, id }); setAsked((held) => held.filter((one) => one.id !== id)); }} />)}
  </>;
}

/** One run a page asked for, followed until it's sealed, then handed back. */
function Awaited({ workspace, run, answer }: { readonly workspace: string; readonly run: string; readonly answer: (reply: Message) => void }) {
  const view = useView<RunView>(uri.run(workspace, run)).data;
  const sealed = view?.run.state === "sealed";
  useEffect(() => {
    if (!view || !sealed) return;
    if (view.result !== undefined && view.result !== null) answer({ runx: "result", result: view.result });
    else answer({ runx: "error", message: view.result_too_large ? "Its result is too large to hand to a page." : view.run.why?.trim() || "It returned nothing." });
  }, [sealed]);
  return null;
}

/** The views a turn's run called, each drawn with what its call returned: a card under the reply. */
export function ViewCards({ workspace, run }: { readonly workspace: string; readonly run: string }) {
  const { skills } = useCore();
  const view = useView<RunView>(uri.run(workspace, run)).data;
  const views = (skills?.skills ?? []).filter((skill) => skill.view && skill.workspace === workspace);
  if (!view || views.length === 0) return null;
  const cards = view.steps.flatMap((step) => stepCalls(step)).flatMap((call) => {
    if (call.target.kind !== "skill" || call.outcome.status !== "completed" || !call.outcome.succeeded || !call.outcome.output) return [];
    const named = call.target.skill.replace(/^\.\//, "").split("#")[0];
    const skill = views.find((held) => skillPath(held) === named || held.name === named || held.package === named);
    const method = call.target.method ?? skill?.default_method ?? skill?.methods[0]?.name;
    return skill && method && runMethods(skill).some((held) => held.name === method) ? [{ key: call.address, skill, method, result: call.outcome.output }] : [];
  });
  return <>{cards.map(({ key, skill, method, result }) => <div class="t-view" key={key}>
    <a class="t-view-open" href={`#views/${encodeURIComponent(workspace)}/${skillPath(skill)}`}>{skill.name}<span>Open in Views</span></a>
    <ViewFrame workspace={workspace} skill={skill} given={{ method, result }} fit={false} />
  </div>)}</>;
}
