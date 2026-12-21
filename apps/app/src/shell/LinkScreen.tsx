/* Link runx: where a person types the code `runx link` printed. It is drawn
   in the palette's shape, the one box round 9 has for telling runx something,
   and holds nothing but fixed labels. */
import { Control, useForm } from "../forms/Form.js";
import type { Schema } from "../forms/schema.js";
import { keepLink, link, type Link } from "../runx/link.js";
import { Btn } from "../ui/kit.js";

/** The pairing code given to this browser by the Runx home. */
const LINKING: Schema = {
  type: "object", required: ["code"],
  properties: {
    code: { type: "string", title: "Code", pattern: "^[\\s-]*([0-9A-Za-z][\\s-]*){12}$", errorMessage: "A pairing code is twelve letters and digits." },
  },
};

export function LinkScreen({ relay, linked, cancel }: { readonly relay: string; readonly linked: (made: Link) => void; readonly cancel?: () => void }) {
  const form = useForm<{ code: string }>(LINKING, { code: "" }, {
    "/code": { placeholder: "XXXX-XXXX-XXXX", focus: true, enter: () => void submit() },
  });
  const hasCode = !!form.value.code.trim();
  const submit = () => {
    if (!hasCode) return;
    return form.submit(async ({ code }) => {
      const made = await link(relay, code, "Browser");
      await keepLink(made);
      linked(made);
    });
  };
  const said = form.error("/code") ?? form.foot;
  return <div class="pal link"><div class="pbox">
    <div class="pin"><img src={`${import.meta.env.BASE_URL}runx.svg`} alt="" /><Control form={form} pointer="/code" /></div>
    <div class="lk">
      <h1>Link runx</h1>
      <p>Enter the pairing code from your Runx administrator.</p>
      <details><summary>Running Runx yourself?</summary><p>Run <code>runx link</code> on the machine that runs this home.</p></details>
      {said && <p class="said" role="alert">{said}</p>}
      <div class="link-actions">
        <Btn cls="go" kbd="↵" disabled={form.busy || !hasCode} onClick={() => void submit()}>{form.busy ? "Linking…" : "Link"}</Btn>
        {cancel && <Btn disabled={form.busy} onClick={cancel}>Back to runx</Btn>}
      </div>
    </div>
  </div></div>;
}
