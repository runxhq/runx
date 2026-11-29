import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import path from "node:path";
import { test } from "node:test";

import { productionRustFiles, productionRustSource, workspaceRoot } from "./context.mjs";

const source = `pub fn kept() {}

#[cfg(test)]
mod tests {
    #[test]
    fn braces_in_text() {
        let _ = "}"; let _ = r#"}"#; let _ = '}'; // }
        /* } /* } */ */
    }
}

pub struct AfterTests;

#[cfg(test)]
#[allow(dead_code)]
mod other_named_tests {
    fn helper<'a>(_: &'a str) -> [u8; 2] { [0, 1] }
}

#[cfg(test)]
mod declared;

pub enum Kept {
    One,
    #[cfg(test)]
    Two { reason: String },
    Three,
}

pub struct Counted {
    #[cfg(test)]
    seen: HashMap<String, Vec<u8>>,
    pub after_seen: u8,
}

fn arms(kept: Kept) -> u8 {
    match kept {
        Kept::One => 1,
        #[cfg(test)]
        Kept::Two { .. } => {
            2
        }
        Kept::Three => 3,
    }
}

// #[cfg(test)] in a comment marks nothing, and neither does one in a string.
const SAID: &str = "#[cfg(test)] mod nothing {";
`;

test("what a test mark stands on is cut whole, wherever it stands, and nothing else", () => {
  const production = productionRustSource(source);
  for (const kept of ["pub fn kept() {}", "pub struct AfterTests;", "One,", "Three,", "Kept::One => 1,", "Kept::Three => 3,", "const SAID", "pub after_seen: u8,"]) {
    assert.ok(production.includes(kept), `keeps ${kept}`);
  }
  for (const cut of ["braces_in_text", "other_named_tests", "mod declared", "Two {", "Kept::Two", "2\n", "seen: HashMap", "Vec<u8>>"]) {
    assert.ok(!production.includes(cut), `cuts ${cut}`);
  }
});

test("a module declared under a test mark is a test file, by its name or its #[path], and the file declaring it is not", () => {
  const files = productionRustFiles("crates");
  const at = (file) => path.join(workspaceRoot, "crates", file);
  const declared = [
    ["runx-runtime/src/execution/run_record.rs", /#\[cfg\(test\)\]\nmod tests;/u, "runx-runtime/src/execution/run_record/tests.rs"],
    ["runx-cli/src/login.rs", /#\[cfg\(test\)\]\n#\[path = "login_tests.rs"\]\nmod login_tests;/u, "runx-cli/src/login_tests.rs"],
  ];
  for (const [parent, declaration, child] of declared) {
    assert.match(readFileSync(at(parent), "utf8"), declaration);
    assert.ok(files.includes(at(parent)), `reads ${parent}`);
    assert.ok(!files.includes(at(child)), `leaves out ${child}`);
  }
});
