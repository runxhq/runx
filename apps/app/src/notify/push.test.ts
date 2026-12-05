import { describe, expect, it } from "vitest";

import { pushRefused } from "./push.js";

describe("a push service's refusal", () => {
  it("tells a Brave user the setting that turns web push on, since Brave's refusal says only push service error", () => {
    const refusal = new DOMException("Registration failed - push service error", "AbortError");
    expect(pushRefused(refusal, true)).toBe(
      "Brave keeps web push off: turn on \"Use Google services for push messaging\" in Brave's privacy settings, relaunch Brave, then try again",
    );
  });

  it("gives another browser's refusal in its own words", () => {
    expect(pushRefused(new Error("Registration failed - permission denied"), false)).toBe(
      "this browser's push service refused: Registration failed - permission denied",
    );
  });
});
