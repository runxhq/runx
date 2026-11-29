/* A run as a line of a history, in columns that hold from line to line: when
   it started and what woke it, how it ended, how long it took and what it
   read, then what it said. A loop's page lists its runs this way, and Today
   the runs of each loop that ran in the day. */
import type { Wake } from "../runx/views.js";
import { OUTCOME, RETRIER, WHO } from "./labels.js";
import { runHref, wakeClass, wakeWord, whyOf } from "./runs.js";
import { instant, tok, took, when } from "./time.js";
import { inline } from "./inline.js";

/** How long a run waited on the person and was answered, in milliseconds: their time, never the run's. */
const waitedMs = (wake: Wake) => (wake.waited ?? []).reduce((sum, span) => sum + instant(span.until) - instant(span.from), 0);
/** How long a run that has ended worked: from its start to its end, less what it waited on the person, as its own
    page counts it. */
const worked = (wake: Wake) => (wake.ended ? Math.max(0, instant(wake.ended.at) - instant(wake.started) - waitedMs(wake)) / 1000 : 0);
/** How long runs worked, together. */
export const tookAll = (wakes: readonly Wake[]) => { const secs = wakes.reduce((sum, wake) => sum + worked(wake), 0); return secs ? took(secs) : ""; };
/** What the model read across runs: nothing where none called one. */
export const tokensIn = (wakes: readonly Wake[]) => { const n = wakes.reduce((sum, wake) => sum + (wake.usage?.tokens.input_tokens ?? 0), 0); return n ? `${tok(n)} in` : ""; };
/** What a run says of itself, where its word doesn't already say it: a run the person declined says so in its word. */
export const wakeLine = (wake: Wake) => (wakeWord(wake) === wakeClass(wake) ? wake.line : undefined);

export function WakeLine({ workspace, wake, now }: { readonly workspace: string; readonly wake: Wake; readonly now: number }) {
  const cls = wakeClass(wake), line = wakeLine(wake), why = whyOf(wake.ended?.ending);
  const shortenedReason = !!line?.endsWith("…") && why?.startsWith(line.slice(0, -1));
  // A run of one of the loop's methods, the person's or one a run gave, names the method it ran.
  const method = wake.woken_by.kind === "person" ? wake.woken_by.name : undefined, retried = wake.woken_by.retried_by;
  // A run a retry started is that retry's: the column says so, and who gave it is said in full where there's room.
  const who = retried ? "retried" : wake.woken_by.by?.kind === "run" ? "runx ran" : WHO[wake.woken_by.kind] ?? wake.woken_by.kind;
  return <li class="wake"><time>{when(instant(wake.started), now)}</time><span class="who" title={retried ? `retried by ${RETRIER[retried.kind]}` : undefined}>{who}</span>
    <a href={runHref(workspace, wake.run)} title={wake.run}>
      <b class={cls}>{OUTCOME[wakeWord(wake)] ?? OUTCOME[cls]}</b><em class="n took">{tookAll([wake])}</em><em class="n">{tokensIn([wake])}</em>
      <span class="said">{method ? <code class="nm">{method}</code> : null}{line && !shortenedReason ? <span class="line">{inline(line)}</span> : null}{why && why !== line ? <em class="bad">{inline(why)}</em> : null}</span>
    </a></li>;
}
