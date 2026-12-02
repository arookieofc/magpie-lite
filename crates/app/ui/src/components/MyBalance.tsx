import { useEffect, useState } from "react";
import { KeyRound, Wallet } from "lucide-react";
import * as api from "../api";
import type { Me } from "../types";
import { Card } from "./ui";
import { useT } from "../i18n";

export default function MyBalance({ refreshedAt }: { refreshedAt: string | null }) {
  const t = useT();
  const [me, setMe] = useState<Me | null>(null);

  useEffect(() => {
    let live = true;
    api
      .get<Me>("/auth/me")
      .then((value) => {
        if (live) setMe(value);
      })
      .catch(() => {
        if (live) setMe(null);
      });
    return () => {
      live = false;
    };
  }, [refreshedAt]);

  if (!me) return null;
  return (
    <>
      {me.role !== "admin" && (
        <Card
          title={t("myBalance.title")}
          icon={<Wallet size={16} />}
          description={t("myBalance.desc")}
          labelledBy="my-balance-title"
        >
          <div className="my-balance">
            <span className="my-balance-amount mono">
              {me.balance_unavailable
                ? t("myBalance.unavailable")
                : me.balance == null ? t("myBalance.noWallet") : `$${me.balance.toFixed(6)}`}
            </span>
            <span className="setting-note">
              {me.group ? t("myBalance.group", { group: me.group }) : t("myBalance.noGroup")}
            </span>
          </div>
        </Card>
      )}
      {me.account_session && <AccountKeys key={me.name} />}
    </>
  );
}

function AccountKeys() {
  const t = useT();
  const [keys, setKeys] = useState<string[]>([]);
  const [name, setName] = useState("");
  const [secret, setSecret] = useState("");
  const [error, setError] = useState("");
  const [busy, setBusy] = useState(false);

  useEffect(() => {
    let active = true;
    api.get<{ keys: string[] }>("/auth/keys")
      .then((reply) => { if (active) setKeys(reply.keys); })
      .catch((err: Error) => { if (active) setError(err.message); });
    return () => { active = false; };
  }, []);

  async function run(action: () => Promise<void>) {
    if (busy) return;
    setBusy(true);
    setError("");
    try {
      await action();
    } catch (err) {
      setError((err as Error).message);
    } finally {
      setBusy(false);
    }
  }

  return (
    <Card title={t("myKeys.title")} icon={<KeyRound size={16} />} labelledBy="my-keys-title">
      <form className="setting" onSubmit={(event) => {
        event.preventDefault();
        void run(async () => {
          const created = await api.post<{ name: string; token: string }>("/auth/keys", { name });
          setKeys((previous) => [...previous, created.name]);
          setSecret(created.token);
          setName("");
        });
      }}>
        <div className="setting-text">
          <label className="field-label" htmlFor="new-account-key">{t("tokens.name")}</label>
          <input className="input mono" id="new-account-key" value={name} required
            pattern="[A-Za-z0-9_\\-]{1,40}" maxLength={40}
            onChange={(event) => setName(event.target.value)} />
        </div>
        <button type="submit" className="btn sm" disabled={busy}>{t("myKeys.create")}</button>
      </form>
      {secret && <div className="setting-text" role="status">
        <label htmlFor="new-account-key-secret">{t("myKeys.saveSecret")}</label>
        <input className="input mono" id="new-account-key-secret" value={secret} readOnly
          onFocus={(event) => event.currentTarget.select()} />
      </div>}
      {keys.map((key) => (
        <div className="setting" key={key}>
          <code>{key}</code>
          <button type="button" className="btn sm ghost" disabled={busy}
            aria-label={t("tokens.revokeName", { name: key })}
            onClick={() => void run(async () => {
              await api.del(`/auth/keys/${encodeURIComponent(key)}`);
              setKeys((previous) => previous.filter((name) => name !== key));
              setSecret("");
            })}>{t("myKeys.revoke")}</button>
        </div>
      ))}
      {error && <p className="setting-note" role="alert">{error}</p>}
    </Card>
  );
}
