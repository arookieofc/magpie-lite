import { Boxes } from "lucide-react";
import type { Stats } from "../types";
import UsageTable from "./UsageTable";

export default function UsageByModel({ stats }: { stats: Stats | null }) {
  return (
    <UsageTable
      stats={stats}
      rows={stats?.recent_usage?.by_model}
      title="usage.title"
      description="usage.desc"
      emptyTitle="usage.emptyTitle"
      emptyCopy="usage.emptyCopy"
      modelLabel="usage.model"
      icon={<Boxes size={16} />}
      labelledBy="usage-title"
    />
  );
}
