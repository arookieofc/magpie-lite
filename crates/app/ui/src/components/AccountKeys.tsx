import { useEffect, useRef, useState } from "react";
import { KeyRound } from "lucide-react";
import * as api from "../api";
import type { Me } from "../types";
import { Card } from "./ui";
import { useT } from "../i18n";

export default function AccountKeys({ refreshedAt }: { refreshedAt: string | null }) {
  const [me, setMe] = useState<Me | null>(null);
  const loadedRef = useRef(false);

  useEffect(() => {
    if (loadedRef.current) return;
    let live = true;
    api
      .get<Me>("/auth/me")
      .then((value) => {
        if (live) {
          loadedRef.current = true;
          setMe(value);
        }
      })
      .catch(() => {
        /* retry on next refreshedAt poll while me is still unloaded */
      });
    return () => {
      live = false;
    };
  }, [refreshedAt]);

  return me?.account_session ? <AccountKeySettings key={me.name} /> : null;
}

function AccountKeySettings() {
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
            pattern="[A-Za-z0-9_-]{1,40}" maxLength={40}
            onChange={(event) => setName(event.target.value)} />
        </div>
        <button type="submit" className="btn sm" disabled={busy}>{t("myKeys.create")}</button>
      </form>
      {secret && <div className="setting" role="status">
        <div className="setting-text">
          <label htmlFor="new-account-key-secret">{t("myKeys.saveSecret")}</label>
          <input className="input mono" id="new-account-key-secret" value={secret} readOnly
            onFocus={(event) => event.currentTarget.select()} />
        </div>
        <button type="button" className="btn sm ghost" onClick={() => setSecret("")}>
          {t("myKeys.dismiss")}
        </button>
      </div>}
      {keys.map((key) => (
        <div className="setting" key={key}>
          <code>{key}</code>
          <button type="button" className="btn sm ghost" disabled={busy}
            aria-label={t("tokens.revokeName", { name: key })}
            onClick={() => {
              if (!window.confirm(t("myKeys.revokeConfirm", { name: key }))) return;
              void run(async () => {
                await api.del(`/auth/keys/${encodeURIComponent(key)}`);
                setKeys((previous) => previous.filter((name) => name !== key));
                setSecret("");
              });
            }}>{t("myKeys.revoke")}</button>
        </div>
      ))}
      {error && <p className="setting-note" role="alert">{error}</p>}
    </Card>
  );
}
