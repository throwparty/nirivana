import { parse } from "smol-toml";
import { z } from "zod";

const config = z.object({
  presets: z.array(z.object({
    name: z.string(),
    workspace: z.string(),
    output: z.string().optional(),
    index: z.number().int().optional(),
    windows: z.array(z.object({
      command: z.array(z.string()),
      app_id: z.string().optional(),
      policy: z.enum(["single", "per-window", "session", "ignore"]).default("single"),
      size: z.tuple([z.number(), z.number()]).optional(),
      cwd: z.string().optional(),
      env: z.record(z.string(), z.string()).default({}),
    })).default([]),
  })).default([]),
});

type ConfigPreset = z.infer<typeof config>["presets"][number];
export type Preset = Omit<ConfigPreset, "windows"> & {
  variables: string[];
  windows: Omit<ConfigPreset["windows"][number], "env">[];
};

export function readPresets(text: string): Preset[] {
  return config.parse(parse(text)).presets.map(({ name, workspace, output, index, windows }) => {
    const fields = [workspace, output ?? "", ...windows.flatMap(w => [
      ...w.command, w.cwd ?? "", ...Object.values(w.env),
    ])];
    const variables = new Set<string>();
    for (const field of fields) {
      for (const match of field.matchAll(/\{([^{}]+)\}/g)) variables.add(match[1]);
    }
    return { name, workspace, output, index, windows: windows.map(({ env, ...window }) => window), variables: [...variables].sort() };
  });
}

export function previewRows(preset: Preset, values?: string[]): [string, string][] {
  const inputs = new Map(preset.variables.map((name, i) => [name, values?.[i]]));
  const resolve = (text: string) => text.replace(/\{([^{}]+)\}/g, (match, key) => inputs.get(key) ?? match);
  const rows: [string, string][] = [["Create or focus workspace", resolve(preset.workspace)]];
  if (preset.output !== undefined) rows.push(["Output", resolve(preset.output)]);
  if (preset.index !== undefined) rows.push(["Workspace position", String(preset.index)]);
  if (!preset.windows.length) rows.push(["Windows", "No windows to launch"]);
  for (const [i, window] of preset.windows.entries()) {
    const command = window.command.map(arg => {
      const value = resolve(arg);
      return !value || /[\s"\\]/.test(value) ? JSON.stringify(value) : value;
    }).join(" ");
    const session = window.policy === "session";
    const skipped = window.policy === "ignore" || (session && !window.app_id);
    rows.push([`${i + 1}. ${skipped ? "Skip" : session ? "Launch if closed" : "Launch and place"}`, command]);
    if (session) rows.push(["Condition", window.app_id ? `No open window with app ID ${window.app_id}` : "Missing app ID"]);
    if (!skipped && window.cwd !== undefined) rows.push(["Working directory", resolve(window.cwd)]);
    if (!skipped && !session && window.size) rows.push(["Window size", window.size.map(n => `${Number((n * 100).toFixed(2))}%`).join(" × ")]);
  }
  return rows;
}

export function applyArgs(path: string, preset: Preset, values: string[]) {
  return ["apply", "--config", path, ...preset.variables.map((key, i) => `--var=${key}=${values[i]}`), "--", preset.name];
}

export type Combination = { values: string[]; weight: number; lastUsed: number };
const halfLife = 7 * 24 * 60 * 60 * 1000;

function score(entry: Combination, now: number) {
  return entry.weight * 2 ** (Math.min(0, entry.lastUsed - now) / halfLife);
}

export function ranked(entries: Combination[], now = Date.now()) {
  return [...entries].sort((a, b) => score(b, now) - score(a, now) || b.lastUsed - a.lastUsed);
}

export function forget(entries: Combination[], values: string[]) {
  const key = JSON.stringify(values);
  return entries.filter(entry => JSON.stringify(entry.values) !== key);
}

export function remember(entries: Combination[], values: string[], now = Date.now()) {
  const key = JSON.stringify(values);
  const previous = entries.find(entry => JSON.stringify(entry.values) === key);
  return ranked([
    ...entries.filter(entry => entry !== previous),
    { values, weight: 1 + (previous ? score(previous, now) : 0), lastUsed: now },
  ], now);
}
