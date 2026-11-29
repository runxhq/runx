// runx/memory: a person's words and an agent's observations, kept on
// `private` by level (memory.md). A worker with no I/O: every read and write
// is a step of run.yaml, or a call the index and search scripts make through
// ctx, so a run's record holds everything memory did.

const SCHEMA = "runx.context_entry.v1";
const SKILL = "runx/memory";
/// The most keys one page of a listing or a search asks a stream for.
const MAX_PAGE_KEYS = 100;
/// The most current entries a write is shown that it likely replaces.
const LIKELY_MATCHES = 5;
/// The fewest characters an index line holds, `<key>@<version> <date>`, so a
/// page asks a stream for no more keys than the room left could show.
const SHORTEST_LINE = 21;
/// The fewest hex characters of an entry's key an index line shows.
const SHORTEST_KEY = 8;
/// A short handle's key: the start of an entry's key, as an index line shows
/// it, which `read` resolves within its stream. An entry's own key is 64.
const SHORT_KEY = /^[0-9a-f]{8,63}$/;
/// The most full handles a short handle that could mean more than one names.
const SHORT_MATCHES = 10;
const NAME = /^[A-Za-z0-9][A-Za-z0-9._-]*$/;
/// The purposes that make the person's words a standing rule, which every
/// index shows whatever its age.
const STANDING = new Set(["mandate", "procedure"]);
const KINDS = {
  said: {
    types: ["memory.remembered", "memory.corrected"],
    trust: "person_confirmed",
  },
  observed: {
    types: ["memory.observed"],
    trust: "untrusted_evidence",
  },
};
/// The levels a read takes when its caller names none and its run has no
/// place: the person's own memory and this workspace's. A run's place,
/// `$run.memory`, is its loop's levels, else these (memory-scope.md).
const READ_LEVELS = [{ level: "personal" }, { level: "workspace" }];
/// The levels a read takes: those its caller names, else where its run
/// works, else the person's own and this workspace's.
const readLevels = (levels, place) => levels ?? place ?? READ_LEVELS;
/// The most subjects one question or focus is looked up under exactly.
const NAMED_SUBJECTS = 4;
/// The native store's maximum full-text query size in UTF-8 bytes.
const MAX_QUERY_BYTES = 512;

function boundedQuery(words) {
  const query = [];
  let bytes = 0;
  for (const word of words) {
    let size = 0;
    for (const character of word) {
      const point = character.codePointAt(0);
      size += point < 0x80 ? 1 : point < 0x800 ? 2 : point < 0x10000 ? 3 : 4;
      if (size > MAX_QUERY_BYTES) break;
    }
    if (size > MAX_QUERY_BYTES) continue;
    const separator = query.length ? 1 : 0;
    if (bytes + separator + size > MAX_QUERY_BYTES) break;
    query.push(word);
    bytes += separator + size;
  }
  return query.join(" ");
}

/// Where a document's entry is kept: `docs/<its path>`.
const DOCS = "docs";
/// The one entry that says what memory holds and where.
const MAP = "memory/map";
// Optional workspace-owned selection. An empty file selects no documents.
// Discover its presence independently of reading its contents so a broken
// selection cannot accidentally admit the whole repository.
const SOURCES = "memory.sources";
async function documentSources(ctx) {
  const root = await ctx.read((await ctx.tool("fs.list", { path: ".", depth: 1, max_entries: 1, glob: SOURCES })).file_list);
  const selection = root.entries.find((entry) => entry.path === SOURCES);
  if (!selection) return null;
  if (selection.kind !== "file") throw new Error("memory.sources must be a regular file.");
  const read = await ctx.read((await ctx.tool("fs.read", { path: SOURCES, max_bytes: 16384 })).file_read);
  if (read.truncated) throw new Error("memory.sources exceeds 16 KiB.");
  const paths = new Set();
  for (const line of read.contents.split(/\r?\n/u)) {
    const path = line.trim();
    if (!path || path.startsWith("#")) continue;
    if (!/^[\p{L}\p{N}._ /-]+\.(md|markdown)$/iu.test(path) || path.split("/").some((part) => !part || part === "." || part === "..") || INSTRUCTION_FILES.has(path)) {
      throw new Error("memory.sources needs one literal workspace-relative Markdown path per line.");
    }
    paths.add(path);
  }
  return paths;
}

function selectedEvent(event, sources) {
  const subject = event?.data?.subject;
  return !subject?.startsWith(`${DOCS}/`) || (sources === null || (!event.valid_until && sources.has(subject.slice(DOCS.length + 1))));
}

// The native glob matcher accepts literal alternatives. Source names above
// exclude glob metacharacters so they cannot widen a selected path.
function documentGlob(sources) {
  if (sources === null) return "**/*.{md,markdown}";
  if (sources.size === 1) return [...sources][0];
  return `{${[...sources].join(",")}}`;
}

/// What describe lists: the documents memory may describe, and every skill
/// manual, since a skill package's files are never the person's documents.
function listedGlob(sources) {
  return sources === null ? documentGlob(null) : `{${[...sources, `**/${SKILL_MANUAL}`].join(",")}}`;
}

/// A markdown file's lines that say what it is: where its frontmatter opens
/// and closes, what it names itself and whose page it is, and its headings.
const DESCRIBING = "^(---\\s*$|#{1,3} |(title|name|description|aliases|tags|email|domain):)";
/// The files at a workspace's root that already reach every turn whole, and
/// the root's own skill manual, which is a model's instructions too.
const INSTRUCTION_FILES = new Set(["AGENTS.md", "CLAUDE.md", "SKILL.md"]);
/// The manual that makes its folder a skill package, by the Agent Skills
/// format.
const SKILL_MANUAL = "SKILL.md";

/// The folders among `files` that are skill packages: each one holding a
/// SKILL.md below the workspace's root. A package's files are a model's
/// instructions, which runx reaches through skill_search and skill_inspect,
/// never the person's documents, so memory neither describes nor searches
/// them. The root itself isn't one, so a workspace that is a skill still
/// holds its notes.
function skillPackages(files) {
  const packages = new Set();
  for (const file of files) {
    const at = file.lastIndexOf("/");
    if (at > 0 && file.slice(at + 1) === SKILL_MANUAL) packages.add(file.slice(0, at));
  }
  return packages;
}

/// Whether `file` is within one of `packages`.
function inPackage(file, packages) {
  for (let at = file.indexOf("/"); at > 0; at = file.indexOf("/", at + 1)) {
    if (packages.has(file.slice(0, at))) return true;
  }
  return false;
}
/// The most files one describe reads on their own, where a folder's lines
/// pass what one search holds. Past it a file is described by its name, and
/// the result and the map say how many.
const DESCRIBE_FILE_SEARCHES = 2000;
/// The most files one describe looks at when its caller names no number,
/// and the most document entries it writes, beside the map: a workspace one
/// run looks at whole is described whole. A folder's entries go to the store
/// in appends of up to `MAX_BATCH_EVENTS`, each synced once for all of them
/// (store.md), so a run of 1,000 writes takes about two seconds where an
/// append an entry took 25 ms each. A script has a fixed allowance of processor time between its calls
/// (run-yaml.md, two seconds), and runx stops one that passes it; one pass
/// over 5,000 unchanged documents, 1,000 in one folder, spent 0.87 s of it
/// in all (measured 23 November). A stop can't harm what's kept, since each
/// append is whole or not made, checked against each entry's own version:
/// it ends the run early, the run says which file it finished, and its
/// caller takes a smaller piece.
const DESCRIBE_FILES = 1000;
const DESCRIBE_WRITES = 1000;
/// The most events one append takes (store.md), and the most bytes of
/// their JSON one append sends, well inside what the worker hashes.
const MAX_BATCH_EVENTS = 200;
const MAX_BATCH_BYTES = 1024 * 1024;
/// The most documents an index shows for matching its focus.
const FOCUS_DOCUMENTS = 5;
/// The most documents a search puts first for the lines that match its
/// question, and the most lines of each it gives.
const MATCHED_DOCUMENTS = 3;
const MATCHED_LINES = 3;
/// A question's words as search reads them: its runs of letters and digits,
/// in lower case, each once, as the store's own search splits a query.
/// Which of them say what it's about isn't read from a list of words: the
/// store ranks by how rare each is, and a document search finds out the
/// same from what the workspace holds.
function askedWords(text) {
  return [...new Set(String(text ?? "").toLowerCase().split(/[^\p{L}\p{N}]+/u).filter((word) => word.length > 0))];
}
/// The most lines one search of the workspace's documents returns: the
/// native search's own bound.
const SEARCHED_LINES = 1000;
/// The most bytes of a document a read of its entry returns with it.
const DOCUMENT_PAGE = 16384;
/// The most characters the map's line holds: the one line of an index that
/// may pass a line's 120, since it stands for everything the index cut.
const MAP_LINE = 240;
/// The kinds of subject whose name is an address or a domain, kept in lower
/// case, so one person or company is one path however it was written.
const NAMED_IN_LOWER_CASE = new Set(["people", "companies"]);

/// An entry's subject as memory keeps it: a path whose start says what the
/// entry is about, `people/<address>/<fact>`, `companies/<domain>/<fact>`,
/// `docs/<path>`, or any other, as it was written.
function subjectOf(subject) {
  if (subject === undefined || subject === null) return undefined;
  const parts = String(subject).split("/");
  if (parts.length > 1 && NAMED_IN_LOWER_CASE.has(parts[0])) parts[1] = parts[1].toLowerCase();
  return parts.join("/");
}

/// The exact term a path is found by: a digest, which search reads as one
/// word, so an address is never split into its parts, never matches another
/// that shares them, and never sits in the store as a term.
function pathTerm(path) {
  return `p${Runx.sha256(`runx/memory.path.v1\n${path}`).slice(0, 31)}`;
}

/// One term for every path that begins `subject`, itself included, so an
/// entry is found under its subject, and under each thing its subject is
/// under: a person, and people.
function pathTerms(subject) {
  const parts = subject.split("/").filter((part) => part.length > 0);
  return parts.map((_, at) => pathTerm(parts.slice(0, at + 1).join("/")));
}

/// What a question names outright, and its other words. A person, by an
/// email address written in it, and their company, by its domain; and a
/// path written in it, as itself and as a document's. An address is a name,
/// never words: searched as words, its parts match everyone who shares one,
/// so the words left are the question without it.
function aboutOf(text) {
  const subjects = [];
  const words = [];
  const name = (subject) => {
    if (subjects.length < NAMED_SUBJECTS && !subjects.includes(subject)) subjects.push(subject);
  };
  for (const written of String(text ?? "").split(/\s+/u)) {
    const word = written.replace(/^[<("'[]+|[>)"'\],;:!?.]+$/gu, "");
    const address = /^[^\s@/]+@([^\s@/]+\.[^\s@/]+)$/u.exec(word);
    if (address) {
      name(`people/${word.toLowerCase()}`);
      name(`companies/${address[1].toLowerCase()}`);
      continue;
    }
    if (/^[^\s/]+(\/[^\s/]+)+$/u.test(word)) {
      name(subjectOf(word));
      if (!word.startsWith("docs/")) name(`docs/${word}`);
    }
    words.push(written);
  }
  const rest = boundedQuery(words);
  return { subjects, words: /[\p{L}\p{N}]/u.test(rest) ? rest : undefined };
}

/// The stream a level names for one kind, as memory.md's table names it.
/// A level that needs a workspace, a project or a brand it wasn't given is
/// a visible missing input, never a default.
function streamOf(kind, { level, project, brand, workspace_id: workspace }) {
  const named = (value, what) => {
    if (typeof value !== "string" || !NAME.test(value)) {
      throw new Error(`level ${level} needs ${what}, and none was given`);
    }
    return value;
  };
  switch (level) {
    case "personal":
      return `${kind}:personal`;
    case "workspace":
      return `${kind}:workspace:${named(workspace, "a workspace: this run has no workspace id")}`;
    case "project":
      return `${kind}:project:${named(workspace, "a workspace: this run has no workspace id")}:${named(project, "a project")}`;
    case "brand":
      return `${kind}:brand:${named(workspace, "a workspace: this run has no workspace id")}:${named(brand, "a brand")}`;
    default:
      throw new Error(`level ${level} is none of personal, workspace, project or brand`);
  }
}

/// A memory stream's kind, or nothing when the stream is none of memory's.
function kindOf(stream) {
  const [kind, level, ...rest] = stream.split(":");
  if (!(kind in KINDS)) return undefined;
  const shaped =
    (level === "personal" && rest.length === 0) ||
    (level === "workspace" && rest.length === 1) ||
    ((level === "project" || level === "brand") && rest.length === 2);
  return shaped && rest.every((part) => part.length > 0) ? kind : undefined;
}

function handleOf(stream, key, version) {
  return `memory:${stream}#${key}@${version}`;
}

/// `memory:<stream>#<key>@<version>`, the version the digits after the last
/// `@`, refused unless it names one of memory's streams, of `kind` when one
/// is given. A short handle, whose key is only the start of an entry's, is
/// refused unless `short` says the caller resolves it.
function parsed(handle, kind, { short = false } = {}) {
  const match = /^memory:([^#]+)#([^#]+)@([0-9]+)$/u.exec(handle ?? "");
  if (!match) throw new Error(`${handle} is no memory handle: memory:<stream>#<key>@<version>`);
  const [, stream, key, digits] = match;
  const version = Number(digits);
  const found = kindOf(stream);
  if (!found) throw new Error(`${handle} names ${stream}, which is none of memory's streams`);
  if (kind && found !== kind) throw new Error(`${handle} isn't a ${kind} entry`);
  if (!Number.isSafeInteger(version) || version < 1) {
    throw new Error(`${handle} names version ${digits}, and an entry's versions start at 1`);
  }
  if (!short && SHORT_KEY.test(key)) {
    throw new Error(`${handle} is a short handle, which only read takes: read it for the entry's full handle`);
  }
  return { stream, key, version, kind: found };
}

/// The entry a `said` or `observed` write names: its stream, from its level,
/// and its key. A write that names nothing it supersedes is a new entry, at
/// version 0, whose key is the digest of its kind, level and
/// content, so the same words name one entry. An observation under a
/// subject is keyed by its stream and subject alone: one subject is one
/// entry, and a write under one memory holds is that entry's next version,
/// which its change finds. One that supersedes a handle names that entry at
/// its version: an observation's next version, or for the person's words,
/// the entry their correction replaces.
export function newEntry({ kind, level, project, brand, workspace_id, text, date, sources, subject: written, supersedes }) {
  const stream = streamOf(kind, { level, project, brand, workspace_id });
  const subject = subjectOf(written);
  if (supersedes !== undefined) {
    const replaced = parsed(supersedes, kind);
    if (replaced.stream !== stream) {
      throw new Error(`${supersedes} is on ${replaced.stream}, not on ${stream}, where this is kept`);
    }
    return { stream, key: replaced.key, version: replaced.version };
  }
  const key = kind === "observed" && subject !== undefined
    ? Runx.sha256(JSON.stringify(["runx/memory.subject.v1", stream, subject]))
    : Runx.sha256(JSON.stringify(["runx/memory.entry.v1", kind, stream, text, date, sources, ...(subject === undefined ? [] : [subject])]));
  return { stream, key, version: 0 };
}

/// An observation that names a file the run can read as its source rests on
/// a passage of it, and is kept only if the file holds that passage. A turn
/// that never read the file can't quote it, so what it kept about a file was
/// its own guess, filed under the file's name (measured, 23 November). A
/// source that is no file the run can read, a message or a page, is nothing
/// to check against, and is the caller's to vouch for.
export async function grounded(ctx, { sources, quote }) {
  const passage = quote?.split(/\r?\n/u).map((line) => line.trim()).filter((line) => line.length > 0).sort((left, right) => right.length - left.length)[0];
  const files = [];
  for (const source of sources) {
    // A locator, memory:..., mail:..., https://..., names no file.
    if (/^[a-z][a-z0-9+.-]*:/iu.test(source)) continue;
    try {
      const found = await ctx.read(
        (await ctx.tool("fs.search", { path: source, pattern: passage ?? source, regex: false, context_lines: 0, max_results: 1 })).file_search,
      );
      if ((found?.files_searched ?? 0) === 0) continue;
      if (passage !== undefined && (found.matches ?? []).length > 0) return { grounded: source };
      files.push(source);
    } catch (error) {
      if (error?.code !== "failed" && error?.code !== "refused") throw error;
    }
  }
  if (files.length === 0) return { grounded: null };
  throw new Error(
    quote === undefined
      ? `${files[0]} is a file, so say what in it this rests on: read the file itself, and give quote, a passage copied from it exactly`
      : `${files.join(" and ")} ${files.length === 1 ? "doesn't" : "don't"} hold the passage given as quote. Memory's line for a document says what it covers, and isn't the document: read ${files[0]} itself and copy the passage this rests on, a line of it word for word`,
  );
}

/// What an observation's event holds, and what it's searched by: its words
/// and its line, and under a subject, the subject's own words and one exact
/// term for every path that begins it. So an entry about a person is found
/// by their address, whole, and by nothing that only shares its parts. Its
/// date is the fact's own, the day the run is on when none was given.
export async function observation(ctx, { text, summary, date, sources, subject: written, about = [], within, holds }) {
  const subject = subjectOf(written);
  // With no date given, it's dated the day the run is on: a turn is told no
  // date, and one it guessed would be kept as the fact's.
  const data = { text, summary, date: date ?? today(ctx), sources };
  if (subject === undefined) return { data, searchable: ["text", "summary"] };
  // A document that is someone's own page is about them too, and found
  // under them as it is under its own path.
  const paths = [subject, ...about.map(subjectOf)];
  // A document is also found as one of the files directly in its folder,
  // by that folder's own term, so a folder is read without its subfolders.
  const terms = [...new Set([...paths.flatMap(pathTerms), ...(within ? [pathTerm(within)] : [])])];
  return {
    data: { ...data, subject, ...(about.length > 0 ? { about: paths.slice(1) } : {}), ...(holds ?? {}), under: terms },
    searchable: ["text", "summary", "subject", "under"],
  };
}

/// The current entries a person's new words most likely replace: those on
/// the stream they'd be kept on whose text best matches, from one search,
/// best first, which their confirmation shows them. They're shown, never
/// decided on, so the words are kept once the person confirms them. The
/// search reads their words as it reads any question's, as many as one
/// search takes; words with none it reads match nothing.
export async function likely(ctx, { entry, kind, text, method }) {
  const query = boundedQuery(askedWords(text));
  const found = query
    ? await resultOf(
      ctx,
      await ctx.operation("private/keys.search", {
        stream: entry.stream,
        query,
        types: KINDS[kind].types,
        limit: LIKELY_MATCHES,
      }),
    )
    : undefined;
  return {
    matches: (found?.matches ?? []).map(({ key, last_event }) =>
      entryOf({ stream: entry.stream, key, event: last_event, method }),
    ),
  };
}

/// The entry a handle names, at its version, and the version a read of that
/// version reads after. A short handle is refused unless `short` says the
/// caller resolves it, as `read` does.
export function parseHandle({ handle, kind, short = false }) {
  const { stream, key, version } = parsed(handle, kind, { short });
  return { stream, key, version, after_version: version - 1 };
}

/// The entry `read` reads, by its full handle. A short handle's key is the
/// start of an entry's, as an index line shows it, and the store resolves it
/// within its stream (`keys.list`'s `prefix`): one that begins no key, or
/// more than one, is refused, naming the full handles it could mean, so a
/// read never guesses.
export async function resolveHandle(ctx, { entry: { stream, key, version } }) {
  const named = (full) => ({ handle: handleOf(stream, full, version), stream, key: full, after_version: version - 1 });
  if (!SHORT_KEY.test(key)) return named(key);
  const listed = await resultOf(
    ctx,
    await ctx.operation("private/keys.list", { stream, prefix: key, limit: SHORT_MATCHES }),
  );
  const keys = (listed?.keys ?? []).map((item) => item.key);
  if (keys.length === 1) return named(keys[0]);
  const handle = handleOf(stream, key, version);
  if (keys.length === 0) throw new Error(`${handle} names no entry: no key on ${stream} begins ${key}`);
  const more = listed?.next_cursor ? ", and more" : "";
  throw new Error(
    `${handle} could mean ${keys.map((full) => handleOf(stream, full, version)).join(", ")}${more}: read one by its full handle`,
  );
}

/// What a purpose makes the person's words, as a gate says it.
const PURPOSES = {
  mandate: "a mandate, a rule every index shows",
  procedure: "a procedure, a rule every index shows",
  confirmed_memory: "something they told you",
};

/// When the content was true, and where it came from, as a gate says it.
function dated({ date, valid_until, sources }) {
  return `${date}${valid_until ? `, until ${valid_until}` : ""}, from ${sources.join(", ")}`;
}

/// What the words answer, as a confirmation says it: who asked, and what,
/// and that keeping them gives them to anyone who asks the same where
/// they're kept.
const answering = (data, stream) =>
  data.answers
    ? `, in answer to ${data.answers.asked_by}, who asked: "${data.answers.question}". Kept, every turn that reads ${stream} is given them for anyone who asks the same`
    : "";

/// The entry a gate changes, as the person knows it: its own line, else its
/// first words, in quotes; its handle only when it has neither, which the
/// request still carries beside the reason.
function named(handle, current) {
  const data = current?.last_event?.data ?? {};
  const words = String(data.summary ?? data.text ?? "").replace(/\s+/g, " ").trim();
  return words ? `"${words.length > 160 ? `${words.slice(0, 159)}…` : words}"` : handle;
}

/// Whose work a stream's words are for, as the person reads it in a gate:
/// all theirs, this workspace's, or a brand's or a project's here.
function whoseWork(stream) {
  const [, level, , name] = stream.split(":");
  switch (level) {
    case "personal":
      return "all your work";
    case "workspace":
      return "this workspace's work";
    default:
      return `${level} ${name}'s work in this workspace`;
  }
}

const DESCRIBED = {
  "memory.remembered": ({ stream, data }) =>
    `Keep these exact words for ${whoseWork(stream)} (${stream}), as ${PURPOSES[data.purpose]}: "${data.text}"${answering(data, stream)} (${dated(data)}). The index shows them as: ${data.summary}`,
  "memory.corrected": ({ handle, current, data }) =>
    `Replace ${named(handle, current)} with these exact words, as ${PURPOSES[data.purpose]}: "${data.text}"${answering(data, handle.slice("memory:".length).split("#")[0])} (${dated(data)}). The index shows them as: ${data.summary}`,
  "memory.disabled": ({ handle, current, data }) => `Stop ${named(handle, current)} applying, because: ${data.reason}`,
  "memory.observed": ({ stream, handle, current, data }) =>
    `${handle ? `Supersede ${named(handle, current)} with` : `Keep on ${stream}`} this observation: "${data.text}" (${dated(data)}). The index shows it as: ${data.summary}`,
};

/// Decide one write: refused unless the entry is where the write expects it,
/// and named by what a gate shows and the idempotency key the append carries.
/// Both cover the event's type, the version it follows and its content, its
/// end date and whether it stands as a rule among it, never the confirmation
/// the gate has yet to give. The person's words stand as a rule when their
/// purpose is a mandate or a procedure, which the append says as `standing`.
export function change({ entry, current, type, data, valid_until }) {
  const describe = DESCRIBED[type];
  if (!describe) throw new Error(`${type} is no memory event`);
  const at = current?.version ?? 0;
  const last = current?.last_event?.type;
  const handle = entry.version > 0 ? handleOf(entry.stream, entry.key, entry.version) : undefined;
  if (entry.version === 0 && at !== 0) {
    throw new Error(`these exact words are already kept, as ${handleOf(entry.stream, entry.key, at)}`);
  }
  if (entry.version > 0 && at !== entry.version) {
    throw new Error(
      at === 0
        ? `${handle} names no entry that's kept`
        : `${handle} isn't current: the entry is at version ${at}, as ${handleOf(entry.stream, entry.key, at)}`,
    );
  }
  if (last === "memory.disabled") {
    throw new Error(`${handle} is disabled, and a disabled entry doesn't change`);
  }
  if (type === "memory.observed" && entry.version > 0 && last !== "memory.observed") {
    throw new Error(`${handle} isn't an observation, so an observation can't supersede it`);
  }
  if (valid_until !== undefined && data.date !== undefined && valid_until < data.date) {
    throw new Error(`it ends on ${valid_until}, before its own date, ${data.date}`);
  }
  const standing = STANDING.has(data.purpose);
  const content = Object.fromEntries(Object.entries(data).filter(([field]) => field !== "confirmation"));
  if (valid_until !== undefined) content.valid_until = valid_until;
  if (standing) content.standing = true;
  return {
    reason: describe({ stream: entry.stream, handle, current, data: content }),
    expected_version: at,
    idempotency_key: `memory:${Runx.sha256(JSON.stringify([type, entry.stream, entry.key, at, content]))}`,
    // Only the person's words have a purpose, which decides it, and are
    // searched by their words, their line and what they answer.
    ...(data.purpose === undefined ? {} : { standing, searchable: ["text", "summary", ...(data.answers ? ["answers"] : [])] }),
  };
}

/// A new observation requires an empty key, proved by the append's compare
/// and swap. Superseding an observation also requires inspecting its current
/// status, under read authority; a write-only caller cannot supersede it.
export async function observationChange(ctx, { entry, data, valid_until, review }) {
  // Under a subject, the entry is the subject's: a write is its next
  // version, at the version the store holds now, guarded by the append.
  const subjected = entry.version === 0 && data.subject !== undefined;
  const current = entry.version > 0 || subjected
    ? await resultOf(ctx, await ctx.operation("private/key.inspect", { stream: entry.stream, key: entry.key }))
    : undefined;
  const at = subjected ? { ...entry, version: current?.version ?? 0 } : entry;
  if (review?.expected_version != null && review.expected_version !== (current?.version ?? 0)) {
    throw new Error("This memory changed since it was reviewed. Review the current version again.");
  }
  // What the person disabled stays disabled: a write under it keeps
  // nothing, and says which entry, as its result rather than a failure.
  if (current?.last_event?.type === "memory.disabled")
    return { disabled: true, entry: handleOf(entry.stream, entry.key, current.version), needs_approval: false, direct_write: false, show_review: false, proposal: null };
  const write = change({ entry: at, current, type: "memory.observed", data, valid_until });
  const proposal = review ? observationDiff({ entry: at, current, data, valid_until, rationale: review.rationale }) : null;
  const needs_approval = review?.mode === "approve" && proposal !== null;
  const unchanged = review && !proposal && current?.version ? handleOf(entry.stream, entry.key, current.version) : null;
  return { disabled: false, ...write, proposal, unchanged, needs_approval, direct_write: !review, show_review: Boolean(review) && !needs_approval };
}

function observationDiff({ entry, current, data, valid_until, rationale }) {
  const snapshot = (value, end) => end == null ? value : { ...value, valid_until: end };
  const before = current?.last_event ? snapshot(current.last_event.data, current.last_event.valid_until) : null;
  const after = snapshot(data, valid_until);
  if (valid_until && !before) return null;
  const oldValues = Object.entries(before ?? {}).sort(([a], [b]) => a.localeCompare(b));
  const newValues = Object.entries(after).sort(([a], [b]) => a.localeCompare(b));
  if (JSON.stringify(oldValues) === JSON.stringify(newValues)) return null;
  const oldLines = new Map(oldValues.map(([key, value]) => [key, `  ${JSON.stringify(key)}: ${JSON.stringify(value)}`]));
  const newLines = new Map(newValues.map(([key, value]) => [key, `  ${JSON.stringify(key)}: ${JSON.stringify(value)}`]));
  const lines = [];
  for (const key of [...new Set([...oldLines.keys(), ...newLines.keys()])].sort((a, b) => a.localeCompare(b))) {
    const oldLine = oldLines.get(key);
    const newLine = newLines.get(key);
    if (oldLine === newLine) lines.push(` ${oldLine}`);
    else {
      if (oldLine !== undefined) lines.push(`-${oldLine}`);
      if (newLine !== undefined) lines.push(`+${newLine}`);
    }
  }
  const subject = data.subject ?? entry.key;
  const title = `${valid_until ? "End" : before ? "Update" : "Add"} memory entry “${data.summary}”`;
  const diff = [`@@ -${oldLines.size ? 1 : 0},${oldLines.size} +1,${newLines.size} @@`, ...lines].join("\n");
  return { title, rationale, expected_version: entry.version, files: [{ path: `${entry.stream}/${subject}`, diff }] };
}

export function observationReview({ proposal, unchanged = null, decision }) {
  return { handle: unchanged, proposal, status: decision?.approved === false ? "declined" : proposal ? "preview" : "unchanged" };
}

/// An observation under an entry the person disabled: nothing kept.
export function keptNothing({ entry }) {
  return { handle: null, disabled: entry };
}

/// The handle of a committed or replayed append. The native private driver
/// verifies the event under its idempotency key before returning this result.
/// An additional inspection, when supplied, must agree with that version. An
/// append after `expected_version`, a subject's next version, is that one's.
export function entryHandle({ entry, appended, readback, expected_version }) {
  const version = appended?.version;
  if (!["committed", "replayed"].includes(appended?.status) ||
      !appended?.event || version !== (expected_version ?? entry.version) + 1 ||
      (readback !== undefined && readback !== null && readback.version !== version)) {
    throw new Error(`the append to ${entry.stream}#${entry.key} wasn't committed and verified at its expected version`);
  }
  return { handle: handleOf(entry.stream, entry.key, version) };
}

function length(text) {
  return [...text].length;
}

/// How many bytes `text` takes as UTF-8, with no copy of it: its UTF-16
/// length, one more for each character UTF-8 writes in two bytes, two more
/// for each it writes in three, and two more for each surrogate pair, whose
/// four bytes its length counts as two. JSON text holds no lone surrogate.
function bytes(text) {
  const count = (pattern) => text.match(pattern)?.length ?? 0;
  return (
    text.length +
    count(/[\u0080-\u07ff]/g) +
    2 * count(/[\u0800-\ud7ff\ue000-\uffff]/g) +
    2 * count(/[\ud800-\udbff]/g)
  );
}

/// The UTF-8 size of `data`'s JSON, `{"entries":[...]}`, counted an entry at
/// a time, so the whole is never built as one string.
function dataBytes({ entries }) {
  return entries.reduce(
    (sum, entry, at) => sum + bytes(JSON.stringify(entry)) + (at > 0 ? 1 : 0),
    bytes(JSON.stringify({ entries: [] })),
  );
}

/// The digest of `text`'s UTF-8 bytes, taken by the runtime (`data.digest`).
async function digestOf(ctx, text) {
  const { digest_result } = await ctx.tool("data.digest", { value: text, encoding: "utf8_text" });
  return digest_result.digest;
}

/// What a store event says of its entry, whole: its handle, its words and
/// line, its date and sources, the person's purpose for their words, and why
/// a disabled one stopped applying. The person's words read with their
/// purpose, and a disabled version of them, which holds none, as what the
/// person told you.
function dataOf({ stream, key, event }) {
  const kind = kindOf(stream);
  const data = {
    handle: handleOf(stream, key, event.version),
    kind,
    version: event.version,
    type: event.type,
    date: event.data?.date ?? null,
    text: event.data?.text ?? "",
    summary: event.data?.summary ?? null,
    sources: event.data?.sources ?? [],
  };
  if (kind === "said") data.purpose = purposeOf({ stream, event });
  if (event.data?.subject !== undefined) data.subject = event.data.subject;
  if (event.data?.answers) data.answers = event.data.answers;
  if (event.valid_until) data.valid_until = event.valid_until;
  if (event.type === "memory.disabled") data.reason = event.data?.reason ?? null;
  return data;
}

/// The purpose a store event's entry reads to a turn with.
function purposeOf({ stream, event }) {
  if (kindOf(stream) === "observed") return "observation";
  return event.type === "memory.disabled" ? "confirmed_memory" : event.data?.purpose;
}

/// Where an entry came from: its sources, or its handle when it names none.
function sourcesOf(data) {
  return data.sources.length > 0 ? data.sources : [data.handle];
}

/// A store event as the context entry a turn reads, named by its full
/// handle: a line, `<handle> <date> <summary>`, the entry whole as its data,
/// and the labels its kind gives it.
function entryOf({ stream, key, event, method }) {
  const kind = kindOf(stream);
  const data = dataOf({ stream, key, event });
  const { handle, text } = data;
  // A document's entry says where the file is and what it covers. Whoever
  // asked for it by name is told where the rest is.
  if (data.subject?.startsWith(`${DOCS}/`) && !event.valid_until) {
    data.next = `This entry describes a file. Its content is in the file: read the file at ${data.subject.slice(DOCS.length + 1)}.`;
  }
  return {
    schema: SCHEMA,
    type: `memory.${kind}`,
    summary: line({ handle, date: data.date, summary: data.summary }),
    data,
    labels: { purpose: purposeOf({ stream, event }), trust: KINDS[kind].trust, sharing: "configured_model" },
    sources: sourcesOf(data),
    origin: {
      artifact_id: handle,
      step_id: null,
      producer: { skill: SKILL, method },
      created_at: event.committed_at,
      digest: `sha256:${Runx.sha256(text)}`,
      size_bytes: bytes(text),
    },
  };
}

/// An index line: `<handle> <date>`, and its summary after when it has one.
function line({ handle, date, summary }) {
  const head = `${handle} ${date ?? "undated"}`;
  return summary ? `${head} ${summary}` : head;
}

/// The entry a read of one version returned, whether or not it's current.
export function contextEntry({ handle, read }) {
  const { stream, key, version } = parsed(handle);
  const event = (read?.events ?? []).find((candidate) => candidate.version === version);
  if (!event) throw new Error(`${handle} names no version that's kept`);
  return { entry: entryOf({ stream, key, event, method: "read" }) };
}

/// A document's entry, read by name, with the document. The entry says
/// where the file is, and whoever reads it is after what the file says, so
/// the file is read where it is, through the run's own reach: a page of it,
/// current as it's read, and never kept. An entry that has ended, or whose
/// file the run can't read, says so instead.
export async function withDocument(ctx, { entry }) {
  const subject = entry?.data?.subject;
  if (!subject?.startsWith(`${DOCS}/`) || entry.data.valid_until) return { entry };
  const path = subject.slice(DOCS.length + 1);
  const said = (more) => ({ entry: { ...entry, data: { ...entry.data, ...more } } });
  try {
    const sources = await documentSources(ctx);
    if (sources !== null && !sources.has(path)) return said({ next: "This file is outside the workspace memory selection." });
    const read = await ctx.read((await ctx.tool("fs.read", { path, max_bytes: DOCUMENT_PAGE })).file_read);
    return said({
      document: read.contents,
      next: read.truncated ? `This is the start of ${path}: read the file itself for the rest.` : `This is ${path}, whole.`,
    });
  } catch (error) {
    if (error?.code !== "failed" && error?.code !== "refused") throw error;
    return said({ next: `The file at ${path} can't be read from this run.` });
  }
}

/// The streams `levels` names, the person's words before observations, each
/// once, passing over a level that needs a workspace this run doesn't have.
function streamsOf(levels, workspace_id) {
  const streams = { said: [], observed: [] };
  for (const kind of Object.keys(KINDS)) {
    for (const level of levels) {
      if (level.level !== "personal" && (workspace_id === null || workspace_id === undefined)) continue;
      const stream = streamOf(kind, { ...level, workspace_id });
      if (!streams[kind].includes(stream)) streams[kind].push(stream);
    }
  }
  return streams;
}

/// A store call's result, as its operation packet holds it. A packet past
/// the inline bound reaches the script as a reference to the artifact the
/// call recorded it in, and `ctx.read` reads it whole, as it gives an inline
/// one back as it is: a page of keys, whatever its size, is never read as
/// empty.
async function resultOf(ctx, value) {
  return (await ctx.read(value?.provider_operation))?.result;
}

/// Whether a call was refused admission: a stream the run's authority
/// doesn't reach is passed over, never an error.
function refused(error) {
  return error?.code === "refused";
}

/// How many keys a page asks a stream for, with `room` characters left.
function pageKeysFor(room) {
  return Math.max(1, Math.min(MAX_PAGE_KEYS, Math.ceil(room / SHORTEST_LINE)));
}

/// One stream's keys, newest commit first, a page at a time, as `query`
/// selects them, each page `pageKeys()` keys. A stream the run's authority
/// doesn't reach reads as empty.
class StreamPages {
  constructor(ctx, stream, query, pageKeys) {
    Object.assign(this, { ctx, stream, query, pageKeys, keys: [], position: 0, cursor: undefined, done: false });
  }

  async head() {
    if (this.position === this.keys.length && !this.done) {
      try {
        const page = await resultOf(
          this.ctx,
          await this.ctx.operation("private/keys.list", {
            stream: this.stream,
            ...this.query,
            limit: this.pageKeys(),
            ...(this.cursor ? { cursor: this.cursor } : {}),
          }),
        );
        this.keys = page?.keys ?? [];
        this.position = 0;
        this.cursor = page?.next_cursor ?? undefined;
        this.done = !this.cursor;
      } catch (error) {
        if (!refused(error)) throw error;
        this.keys = [];
        this.done = true;
      }
    }
    return this.keys[this.position];
  }

  take() {
    return this.keys[this.position++];
  }
}

/// The newer of two keys, as each stream lists them: newest commit first,
/// ties by key, then by the stream the levels name first.
function newer(left, right) {
  const at = (item) => item.last_event.committed_at;
  if (at(left) !== at(right)) return at(left) > at(right);
  return left.key < right.key;
}

/// Every key of `pages` newest first, merged across their streams, each
/// handed to `take` until it says stop.
async function walk(pages, take) {
  for (;;) {
    let from;
    let newest;
    for (const candidate of pages) {
      const head = await candidate.head();
      if (head && (!newest || newer(head, newest))) {
        newest = head;
        from = candidate;
      }
    }
    if (!from) return;
    const head = from.take();
    if (!(await take(from.stream, head))) return;
  }
}

/// The date `ctx.now()` reads, `YYYY-MM-DD`, in UTC.
function today(ctx) {
  return new Date(ctx.now()).toISOString().slice(0, 10);
}

/// How many characters two keys start with alike.
function sharedStart(left, right) {
  let at = 0;
  while (at < left.length && at < right.length && left[at] === right[at]) at += 1;
  return at;
}

/// An index's lines under their headers: one group per stream and purpose,
/// each line `<key>@<version> <date> <summary>`, and the characters the
/// groups' summaries hold. A line's key is the shortest start of its entry's,
/// at least [`SHORTEST_KEY`] characters, that no other line of its stream
/// shares, so its header and the line make a short handle `read` resolves.
class Lines {
  constructor() {
    // Each stream's lines in key order, so a key's longest shared start is
    // with a neighbour, and weighing a line costs no walk of its stream.
    // `listing` says, for a stream whose documents are listed in part, how
    // many of how many: a turn shown five lines of four hundred takes them
    // for all there is unless it's told.
    Object.assign(this, { groups: [], used: 0, sorted: new Map(), listing: new Map() });
  }

  /// The line `item` shows, whole or without its summary.
  static text({ key, event, keyLength, whole }) {
    const head = `${key.slice(0, keyLength)}@${event.version} ${event.data?.date ?? "undated"}`;
    return whole && event.data?.summary ? `${head} ${event.data.summary}` : head;
  }

  /// Where `key` goes among `stream`'s lines in key order, and the lines
  /// either side of it: the only ones that can share its longest start, since
  /// any other shares no more with it than with the neighbour between them.
  neighbours(stream, key) {
    const lines = this.sorted.get(stream) ?? [];
    let low = 0;
    let high = lines.length;
    while (low < high) {
      const middle = (low + high) >> 1;
      if (lines[middle].key < key) low = middle + 1;
      else high = middle;
    }
    return { at: low, peers: [lines[low - 1], lines[low]].filter(Boolean) };
  }

  /// Show one whole line if it and the longer prefixes its neighbours need
  /// fit. A rejected line changes neither the prefixes nor the running budget.
  add(item, room = Infinity) {
    const { stream, purpose, key, event } = item;
    const { at, peers } = this.neighbours(stream, key);
    const lengths = peers.map((peer) => sharedStart(key, peer.key) + 1);
    const keyLength = Math.max(SHORTEST_KEY, ...lengths);
    let group = this.groups.find(
      (candidate) => candidate.stream === stream && candidate.purpose === purpose && candidate.apart === item.apart,
    );
    let characters = (group ? 0 : length(`memory:${stream}`)) + 1 + length(Lines.text({ key, event, keyLength, whole: true }));
    for (const [i, peer] of peers.entries()) characters += Math.max(0, lengths[i] - peer.keyLength);
    if (characters > room) return;
    for (const [i, peer] of peers.entries()) peer.keyLength = Math.max(peer.keyLength, lengths[i]);
    if (!group) {
      group = { stream: item.stream, purpose: item.purpose, apart: item.apart, items: [] };
      this.groups.push(group);
    }
    const line = { ...item, keyLength, whole: true };
    group.items.push(line);
    if (!this.sorted.has(item.stream)) this.sorted.set(item.stream, []);
    this.sorted.get(item.stream).splice(at, 0, line);
    this.used += characters;
    return line;
  }

  /// Take `item`'s summary from its line, as a rule loses it past the budget.
  bare(item) {
    if (!item.whole || !item.event.data?.summary) return;
    this.used -= length(Lines.text(item)) - length(Lines.text({ ...item, whole: false }));
    item.whole = false;
  }

  /// Each group as one context entry: its header and lines as its summary,
  /// its entries whole as its data, labelled with its stream's trust and its
  /// purpose.
  async entries(ctx) {
    const entries = [];
    for (const { stream, purpose, items } of this.groups) {
      const kind = kindOf(stream);
      const header = `memory:${stream}`;
      // A document's entry whose words are its line is in the lines whole,
      // so the data leaves it out: a turn would read it twice, once for
      // each file in the workspace.
      const data = {
        entries: items
          .filter(({ event }) => !(event.data?.subject?.startsWith(`${DOCS}/`) && event.data.text === event.data.summary))
          .map(({ key, event }) => dataOf({ stream, key, event })),
      };
      const listed = items.some(({ event }) => event.data?.subject === MAP) ? this.listing.get(stream) : undefined;
      if (listed) data.listed = listed;
      const summary = [header, ...items.map(Lines.text)].join("\n");
      entries.push({
        schema: SCHEMA,
        type: `memory.${kind}`,
        summary,
        data,
        labels: { purpose, trust: KINDS[kind].trust, sharing: "configured_model" },
        sources: [...new Set(items.flatMap(({ key, event }) => sourcesOf(dataOf({ stream, key, event }))))],
        origin: {
          artifact_id: header,
          step_id: null,
          producer: { skill: SKILL, method: "index" },
          created_at: items.map(({ event }) => event.committed_at).reduce((newest, at) => (at > newest ? at : newest)),
          // What it says, as a single entry's digest is its words': each
          // line names its entry's key and version.
          digest: await digestOf(ctx, summary),
          size_bytes: dataBytes(data),
        },
      });
    }
    return entries;
  }
}

/// The current observations kept under `subject` on `streams`, found by the
/// subject's exact term, newest first. A stream the run's authority doesn't
/// reach is passed over.
async function kept(ctx, streams, subject, query) {
  const found = [];
  for (const [order, stream] of streams.entries()) {
    try {
      const page = await resultOf(
        ctx,
        await ctx.operation("private/keys.search", {
          stream,
          query: pathTerm(subject),
          types: KINDS.observed.types,
          ...query,
        }),
      );
      for (const match of page?.matches ?? []) found.push({ stream, order, ...match });
    } catch (error) {
      if (!refused(error)) throw error;
    }
  }
  return found.sort(
    (left, right) =>
      (left.last_event.committed_at > right.last_event.committed_at ? -1 : left.last_event.committed_at < right.last_event.committed_at ? 1 : 0) ||
      (left.key < right.key ? -1 : left.key > right.key ? 1 : 0) ||
      left.order - right.order,
  );
}

/// A bounded index for a turn: one context entry per stream and purpose, its
/// summary a header, `memory:<stream>`, and a line per entry (see [`Lines`]).
/// The person's standing rules first, every one, oldest first, read from the
/// standing keys apart, so the facts' walk never visits one. Then facts, the
/// person's other words before observations: with a focus, those its search
/// matches first, best first and newest first among equals, and the rest
/// newest first; without one, newest first. An entry whose end date has
/// passed by the run's clock is passed over by the store, never read and
/// dropped here.
///
/// Every line holds its summary. Facts fill the room the rules leave whole,
/// in rank order, read page by page and no further than the last line that
/// could fit, and the first that doesn't fit ends them. A rule's line never
/// goes: when the rules alone pass the budget, no fact shows, the rules'
/// summaries go, newest first, which keeps the request's prefix, and the index
/// says so. It says when it cut entries, which search and read reach, and
/// counts nothing.
export async function index(ctx, { levels: named, place, max_characters = 4096, focus, standing_only = false, workspace_id }) {
  const levels = readLevels(named, place);
  const streams = streamsOf(levels, workspace_id);
  const documentStreams = streamsOf(levels.filter(({ level }) => level === "workspace"), workspace_id).observed;
  const selection = documentStreams.length && !standing_only ? await documentSources(ctx) : null;
  const valid_at = today(ctx);
  const budget = max_characters;
  const shown = new Lines();
  const rules = [];
  for (const [order, stream] of streams.said.entries()) {
    const pages = new StreamPages(
      ctx,
      stream,
      { types: KINDS.said.types, standing: true, valid_at },
      () => MAX_PAGE_KEYS,
    );
    await walk([pages], (_, listed) => {
      rules.push({ stream, order, key: listed.key, event: listed.last_event });
      return true;
    });
  }
  rules.sort(
    (left, right) =>
      (left.event.committed_at < right.event.committed_at ? -1 : left.event.committed_at > right.event.committed_at ? 1 : 0) ||
      (left.key < right.key ? -1 : left.key > right.key ? 1 : 0) ||
      left.order - right.order,
  );
  const ruleLines = rules.map(({ stream, key, event }) =>
    shown.add({ stream, key, event, purpose: purposeOf({ stream, event }) }),
  );
  // Facts get only the room the rules leave whole, so no fact takes the
  // room a rule's summary needed.
  const over_budget = shown.used > budget;
  let omitted = false;
  const seen = new Set();
  // The map, what memory holds and where, after the rules and apart from
  // the facts: read by its own key, and shown whatever the facts' ranking,
  // so a turn that sees nothing else of memory knows what's there.
  const workspace = { apart: "workspace" };
  for (const stream of standing_only ? [] : documentStreams) {
    try {
      const key = Runx.sha256(JSON.stringify(["runx/memory.subject.v1", stream, MAP]));
      const event = (await resultOf(ctx, await ctx.operation("private/key.inspect", { stream, key })))?.last_event;
      if (event?.type !== "memory.observed" || (event.valid_until && event.valid_until < valid_at)) continue;
      shown.add({ stream, key, event, purpose: purposeOf({ stream, event }), ...workspace });
      seen.add(`${stream}#${key}`);
    } catch (error) {
      if (!refused(error)) throw error;
    }
  }
  const room = () => budget - shown.used;
  // A fact's line whole while it fits; the first that doesn't ends the facts.
  const fact = (stream, key, event) => {
    if (!selectedEvent(event, selection)) return true;
    const item = { stream, key, event, purpose: purposeOf({ stream, event }) };
    if (!shown.add(item, room())) {
      omitted = true;
      return false;
    }
    seen.add(`${stream}#${key}`);
    return true;
  };
  // What's kept under a person or a thing the focus names outright comes
  // first, found by its subject exactly, newest first.
  const about = aboutOf(focus);
  for (const subject of standing_only ? [] : about.subjects) {
    const under = await kept(ctx, streams.observed, subject, { valid_at, limit: pageKeysFor(room()) });
    if (under.some((match) => !seen.has(`${match.stream}#${match.key}`) && !fact(match.stream, match.key, match.last_event))) break;
  }
  // A document is never among the facts: its entry stands apart, so the
  // workspace's files can't crowd out what the person said or a run
  // learned. With a focus, the few documents its words match come here,
  // under the map, best first.
  const documents = { types: KINDS.observed.types, standing: true, valid_at };
  // A document is matched by the focus's words that say what it's about.
  const topic = boundedQuery(askedWords(about.words));
  if (topic && !standing_only && !omitted) {
    const matched = [];
    for (const [order, stream] of documentStreams.entries()) {
      try {
        const page = await resultOf(ctx, await ctx.operation("private/keys.search", { stream, query: topic, ...documents, limit: FOCUS_DOCUMENTS }));
        for (const match of page?.matches ?? []) matched.push({ stream, order, ...match });
      } catch (error) {
        if (!refused(error)) throw error;
      }
    }
    matched.sort((left, right) => right.score - left.score || (left.key < right.key ? -1 : left.key > right.key ? 1 : 0) || left.order - right.order);
    for (const match of matched.filter((item) => selectedEvent(item.last_event, selection)).slice(0, FOCUS_DOCUMENTS)) {
      if (seen.has(`${match.stream}#${match.key}`)) continue;
      if (!shown.add({ stream: match.stream, key: match.key, event: match.last_event, purpose: purposeOf({ stream: match.stream, event: match.last_event }), ...workspace }, room())) break;
      seen.add(`${match.stream}#${match.key}`);
    }
  }
  for (const kind of standing_only || omitted ? [] : Object.keys(KINDS)) {
    const query = { types: KINDS[kind].types, standing: false, valid_at };
    if (about.words) {
      const matched = [];
      for (const [order, stream] of streams[kind].entries()) {
        try {
          const page = await resultOf(
            ctx,
            await ctx.operation("private/keys.search", { stream, query: about.words, ...query, limit: pageKeysFor(room()) }),
          );
          for (const match of page?.matches ?? []) matched.push({ stream, order, ...match });
        } catch (error) {
          if (!refused(error)) throw error;
        }
      }
      matched.sort(
        (left, right) =>
          right.score - left.score ||
          (left.last_event.committed_at > right.last_event.committed_at ? -1 : left.last_event.committed_at < right.last_event.committed_at ? 1 : 0) ||
          (left.key < right.key ? -1 : left.key > right.key ? 1 : 0) ||
          left.order - right.order,
      );
      for (const match of matched) {
        if (seen.has(`${match.stream}#${match.key}`)) continue;
        if (!fact(match.stream, match.key, match.last_event)) break;
      }
    }
    if (omitted) break;
    const pages = streams[kind].map((stream) => new StreamPages(ctx, stream, query, () => pageKeysFor(room())));
    await walk(pages, (stream, listed) =>
      seen.has(`${stream}#${listed.key}`) ? true : fact(stream, listed.key, listed.last_event),
    );
    if (omitted) break;
  }
  // The workspace's documents as a table of contents, under the map, when
  // every one of them fits in the room the facts left. A part of them would
  // be whichever files changed last, so past that room the map stands for
  // them all, and search and the focus reach each.
  for (const stream of standing_only || omitted ? [] : documentStreams) {
    try {
      const most = pageKeysFor(room());
      const page = await resultOf(ctx, await ctx.operation("private/keys.list", { stream, ...documents, limit: Math.min(MAX_PAGE_KEYS, most + 1) }));
      const listed = (page?.keys ?? [])
        .filter((item) => selectedEvent(item.last_event, selection) && !seen.has(`${stream}#${item.key}`) && item.last_event.data?.subject?.startsWith(`${DOCS}/`))
        .sort((left, right) => (left.last_event.data.subject < right.last_event.data.subject ? -1 : 1));
      const needed = listed.reduce((sum, item) => sum + 1 + length(Lines.text({ key: item.key, event: item.last_event, keyLength: SHORTEST_KEY + 2, whole: true })), 0);
      if (page?.next_cursor || listed.length === 0 || needed > room()) continue;
      for (const item of listed) {
        if (!shown.add({ stream, key: item.key, event: item.last_event, purpose: purposeOf({ stream, event: item.last_event }), ...workspace }, room())) break;
        seen.add(`${stream}#${item.key}`);
      }
    } catch (error) {
      if (!refused(error)) throw error;
    }
  }
  // Where a stream's documents are listed in part, or not at all, its map's
  // group says how many of how many: the few a focus's words matched are the
  // best guess at what was asked, never all there is.
  for (const group of shown.groups) {
    if (group.apart !== workspace.apart) continue;
    const held = group.items.find(({ event }) => event.data?.subject === MAP)?.event.data?.documents;
    const documents = group.items.filter(({ event }) => event.data?.subject?.startsWith(`${DOCS}/`)).length;
    if (Number.isInteger(held) && documents < held) shown.listing.set(group.stream, { documents, of: held });
  }
  // Rules past the budget lose their summaries newest first.
  for (let at = ruleLines.length - 1; at >= 0 && shown.used > budget; at -= 1) shown.bare(ruleLines[at]);
  return { entries: await shown.entries(ctx), entries_omitted: omitted, over_budget };
}

/// Matches among the current entries of the streams the run may read, where
/// the run works when no level is named. What's
/// kept under a person or a thing the question names outright comes first,
/// exactly. Then one search of each stream by the question's words, merged
/// by score, a person's words before an observation, then newest first,
/// then by key.
export async function search(ctx, { levels: named, place, query, limit = 10, workspace_id }) {
  const levels = readLevels(named, place);
  const streams = streamsOf(levels, workspace_id);
  // What's kept under a person or a thing the question names outright,
  // found by its subject exactly, before anything its words only match.
  const about = aboutOf(query);
  const exact = [];
  for (const subject of about.subjects) {
    for (const match of await kept(ctx, streams.observed, subject, { limit })) {
      if (!exact.some((held) => held.stream === match.stream && held.key === match.key)) exact.push(match);
    }
  }
  const found = [];
  for (const kind of about.words ? Object.keys(KINDS) : []) {
    for (const stream of streams[kind]) {
      try {
        const result = await resultOf(
          ctx,
          await ctx.operation("private/keys.search", {
            stream,
            query: about.words,
            types: KINDS[kind].types,
            limit,
          }),
        );
        for (const match of result?.matches ?? []) found.push({ kind, stream, ...match });
      } catch (error) {
        if (!refused(error)) throw error;
      }
    }
  }
  const rank = { said: 0, observed: 1 };
  found.sort(
    (left, right) =>
      right.score - left.score ||
      rank[left.kind] - rank[right.kind] ||
      (left.last_event.committed_at > right.last_event.committed_at
        ? -1
        : left.last_event.committed_at < right.last_event.committed_at
          ? 1
          : 0) ||
      (left.key < right.key ? -1 : left.key > right.key ? 1 : 0) ||
      (left.stream < right.stream ? -1 : left.stream > right.stream ? 1 : 0),
  );
  // The workspace's documents are searched where they are, for the
  // question's own words: the files whose lines hold the most of them come
  // first, each with those lines beside its entry. So a question is
  // answered from what a file says, not only from what its description
  // says, the answer is in what search returns, and nothing of a file is
  // kept.
  const documents = [];
  const asked = askedWords(about.words);
  // A workspace's documents are the workspace's: a search that reads its
  // level reads them, and one of the person's own memory alone doesn't.
  const reads_workspace = workspace_id !== null && workspace_id !== undefined && levels.some((level) => level.level === "workspace");
  const selection = reads_workspace ? await documentSources(ctx) : null;
  if (asked.length > 0 && reads_workspace && selection?.size !== 0) {
    try {
      // A word so common that its lines fill the search's bound says
      // nothing of what the question is about: it's left out, the most
      // common first, and the rest searched again, so what's found is every
      // line that holds what's left.
      let words = asked;
      let read;
      for (;;) {
        read = await ctx.read(
          (await ctx.tool("fs.search", { path: ".", glob: documentGlob(selection), pattern: words.join("|"), regex: true, case_sensitive: false, context_lines: 0, max_results: SEARCHED_LINES })).file_search,
        );
        if (read?.truncated !== true || words.length === 1) break;
        const texts = (read.matches ?? []).map((match) => match.text.toLowerCase());
        const [most] = words
          .map((word) => ({ word, lines: texts.filter((text) => text.includes(word)).length }))
          .sort((left, right) => right.lines - left.lines);
        words = words.filter((word) => word !== most.word);
      }
      // Each word weighs by how few of the lines found hold it.
      const texts = (read?.matches ?? []).map((match) => match.text.toLowerCase());
      const weight = new Map(
        words.map((word) => [word, Math.log(1 + texts.length / Math.max(1, texts.filter((text) => text.includes(word)).length))]),
      );
      // The skill packages describe left out, as its map keeps them; a map
      // from before it kept them is found by each manual's frontmatter name,
      // which the Agent Skills format requires.
      const map = (await allKept(ctx, streamOf("observed", { level: "workspace", workspace_id }), MAP)).get(MAP);
      const packages = Array.isArray(map?.event.data?.packages)
        ? new Set(map.event.data.packages)
        : skillPackages(
            ((await ctx.read((await ctx.tool("fs.search", { path: ".", glob: `**/${SKILL_MANUAL}`, pattern: "^name:", regex: true, context_lines: 0, max_results: 1000 })).file_search))?.matches ?? []).map((match) => match.path),
          );
      const files = new Map();
      for (const match of read?.matches ?? []) {
        if (INSTRUCTION_FILES.has(match.path) || (selection !== null && !selection.has(match.path)) || inPackage(match.path, packages)) continue;
        const text = match.text.toLowerCase();
        const holds = words.reduce((sum, word) => sum + (text.includes(word) ? weight.get(word) : 0), 0);
        if (!files.has(match.path)) files.set(match.path, []);
        files.get(match.path).push({ holds, line: match.line, text: match.text.trim() });
      }
      const best = [...files]
        .map(([path, lines]) => ({ path, lines: lines.sort((left, right) => right.holds - left.holds || left.line - right.line) }))
        .sort((left, right) => right.lines[0].holds - left.lines[0].holds || right.lines.length - left.lines.length || (left.path < right.path ? -1 : 1))
        .slice(0, MATCHED_DOCUMENTS);
      for (const { path, lines } of best) {
        const held = (await kept(ctx, streams.observed, `${DOCS}/${path}`, { limit: 1 })).find((match) => match.last_event.data?.subject === `${DOCS}/${path}`);
        const matching = lines.slice(0, MATCHED_LINES).map((line) => line.text);
        // A file describe hasn't reached is found all the same: what a
        // file says never waits on its description.
        if (!held || held.last_event.valid_until) documents.push({ file: path, lines: matching });
        else documents.push({ ...held, lines: matching });
      }
    } catch (error) {
      if (error?.code !== "failed" && error?.code !== "refused") throw error;
    }
  }
  const alike = (left, right) => left.key !== undefined && left.stream === right.stream && left.key === right.key;
  const first = [...exact, ...documents.filter((match) => !exact.some((held) => alike(held, match)))];
  const ranked = found.filter((match) => !first.some((held) => alike(held, match)));
  return {
    entries: [...first, ...ranked].filter((item) => selectedEvent(item.last_event, selection)).slice(0, limit).map(({ stream, key, last_event, lines, file }) => {
      if (file !== undefined) return fileEntry(ctx, file, lines);
      const entry = entryOf({ stream, key, event: last_event, method: "search" });
      if (lines) entry.data.matching_lines = lines;
      return entry;
    }),
  };
}

/// A file in the workspace that answers a search and has no entry yet, as
/// the entry it would have: where it is, the lines of it that matched, and
/// where the rest is. Nothing of it is kept.
function fileEntry(ctx, path, lines) {
  const text = `${path}: a file in the workspace.`;
  return {
    schema: SCHEMA,
    type: "memory.observed",
    summary: `${path}: ${lines[0] ?? "a file in the workspace"}`,
    data: {
      kind: "observed",
      subject: `${DOCS}/${path}`,
      text,
      sources: [path],
      matching_lines: lines,
      next: `This is a file memory hasn't described yet. Its content is in the file: read the file at ${path}.`,
    },
    labels: { purpose: "observation", trust: KINDS.observed.trust, sharing: "configured_model" },
    sources: [path],
    origin: {
      artifact_id: `file:${path}`,
      step_id: null,
      producer: { skill: SKILL, method: "search" },
      created_at: new Date(ctx.now()).toISOString(),
      digest: `sha256:${Runx.sha256(text)}`,
      size_bytes: bytes(text),
    },
  };
}

/// `text` cut to `most` characters at a word's end.
function clipped(text, most) {
  const flat = text.replace(/\s+/g, " ").trim();
  if (length(flat) <= most) return flat;
  const cut = [...flat].slice(0, most - 1).join("");
  const at = cut.lastIndexOf(" ");
  return `${(at > most / 2 ? cut.slice(0, at) : cut).replace(/[\s,;:.]+$/u, "")}…`;
}

/// What a markdown file says it is, from its describing lines alone: its
/// title, what it says it's about, its headings, its other names and tags,
/// and whose page it is. A key is read only inside frontmatter that opens
/// on the file's first line, and a heading only outside it.
function described(path, lines) {
  const sorted = [...lines].sort((left, right) => left.line - right.line);
  const fenced = sorted.filter((line) => /^---\s*$/u.test(line.text));
  const closes = fenced[0]?.line === 1 ? (fenced[1]?.line ?? Infinity) : 0;
  const front = {};
  const headings = [];
  for (const { line, text } of sorted) {
    if (line < closes) {
      const pair = /^([a-z]+):\s*(.*)$/u.exec(text);
      const value = pair?.[2].replace(/^\[|\]$/gu, "").replace(/^["']|["']$/gu, "").trim();
      if (pair && value) front[pair[1]] = value;
    } else if (line > closes && text.startsWith("#")) {
      headings.push({ depth: text.indexOf(" "), text: text.replace(/^#+\s+/u, "").replace(/\s+#*$/u, "").trim() });
    }
  }
  const first = headings.find((heading) => heading.depth === 1);
  // What the file says of itself first: the line under its title, or under
  // its frontmatter when it has no title.
  const opens = sorted.find((line) => (first ? line.text.startsWith("# ") && line.line > closes : line.line === closes));
  const lede = (opens?.after ?? []).map((line) => line.trim()).find((line) => line.length > 0 && !/^(#|---|[-*+] |\d+\. |>|```|\|)/u.test(line));
  const name = path.split("/").pop().replace(/\.(md|markdown)$/iu, "");
  const title = front.title ?? first?.text ?? front.name ?? name;
  const others = headings.filter((heading) => heading !== first && heading.text.length > 0).map((heading) => heading.text);
  const address = /^[^\s@/]+@[^\s@/]+\.[^\s@/]+$/u.test(front.email ?? "") ? front.email.toLowerCase() : undefined;
  const domain = /^[a-z0-9-]+(\.[a-z0-9-]+)+$/iu.test(front.domain ?? "") ? front.domain.toLowerCase() : undefined;
  return { path, title, about: front.description ?? lede, headings: others, aliases: front.aliases, tags: front.tags, address, domain };
}

/// A document's entry: where it is, what it's called, what it says of
/// itself first and what it covers, which tells a turn what the file holds
/// and where to read it. A person's or a company's own page is kept about
/// them too, so a lookup by address or domain returns the page with what
/// use taught. Its line is those words cut to a line, and its
/// words are them whole, with the file's other names and tags, so a search
/// matches it by any of them. The content stays in the file.
function documentEntry({ path, title, about, headings, aliases, tags, address, domain }) {
  // Whose page it is goes beside its title, so a turn can name them.
  const whose = address ? ` <${address}>` : domain ? ` (${domain})` : "";
  // Each part as the file words it, set apart, never read for where it ends.
  const says = [
    `${path}: ${title}${whose}`,
    ...(about ? [about] : []),
    ...(headings.length > 0 ? [`Covers ${headings.join(", ")}`] : []),
  ].join(" · ");
  return {
    subject: `${DOCS}/${path}`,
    summary: clipped(says, 120),
    text: [says, ...(aliases ? [`Also called ${aliases}`] : []), ...(tags ? [`Tags: ${tags}`] : [])].join(" · ").slice(0, 4000),
    sources: [path],
    // Whose own page it is, by the address or domain its frontmatter states.
    about: [...(address ? [`people/${address}`] : []), ...(domain ? [`companies/${domain}`] : [])],
    within: directly(path.includes("/") ? path.slice(0, path.lastIndexOf("/")) : "."),
  };
}

/// The path a folder's own files are found under, apart from its subfolders'.
function directly(folder) {
  return `${DOCS}/${folder === "." ? "" : `${folder}/`}.`;
}

/// Every current observation kept under `subject` on `stream`, by its
/// subject, read a page at a time.
async function allKept(ctx, stream, subject) {
  const held = new Map();
  let cursor;
  do {
    const page = await resultOf(
      ctx,
      await ctx.operation("private/keys.search", {
        stream,
        query: pathTerm(subject),
        types: KINDS.observed.types,
        limit: MAX_PAGE_KEYS,
        ...(cursor ? { cursor } : {}),
      }),
    );
    for (const { key, last_event } of page?.matches ?? []) {
      if (last_event.data?.subject !== undefined) held.set(last_event.data.subject, { key, event: last_event });
    }
    cursor = page?.next_cursor ?? undefined;
  } while (cursor);
  return held;
}

/// Describe the workspace's markdown documents in memory (memory.md): one
/// entry a file under `docs/<path>`, derived from its title, headings and
/// frontmatter, never from a model; a pointer under a person or a company
/// whose own page a file is; and one entry, the map, that says what memory
/// holds and where. What it describes is what the workspace includes: its
/// ignore files and memory's selection say which, and the whole of it is
/// listed before anything ends, so a file it didn't see is never called gone.
/// An entry is written only when what it says changed, a file that's gone
/// ends its entry, and one the person disabled stays so.
export async function describe(ctx, { after: given, most = DESCRIBE_FILES, only_whole = false, workspace_id }) {
  // `after` as a run returned it: a file, or null when there was no file
  // before, which admission reads as left out.
  const after = given ?? undefined;
  const stream = streamOf("observed", { level: "workspace", workspace_id });
  const date = today(ctx);
  // The folders memory already holds documents of, and how many documents
  // the workspace held, as the map keeps them.
  const kept_map = (await allKept(ctx, stream, MAP)).get(MAP);
  const described_folders = new Set(kept_map?.event.data?.folders ?? []);
  // Asked only for a workspace one run covers, a larger one is left to the
  // runs that go on from where each stopped: nothing is listed or written.
  const left_whole = (documents) => ({
    documents, looked_at: 0, written: 0, ended: 0, unchanged: 0, disabled: 0, left: 0,
    described_by_name: 0, after: null, complete: false,
  });
  const selection = await documentSources(ctx);
  if (selection === null && only_whole && (kept_map?.event.data?.documents ?? 0) > most) return left_whole(kept_map.event.data.documents);
  // Every file the workspace includes that describe reads, listing after
  // listing until the last: a listing's bound is never where the workspace
  // ends. A path the filesystem wouldn't open is unseen, and nothing memory
  // holds under it ends.
  const entries = [];
  const unseen = [];
  for (let from; ; ) {
    const page = await ctx.read((await ctx.tool("fs.list", { path: ".", depth: 16, max_entries: 5000, glob: listedGlob(selection), ...(from ? { after: from } : {}) })).file_list);
    entries.push(...(page?.entries ?? []));
    unseen.push(...(page?.skipped ?? []));
    if (!page?.truncated) break;
    const last = page.entries.at(-1)?.path;
    if (last === undefined || last === from) throw new Error("The workspace's listing stopped where it couldn't go on, so describe can't say what's gone.");
    from = last;
  }
  const seen = (file) => !unseen.some((path) => file === path || file.startsWith(`${path}/`));
  const parent = (file) => (file.includes("/") ? file.slice(0, file.lastIndexOf("/")) : ".");
  // The files in path order, which is the order runs take them in, and
  // each folder's own files: the person's documents, not a skill package's.
  const paths = entries.filter((entry) => entry.kind === "file").map((entry) => entry.path);
  const packages = skillPackages(paths);
  // Why memory no longer holds a file it described.
  const left_out = (file) =>
    selection !== null && !selection.has(file) ? `${file} is outside the workspace memory selection.` : inPackage(file, packages) ? `${file} is part of a skill package, which memory doesn't hold as a document.` : `${file} is no longer in the workspace.`;
  const files = paths
    .filter((file) => /\.(md|markdown)$/iu.test(file) && !INSTRUCTION_FILES.has(file) && !inPackage(file, packages) && (selection === null || selection.has(file)))
    .sort();
  const folders = new Map();
  for (const file of files) {
    if (!folders.has(parent(file))) folders.set(parent(file), []);
    folders.get(parent(file)).push(file);
  }
  if (only_whole && files.length > most) return left_whole(files.length);

  const counts = { written: 0, ended: 0, unchanged: 0, disabled: 0, left: 0 };
  // The entries a folder writes, sent together when it's done.
  let pending = [];
  const full = () => counts.written + counts.ended + pending.length >= Math.min(DESCRIBE_WRITES, most);
  // One entry, its key read first, so one the person disabled stays so. It
  // counts once the store says it landed. A key another writer moved since
  // is read again: one that already says this is unchanged, and one that
  // says otherwise may hold a fresher reading of the file, so the run fails
  // rather than write an older one over it, and the next run reads anew.
  const write = async (entry, { valid_until, standing = false, always = false } = {}) => {
    if (!always && full()) {
      counts.left += 1;
      return;
    }
    const { data, searchable } = await observation(ctx, { ...entry, date });
    const key = Runx.sha256(JSON.stringify(["runx/memory.subject.v1", stream, data.subject]));
    const inspect = async () => resultOf(ctx, await ctx.operation("private/key.inspect", { stream, key }));
    const says = (inspected) =>
      inspected?.last_event?.type === "memory.observed" &&
      inspected.last_event.data?.text === data.text &&
      inspected.last_event.data?.summary === data.summary &&
      (inspected.last_event.valid_until ?? undefined) === valid_until;
    const inspected = await inspect();
    if (inspected?.last_event?.type === "memory.disabled") {
      counts.disabled += 1;
      return;
    }
    if (says(inspected)) {
      counts.unchanged += 1;
      return;
    }
    const at = { stream, key, version: inspected?.version ?? 0 };
    const { expected_version, idempotency_key } = change({ entry: at, current: inspected, type: "memory.observed", data, valid_until });
    const appended = await resultOf(
      ctx,
      await ctx.operation(
        "private/events.append",
        { stream, key, expected_version, type: "memory.observed", data, searchable, ...(valid_until ? { valid_until } : {}), ...(standing ? { standing: true } : {}) },
        { idempotency_key },
      ),
    );
    if (appended?.status === "committed" || appended?.status === "replayed") {
      counts[valid_until ? "ended" : "written"] += 1;
      return;
    }
    const now = await inspect();
    if (says(now)) {
      counts.unchanged += 1;
      return;
    }
    throw new Error(`${data.subject} changed while describe wrote it; describe it again`);
  };
  // A folder's writes go to the store as one append, one claim and one
  // commit for all of them, at the versions its current entries hold
  // (store.md). One refused, a key moved since or an entry the person
  // disabled among them, which carries no subject the folder's search
  // finds, its entries are written one at a time, each key read first.
  const pend = (entry, options) => {
    if (full()) counts.left += 1;
    else pending.push({ entry, options });
  };
  const flush = async (current) => {
    const batch = pending;
    pending = [];
    if (batch.length === 0) return;
    const events = [];
    for (const { entry, options } of batch) {
      const { data, searchable } = await observation(ctx, { ...entry, date });
      events.push({
        key: Runx.sha256(JSON.stringify(["runx/memory.subject.v1", stream, data.subject])),
        expected_version: current.get(data.subject)?.event.version ?? 0,
        type: "memory.observed",
        data,
        searchable,
        ...(options.valid_until ? { valid_until: options.valid_until } : {}),
        ...(options.standing ? { standing: true } : {}),
      });
    }
    // Appends of up to MAX_BATCH_EVENTS, and of MAX_BATCH_BYTES of JSON.
    const parts = [];
    let size = 0;
    for (const [at, event] of events.entries()) {
      // An event's JSON and the comma between it and the next.
      const weight = bytes(JSON.stringify(event)) + 1;
      const last = parts.at(-1);
      if (!last || last.length === MAX_BATCH_EVENTS || size + weight > MAX_BATCH_BYTES) {
        parts.push([at]);
        size = weight;
      } else {
        last.push(at);
        size += weight;
      }
    }
    for (const positions of parts) {
      const sent = positions.map((at) => events[at]);
      const appended = await resultOf(
        ctx,
        await ctx.operation(
          "private/events.append",
          { stream, events: sent },
          { idempotency_key: `memory:${Runx.sha256(JSON.stringify(["memory.batch", stream, sent]))}` },
        ),
      );
      const part = positions.map((at) => batch[at]);
      if (appended?.status === "committed" || appended?.status === "replayed") {
        for (const { options } of part) counts[options.valid_until ? "ended" : "written"] += 1;
      } else {
        for (const { entry, options } of part) await write(entry, { ...options, always: true });
      }
    }
  };
  const same = (held, entry) =>
    !held.event.valid_until &&
    held.event.data?.text === entry.text &&
    held.event.data?.summary === entry.summary &&
    JSON.stringify(held.event.data?.about ?? []) === JSON.stringify((entry.about ?? []).map(subjectOf));
  const search = async (inputs) =>
    ctx.read((await ctx.tool("fs.search", { pattern: DESCRIBING, regex: true, context_lines: 2, max_results: 1000, ...inputs })).file_search);

  // The next files after `after`, in path order, as many as this run may
  // look at, a folder's at a time. A file is finished when its entry says
  // what the file says, and the run names the last one it finished, so the
  // next starts at the file after it: no folder is too large to get
  // through, and a run stopped early loses nothing it finished. One search
  // reads a folder's lines where they fit. Where they don't, each file is
  // read on its own, so none is described from part of its lines.
  const waiting = files.filter((file) => after === undefined || file > after);
  const taken = waiting.slice(0, Math.max(1, most));
  let looked = 0;
  let alone = 0;
  let by_name = 0;
  let reached = after;
  let stopped = taken.length < waiting.length;
  const groups = new Map();
  for (const file of taken) {
    if (!groups.has(parent(file))) groups.set(parent(file), []);
    groups.get(parent(file)).push(file);
  }
  groups: for (const [folder, own] of groups) {
    const lines = new Map(own.map((file) => [file, []]));
    const take = (matches) => {
      for (const match of matches ?? []) lines.get(match.path)?.push({ line: match.line, text: match.text, after: match.after });
    };
    const found = await search({ path: folder, glob: documentGlob(selection === null ? null : new Set(own)) });
    if (!found?.truncated) take(found?.matches);
    else {
      for (const file of own) {
        if (alone === DESCRIBE_FILE_SEARCHES) by_name += 1;
        else {
          alone += 1;
          take((await search({ path: file }))?.matches);
        }
      }
    }
    const current = await allKept(ctx, stream, directly(folder));
    // A document's entry stands, the store's own flag, so it's listed apart
    // from the facts and never visited by their walk.
    for (const file of own) {
      const entry = documentEntry(described(file, lines.get(file)));
      const held = current.get(entry.subject);
      if (held && same(held, entry)) counts.unchanged += 1;
      else if (full()) {
        // This file is where the next run starts.
        stopped = true;
        await flush(current);
        break groups;
      } else pend(entry, { standing: true });
      looked += 1;
      reached = file;
    }
    // With the folder's last file finished, what memory holds for it that
    // is no file any more is ended.
    if (own.at(-1) === folders.get(folder).at(-1)) {
      const holds = new Set(folders.get(folder).map((file) => `${DOCS}/${file}`));
      const gone = [...current].filter(([subject, held]) => !holds.has(subject) && !held.event.valid_until && seen(held.event.data.sources?.[0] ?? subject));
      const room = Math.min(DESCRIBE_WRITES, most) - (counts.written + counts.ended + pending.length);
      for (const [subject, held] of gone.slice(0, Math.max(0, room))) {
        const path = held.event.data.sources?.[0] ?? subject;
        pend(
          { subject, summary: clipped(`gone: ${held.event.data.summary}`, 120), text: `${held.event.data.text} ${left_out(path)}`.slice(0, 4000), sources: held.event.data.sources, within: directly(folder) },
          { valid_until: date, standing: true },
        );
      }
      if (gone.length > room) {
        // What didn't fit ends in the next run, which starts again at the
        // folder's last file, so the folder is never passed with entries
        // for files that are gone.
        stopped = true;
        const last = files.indexOf(own.at(-1));
        reached = last > 0 ? files[last - 1] : undefined;
        await flush(current);
        break groups;
      }
      described_folders.add(folder);
    }
    await flush(current);
  }
  // A folder memory described that holds no document now, emptied or gone:
  // each entry it left is ended, and the map forgets the folder. One under a
  // path the listing couldn't open is kept as it is.
  for (const folder of [...described_folders].filter((folder) => !folders.has(folder) && seen(folder))) {
    const left = await allKept(ctx, stream, directly(folder));
    const unended = counts.left;
    for (const [subject, held] of left) {
      if (held.event.valid_until) continue;
      const gone = held.event.data.sources?.[0] ?? subject;
      pend(
        { subject, summary: clipped(`gone: ${held.event.data.summary}`, 120), text: `${held.event.data.text} ${left_out(gone)}`.slice(0, 4000), sources: held.event.data.sources, within: directly(folder) },
        { valid_until: date, standing: true },
      );
    }
    await flush(left);
    // Forgotten only once all it left is ended; else the next run goes on.
    if (counts.left === unended) described_folders.delete(folder);
    else stopped = true;
  }

  // The map: what memory holds and where, from what was just counted.
  const tops = new Map();
  for (const file of files) {
    const top = file.includes("/") ? file.slice(0, file.indexOf("/")) : ".";
    tops.set(top, (tops.get(top) ?? 0) + 1);
  }
  // How many people and companies memory holds anything about: each one a
  // fact is kept under, or a page is about, counted from one page of them.
  const named = async (kind) => {
    const page = await resultOf(
      ctx,
      await ctx.operation("private/keys.search", { stream, query: pathTerm(kind), types: KINDS.observed.types, limit: MAX_PAGE_KEYS }),
    );
    const names = new Set(
      (page?.matches ?? []).flatMap(({ last_event }) =>
        [last_event.data?.subject, ...(last_event.data?.about ?? [])].filter((held) => held?.startsWith(`${kind}/`)).map((held) => held.split("/")[1]),
      ),
    );
    return { count: names.size, more: Boolean(page?.next_cursor) };
  };
  const counted = (held, one, many) => (held.count === 0 ? "" : `${held.more ? "more than " : ""}${held.count} ${held.count === 1 && !held.more ? one : many}`);
  const about = { people: await named("people"), companies: await named("companies") };
  const places = [...tops].sort(([, left], [, right]) => right - left).slice(0, 8).map(([top, count]) => `${top === "." ? "top folder" : `${top}/`} ${count}`);
  const facts = [counted(about.people, "person", "people"), counted(about.companies, "company", "companies")].filter(Boolean);
  const map = {
    subject: MAP,
    summary: clipped(
      `Map: ${files.length} ${files.length === 1 ? "document" : "documents"}${places.length > 0 ? ` (${places.join(", ")})` : ""}${facts.length > 0 ? `; facts about ${facts.join(" and ")}` : ""}. Search memory by a name, an email address or a path; read a document at its path.`,
      MAP_LINE,
    ),
    text: [
      `Memory holds a line for each of the workspace's ${files.length} markdown documents${places.length > 0 ? `: ${places.join(", ")}` : ""}. A line starts with its file's path from the workspace root, and the file holds the content.`,
      facts.length > 0 ? `It holds facts about ${facts.join(" and ")}, under people/<email address> and companies/<domain>, found by that address or domain exactly.` : "It holds no facts about a person or a company yet.",
      ...(stopped ? ["Not every document is described yet: describe goes on from where it stopped."] : []),
      ...(by_name > 0 ? [`${by_name} documents are described by their names alone: their folder holds more than one run reads file by file.`] : []),
      ...(unseen.length > 0 ? [`${unseen.length === 1 ? "One path" : `${unseen.length} paths`} in the workspace couldn't be opened (${unseen.slice(0, 8).join(", ")}${unseen.length > 8 ? ", and more" : ""}), and what memory holds under ${unseen.length === 1 ? "it" : "them"} is kept as it was.`] : []),
    ].join("\n"),
    sources: ["."],
    // The skill packages it left out, so a search leaves them out as well.
    holds: { folders: [...described_folders].sort(), documents: files.length, packages: [...packages].sort() },
  };
  // The map is one entry, written past any run's count.
  if (
    kept_map && same(kept_map, map) &&
    kept_map.event.data?.documents === map.holds.documents &&
    JSON.stringify(kept_map.event.data?.folders ?? []) === JSON.stringify(map.holds.folders) &&
    JSON.stringify(kept_map.event.data?.packages ?? []) === JSON.stringify(map.holds.packages)
  ) counts.unchanged += 1;
  else await write(map, { standing: true, always: true });
  return {
    documents: files.length,
    looked_at: looked,
    ...counts,
    described_by_name: by_name,
    // The last file this run finished, where the next starts, when this
    // one didn't reach the end.
    after: stopped ? (reached ?? null) : null,
    complete: !stopped,
  };
}
