import { LocalStorage } from "@vicinae/api";
import { z } from "zod";
import { forget, ranked, remember, type Combination, type Preset } from "./presets";

const entry = z.object({ values: z.array(z.string()), weight: z.number().positive(), lastUsed: z.number() });

export function combinationHistory(config: string, preset: Preset) {
  const key = JSON.stringify(["combinations-v1", config, preset.name, preset.variables]);
  async function load(): Promise<Combination[]> {
    const raw = await LocalStorage.getItem<string>(key);
    if (!raw) return [];
    let rows: unknown;
    try { rows = JSON.parse(raw); } catch { return []; }
    if (!Array.isArray(rows)) return [];
    return rows.flatMap(row => {
      const result = entry.safeParse(row);
      return result.success && result.data.values.length === preset.variables.length ? [result.data] : [];
    });
  }
  return {
    ranked: async () => ranked(await load()),
    record: async (values: string[]) => {
      await LocalStorage.setItem(key, JSON.stringify(remember(await load(), values)));
    },
    forget: async (values: string[]) => {
      const remaining = forget(await load(), values);
      if (remaining.length) await LocalStorage.setItem(key, JSON.stringify(remaining));
      else await LocalStorage.removeItem(key);
      return remaining;
    },
  };
}
