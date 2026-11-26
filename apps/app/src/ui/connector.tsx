/* A connector, drawn one way wherever it appears: in a chat, a call's row, a request, a choice among several, a
   setting. Its mark, its name as the person knows it, and what connecting it takes, what a call costs and where the
   call goes, all from what runx says of it. */
import type { ComponentChildren } from "preact";

import type { Connector } from "../runx/views.js";
import { useCore } from "../store/app.js";
import { Tile } from "./kit.js";
import { connectorWords } from "./labels.js";

/** A connector as runx serves it, or, where runx says nothing of it, its name alone. */
export function useConnector(name: string): Connector {
  return useCore().connectorNamed(name) ?? { name, title: connectorWords(name), description: connectorWords(name), connects: [] };
}

/** Its mark on a plate of its own, so a vendor's colours read as theirs; its initials where it has none. */
export function ConnectorMark({ name, cls = "" }: { readonly name: string; readonly cls?: string }) {
  const connector = useConnector(name);
  return <Tile name={name} mark={connector.mark} cls={`cmark ${cls}`} />;
}

/** A connector inside a line: its mark and its name. */
export function ConnectorChip({ name, cls = "" }: { readonly name: string; readonly cls?: string }) {
  return <span class={`cchip ${cls}`}><ConnectorMark name={name} /><b>{useConnector(name).title}</b></span>;
}

/** The connectors a setup asks for, as a row's icon: the one that needs nothing but this machine first, as a choice
    of them lists it. */
export function SetupMarks({ names }: { readonly names: readonly string[] }) {
  const { connectorNamed } = useCore();
  const needsNothing = (name: string) => !!connectorNamed(name)?.connects.some((way) => way === "nothing" || way === "session");
  const sorted = [...names].sort((a, b) => Number(needsNothing(b)) - Number(needsNothing(a)));
  return <ConnectorStack names={sorted} />;
}

/** Several connectors at once, as one choice among them: their marks, overlapped. */
export function ConnectorStack({ names, cls = "" }: { readonly names: readonly string[]; readonly cls?: string }) {
  return <span class={`cstack ${cls}`} aria-hidden="true">{names.slice(0, 3).map((name) => <ConnectorMark key={name} name={name} cls="md" />)}</span>;
}

const dollars = (usdMicro: number) => {
  const usd = usdMicro / 1_000_000;
  return usd >= 1 ? `$${usd.toFixed(2)}` : usd >= 0.01 ? `$${usd.toFixed(usd * 100 % 1 ? 3 : 2)}` : `$${usd.toPrecision(2)}`;
};

/** What a call of `operation` costs, a word for what one call is: its operation's first word, "search" of
    `search.query`. A connector that states no price for it is said to, never called free. */
export function costOf(connector: Connector, operation?: string): { readonly free: boolean; readonly words: string } {
  const quote = operation ? connector.costs?.[operation] : undefined;
  return quote === 0 ? { free: true, words: "Free" } : quote ? { free: false, words: `${dollars(quote)} a ${operation!.split(".")[0]}` } : { free: false, words: "No price stated" };
}

/** What connecting it takes, in words: each way it can be connected, simplest first. Nothing to connect and a session on
    this machine both need no account. */
export function needsWords(connector: Connector): string | undefined {
  const ways = [...new Set(connector.connects.map((way) => (way === "nothing" || way === "session" ? "none" : way)))];
  if (!ways.length) return undefined;
  if (ways[0] === "none") return "No account";
  return `Your ${connector.title} ${ways.join(" or ")}`;
}

/** A connector as one row of a choice or a setting: its mark, its name, its terms, and what the person can do. */
export function ConnectorRow({ name, operation, note, children, cls = "" }: {
  readonly name: string;
  readonly operation?: string;
  readonly note?: ComponentChildren;
  readonly children?: ComponentChildren;
  readonly cls?: string;
}) {
  const connector = useConnector(name), cost = costOf(connector, operation);
  return <div class={`crow ${cls}`}>
    <ConnectorMark name={name} cls="lg" />
    <div class="crow-what">
      <b>{connector.title}</b>
      <span class="crow-terms">
        {operation ? <span class={cost.free ? "free" : connector.costs?.[operation] ? "paid" : "unpriced"}>{cost.words}</span> : null}
        {needsWords(connector) ? <span>{needsWords(connector)}</span> : null}
        {connector.reaches?.length ? <span class="reach" title={connector.reaches.join(", ")}>{connector.reaches.length > 2 ? `${connector.reaches.slice(0, 2).join(", ")} +${connector.reaches.length - 2}` : connector.reaches.join(", ")}</span> : null}
      </span>
      {note ? <span class="crow-note">{note}</span> : null}
    </div>
    {children ? <div class="crow-act">{children}</div> : null}
  </div>;
}
