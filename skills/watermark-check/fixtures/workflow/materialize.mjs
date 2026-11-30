// Test setup only. The registry packages UTF-8 files, so preserve binary control
// images as base64 and restore their exact bytes in the isolated test workspace.
import { mkdtempSync, readFileSync, writeFileSync } from "node:fs";
import { join } from "node:path";

const controls = JSON.parse(
  readFileSync(new URL("./controls.json", import.meta.url), "utf8"),
);
const { sample } = JSON.parse(readFileSync(0, "utf8"));
if (!Object.hasOwn(controls, sample)) throw new Error("Unknown fixture");
const directory = mkdtempSync(join(process.env.RUNX_CWD, "watermark-fixture-"));
const path = join(directory, sample);
writeFileSync(path, Buffer.from(controls[sample], "base64"));
console.log(JSON.stringify({ path }));
