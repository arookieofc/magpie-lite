import { useEffect, useState } from "react";
import { Plus, Trash2, Wallet } from "lucide-react";
import * as api from "../api";
import type { BalanceEntry } from "../types";
import { Card } from "./ui";
import { Input } from "./Input";
import { useT } from "../i18n";

interface Props {
  revision: number;
  busy: boolean;
  setBusy: (busy: boolean) => void;
  onChanged: () => void;
}

function money(value: number): string {
  return `$${value.toFixed(6)}`;
}

export default function BalanceSettings({ revision, busy, setBusy, onChanged }: Props) {
  const t = useT();
  const [balances, setBalances] = useState<BalanceEntry[]>([]);
  const [enabled, setEnabled] = useState(true);
  const [message, setMessage] = useState("");
  const [name, setName] = useState("");
  const [amount, setAmount] = useState("");
  const [topUps, setTopUps] = useState<Record<string, string>>({});

  async function load() {
    try {
      const result = await api.get<{ enabled: boolean; balances: BalanceEntry[] }>(
        "/config/balances",
      );
      setBalances(result.balances);
      setEnabled(result.enabled);
    } catch (err) {
      setMessage((err as Error).message);
    }
  }

  useEffect(() => {
    void load();
    setMessage("");
    // Reload when the config revision changes, so balances stay in step
    // with the rest of the console after a refresh.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [revision]);

  async function run(action: () => Promise<unknown>, ok: string) {
    if (busy) return;
    setBusy(true);
    try {
      await action();
      setMessage(ok);
      await load();
      onChanged();
    } catch (err) {
      setMessage((err as Error).message);
    } finally {
      setBusy(false);
    }
  }

  function setBalance() {
    const trimmed = name.trim();
    const value = Number(amount);
    if (!trimmed) {
      setMessage(t("balance.needName"));
      return;
    }
    if (!Number.isFinite(value) || value < 0) {
      setMessage(t("balance.needAmount"));
      return;
    }
    void run(
      () => api.put(`/config/balances/${encodeURIComponent(trimmed)}`, { amount: value }),
      t("balance.saved", { name: trimmed }),
    ).then(() => {
      setName("");
      setAmount("");
    });
  }

  function topUp(entry: BalanceEntry) {
    const raw = (topUps[entry.name] ?? "").trim();
    const delta = Number(raw);
    if (!raw || !Number.isFinite(delta)) {
      setMessage(t("balance.needAmount"));
      return;
    }
    void run(
      () => api.post(`/config/balances/${encodeURIComponent(entry.name)}/add`, { delta }),
      t("balance.toppedUp", { name: entry.name }),
    ).then(() => setTopUps((prev) => ({ ...prev, [entry.name]: "" })));
  }

  function remove(entry: BalanceEntry) {
    void run(
      () => api.del(`/config/balances/${encodeURIComponent(entry.name)}`),
      t("balance.removed", { name: entry.name }),
    );
  }

  return (
    <Card
      title={t("balance.title")}
      icon={<Wallet size={16} />}
      description={t("balance.desc")}
      labelledBy="balance-title"
    >
      {!enabled ? <p className="setting-note">{t("balance.disabled")}</p> : null}
      <div className="pricing-models">
        <div className="pricing-models-head">
          <div>
            <span className="field-label">{t("balance.list")}</span>
            <p className="setting-note">{t("balance.listDesc")}</p>
          </div>
        </div>
        {balances.length === 0 ? (
          <p className="setting-note">{t("balance.empty")}</p>
        ) : (
          <div className="pricing-table">
            <div className="pricing-row pricing-row-balance pricing-row-head" aria-hidden="true">
              <span>{t("balance.name")}</span>
              <span>{t("balance.remaining")}</span>
              <span>{t("balance.topUp")}</span>
              <span />
            </div>
            {balances.map((entry) => (
              <div className="pricing-row pricing-row-balance" key={entry.name}>
                <code className="mono">{entry.name}</code>
                <span className="mono">{money(entry.amount)}</span>
                <div className="token-actions">
                  <Input
                    size="sm"
                    type="number"
                    step="0.01"
                    aria-label={t("balance.topUpFor", { name: entry.name })}
                    placeholder={t("balance.topUpPh")}
                    value={topUps[entry.name] ?? ""}
                    disabled={busy}
                    onChange={(e) =>
                      setTopUps((prev) => ({ ...prev, [entry.name]: e.target.value }))
                    }
                  />
                  <button
                    type="button"
                    className="btn sm ghost"
                    disabled={busy}
                    onClick={() => topUp(entry)}
                  >
                    <Plus size={13} aria-hidden="true" />
                    {t("balance.add")}
                  </button>
                </div>
                <button
                  type="button"
                  className="icon-btn tiny"
                  aria-label={t("balance.removeFor", { name: entry.name })}
                  disabled={busy}
                  onClick={() => remove(entry)}
                >
                  <Trash2 size={14} />
                </button>
              </div>
            ))}
          </div>
        )}
        <div className="pricing-row pricing-row-balance pricing-row-new">
          <Input
            size="sm"
            mono
            aria-label={t("balance.name")}
            placeholder={t("balance.namePh")}
            value={name}
            disabled={busy}
            onChange={(e) => setName(e.target.value)}
          />
          <Input
            size="sm"
            type="number"
            min="0"
            step="0.01"
            aria-label={t("balance.remaining")}
            placeholder={t("balance.amountPh")}
            value={amount}
            disabled={busy}
            onChange={(e) => setAmount(e.target.value)}
          />
          <span />
          <button type="button" className="btn sm" disabled={busy} onClick={setBalance}>
            {t("balance.set")}
          </button>
        </div>
        <p className="setting-note" role="status" aria-live="polite">
          {message}
        </p>
      </div>
    </Card>
  );
}
