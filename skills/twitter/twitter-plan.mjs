// The words of a plan's public acts, written by ghostwrite. The plan turn
// decides the acts; each post, reply, quote or thread names in `say` what its
// words state, from what the operator gave, and ghostwrite writes them.

/** The acts whose words are published. */
const PUBLIC = new Set(["post", "reply", "quote", "thread"]);
/** X's limits as this skill publishes: a post, and a thread's posts. */
const POST_CHARACTERS = 4000;
const THREAD_POSTS = 25;

const object = (value) => (value && typeof value === "object" && !Array.isArray(value) ? value : {});
const text = (value) => (typeof value === "string" ? value.trim() : "");
const strings = (value) => (Array.isArray(value) ? value.map(text).filter(Boolean) : []);

/** The post an act answers or quotes, as its author wrote it, from the evidence. */
function answered(evidence, id) {
  const post = (Array.isArray(object(evidence).items) ? evidence.items : []).find((item) => text(object(item).id) === id);
  if (!post || !text(post.text)) return null;
  const author = text(post.author_username) || text(post.author) || text(post.username);
  return (author ? "@" + author : "They") + " posted" + (text(post.created_at) ? " on " + text(post.created_at) : "") + ":\n\n" + post.text;
}

/** What ghostwrite is given for one act's words. */
function brief(act, input) {
  const params = object(act.params);
  const replying_to = act.kind === "reply" ? answered(input.evidence_json, text(params.in_reply_to))
    : act.kind === "quote" ? answered(input.evidence_json, text(params.quote_of)) : null;
  const shape = act.kind === "thread"
    ? "an X thread of at most " + THREAD_POSTS + " posts, each its own paragraph and at most " + POST_CHARACTERS + " characters"
    : "one X " + act.kind + " of at most " + POST_CHARACTERS + " characters";
  // The brand context the plan applied, as the writer's guide: its packet
  // names its own audience and channel, so it isn't admitted for X's.
  const voice = object(object(input.brand_context).data ?? input.brand_context);
  const guide = [
    text(input.operator_policy),
    text(input.operator_context),
    Object.keys(voice).length ? "The brand's voice, as the plan applied it: " + JSON.stringify(voice).slice(0, 4000) : "",
  ].filter(Boolean).join("\n");
  return {
    objective: "Write " + shape + " as " + text(input.principal) + ". " + text(act.rationale),
    audience: "the account's followers on X",
    channel: "x " + act.kind,
    facts: strings(params.say),
    // A post or a thread says something its facts hold. What answers
    // another post may only ask.
    ...(replying_to ? { replying_to } : { requires_claim: true }),
    ...(guide ? { voice_guide: guide } : {}),
  };
}

/** An act with its words, in place of what they state. */
function worded(act, body) {
  const { say: _say, ...params } = object(act.params);
  if (act.kind !== "thread") return { ...act, params: { ...params, text: body } };
  return { ...act, params: { ...params, texts: body.split(/\n[ \t]*\n/u).map((part) => part.trim()).filter(Boolean) } };
}

export async function write(ctx, input) {
  const plan = object(input.plan);
  if (plan.decision !== "ready") return { twitter_plan: plan };
  const blockers = [...strings(plan.blockers)];
  const acts = [];
  for (const act of Array.isArray(plan.acts) ? plan.acts : []) {
    if (!PUBLIC.has(act.kind)) {
      acts.push(act);
      continue;
    }
    if (strings(object(act.params).say).length === 0) {
      blockers.push(act.act_id + " says nothing to write from: name what its words state in say");
      acts.push(act);
      continue;
    }
    const { content_draft_packet: written } = await ctx.skill("../ghostwrite#draft", brief(act, input));
    const packet = object(written?.data ?? written);
    const body = text(object(packet.draft).body);
    if (packet.decision !== "ready" || object(packet.validation).status !== "pass" || !body) {
      const [reason] = strings(packet.review_checklist);
      blockers.push(act.act_id + "'s words were withheld: " + (reason ?? "what it says isn't supported"));
      acts.push(act);
      continue;
    }
    const done = worded(act, body);
    const parts = done.kind === "thread" ? done.params.texts : [done.params.text];
    if (parts.length > THREAD_POSTS || parts.some((part) => Array.from(part).length > POST_CHARACTERS)) {
      blockers.push(act.act_id + "'s words are past X's limits");
    }
    acts.push(done);
  }
  const held = blockers.length > strings(plan.blockers).length;
  return { twitter_plan: { ...plan, acts, blockers, decision: held ? "needs_input" : plan.decision } };
}
