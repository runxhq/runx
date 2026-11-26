/* Tiles for what runx names: a skill's own mark when it has one, a loop by
   the skill it calls; and a loop's name as the person knows it. */
import { useCore } from "../store/app.js";
import { Icon } from "./icons.js";
import { Tile } from "./kit.js";
import { TALK } from "./labels.js";
import { skillOf } from "./runs.js";

/** A loop by the name the person knows it by: its own, a code name, or Talk to runx for its workspace's conversation. */
export function LoopName({ workspace, name, tag: Tag = "b" }: { readonly workspace: string; readonly name: string; readonly tag?: "b" | "span" | "em" }) {
  return useCore().isConversation(workspace, name) ? <Tag>{TALK}</Tag> : <Tag class="nm">{name}</Tag>;
}

/** A skill's tile, by name: its mark when runx holds one. */
export function SkillTile({ name, cls = "" }: { readonly name: string; readonly cls?: string }) {
  return <Tile name={name} mark={useCore().skillNamed(name)?.mark} cls={cls} />;
}

/** A loop's tile: the skill it calls, else its own name. `calls` says the skill for a loop no longer listed, as the
    record kept of it says. */
export function LoopTile({ workspace, name, calls, cls = "" }: { readonly workspace: string; readonly name: string; readonly calls?: string; readonly cls?: string }) {
  const { loopAt, isConversation } = useCore();
  // Talk to runx is runx's own, not a loop of a skill's: its tile is Talk's mark, as its button and tab show it.
  if (isConversation(workspace, name)) return <span class={`tile talk ${cls}`} aria-hidden="true"><Icon name="command" /></span>;
  return <SkillTile name={skillOf(loopAt(workspace, name)?.calls ?? calls) || name} cls={cls} />;
}
