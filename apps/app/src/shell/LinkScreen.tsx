/* Link runx: where a person types the code `runx link` printed. It is drawn
   in the palette's shape, the one box round 9 has for telling runx something,
   and holds nothing but fixed labels. */
import { Control, useForm } from "../forms/Form.js";
import type { Schema } from "../forms/schema.js";
import { keepLink, link, type Link } from "../runx/link.js";
import { Btn } from "../ui/kit.js";

/** What a person would call this browser on this device, as a starting name. */
export function browserName(agent = typeof navigator === "undefined" ? "" : navigator.userAgent, brave = typeof navigator !== "undefined" && "brave" in navigator): string {
  // Brave says it's Chrome in its user agent; it says it's Brave only as navigator.brave.
  const browser = brave ? "Brave" : /Edg\//.test(agent) ? "Edge" : /Firefox\//.test(agent) ? "Firefox" : /Chrome\//.test(agent) ? "Chrome" : /Safari\//.test(agent) ? "Safari" : "A browser";
  const device = /iPhone/.test(agent) ? "iPhone" : /iPad/.test(agent) ? "iPad" : /Android/.test(agent) ? "Android" : /Mac OS X/.test(agent) ? "Mac" : /Windows/.test(agent) ? "Windows" : /Linux/.test(agent) ? "Linux" : "this device";
  return `${browser} on ${device}`;
}

/** What linking takes: the code runx link printed, as a person types it, and what this browser is called. */
const LINKING: Schema = {
  type: "object", required: ["code", "name"],
  properties: {
    code: { type: "string", title: "Code", pattern: "^[\\s-]*([0-9A-Za-z][\\s-]*){12}$", errorMessage: "A code is twelve letters and digits, as runx link prints it." },
    name: { type: "string", title: "This browser", minLength: 1, maxLength: 80 },
  },
};

export function LinkScreen({ relay, linked, cancel }: { readonly relay: string; readonly linked: (made: Link) => void; readonly cancel?: () => void }) {
  const form = useForm<{ code: string; name: string }>(LINKING, { code: "", name: browserName() }, {
    "/code": { placeholder: "XXXX-XXXX-XXXX", focus: true, enter: () => void submit() }, "/name": { enter: () => void submit() },
  });
  const hasCode = !!form.value.code.trim();
  const submit = () => {
    if (!hasCode) return;
    return form.submit(async ({ code, name }) => {
      const made = await link(relay, code, name.trim());
      await keepLink(made);
      linked(made);
    });
  };
  const said = form.error("/code") ?? form.error("/name") ?? form.foot;
  return <div class="pal link"><div class="pbox">
    <div class="pin"><img src={`${import.meta.env.BASE_URL}runx.svg`} alt="" /><Control form={form} pointer="/code" /></div>
    <div class="lk">
      <h1>Link runx</h1>
      <p>On the computer runx runs on, run <code>runx link</code> and enter the code it prints.</p>
      <label><span>This browser</span><Control form={form} pointer="/name" /></label>
      {said && <p class="said" role="alert">{said}</p>}
      <div class="link-actions">
        <Btn cls="go" kbd="↵" disabled={form.busy || !hasCode} onClick={() => void submit()}>{form.busy ? "Linking…" : "Link"}</Btn>
        {cancel && <Btn disabled={form.busy} onClick={cancel}>Back to runx</Btn>}
      </div>
    </div>
  </div></div>;
}
