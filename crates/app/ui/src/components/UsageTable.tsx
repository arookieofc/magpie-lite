import type { ReactNode } from "react";
import { Boxes } from "lucide-react";
import type { DictKey } from "../i18n";
import type { RecentUsageStats, Stats } from "../types";
import { cacheHitRate, compact, decodeSpeed, fmt, fmtCost, hitPct } from "../util";
import { Card, Empty } from "./ui";
import { useT } from "../i18n";

interface UsageTableProps {
  stats: Stats | null;
  rows: Record<string, RecentUsageStats> | undefined;
  title: DictKey;
  description: DictKey;
  emptyTitle: DictKey;
  emptyCopy: DictKey;
  modelLabel: DictKey;
  icon?: ReactNode;
  labelledBy?: string;
}

export default function UsageTable({
  stats,
  rows,
  title,
  description,
  emptyTitle,
  emptyCopy,
  modelLabel,
  icon,
  labelledBy = "usage-title",
}: UsageTableProps) {
  const t = useT();
  const entries = Object.entries(rows ?? {}).sort(
    (a, b) => b[1].input_tokens + b[1].output_tokens - (a[1].input_tokens + a[1].output_tokens),
  );
  const peak = Math.max(1, ...entries.map(([, u]) => u.input_tokens + u.output_tokens));
  const admin = stats?.admin !== false;
  return (
    <Card
      title={t(title)}
      icon={icon ?? <Boxes size={16} />}
      description={t(description)}
      flush
      labelledBy={labelledBy}
    >
      {entries.length === 0 ? (
        <Empty icon={<Boxes size={18} />} title={t(emptyTitle)}>
          {t(emptyCopy)}
        </Empty>
      ) : (
        <div className="table-wrap">
          <table className="table">
            <thead>
              <tr>
                <th scope="col">{t(modelLabel)}</th>
                <th scope="col" className="share-col">{t("usage.share")}</th>
                <th scope="col" className="num">{t("usage.requests")}</th>
                <th scope="col" className="num">{t("usage.errors")}</th>
                <th scope="col" className="num">{t("usage.input")}</th>
                <th scope="col" className="num">{t("usage.output")}</th>
                <th scope="col" className="num" title={t("usage.hitTitle")}>{t("usage.hitRate")}</th>
                <th scope="col" className="num">{t("usage.cost")}</th>
                <th scope="col" className="num">{t("usage.upstreamCost")}</th>
                <th scope="col" className="num" title={t("usage.speedTitle")}>{t("usage.speed")}</th>
              </tr>
            </thead>
            <tbody>
              {entries.map(([model, u]) => {
                const tokens = u.input_tokens + u.output_tokens;
                const speed = decodeSpeed(u);
                return (
                  <tr key={model}>
                    <td><code className="route">{model}</code></td>
                    <td className="share-col">
                      <div className="share">
                        <span className="share-bar"><span style={{ width: `${(tokens / peak) * 100}%` }} /></span>
                        <span className="share-value">{compact(tokens)}</span>
                      </div>
                    </td>
                    <td className="num">{fmt(u.requests)}</td>
                    <td className={`num${u.errors ? " text-bad" : " text-muted"}`}>{fmt(u.errors)}</td>
                    <td className="num">{fmt(u.input_tokens)}</td>
                    <td className="num">{fmt(u.output_tokens)}</td>
                    <td className="num">{hitPct(cacheHitRate(u))}</td>
                    <td
                      className={`num${u.cost ? "" : " text-muted"}`}
                      title={
                        u.estimated
                          ? t("usage.estimatedTitle")
                          : u.unpriced
                            ? t("usage.unpricedTitle", { n: fmt(u.unpriced) })
                            : undefined
                      }
                    >
                      {fmtCost(u.cost, u.unpriced, (u.estimated ?? 0) > 0)}
                    </td>
                    <td
                      className={`num${admin && u.upstream_cost != null ? "" : " text-muted"}`}
                      title={
                        admin && u.upstream_estimated
                          ? t("usage.upstreamEstimatedTitle")
                          : admin && u.upstream_unpriced
                            ? t("usage.upstreamUnpricedTitle", { n: fmt(u.upstream_unpriced) })
                            : undefined
                      }
                    >
                      {admin && u.upstream_cost != null
                        ? fmtCost(u.upstream_cost, u.upstream_unpriced, (u.upstream_estimated ?? 0) > 0)
                        : "—"}
                    </td>
                    <td className={`num${speed ? "" : " text-muted"}`} title={u.decode_n ? t("usage.speedCount", { n: fmt(u.decode_n) }) : undefined}>
                      {speed ? t("usage.tps", { n: fmt(Math.round(speed)) }) : "—"}
                    </td>
                  </tr>
                );
              })}
            </tbody>
          </table>
        </div>
      )}
    </Card>
  );
}
