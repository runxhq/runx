/* The fixture runx's commands and their schemas, in the shape runx serves
   them from tools/list once each field carries its title, description and
   constraints (0state-12, 20 Nov): the name's pattern, the brief's length,
   `<skill>#<method>`, and a loop's wakes as a oneOf of what a file writes. */
import type { ToolSpec } from "../runx/source.js";
import type { Schema } from "../forms/schema.js";

const workspace: Schema = { type: "string", title: "Workspace", description: "The workspace's id." };
const loop: Schema = { type: "string", title: "Name", pattern: "^[a-z][a-z0-9-]{0,63}$", description: "Lowercase letters, digits and hyphens, starting with a letter", errorMessage: "A loop's name is lowercase letters, digits and hyphens, starting with a letter" };
const brief: Schema = { type: "string", title: "Brief", minLength: 1, description: "What it's for, in a sentence or two: every run is given it" };
const calls: Schema = { type: "string", title: "Calls", pattern: "^[^#\\s]+#[a-z][a-z0-9_-]*$", description: "The skill and method it runs, <skill>#<method>" };
const zone: Schema = { type: "string", title: "Time zone", minLength: 1, description: "An IANA time zone, such as Australia/Hobart" };
const wake: Schema = {
  title: "Wake",
  oneOf: [
    { title: "Every", type: "object", required: ["every"], additionalProperties: false, properties: { every: { type: "string", title: "How often", pattern: "^[1-9][0-9]*[smhd]$", description: "A whole number then s, m, h or d, such as 30m or 1d", errorMessage: "How often is a whole number then s, m, h or d, such as 30m or 1d" } } },
    { title: "At a time", type: "object", required: ["at", "tz"], additionalProperties: false, properties: { at: { type: "string", title: "Time", pattern: "^(?:[01][0-9]|2[0-3]):[0-5][0-9]$", errorMessage: "Time must be a time of day, HH:MM" }, days: { type: "array", title: "Days", uniqueItems: true, items: { type: "string", enum: ["mon", "tue", "wed", "thu", "fri", "sat", "sun"] }, description: "None means every day" }, tz: zone } },
    { title: "A feed", type: "object", required: ["feed"], additionalProperties: false, properties: { feed: { type: "string", title: "Feed", pattern: "^.+/[^/]+$", description: "<connector>/<feed>, such as gmail/inbox", errorMessage: "A feed is <connector>/<feed>, such as gmail/inbox" } } },
    { title: "A webhook", type: "object", required: ["webhook"], additionalProperties: false, properties: { webhook: { type: "string", title: "Its name", pattern: "^[a-z][a-z0-9-]{0,63}$", description: "Lowercase letters, digits and hyphens" }, delivery: { type: "string", title: "Delivery header", description: "The header its sender names each delivery by, such as X-GitHub-Delivery" } } },
    { title: "A cron", type: "object", required: ["cron", "tz"], additionalProperties: false, properties: { cron: { type: "string", title: "Cron", pattern: "^\\S+( \\S+){4}$", description: "Five fields: minute, hour, day of month, month, day of week" }, tz: zone } },
  ],
};
const on: Schema = { type: "array", title: "Wakes", items: wake, description: "It also wakes on your messages, and when you run it now" };
const inputs: Schema = { type: "object", title: "Inputs", additionalProperties: {}, description: "What the method takes, as its skill declares it" };
const reason: Schema = { type: "string", title: "Reason", minLength: 1, description: "Kept as your words" };
const ref = (extra: Record<string, Schema> = {}, required: string[] = []): Schema => ({ type: "object", additionalProperties: false, required: ["workspace", "loop", ...required], properties: { workspace, loop, ...extra } });
const approval: Schema = { type: "object", additionalProperties: false, required: ["request_digest"], properties: { request_digest: { type: "string", minLength: 1 }, approved: { type: "boolean" }, reason, choice: { type: "string", minLength: 1 }, revise: { type: "object", additionalProperties: {} }, value: {} } };

export const TOOLS: readonly ToolSpec[] = [
  { name: "setup_inspect", description: "Read the written loop's setup requirements without starting it.", inputSchema: ref() },
  { name: "setup_apply", description: "Apply a selected connector action.", inputSchema: { type: "object" } },
  { name: "setup_retry", description: "Take a run on once what it waited on is set up.", inputSchema: { type: "object" } },
  { name: "loop_new", description: "Make a loop: its file written, not started.", inputSchema: { type: "object", additionalProperties: false, required: ["workspace", "loop", "calls", "brief", "on"], properties: { workspace, loop, calls, brief, inputs, on } } },
  { name: "loop_edit", description: "Edit a loop as its file was read.", inputSchema: ref({ revision: { type: "string", title: "Revision", minLength: 1 }, brief, inputs, on, authority: { type: "string" }, per_day_usd: { type: "number", minimum: 0 } }, ["revision"]) },
  { name: "loop_remove", description: "Remove a loop: stopped, and its file deleted. Its record stays.", inputSchema: ref({ expected_revision: { type: "string" }, draft_only: { type: "boolean" } }) },
  { name: "loop_start", description: "Start a loop, on its file as written now.", inputSchema: ref() },
  { name: "loop_stop", description: "Stop a loop.", inputSchema: ref({ why: reason }) },
  { name: "loop_run_now", description: "Wake a loop now.", inputSchema: ref() },
  { name: "loop_run", description: "Run a method on a loop, with its inputs: started now, for runx to drive.", inputSchema: ref({ method: { type: "string", minLength: 1 }, inputs }, ["method"]) },
  { name: "loop_message", description: "Send a loop a message; it wakes on it.", inputSchema: ref({ text: { type: "string", title: "Message", minLength: 1 } }, ["text"]) },
  { name: "loop_retry", description: "Try a paused loop's failed batch again.", inputSchema: ref() },
  { name: "loop_skip", description: "Move a paused loop past its failed batch.", inputSchema: ref() },
  { name: "proposal_accept", description: "Accept a loop's proposal into its file.", inputSchema: ref({ proposal: { type: "string", minLength: 1 }, authority: { type: "string" } }, ["proposal"]) },
  { name: "proposal_decline", description: "Decline a loop's proposal.", inputSchema: ref({ proposal: { type: "string", minLength: 1 }, why: reason }, ["proposal"]) },
  { name: "answer", description: "Answer what a paused run waits on.", inputSchema: { type: "object", additionalProperties: false, required: ["workspace", "run", "answers"], properties: { workspace, run: { type: "string", minLength: 1 }, answers: { type: "object", properties: { approvals: { type: "object", additionalProperties: approval }, close: { type: "object", required: ["outcome"], properties: { outcome: { type: "string", enum: ["declined", "superseded"] } } } } } } } },
  { name: "seen", description: "The person has seen everything up to a time.", inputSchema: { type: "object", required: ["through"], properties: { through: { type: "string", minLength: 1 }, workspace } } },
  { name: "run_close", description: "End an open run where it stands, as the person: one an earlier runx started, which only that runx goes on with, or any other they're done with. What it already changed stays changed, and its loop wakes again.", inputSchema: { type: "object", additionalProperties: false, required: ["workspace", "run"], properties: { workspace, run: { type: "string", minLength: 1 } } } },
  { name: "skill_run", description: "Submit one standalone run.", inputSchema: { type: "object", required: ["workspace", "skill", "method", "package_digest", "submission"], properties: { workspace, skill: { type: "string" }, method: { type: "string" }, package_digest: { type: "string" }, submission: { type: "string" }, inputs } } },
  { name: "skill_install", description: "Install a registry skill into a workspace.", inputSchema: { type: "object", required: ["workspace", "skill"], properties: { workspace, skill: { type: "string", title: "Skill", pattern: "^[^/\\s]+/[^/\\s]+$", description: "<publisher>/<name>" }, version: { type: "string", title: "Version" } } } },
  { name: "skill_remove", description: "Remove a workspace's registry skill.", inputSchema: { type: "object", required: ["workspace", "skill"], properties: { workspace, skill: { type: "string", title: "Skill", minLength: 1 } } } },
];
