import { GitBranch } from "lucide-react";
import type { Stats } from "../types";
import UsageTable from "./UsageTable";

export default function UsageByRoute({ stats }: { stats: Stats | null }) {
  if (stats?.admin === false) return null;
  return (
    <UsageTable
      stats={stats}
      rows={stats?.recent_usage?.by_route}
      title="usage.routeTitle"
      description="usage.routeDesc"
      emptyTitle="usage.routeEmptyTitle"
      emptyCopy="usage.routeEmptyCopy"
      modelLabel="usage.routeModel"
      icon={<GitBranch size={16} />}
      labelledBy="usage-route-title"
    />
  );
}
