/* What a loop is for and when its job is over (loop.md §19 and §20), in the rows the person reads wherever they
   decide on a loop: making it, starting it, accepting a run's new one, or looking at it as it runs. */
import type { JsonObject, JsonValue } from "@runxhq/contracts";
import type { Fact } from "./kit.js";

/** A loop's goal as its file writes it. */
export type WrittenGoal = { readonly says: string; readonly evaluator: string; readonly window: string; readonly revise?: string };

/** What a loop is for, how it's checked and revised, when it ends, and the runx commands it gives. */
export function goalFacts(goal?: WrittenGoal, ends?: string, gives?: readonly string[]): Fact[] {
  return [
    goal && ["Goal", goal.says],
    goal && ["Checked by", <><code>{goal.evaluator}</code> over {goal.window}</>],
    goal?.revise && ["Revised by", <code>{goal.revise}</code>],
    ends && ["Ends", ends],
    gives?.length && ["Gives", <>{gives.map((given, index) => [index ? ", " : "", <code key={given}>{given}</code>])}</>],
  ];
}

const text = (value: unknown) => (typeof value === "string" ? value : undefined);
const isObject = (value: JsonValue | undefined): value is JsonObject => typeof value === "object" && value !== null && !Array.isArray(value);

/** The goal, end and commands a proposed loop's file writes, from what its skill's loop holds beyond its calls. */
export function templateFacts(template?: JsonObject): Fact[] {
  const goal = template?.goal, commands = template?.commands;
  const written = isObject(goal) && text(goal.says)
    ? { says: text(goal.says) ?? "", evaluator: text(goal.evaluator) ?? "", window: text(goal.window) ?? "", revise: text(goal.revise) }
    : undefined;
  const listed = isObject(commands) ? commands.give : undefined;
  const give = Array.isArray(listed) ? (listed as readonly JsonValue[]).filter((given): given is string => typeof given === "string") : undefined;
  return goalFacts(written, text(template?.ends), give);
}
