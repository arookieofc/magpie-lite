import { useEffect, useRef, useState } from "react";
import { Coins, Plus, Trash2 } from "lucide-react";
import * as api from "../api";
import type { Config, ModelPrice, PricePeriod } from "../types";
import { Card } from "./ui";
import { Input } from "./Input";
import { useT } from "../i18n";

interface PriceRow {
  id: number;
  key: string;
  input: string;
  output: string;
  cacheRead: string;
  cacheWrite: string;
}

interface GroupRow {
  id: number;
  group: string;
  multiplier: string;
}

interface PeriodRow {
  id: number;
  key: string;
  start: string;
  end: string;
  input: string;
  output: string;
  cacheRead: string;
  cacheWrite: string;
}

let rowSeq = 0;

function rowOf(key: string, price: ModelPrice): PriceRow {
  return {
    id: ++rowSeq,
    key,
    input: String(price.input ?? 0),
    output: String(price.output ?? 0),
    cacheRead: String(price.cache_read ?? 0),
    cacheWrite: String(price.cache_write ?? 0),
  };
}

function periodRowOf(key: string, period: PricePeriod): PeriodRow {
  return {
    id: ++rowSeq,
    key,
    start: period.start,
    end: period.end,
    input: String(period.input ?? 0),
    output: String(period.output ?? 0),
    cacheRead: String(period.cache_read ?? 0),
    cacheWrite: String(period.cache_write ?? 0),
  };
}

function blankPeriodRow(): PeriodRow {
  return {
    id: ++rowSeq,
    key: "",
    start: "09:00",
    end: "18:00",
    input: "0",
    output: "0",
    cacheRead: "0",
    cacheWrite: "0",
  };
}

function blankRow(): PriceRow {
  return { id: ++rowSeq, key: "", input: "0", output: "0", cacheRead: "0", cacheWrite: "0" };
}

function groupRowOf(group: string, multiplier: number): GroupRow {
  return { id: ++rowSeq, group, multiplier: String(multiplier) };
}

function blankGroupRow(): GroupRow {
  return { id: ++rowSeq, group: "", multiplier: "1" };
}

function priceValue(value: string): number {
  return value.trim() === "" ? 0 : Number(value);
}

function parsePriceFields(
  row: { input: string; output: string; cacheRead: string; cacheWrite: string },
): ModelPrice | null {
  const values = [row.input, row.output, row.cacheRead, row.cacheWrite].map(priceValue);
  if (values.some((value) => !Number.isFinite(value) || value < 0)) return null;
  return {
    input: values[0],
    output: values[1],
    cache_read: values[2],
    cache_write: values[3],
  };
}

interface Props {
  config: Config | null;
  busy: boolean;
  setBusy: (busy: boolean) => void;
  onChanged: () => void;
}

export default function PricingSettings({ config, busy, setBusy, onChanged }: Props) {
  const t = useT();
  const [rows, setRows] = useState<PriceRow[]>([]);
  const [groupRows, setGroupRows] = useState<GroupRow[]>([]);
  const [periodRows, setPeriodRows] = useState<PeriodRow[]>([]);
  const dirtyRef = useRef(false);
  const [message, setMessage] = useState("");
  const revision = config?.revision ?? -1;

  useEffect(() => {
    if (dirtyRef.current) return;
    setRows(Object.entries(config?.pricing?.models ?? {}).map(([key, price]) => rowOf(key, price)));
    setGroupRows(
      Object.entries(config?.pricing?.group_multipliers ?? {}).map(([group, multiplier]) =>
        groupRowOf(group, multiplier),
      ),
    );
    const schedule = config?.pricing?.time_of_use;
    setPeriodRows(
      Object.entries(schedule?.models ?? {}).flatMap(([key, periods]) =>
        periods.map((period) => periodRowOf(key, period)),
      ),
    );
  }, [revision]);

  function patchRow(id: number, patch: Partial<PriceRow>) {
    dirtyRef.current = true;
    setRows((prev) => prev.map((row) => (row.id === id ? { ...row, ...patch } : row)));
  }

  function patchGroupRow(id: number, patch: Partial<GroupRow>) {
    dirtyRef.current = true;
    setGroupRows((prev) => prev.map((row) => (row.id === id ? { ...row, ...patch } : row)));
  }

  function patchPeriodRow(id: number, patch: Partial<PeriodRow>) {
    dirtyRef.current = true;
    setPeriodRows((prev) => prev.map((row) => (row.id === id ? { ...row, ...patch } : row)));
  }

  async function save() {
    if (busy) return;
    const models: Record<string, ModelPrice> = {};
    for (const row of rows) {
      const key = row.key.trim();
      if (!key) continue;
      if (!key.includes("/") || key.startsWith("/") || key.endsWith("/")) {
        setMessage(t("pricing.badKey", { key }));
        return;
      }
      const parsed = parsePriceFields(row);
      if (!parsed) {
        setMessage(t("pricing.badNumber", { key }));
        return;
      }
      models[key] = parsed;
    }
    const group_multipliers: Record<string, number> = {};
    for (const row of groupRows) {
      const group = row.group.trim();
      if (!group) continue;
      if (/\s/.test(group)) {
        setMessage(t("pricing.badGroup", { group }));
        return;
      }
      const multiplier = priceValue(row.multiplier);
      if (!Number.isFinite(multiplier) || multiplier < 0) {
        setMessage(t("pricing.badMultiplier", { group }));
        return;
      }
      group_multipliers[group] = multiplier;
    }
    const periodModels: Record<string, PricePeriod[]> = {};
    for (const row of periodRows) {
      const key = row.key.trim();
      if (!key) continue;
      if (!/^[^/\s]+\/\S+$/.test(key)) {
        setMessage(t("pricing.badKey", { key }));
        return;
      }
      if (!row.start || !row.end || row.start === row.end) {
        setMessage(t("pricing.badPeriod", { key }));
        return;
      }
      const parsed = parsePriceFields(row);
      if (!parsed) {
        setMessage(t("pricing.badNumber", { key }));
        return;
      }
      (periodModels[key] ??= []).push({ start: row.start, end: row.end, ...parsed });
    }
    const time_of_use = Object.keys(periodModels).length ? { models: periodModels } : null;
    setBusy(true);
    setMessage(t("pricing.saving"));
    try {
      await api.put(
        "/config/pricing",
        { models, group_multipliers, time_of_use },
        revision >= 0 ? { revision } : undefined,
      );
      dirtyRef.current = false;
      setMessage(t("pricing.saved"));
      onChanged();
    } catch (err) {
      setMessage((err as Error).message);
    } finally {
      setBusy(false);
    }
  }

  return (
    <Card
      title={t("pricing.title")}
      icon={<Coins size={16} />}
      description={t("pricing.desc")}
      labelledBy="pricing-title"
      actions={
        <button type="button" className="btn" disabled={busy} onClick={save}>
          {t("pricing.save")}
        </button>
      }
    >
      <div className="pricing-models">
        <div className="pricing-models-head">
          <div>
            <span className="field-label">{t("pricing.models")}</span>
            <p className="setting-note">{t("pricing.modelsDesc")}</p>
          </div>
          <button type="button" className="btn sm ghost" disabled={busy} onClick={() => {
            dirtyRef.current = true;
            setRows((prev) => [...prev, blankRow()]);
          }}>
            <Plus size={14} aria-hidden="true" />
            {t("pricing.add")}
          </button>
        </div>
        {rows.length === 0 ? (
          <p className="setting-note">{t("pricing.empty")}</p>
        ) : (
          <div className="pricing-table">
            <div className="pricing-row pricing-row-head" aria-hidden="true">
              <span>{t("pricing.key")}</span>
              <span>{t("pricing.input")}</span>
              <span>{t("pricing.output")}</span>
              <span>{t("pricing.cacheRead")}</span>
              <span>{t("pricing.cacheWrite")}</span>
              <span />
            </div>
            {rows.map((row) => (
              <div className="pricing-row" key={row.id}>
                <Input
                  mono
                  size="sm"
                  aria-label={t("pricing.key")}
                  placeholder={t("pricing.keyPh")}
                  spellCheck={false}
                  value={row.key}
                  disabled={busy}
                  onChange={(e) => patchRow(row.id, { key: e.target.value })}
                />
                <Input
                  size="sm"
                  type="number"
                  min="0"
                  step="0.0001"
                  aria-label={t("pricing.input")}
                  value={row.input}
                  disabled={busy}
                  onChange={(e) => patchRow(row.id, { input: e.target.value })}
                />
                <Input
                  size="sm"
                  type="number"
                  min="0"
                  step="0.0001"
                  aria-label={t("pricing.output")}
                  value={row.output}
                  disabled={busy}
                  onChange={(e) => patchRow(row.id, { output: e.target.value })}
                />
                <Input
                  size="sm"
                  type="number"
                  min="0"
                  step="0.0001"
                  aria-label={t("pricing.cacheRead")}
                  value={row.cacheRead}
                  disabled={busy}
                  onChange={(e) => patchRow(row.id, { cacheRead: e.target.value })}
                />
                <Input
                  size="sm"
                  type="number"
                  min="0"
                  step="0.0001"
                  aria-label={t("pricing.cacheWrite")}
                  value={row.cacheWrite}
                  disabled={busy}
                  onChange={(e) => patchRow(row.id, { cacheWrite: e.target.value })}
                />
                <button
                  type="button"
                  className="icon-btn tiny"
                  aria-label={t("pricing.remove")}
                  disabled={busy}
                  onClick={() => {
                    dirtyRef.current = true;
                    setRows((prev) => prev.filter((item) => item.id !== row.id));
                  }}
                >
                  <Trash2 size={14} />
                </button>
              </div>
            ))}
          </div>
        )}
      </div>

      <div className="pricing-models">
        <div className="pricing-models-head">
          <div>
            <span className="field-label">{t("pricing.groups")}</span>
            <p className="setting-note">{t("pricing.groupsDesc")}</p>
          </div>
          <button
            type="button"
            className="btn sm ghost"
            disabled={busy}
            onClick={() => {
              dirtyRef.current = true;
              setGroupRows((prev) => [...prev, blankGroupRow()]);
            }}
          >
            <Plus size={14} aria-hidden="true" />
            {t("pricing.addGroup")}
          </button>
        </div>
        {groupRows.length === 0 ? (
          <p className="setting-note">{t("pricing.groupsEmpty")}</p>
        ) : (
          <div className="pricing-table">
            <div className="pricing-row pricing-row-group pricing-row-head" aria-hidden="true">
              <span>{t("pricing.group")}</span>
              <span>{t("pricing.multiplier")}</span>
              <span />
            </div>
            {groupRows.map((row) => (
              <div className="pricing-row pricing-row-group" key={row.id}>
                <Input
                  mono
                  size="sm"
                  aria-label={t("pricing.group")}
                  placeholder={t("pricing.groupPh")}
                  spellCheck={false}
                  value={row.group}
                  disabled={busy}
                  onChange={(e) => patchGroupRow(row.id, { group: e.target.value })}
                />
                <Input
                  size="sm"
                  type="number"
                  min="0"
                  step="0.01"
                  aria-label={t("pricing.multiplier")}
                  value={row.multiplier}
                  disabled={busy}
                  onChange={(e) => patchGroupRow(row.id, { multiplier: e.target.value })}
                />
                <button
                  type="button"
                  className="icon-btn tiny"
                  aria-label={t("pricing.removeGroup")}
                  disabled={busy}
                  onClick={() => {
                    dirtyRef.current = true;
                    setGroupRows((prev) => prev.filter((item) => item.id !== row.id));
                  }}
                >
                  <Trash2 size={14} />
                </button>
              </div>
            ))}
          </div>
        )}
      </div>

      <div className="pricing-models">
        <div className="pricing-models-head">
          <div>
            <span className="field-label">{t("pricing.periods")}</span>
            <p className="setting-note">{t("pricing.periodsDesc")}</p>
          </div>
          <button
            type="button"
            className="btn sm ghost"
            disabled={busy}
            onClick={() => {
              dirtyRef.current = true;
              setPeriodRows((prev) => [...prev, blankPeriodRow()]);
            }}
          >
            <Plus size={14} aria-hidden="true" />
            {t("pricing.addPeriod")}
          </button>
        </div>
        {periodRows.length > 0 && (
          <div className="pricing-table">
            <div className="pricing-row pricing-row-period pricing-row-head" aria-hidden="true">
              <span>{t("pricing.key")}</span>
              <span>{t("pricing.periodStart")}</span>
              <span>{t("pricing.periodEnd")}</span>
              <span>{t("pricing.input")}</span>
              <span>{t("pricing.output")}</span>
              <span>{t("pricing.cacheRead")}</span>
              <span>{t("pricing.cacheWrite")}</span>
              <span />
            </div>
            {periodRows.map((row) => (
              <div className="pricing-row pricing-row-period" key={row.id}>
                <Input mono size="sm" aria-label={t("pricing.key")} placeholder={t("pricing.keyPh")}
                  spellCheck={false} value={row.key} disabled={busy}
                  onChange={(e) => patchPeriodRow(row.id, { key: e.target.value })} />
                <Input size="sm" type="time" aria-label={t("pricing.periodStart")}
                  value={row.start} disabled={busy}
                  onChange={(e) => patchPeriodRow(row.id, { start: e.target.value })} />
                <Input size="sm" type="time" aria-label={t("pricing.periodEnd")}
                  value={row.end} disabled={busy}
                  onChange={(e) => patchPeriodRow(row.id, { end: e.target.value })} />
                <Input size="sm" type="number" min="0" step="0.0001" aria-label={t("pricing.input")}
                  value={row.input} disabled={busy}
                  onChange={(e) => patchPeriodRow(row.id, { input: e.target.value })} />
                <Input size="sm" type="number" min="0" step="0.0001" aria-label={t("pricing.output")}
                  value={row.output} disabled={busy}
                  onChange={(e) => patchPeriodRow(row.id, { output: e.target.value })} />
                <Input size="sm" type="number" min="0" step="0.0001" aria-label={t("pricing.cacheRead")}
                  value={row.cacheRead} disabled={busy}
                  onChange={(e) => patchPeriodRow(row.id, { cacheRead: e.target.value })} />
                <Input size="sm" type="number" min="0" step="0.0001" aria-label={t("pricing.cacheWrite")}
                  value={row.cacheWrite} disabled={busy}
                  onChange={(e) => patchPeriodRow(row.id, { cacheWrite: e.target.value })} />
                <button
                  type="button"
                  className="icon-btn tiny"
                  aria-label={t("pricing.removePeriod")}
                  disabled={busy}
                  onClick={() => {
                    dirtyRef.current = true;
                    setPeriodRows((prev) => prev.filter((item) => item.id !== row.id));
                  }}
                >
                  <Trash2 size={14} />
                </button>
              </div>
            ))}
          </div>
        )}
      </div>
      <p className="setting-note" role="status" aria-live="polite">{message}</p>
    </Card>
  );
}
