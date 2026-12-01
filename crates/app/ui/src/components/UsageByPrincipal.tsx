import { Users } from "lucide-react";
import type { Stats } from "../types";
import UsageTable from "./UsageTable";

export default function UsageByPrincipal({ stats }: { stats: Stats | null }) {
  if (stats?.admin === false) return null;
  return (
    <UsageTable
      stats={stats}
      rows={stats?.recent_usage?.by_principal}
      title="usage.principalTitle"
      description="usage.principalDesc"
      emptyTitle="usage.principalEmptyTitle"
      emptyCopy="usage.principalEmptyCopy"
      modelLabel="usage.principal"
      icon={<Users size={16} />}
      labelledBy="usage-principal-title"
    />
  );
}
