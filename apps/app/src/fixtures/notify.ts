/* runx's notifications as the fixtures answer them: a push key, the person's
   choices and the browsers told, held for the page's life, each browser named
   as runx names its client. */
import type { Choices, NotifyView, Teller } from "../notify/teller.js";
import type { Source } from "../runx/source.js";
import { uri, type SettingsView } from "../runx/views.js";

/** A real P-256 public key, so a browser in development can subscribe with it; nothing pushes to it. */
const PUSH_KEY = "BLs-Tg3T3hV9AWK2t7dcDcY6umtBYSR6Eu31m94AnA7XGci04kQNNvOAosuRPV0-4uIegBjITjjbQStl0J2U4dg"; // gitleaks:allow: a public key

export function fixtureTeller(source: Source, here: string): Teller {
  let on: Choices = { waits: true, failing: true }, browsers: NotifyView["browsers"] = [];
  const nameOf = async (client: string) => (await source.read<SettingsView>(uri.settings()))[0]?.clients.find((c) => c.id === client)?.name ?? client;
  return {
    async read() { return { key: PUSH_KEY, on, browsers }; },
    async subscribe() { browsers = [...browsers.filter((b) => b.client !== here), { client: here, name: await nameOf(here), since: new Date().toISOString() }]; },
    async unsubscribe() { browsers = browsers.filter((b) => b.client !== here); },
    async choose(change) { on = { ...on, ...change }; },
    async shown() {},
    async test() {
      if (!browsers.length) throw new Error("no browser of this runx takes notifications: turn them on first");
      return { sent: browsers.length, failed: [], gone: 0 };
    },
  };
}
