import { KeyRound } from "lucide-react";
import type { Stats } from "../types";
import UsageTable from "./UsageTable";

export default function UsageByApiKey({ stats }: { stats: Stats | null }) {
  return (
    <UsageTable
      stats={stats}
      rows={stats?.recent_usage?.by_api_key}
      title="usage.apiKeyTitle"
      description="usage.apiKeyDesc"
      emptyTitle="usage.apiKeyEmptyTitle"
      emptyCopy="usage.apiKeyEmptyCopy"
      modelLabel="req.dApiKey"
      icon={<KeyRound size={16} aria-hidden="true" />}
      labelledBy="usage-api-key-title"
    />
  );
}
