import { useEffect, useState } from "react";
import { Wallet } from "lucide-react";
import * as api from "../api";
import type { Me } from "../types";
import { Card } from "./ui";
import { useT } from "../i18n";

/// The signed-in caller's own remaining credit, when the gateway meters
/// them. Hidden for unmetered callers and for admins (who are not billed).
export default function MyBalance({ revision }: { revision: number }) {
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
  }, [revision]);

  if (!me || me.balance === null || me.balance === undefined) return null;
  return (
    <Card
      title={t("myBalance.title")}
      icon={<Wallet size={16} />}
      description={t("myBalance.desc")}
      labelledBy="my-balance-title"
    >
      <div className="my-balance">
        <span className="my-balance-amount mono">${me.balance.toFixed(6)}</span>
        <span className="setting-note">
          {me.group
            ? t("myBalance.group", { group: me.group })
            : t("myBalance.noGroup")}
        </span>
      </div>
    </Card>
  );
}
