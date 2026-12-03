import { useEffect, useRef, useState } from "react";
import { KeyRound, RefreshCw, Trash2, Users } from "lucide-react";
import * as api from "../api";
import type { AccountEntry, Config } from "../types";
import { Card, Field, Notice, Sheet } from "./ui";
import { Input } from "./Input";
import Select from "./Select";
import { useT } from "../i18n";

interface Props {
  config: Config | null;
  busy: boolean;
  setBusy: (busy: boolean) => void;
  onChanged: () => void;
}

type Role = AccountEntry["role"];

export default function AccountSettings({ config, busy, setBusy, onChanged }: Props) {
  const t = useT();
  const [name, setName] = useState("");
  const [password, setPassword] = useState("");
  const [role, setRole] = useState<Role>("user");
  const [group, setGroup] = useState("");
  const [message, setMessage] = useState("");
  const [resetting, setResetting] = useState<string | null>(null);
  const [issuingFor, setIssuingFor] = useState<string | null>(null);
  const [newPassword, setNewPassword] = useState("");
  const [groups, setGroups] = useState<Record<string, string>>({});
  const revision = config?.revision ?? -1;
  const accounts = config?.accounts ?? [];

  useEffect(() => {
    setGroups(Object.fromEntries((config?.accounts ?? []).map((item) => [item.name, item.group ?? ""])));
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
    if (!trimmed || !password) {
      setMessage(t("accounts.needBoth"));
      return;
    }
    const ok = await run(
      () =>
        api.post(
          "/config/accounts",
          { name: trimmed, password, role, group: group.trim() },
          revOpts,
        ),
      t("accounts.created"),
    );
    if (ok) {
      setName("");
      setPassword("");
      setRole("user");
      setGroup("");
    }
  }

  async function changeRole(account: AccountEntry, next: string) {
    await run(
      () => api.put(`/config/accounts/${encodeURIComponent(account.name)}`, { role: next }, revOpts),
      t("accounts.saved"),
    );
  }

  async function changeGroup(account: AccountEntry, next: string) {
    await run(
      () =>
        api.put(
          `/config/accounts/${encodeURIComponent(account.name)}`,
          { group: next.trim() },
          revOpts,
        ),
      t("accounts.saved"),
    );
  }

  async function resetPassword(account: AccountEntry) {
    if (!newPassword) {
      setMessage(t("accounts.needPassword"));
      return;
    }
    const ok = await run(
      () =>
        api.put(
          `/config/accounts/${encodeURIComponent(account.name)}`,
          { password: newPassword },
          revOpts,
        ),
      t("accounts.resetDone"),
    );
    if (ok) {
      setResetting(null);
      setNewPassword("");
    }
  }

  async function remove(account: AccountEntry) {
    if (!window.confirm(t("accounts.removeConfirm", { name: account.name }))) return;
    await run(
      () => api.del(`/config/accounts/${encodeURIComponent(account.name)}`, revOpts),
      t("accounts.removed"),
    );
  }

  return (
    <Card
      title={t("accounts.title")}
      icon={<Users size={16} />}
      description={t("accounts.desc")}
      labelledBy="accounts-title"
    >
      <div className="pricing-models">
        <div className="pricing-models-head">
          <div>
            <span className="field-label">{t("accounts.list")}</span>
            <p className="setting-note">{t("accounts.listDesc")}</p>
          </div>
        </div>
        <div className="token-table">
          <div className="token-row token-row-head" aria-hidden="true">
            <span>{t("accounts.name")}</span>
            <span>{t("accounts.role")}</span>
            <span>{t("accounts.group")}</span>
            <span>{t("accounts.password")}</span>
            <span>{t("accounts.actions")}</span>
          </div>
          {accounts.length === 0 ? (
            <p className="setting-note">{t("accounts.empty")}</p>
          ) : (
            accounts.map((account) => (
              <div className="token-row" key={account.name}>
                <code className="mono">{account.name}</code>
                <Select
                  value={account.role}
                  onChange={(next) => changeRole(account, next)}
                  options={[
                    { value: "user", label: t("accounts.roleUser") },
                    { value: "admin", label: t("accounts.roleAdmin") },
                  ]}
                  disabled={busy}
                  aria-label={t("accounts.roleFor", { name: account.name })}
                />
                <Input
                  size="sm"
                  mono
                  placeholder={t("accounts.groupPh")}
                  value={groups[account.name] ?? account.group ?? ""}
                  disabled={busy}
                  aria-label={t("accounts.groupFor", { name: account.name })}
                  onChange={(e) =>
                    setGroups((prev) => ({ ...prev, [account.name]: e.target.value }))
                  }
                  onBlur={(e) => {
                    const next = e.target.value.trim();
                    if (next !== (account.group ?? "")) {
                      void changeGroup(account, next);
                    }
                  }}
                />
                {resetting === account.name ? (
                  <Input
                    type="password"
                    size="sm"
                    mono
                    autoComplete="new-password"
                    placeholder={t("accounts.passwordPh")}
                    value={newPassword}
                    disabled={busy}
                    onChange={(e) => setNewPassword(e.target.value)}
                  />
                ) : (
                  <span className="setting-note">{t("accounts.hidden")}</span>
                )}
                <div className="token-actions">
                  <button
                    type="button"
                    className="btn sm ghost"
                    disabled={busy}
                    aria-label={t("accounts.issueKeyFor", { name: account.name })}
                    onClick={() => setIssuingFor(account.name)}
                  >
                    <KeyRound size={13} aria-hidden="true" />
                    {t("accounts.issueKey")}
                  </button>
                  {resetting === account.name ? (
                    <button
                      type="button"
                      className="btn sm"
                      disabled={busy}
                      onClick={() => resetPassword(account)}
                    >
                      {t("accounts.resetSave")}
                    </button>
                  ) : (
                    <button
                      type="button"
                      className="btn sm ghost"
                      disabled={busy}
                      onClick={() => {
                        setResetting(account.name);
                        setNewPassword("");
                      }}
                    >
                      <RefreshCw size={13} aria-hidden="true" />
                      {t("accounts.reset")}
                    </button>
                  )}
                  <button
                    type="button"
                    className="btn sm ghost"
                    disabled={busy}
                    aria-label={t("accounts.removeName", { name: account.name })}
                    onClick={() => remove(account)}
                  >
                    <Trash2 size={13} aria-hidden="true" />
                  </button>
                </div>
              </div>
            ))
          )}
        </div>
        <div className="token-row token-row-new">
          <Input
            size="sm"
            mono
            placeholder={t("accounts.namePh")}
            value={name}
            disabled={busy}
            onChange={(e) => setName(e.target.value)}
            aria-label={t("accounts.name")}
          />
          <Select
            value={role}
            onChange={(next) => setRole(next as Role)}
            options={[
              { value: "user", label: t("accounts.roleUser") },
              { value: "admin", label: t("accounts.roleAdmin") },
            ]}
            disabled={busy}
            aria-label={t("accounts.role")}
          />
          <Input
            size="sm"
            mono
            placeholder={t("accounts.groupPh")}
            value={group}
            disabled={busy}
            onChange={(e) => setGroup(e.target.value)}
            aria-label={t("accounts.group")}
          />
          <Input
            type="password"
            size="sm"
            mono
            autoComplete="new-password"
            placeholder={t("accounts.passwordPh")}
            value={password}
            disabled={busy}
            onChange={(e) => setPassword(e.target.value)}
            aria-label={t("accounts.password")}
          />
          <div className="token-actions">
            <button type="button" className="btn sm" disabled={busy} onClick={create}>
              {t("accounts.add")}
            </button>
          </div>
        </div>
        {message ? (
          <p className="setting-note" role="status" aria-live="polite">
            {message}
          </p>
        ) : null}
      </div>
      {issuingFor !== null && (
        <AccountKeySheet
          account={issuingFor}
          onClose={() => setIssuingFor(null)}
          onIssued={onChanged}
        />
      )}
    </Card>
  );
}

function AccountKeySheet({ account, onClose, onIssued }: {
  account: string;
  onClose: () => void;
  onIssued: () => void;
}) {
  const t = useT();
  const [name, setName] = useState("");
  const [secret, setSecret] = useState("");
  const [error, setError] = useState("");
  const [busy, setBusy] = useState(false);
  const [copied, setCopied] = useState(false);
  const secretInput = useRef<HTMLInputElement>(null);

  useEffect(() => {
    if (secret) secretInput.current?.focus();
  }, [secret]);

  async function issueKey() {
    if (busy || secret) return;
    const trimmed = name.trim();
    if (!/^[A-Za-z0-9_-]{1,40}$/.test(trimmed)) {
      setError(t("accounts.keyNameHelp"));
      return;
    }
    setBusy(true);
    setError("");
    try {
      const result = await api.post<{ name: string; token: string }>(
        `/config/accounts/${encodeURIComponent(account)}/keys`,
        { name: trimmed },
      );
      setSecret(result.token);
      onIssued();
    } catch (err) {
      setError((err as Error).message);
    } finally {
      setBusy(false);
    }
  }

  async function copyKey() {
    try {
      await navigator.clipboard.writeText(secret);
      setCopied(true);
    } catch {
      secretInput.current?.focus();
      secretInput.current?.select();
    }
  }

  return (
    <Sheet
      open
      onClose={onClose}
      title={t("accounts.issueKeyFor", { name: account })}
      icon={<KeyRound size={16} aria-hidden="true" />}
      busy={busy}
      onSubmit={(event) => {
        event.preventDefault();
        void issueKey();
      }}
      footer={secret ? (
        <>
          <button type="button" className="btn primary" onClick={() => void copyKey()} aria-live="polite">
            {t(copied ? "gw.copied" : "gw.copy")}
          </button>
          <button type="button" className="btn" onClick={onClose}>{t("add.close")}</button>
        </>
      ) : (
        <>
          <button type="submit" className="btn primary" disabled={busy}>
            {t(busy ? "accounts.issuingKey" : "accounts.issueKey")}
          </button>
          <button type="button" className="btn" disabled={busy} onClick={onClose}>{t("common.cancel")}</button>
        </>
      )}
    >
      {secret ? (
        <Field label={t("accounts.keySecret")} htmlFor="managed-account-key-secret">
          <Input id="managed-account-key-secret" ref={secretInput} mono readOnly value={secret}
            aria-describedby="managed-account-key-once" onFocus={(event) => event.currentTarget.select()} />
          <p id="managed-account-key-once" className="help" role="status">{t("myKeys.saveSecret")}</p>
        </Field>
      ) : (
        <Field label={t("accounts.keyName")} htmlFor="managed-account-key-name">
          <Input id="managed-account-key-name" mono required maxLength={40} spellCheck={false}
            value={name} disabled={busy} aria-describedby="managed-account-key-name-help"
            onChange={(event) => setName(event.target.value)} />
          <p id="managed-account-key-name-help" className="help">{t("accounts.keyNameHelp")}</p>
        </Field>
      )}
      {error && <Notice tone="bad" live>{error}</Notice>}
    </Sheet>
  );
}
