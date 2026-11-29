import { render } from "preact-render-to-string";
import { describe, expect, it } from "vitest";

import { plain, Said } from "./inline.js";

describe("what runx said back", () => {
  it("draws paragraphs, lists, bold, code and a fenced command, never their markup", () => {
    // As Qwen wrote it on real runx: a fence closed with one backtick.
    const html = render(<Said text={"The **reflect** loop ran.\n\nWhat I read:\n- `run.list` showed 10 runs\n- 4 completed\n\n```bash\nrunx loop start reflect\n`\nThat's all."} />);
    expect(html).toContain("<p>The <b>reflect</b> loop ran.</p>");
    expect(html).toContain("<p>What I read:</p><ul><li><code>run.list</code> showed 10 runs</li><li>4 completed</li></ul>");
    expect(html).toContain("<pre><code>runx loop start reflect</code></pre><p>That's all.</p>");
    expect(html).not.toMatch(/\*\*|`/);
  });

  it("draws code a model set in bold, as Flash-Lite names a Sentry issue", () => {
    const html = render(<Said text={"- **`RUBY-RAILS-XF`** (`API::V1::My::MessagesController#create`): denied."} />);
    expect(html).toContain("<li><b><code>RUBY-RAILS-XF</code></b> (<code>API::V1::My::MessagesController#create</code>): denied.</li>");
    expect(html).not.toMatch(/\*\*|`/);
    expect(plain("**`RUBY-RAILS-XF`** is open")).toBe("RUBY-RAILS-XF is open");
  });
});
