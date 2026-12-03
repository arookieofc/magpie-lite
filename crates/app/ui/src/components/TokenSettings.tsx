import { useEffect, useState } from "react";
import { KeyRound, RefreshCw, Trash2 } from "lucide-react";
import * as api from "../api";
import type { Config, TokenEntry } from "../types";
import { Card } from "./ui";
import { Input } from "./Input";
import Select from "./Select";
import { useT } from "../i18n";

interface Props {
  external: boolean;
  config: Config | null;
  busy: boolean;
  setBusy: (busy: boolean) => void;
  onChanged: () => void;
}

type Role = TokenEntry["role"];

export default function TokenSettings({ external, config, busy, setBusy, onChanged }: Props) {
  const t = useT();
  const [name, setName] = useState("");
  const [secret, setSecret] = useState("");
  const [role, setRole] = useState<Role>("user");
  const [group, setGroup] = useState("");
  const [message, setMessage] = useState("");
  const [rotating, setRotating] = useState<string | null>(null);
  const [rotatedSecret, setRotatedSecret] = useState("");
  const [groups, setGroups] = useState<Record<string, string>>({});
  const revision = config?.revision ?? -1;
  const tokens = config?.tokens ?? [];

  useEffect(() => {
    setGroups(Object.fromEntries((config?.tokens ?? []).map((item) => [item.name, item.group ?? ""])));
  }, [revision]);

  const revOpts = revision >= 0 ? { revision } : undefined;

  async function run(action: () => Promise<unknown>, ok: string): Promise<boolean> {
    if (busy) return false;
    setBusy(true);
    try {
      await action();
      setMessage(ok);
      onChanged();
      return true;
    } catch (err) {
      setMessage((err as Error).message);
      return false;
    } finally {
      setBusy(false);
    }
  }

  async function create() {
    const trimmed = name.trim();
    if (!trimmed || !secret) {
      setMessage(t("tokens.needBoth"));
      return;
    }
    const ok = await run(
      () =>
        api.post(
          "/config/tokens",
          { name: trimmed, token: secret, role, ...(external ? { group: group.trim() } : {}) },
          revOpts,
        ),
      t("tokens.created"),
    );
    if (ok) {
      setName("");
      setSecret("");
      setRole("user");
      setGroup("");
    }
  }

  async function changeRole(token: TokenEntry, next: string) {
    await run(
      () => api.put(`/config/tokens/${encodeURIComponent(token.name)}`, { role: next }, revOpts),
      t("tokens.saved"),
    );
  }

  async function changeGroup(token: TokenEntry, next: string) {
    await run(
      () =>
        api.put(`/config/tokens/${encodeURIComponent(token.name)}`, { group: next.trim() }, revOpts),
      t("tokens.saved"),
    );
  }

  async function rotate(token: TokenEntry) {
    if (!rotatedSecret) {
      setMessage(t("tokens.needSecret"));
      return;
    }
    const ok = await run(
      () =>
        api.put(
          `/config/tokens/${encodeURIComponent(token.name)}`,
          { token: rotatedSecret },
          revOpts,
        ),
      t("tokens.rotated"),
    );
    if (ok) {
      setRotating(null);
      setRotatedSecret("");
    }
  }

  async function revoke(token: TokenEntry) {
    if (!window.confirm(t("tokens.revokeConfirm", { name: token.name }))) return;
    await run(
      () => api.del(`/config/tokens/${encodeURIComponent(token.name)}`, revOpts),
      t("tokens.revoked"),
    );
  }

  return (
    <Card
      title={t("tokens.title")}
      icon={<KeyRound size={16} />}
      description={t("tokens.desc")}
      labelledBy="tokens-title"
    >
      <div className="pricing-models">
        <div className="pricing-models-head">
          <div>
            <span className="field-label">{t("tokens.list")}</span>
            <p className="setting-note">{t("tokens.listDesc")}</p>
          </div>
        </div>
        <div className={external ? "token-table" : "token-table token-table-internal"}>
          <div className="token-row token-row-head" aria-hidden="true">
            <span>{t("tokens.name")}</span>
            <span>{t("tokens.role")}</span>
            {external && <span>{t("tokens.group")}</span>}
            <span>{t("tokens.secret")}</span>
            <span>{t("tokens.actions")}</span>
          </div>
          {tokens.length === 0 ? (
            <p className="setting-note">{t("tokens.empty")}</p>
          ) : (
            tokens.map((token) => (
              <div className="token-row" key={token.name}>
                <code className="mono">{token.name}</code>
                <Select
                  value={token.role}
                  onChange={(next) => changeRole(token, next)}
                  options={[
                    { value: "user", label: t("tokens.roleUser") },
                    { value: "admin", label: t("tokens.roleAdmin") },
                  ]}
                  disabled={busy || Boolean(token.account)}
                  aria-label={t("tokens.roleFor", { name: token.name })}
                />
                {external && (token.account ? <code className="mono">{token.account}</code> : <Input
                  size="sm"
                  mono
                  placeholder={t("tokens.groupPh")}
                  value={groups[token.name] ?? token.group ?? ""}
                  disabled={busy}
                  aria-label={t("tokens.groupFor", { name: token.name })}
                  onChange={(e) =>
                    setGroups((prev) => ({ ...prev, [token.name]: e.target.value }))
                  }
                  onBlur={(e) => {
                    const next = e.target.value.trim();
                    if (next !== (token.group ?? "")) {
                      void changeGroup(token, next);
                    }
                  }}
                />)}
                {rotating === token.name ? (
                  <Input
                    type="password"
                    size="sm"
                    mono
                    autoComplete="new-password"
                    placeholder={t("tokens.secretPh")}
                    value={rotatedSecret}
                    disabled={busy}
                    onChange={(e) => setRotatedSecret(e.target.value)}
                  />
                ) : (
                  <span className="setting-note">{t("tokens.hidden")}</span>
                )}
                <div className="token-actions">
                  {rotating === token.name ? (
                    <button
                      type="button"
                      className="btn sm"
                      disabled={busy}
                      onClick={() => rotate(token)}
                    >
                      {t("tokens.rotateSave")}
                    </button>
                  ) : (
                    <button
                      type="button"
                      className="btn sm ghost"
                      disabled={busy}
                      onClick={() => {
                        setRotating(token.name);
                        setRotatedSecret("");
                      }}
                    >
                      <RefreshCw size={13} aria-hidden="true" />
                      {t("tokens.rotate")}
                    </button>
                  )}
                  <button
                    type="button"
                    className="btn sm ghost"
                    disabled={busy}
                    aria-label={t("tokens.revokeName", { name: token.name })}
                    onClick={() => revoke(token)}
                  >
                    <Trash2 size={13} aria-hidden="true" />
                  </button>
                </div>
              </div>
            ))
          )}
        </div>
        <div className={`token-row token-row-new${external ? "" : " token-row-internal"}`}>
          <Input
            size="sm"
            mono
            placeholder={t("tokens.namePh")}
            value={name}
            disabled={busy}
            onChange={(e) => setName(e.target.value)}
            aria-label={t("tokens.name")}
          />
          <Select
            value={role}
            onChange={(next) => setRole(next as Role)}
            options={[
              { value: "user", label: t("tokens.roleUser") },
              { value: "admin", label: t("tokens.roleAdmin") },
            ]}
            disabled={busy}
            aria-label={t("tokens.role")}
          />
          {external && <Input
            size="sm"
            mono
            placeholder={t("tokens.groupPh")}
            value={group}
            disabled={busy}
            onChange={(e) => setGroup(e.target.value)}
            aria-label={t("tokens.group")}
          />}
          <Input
            type="password"
            size="sm"
            mono
            autoComplete="new-password"
            placeholder={t("tokens.secretPh")}
            value={secret}
            disabled={busy}
            onChange={(e) => setSecret(e.target.value)}
            aria-label={t("tokens.secret")}
          />
          <div className="token-actions">
            <button type="button" className="btn sm" disabled={busy} onClick={create}>
              {t("tokens.add")}
            </button>
          </div>
        </div>
        {message ? (
          <p className="setting-note" role="status" aria-live="polite">
            {message}
          </p>
        ) : null}
      </div>
    </Card>
  );
}
