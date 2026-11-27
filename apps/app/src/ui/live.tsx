/* What's still going, drawn as going: that it's at work, and how long it has been, to the second. */
import { useSecond } from "../store/app.js";
import { took } from "./time.js";

/** That something is at work now. A drawing: the words beside it say what. */
export const Spin = () => <i class="spin" aria-hidden="true" />;

/** How long something still going has been at it since `since`. It counts on by the second while it's drawn. */
export function Elapsed({ since }: { readonly since: number }) {
  return <>{took(Math.max(0, useSecond() - since) / 1000)}</>;
}
