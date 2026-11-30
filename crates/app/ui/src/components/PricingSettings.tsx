import { useEffect, useState } from "react";
import { Coins, Plus, Trash2 } from "lucide-react";
import * as api from "../api";
import type { Config, ModelPrice } from "../types";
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

function blankRow(): PriceRow {
  return { id: ++rowSeq, key: "", input: "0", output: "0", cacheRead: "0", cacheWrite: "0" };
}

function priceValue(value: string): number {
  return value.trim() === "" ? 0 : Number(value);
}

interface Props {
  config: Config | null;
  busy: boolean;
  setBusy: (busy: boolean) => void;
  onChanged: () => void;
}

export default function PricingSettings({ config, busy, setBusy, onChanged }: Props) {
  const t = useT();
  const [markup, setMarkup] = useState("1");
  const [rows, setRows] = useState<PriceRow[]>([]);
  const [message, setMessage] = useState("");
  const revision = config?.revision ?? -1;

  useEffect(() => {
    setMarkup(String(config?.pricing?.markup ?? 1));
    setRows(Object.entries(config?.pricing?.models ?? {}).map(([key, price]) => rowOf(key, price)));
    setMessage("");
  }, [revision]);

  function patchRow(id: number, patch: Partial<PriceRow>) {
    setRows((prev) => prev.map((row) => (row.id === id ? { ...row, ...patch } : row)));
  }

  async function save() {
    if (busy) return;
    const rate = Number(markup);
    if (!Number.isFinite(rate) || rate < 0) {
      setMessage(t("pricing.badMarkup"));
      return;
    }
    const models: Record<string, ModelPrice> = {};
    for (const row of rows) {
      const key = row.key.trim();
      if (!key) continue;
      if (!key.includes("/") || key.startsWith("/") || key.endsWith("/")) {
        setMessage(t("pricing.badKey", { key }));
        return;
      }
      const values = [row.input, row.output, row.cacheRead, row.cacheWrite].map(priceValue);
      if (values.some((value) => !Number.isFinite(value) || value < 0)) {
        setMessage(t("pricing.badNumber", { key }));
        return;
      }
      models[key] = {
        input: values[0],
        output: values[1],
        cache_read: values[2],
        cache_write: values[3],
      };
    }
    setBusy(true);
    setMessage(t("pricing.saving"));
    try {
      await api.put("/config/pricing", { markup: rate, models });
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
      <div className="settings">
        <div className="setting">
          <div className="setting-text">
            <label htmlFor="pricing-markup">{t("pricing.markup")}</label>
            <p>{t("pricing.markupDesc")}</p>
          </div>
          <div className="setting-control">
            <Input
              id="pricing-markup"
              type="number"
              min="0"
              step="0.01"
              value={markup}
              disabled={busy}
              onChange={(e) => setMarkup(e.target.value)}
            />
          </div>
        </div>
      </div>

      <div className="pricing-models">
        <div className="pricing-models-head">
          <div>
            <span className="field-label">{t("pricing.models")}</span>
            <p className="setting-note">{t("pricing.modelsDesc")}</p>
          </div>
          <button type="button" className="btn sm ghost" disabled={busy} onClick={() => setRows((prev) => [...prev, blankRow()])}>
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
                  onClick={() => setRows((prev) => prev.filter((item) => item.id !== row.id))}
                >
                  <Trash2 size={14} />
                </button>
              </div>
            ))}
          </div>
        )}
        <p className="setting-note" role="status" aria-live="polite">{message}</p>
      </div>
    </Card>
  );
}
