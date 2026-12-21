import { base64url, forgetLink, keepLink, makeKeys, readLink, type Link } from "./link.js";

const SIGN_IN = "/link/sign-in";
export type SignIn = {
  readonly label: string;
  readonly challenge: string | null;
  readonly home: string;
  readonly role: "staff" | "superadmin" | null;
  readonly client: string | null;
};

type Pairing = { readonly pairing: true; readonly home: string };

export async function signInMode(): Promise<SignIn | Pairing | null> {
  return navigator.locks ? navigator.locks.request("runx-browser-identity", readMode) : readMode();
}

// A second tab must see the cookie established by the first mode check.
async function readMode(): Promise<SignIn | Pairing | null> {
  const response = await fetch(SIGN_IN, { cache: "no-store", signal: AbortSignal.timeout(8000) });
  if (response.status === 404 || response.status === 405) return null;
  // Vite's local router serves its HTML shell to an unknown path.
  if (import.meta.env.DEV && response.ok && !response.headers.get("content-type")?.includes("application/json")) return null;
  if (!response.ok) throw new Error("runx couldn't check how this home signs in.");
  const mode: SignIn | Pairing = await response.json();
  if ("pairing" in mode && mode.pairing === true && typeof mode.home === "string") return mode;
  if (!("label" in mode) || typeof mode.label !== "string" || typeof mode.home !== "string") throw new Error("runx didn't return its sign-in settings.");
  return mode;
}

export function signInUrl(hash = location.hash) {
  return `${SIGN_IN}/start?${new URLSearchParams({ return: hash })}`;
}

export async function enrollBrowser(mode: SignIn, kept?: Link): Promise<{ link: Link; mode: SignIn }> {
  const matches = (saved: Link | undefined, current: SignIn) => !!saved?.signedIn
    && saved.home === current.home && saved.client === current.client && saved.relay === location.origin;
  if (kept && matches(kept, mode)) return { link: kept, mode };
  const enroll = async () => {
    const [current, saved] = await Promise.all([signInMode(), readLink()]);
    if (!current || !("role" in current) || !current.role || current.home !== mode.home) throw new Error("Sign in again to open runx.");
    if (saved && matches(saved, current)) return { link: saved, mode: current };
    const keys = saved?.signedIn && saved.home === current.home && saved.relay === location.origin
      ? saved.keys
      : await makeKeys();
    const key = base64url(await crypto.subtle.exportKey("spki", keys.publicKey));
    if (!current.challenge) throw new Error("runx couldn't confirm this browser’s sign-in.");
    const words = new TextEncoder().encode(`runx.browser.enroll\n${current.challenge}`);
    const proof = base64url(await crypto.subtle.sign({ name: "ECDSA", hash: "SHA-256" }, keys.privateKey, words));
    const response = await fetch(`${SIGN_IN}/client`, {
      method: "POST",
      headers: { "content-type": "application/json" },
      body: JSON.stringify({ key, proof, previous: current.client }),
      signal: AbortSignal.timeout(8000),
    });
    if (response.status === 409) throw new Error("Another tab enrolled this browser. Reload to use its link.");
    if (!response.ok) throw new Error("runx couldn't finish signing in this browser.");
    const answer = await response.json() as Pick<Link, "home" | "client" | "runx">;
    if (answer.home !== current.home || !answer.client || !answer.runx) throw new Error("runx didn't return this browser's link.");
    const link: Link = { ...answer, keys, relay: location.origin, signedIn: true };
    await keepLink(link);
    return { link, mode: current };
  };
  return navigator.locks ? navigator.locks.request("runx-browser-enrollment", enroll) : enroll();
}

export async function signOut(link: Link, mode: SignIn) {
  const logout = async () => {
    // The current browser may have renewed in another tab. Read inside
    // the existing identity lock, also on retries. If the cookies expired,
    // the original login challenge still proves this enrollment.
    const current = await readMode();
    if (!current || !("role" in current) || current.home !== link.home || (current.role && current.client !== link.client)) {
      throw new Error("This browser has changed accounts.");
    }
    const challenge = current.role ? current.challenge : mode.challenge;
    if (!challenge) throw new Error("Missing browser enrollment.");
    const words = new TextEncoder().encode(`runx.browser.logout\n${challenge}`);
    const proof = base64url(await crypto.subtle.sign({ name: "ECDSA", hash: "SHA-256" }, link.keys.privateKey, words));
    const response = await fetch(`${SIGN_IN}/logout`, {
      method: "POST", redirect: "error", signal: AbortSignal.timeout(8000),
      headers: { "content-type": "application/json" },
      body: JSON.stringify({ client: link.client, proof }),
    });
    if (response.redirected || response.status !== 204) throw new Error("runx couldn't sign this browser out.");
    // A successful retry must also reach tabs opened after the first
    // attempt. The connection used by the initiating tab is already closed.
    if (typeof BroadcastChannel !== "undefined") {
      const changes = new BroadcastChannel("runx-sign-in");
      changes.postMessage({ retired: link.client, home: link.home, generation: challenge });
      changes.close();
    }
    const saved = await readLink();
    if (saved?.signedIn && saved.client === link.client && saved.home === link.home) await forgetLink();
  };
  const retire = () => navigator.locks ? navigator.locks.request("runx-browser-identity", logout) : logout();
  return navigator.locks ? navigator.locks.request("runx-browser-enrollment", retire) : retire();
}
