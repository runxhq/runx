/* A skill's page, framed. The page lays out what its skill's methods return; runx draws none of it. It runs sandboxed,
   scripts and nothing else, so it reaches no network, no storage and nothing of the app's. The app is its one way
   out: the page asks, by name, for one of its own skill's methods a person can run, the app runs it as the person
   would from Skills, and hands back what the run returned. */
import { useEffect, useRef, useState } from "preact/hooks";

import { useApp, useView } from "../store/app.js";
import { uri, type RunView, type Skill, type SkillPage } from "../runx/views.js";
import { Icon } from "./icons.js";
import { runHref } from "./runs.js";
import { runMethods } from "./skills.js";

type Message = { readonly runx: "result"; readonly result: unknown } | { readonly runx: "error"; readonly message: string };
/** A run a page asked for, and whether it waits on a connection before it can read. */
type Asked = { readonly id: number; readonly run: string; readonly setup: boolean };

/** The path of a workspace's own skill, from how a loop calls it. */
export const skillPath = (skill: Skill) => skill.calls.replace(/^\.\//, "");

export function ViewFrame({ workspace, skill }: { readonly workspace: string; readonly skill: Skill }) {
  const { commands, ui } = useApp();
  const page = useView<SkillPage>(uri.view(workspace, skillPath(skill)));
  const frame = useRef<HTMLIFrameElement>(null);
  const [asked, setAsked] = useState<readonly Asked[]>([]);
  const [height, setHeight] = useState<number>();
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
      try {
        const done = await commands.attempt("skill_run", { workspace, skill: skill.calls, method: method.name, package_digest: skill.package_digest, submission: crypto.randomUUID(), inputs });
        if (!done.run) return answer({ runx: "error", message: `${skill.name} needs setting up before it can run: run it once from Skills to connect it.` });
        // A run that waits on a connection is followed as any other: the page keeps waiting, told why above it, and is
        // answered once the person has connected it and the run has read.
        const run = done.run, setup = !!done.setup?.length;
        setAsked((held) => [...held, { id, run, setup }]);
      } catch (error) {
        answer({ runx: "error", message: error instanceof Error ? error.message : String(error) });
      }
    };
    addEventListener("message", listen);
    return () => removeEventListener("message", listen);
  }, [workspace, skill.package_digest]);
  if (!page.data) return <p class="unread">{page.error ? `This view's page couldn't be read: ${page.error}` : "Reading the page…"}</p>;
  const waiting = asked.find((one) => one.setup);
  return <>
    {waiting ? <p class="view-setup" role="status"><Icon name="key" /><span>{skill.name} needs a connection before it can read.</span><a href={runHref(workspace, waiting.run)}>Connect it</a></p> : null}
    <iframe ref={frame} class="view-frame" title={skill.name} sandbox="allow-scripts" srcdoc={page.data.page}
      style={height ? { height: `${height}px` } : undefined} onLoad={() => post({ runx: "theme", theme })} />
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
    // Only a run that completed returned what its page asked for; any other is handed back as why.
    const completed = view.run.outcome === "completed";
    if (completed && view.result !== undefined && view.result !== null) return answer({ runx: "result", result: view.result });
    const said = (view.result as { message?: unknown } | null | undefined)?.message;
    answer({ runx: "error", message: view.result_too_large ? "Its result is too large to hand to a page." : view.run.why?.trim() || (typeof said === "string" && said.trim()) || "It returned nothing." });
  }, [sealed]);
  return null;
}
