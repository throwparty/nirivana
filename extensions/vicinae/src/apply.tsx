import { Action, ActionPanel, Cache, closeMainWindow, Form, Keyboard, List, PopToRootType, showToast, Toast } from "@vicinae/api";
import { readFile } from "node:fs/promises";
import { homedir } from "node:os";
import { isAbsolute, join } from "node:path";
import { useEffect, useRef, useState } from "react";
import { applyArgs, previewRows, readPresets, type Combination, type Preset } from "./presets";
import { combinationHistory } from "./history";
import { run } from "./run";

const configHome = process.env.XDG_CONFIG_HOME;
const configPath = join(configHome && isAbsolute(configHome) ? configHome : join(homedir(), ".config"), "nirivana/config.toml");
const cache = new Cache({ namespace: "presets-v2" });

function failure(title: string, error: unknown) {
  return showToast({ style: Toast.Style.Failure, title, message: error instanceof Error ? error.message : String(error) });
}

type Apply = (preset: Preset, values: string[]) => Promise<void>;

function presetDetail(preset: Preset, values?: string[]) {
  const { Metadata } = List.Item.Detail;
  return <List.Item.Detail metadata={<Metadata>
    {preset.variables.map((name, i) =>
      <Metadata.Label key={name} title={name} text={values ? values[i] || "(empty)" : `{${name}}`} />)}
    {preset.variables.length > 0 && <Metadata.Separator />}
    {previewRows(preset, values).map(([title, text], i) =>
      <Metadata.Label key={`preview-${i}`} title={title} text={text} />)}
  </Metadata>} />;
}

function Inputs({ preset, apply, values }: { preset: Preset; apply: Apply; values?: string[] }) {
  return <Form navigationTitle={preset.name} actions={<ActionPanel>
    <Action.SubmitForm title="Apply Preset" onSubmit={fields =>
      apply(preset, preset.variables.map((_, i) => String(fields[`var${i}`] ?? "")))} />
  </ActionPanel>}>
    {preset.variables.map((name, i) =>
      <Form.TextField key={name} id={`var${i}`} title={name} defaultValue={values?.[i] ?? ""} />)}
  </Form>;
}

function Combinations({ preset, apply }: { preset: Preset; apply: Apply }) {
  const [entries, setEntries] = useState<Combination[]>();
  useEffect(() => {
    combinationHistory(configPath, preset).ranked().then(setEntries).catch(error => {
      setEntries([]);
      void failure("Could not read saved combinations", error);
    });
  }, [preset]);
  if (entries?.length === 0) return <Inputs preset={preset} apply={apply} />;
  const remove = async (values: string[]) => {
    try {
      setEntries(await combinationHistory(configPath, preset).forget(values));
    } catch (error) {
      await failure("Could not remove saved combination", error);
    }
  };
  const newValues = <Action.Push title="Enter New Values" target={<Inputs preset={preset} apply={apply} />} />;
  return <List navigationTitle={preset.name} isLoading={!entries} isShowingDetail>
    {entries?.map(entry => <List.Item key={JSON.stringify(entry.values)}
      title={entry.values.map(value => value || "(empty)").join(" · ")}
      keywords={preset.variables}
      detail={presetDetail(preset, entry.values)}
      actions={<ActionPanel>
        <Action.Push title="Open Input Form" target={<Inputs preset={preset} apply={apply} values={entry.values} />} />
        <Action title="Apply Saved Combination" onAction={() => apply(preset, entry.values)} />
        <Action title="Remove Saved Combination" style={Action.Style.Destructive}
          shortcut={Keyboard.Shortcut.Common.Remove} onAction={() => remove(entry.values)} />
        {newValues}
      </ActionPanel>} />)}
    <List.Item title="Enter New Values" detail={presetDetail(preset)} actions={<ActionPanel>{newValues}</ActionPanel>} />
  </List>;
}

export default function ApplyPreset() {
  const [presets, setPresets] = useState<Preset[]>([]);
  const [loading, setLoading] = useState(true);
  const running = useRef(false);

  async function load(reload = false) {
    setLoading(true);
    try {
      if (!reload) {
        try {
          const cached = cache.get(configPath);
          if (cached) {
            setPresets(JSON.parse(cached));
            return;
          }
        } catch { /* Rebuild an unreadable cache from the config. */ }
      }
      const text = await readFile(configPath, "utf8").catch((error: NodeJS.ErrnoException) => {
        if (error.code === "ENOENT") return "";
        throw error;
      });
      const items = readPresets(text);
      setPresets(items);
      try {
        cache.set(configPath, JSON.stringify(items));
      } catch (error) {
        await failure("Presets loaded, but could not be cached", error);
        return;
      }
      if (reload) await showToast({ style: Toast.Style.Success, title: "Presets reloaded" });
    } catch (error) {
      await failure("Could not load presets", error);
    } finally {
      setLoading(false);
    }
  }

  useEffect(() => { void load(); }, []);

  const apply: Apply = async (preset, values) => {
    if (running.current) return;
    running.current = true;
    try {
      await showToast({ style: Toast.Style.Animated, title: `Applying ${preset.name}` });
      await run("nirivana", applyArgs(configPath, preset, values));
      if (values.length) {
        try {
          await combinationHistory(configPath, preset).record(values);
        } catch (error) {
          await failure("Preset applied, but history could not be saved", error);
          return;
        }
      }
      await showToast({ style: Toast.Style.Success, title: `Applied ${preset.name}` });
      await closeMainWindow({ popToRootType: PopToRootType.Immediate });
    } catch (error) {
      await failure("Could not apply preset", error);
    } finally {
      running.current = false;
    }
  };

  const reload = <Action title="Reload Presets" shortcut={{ modifiers: ["ctrl"], key: "r" }} onAction={() => load(true)} />;
  return <List isLoading={loading} isShowingDetail searchBarPlaceholder="Find a workspace preset">
    <List.EmptyView title="No presets found" description={configPath} actions={<ActionPanel>{reload}</ActionPanel>} />
    {presets.map(preset => <List.Item key={preset.name} title={preset.name} subtitle={preset.variables.join(", ")}
      detail={presetDetail(preset)}
      actions={<ActionPanel>
        {preset.variables.length
          ? <Action.Push title="Choose Inputs" target={<Combinations preset={preset} apply={apply} />} />
          : <Action title="Apply Preset" onAction={() => apply(preset, [])} />}
        {reload}
      </ActionPanel>} />)}
  </List>;
}
