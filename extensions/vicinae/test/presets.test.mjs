import assert from "node:assert/strict";
import test from "node:test";
import { applyArgs, forget, previewRows, readPresets, remember } from "../src/presets.ts";

test("collects distinct variables only from fields expanded by apply", () => {
  const [preset] = readPresets(`
    [[presets]]
    name = "dev"
    workspace = "{project}"
    output = "{monitor}"
    [[presets.windows]]
    command = ["editor", "{file}", "{{project}}", "{}", "{unclosed"]
    app_id = "{literal}"
    cwd = "{root}"
    env = { "{literal}" = "{profile}" }
  `);
  assert.deepEqual(preset.variables, ["file", "monitor", "profile", "project", "root"]);
});

test("applies one argument per assignment, including empty and shell-like values", () => {
  assert.deepEqual(applyArgs("/tmp/my config", {name: "-desk", variables: ["root", "url"]}, ["", "a b=$(x)"]),
    ["apply", "--config", "/tmp/my config", "--var=root=", "--var=url=a b=$(x)", "--", "-desk"]);
});

test("previews the selected values, window order and conditional placement", () => {
  const [preset] = readPresets(`
    [[presets]]
    name = "dev"
    workspace = "dev-{project}"
    output = "DP-1"
    index = 2
    [[presets.windows]]
    command = ["editor", "{project}"]
    cwd = "/src/{project}"
    size = [0.5, 1]
    [[presets.windows]]
    command = ["browser"]
    app_id = "browser"
    policy = "session"
    size = [1, 1]
    [[presets.windows]]
    command = ["old"]
    policy = "ignore"
  `);
  assert.equal(previewRows(preset)[0][1], "dev-{project}");
  assert.deepEqual(previewRows(preset, ["my project"]), [
    ["Create or focus workspace", "dev-my project"], ["Output", "DP-1"], ["Workspace position", "2"],
    ["1. Launch and place", 'editor "my project"'], ["Working directory", "/src/my project"], ["Window size", "50% × 100%"],
    ["2. Launch if closed", "browser"], ["Condition", "No open window with app ID browser"], ["3. Skip", "old"],
  ]);
});

test("forgetting a combination removes only that complete tuple", () => {
  const a = ["same", "x"], b = ["same", "y"], c = ["different", "x"];
  const entries = remember(remember(remember([], a, 0), b, 1), c, 2);
  assert.deepEqual(forget(entries, a).map(e => e.values), [c, b]);
  assert.deepEqual(forget(entries, ["same"]).map(e => e.values), [c, b, a]);
});

test("reusing a complete tuple increases its rank; old uses decay", () => {
  const week = 7 * 86400000;
  const a = ["same", "x"], b = ["same", "y"], c = ["different", "x"];
  let entries = remember([], a, 0);
  assert.equal(remember(entries, a, week)[0].weight, 1.5);
  entries = remember(entries, a, 0);
  entries = remember(entries, b, 1);
  assert.deepEqual(entries.map(e => e.values), [a, b]);
  entries = remember(entries, c, 2 * week);
  assert.deepEqual(entries.map(e => e.values), [c, a, b]);
  entries = remember(entries, b, 2 * week);
  assert.deepEqual(entries.map(e => e.values), [b, c, a]);
});
