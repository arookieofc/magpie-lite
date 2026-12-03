import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { ShieldCheck } from "lucide-react";
import * as api from "./api";
import type {
  Config,
  ModelsResponse,
  RequestRecord,
  Stats,
  TraceResponse,
  VendorPreset,
} from "./types";
import { groupRef, RETRIEVAL_GROUP_IDS } from "./types";
import AppShell from "./components/AppShell";
import AuthGate from "./components/AuthGate";
import Sidebar, { type NavItem, type ThemeChoice, type View } from "./components/Sidebar";
import TopBar from "./components/TopBar";
import NoticeBanner from "./components/NoticeBanner";
import Tooltip from "./components/Tooltip";
import { useT } from "./i18n";
import StatsGauge from "./components/StatsGauge";
import AccountKeys from "./components/AccountKeys";
import UsageByApiKey from "./components/UsageByApiKey";
import Activity from "./components/Activity";
import Gateway from "./components/Gateway";
import ProviderTotals from "./components/ProviderTotals";
import Routing from "./components/Routing";
import RecentRequests from "./components/RecentRequests";
import ProviderConfig from "./components/ProviderConfig";
import Groups from "./components/Groups";
import Models from "./components/Models";
import UsageByModel from "./components/UsageByModel";
import UsageByRoute from "./components/UsageByRoute";
import UsageByPrincipal from "./components/UsageByPrincipal";
import Chat from "./components/Chat";
import { PageHeader } from "./components/ui";

const VIEWS: View[] = ["overview", "gateway", "providers", "groups", "requests", "chat"];
const THEME_KEY = "magpie-theme";
const TOKEN_KEY = "magpie-local-token";
const LOGOUT_EVENT_KEY = "magpie-logout-at";

/// Keep credentials in sessionStorage so they do not outlive the browser
/// session on disk; migrate any legacy localStorage entry once on load.
function storedToken(): string {
  try {
    const active = sessionStorage.getItem(TOKEN_KEY);
    if (active) return active;
    const legacy = localStorage.getItem(TOKEN_KEY);
    if (legacy) {
      sessionStorage.setItem(TOKEN_KEY, legacy);
      localStorage.removeItem(TOKEN_KEY);
      return legacy;
    }
    return "";
  } catch {
    return "";
  }
}
const COLLAPSE_KEY = "magpie-sidenav-collapsed";

function viewFromHash(): View {
  const id = window.location.hash.replace(/^#/, "");
  return (VIEWS as string[]).includes(id) ? (id as View) : "overview";
}

function storedTheme(): ThemeChoice {
  try {
    const value = localStorage.getItem(THEME_KEY);
    return value === "light" || value === "dark" ? value : "system";
  } catch {
    return "system";
  }
}

function storedCollapsed(): boolean {
  try {
    return localStorage.getItem(COLLAPSE_KEY) === "1";
  } catch {
    return false;
  }
}

export interface GatewayData {
  stats: Stats | null;
  models: ModelsResponse | null;
  config: Config | null;
  lastUpdate: string | null;
}

export interface StatsRange {
  from: number | null;
  to: number | null;
}

export default function App() {
  const [healthy, setHealthy] = useState<boolean | null>(null);
  const [edition, setEdition] = useState<"internal" | "external" | null>(null);
  const external = edition === "external";
  const [localToken, setLocalToken] = useState(storedToken);
  const [authError, setAuthError] = useState(false);
  const [data, setData] = useState<GatewayData>({
    stats: null,
    models: null,
    config: null,
    lastUpdate: null,
  });
  const [presets, setPresets] = useState<VendorPreset[] | null>(null);
  const [message, setMessage] = useState("");
  const [refreshFailed, setRefreshFailed] = useState(false);
  const [refreshing, setRefreshing] = useState(false);
  const [autoRefresh, setAutoRefresh] = useState(true);
  const [statsRange, setStatsRange] = useState<StatsRange | null>(null);
  const [statsOffset, setStatsOffset] = useState(0);
  const statsRunId = useRef(0);
  const [busy, setBusy] = useState(false);
  const [view, setView] = useState<View>(viewFromHash);
  const [theme, setTheme] = useState<ThemeChoice>(storedTheme);
  const [collapsed, setCollapsed] = useState(storedCollapsed);
  const [offlineDismissed, setOfflineDismissed] = useState(false);

  const t = useT();
  const titleByView: Record<View, string> = {
    overview: t("view.overviewTitle"),
    requests: t("view.requestsTitle"),
    chat: t("view.chatTitle"),
    gateway: t("view.gatewayTitle"),
    providers: t("view.providersTitle"),
    groups: t("view.groupsTitle"),
  };

  useEffect(() => {
    try {
      localStorage.setItem(COLLAPSE_KEY, collapsed ? "1" : "0");
    } catch {
      /* storage unavailable */
    }
  }, [collapsed]);

  useEffect(() => {
    const media = window.matchMedia("(prefers-color-scheme: light)");
    const apply = () => {
      const resolved = theme === "system" ? (media.matches ? "light" : "dark") : theme;
      document.documentElement.dataset.theme = resolved;
    };
    apply();
    try {
      localStorage.setItem(THEME_KEY, theme);
    } catch {
      /* storage unavailable */
    }
    if (theme !== "system") return;
    media.addEventListener("change", apply);
    return () => media.removeEventListener("change", apply);
  }, [theme]);

  useEffect(() => {
    const onHash = () => {
      setView(viewFromHash());
      document.querySelector("#main")?.scrollTo({ top: 0 });
    };
    window.addEventListener("hashchange", onHash);
    return () => window.removeEventListener("hashchange", onHash);
  }, []);

  const [trace, setTrace] = useState<TraceResponse | null>(null);
  const traceSeq = useRef(0);
  const traceRunId = useRef(0);

  useEffect(() => {
    api.setLocalToken(localToken);
  }, [localToken]);

  const changeToken = useCallback((token: string) => {
    statsRunId.current += 1;
    traceRunId.current += 1;
    traceSeq.current = 0;
    setData({ stats: null, models: null, config: null, lastUpdate: null });
    setPresets(null);
    setTrace(null);
    setStatsRange(null);
    setStatsOffset(0);
    setMessage("");
    setRefreshFailed(false);
    setRefreshing(false);
    setBusy(false);
    api.setLocalToken(token);
    setLocalToken(token);
  }, []);

  const statsPath = useCallback(() => {
    const params = new URLSearchParams();
    if (statsRange?.from != null) params.set("from", String(statsRange.from));
    if (statsRange?.to != null) params.set("to", String(statsRange.to));
    if (statsOffset && view === "requests") params.set("offset", String(statsOffset));
    const qs = params.toString();
    return qs ? `/stats?${qs}` : "/stats";
  }, [statsRange, statsOffset, view]);

  const update = useCallback(
    async (silent: boolean) => {
      if (!localToken) return false;
      const run = ++statsRunId.current;
      if (!silent) setRefreshing(true);
      try {
        const [stats, models, config] = await Promise.all([
          api.get<Stats>(statsPath()),
          api.get<ModelsResponse>("/v1/models"),
          api.get<Config>("/config"),
        ]);
        if (run !== statsRunId.current) return false;
        setData({
          stats,
          models,
          config,
          lastUpdate: new Date().toLocaleTimeString([], { hour12: false }),
        });
        setRefreshFailed(false);
        if (!silent) setMessage("");
        return true;
      } catch (e) {
        if (run !== statsRunId.current) return false;
        setRefreshFailed(true);
        if (!silent) setMessage((e as Error).message || "Could not refresh gateway data.");
        return false;
      } finally {
        if (run === statsRunId.current) setRefreshing(false);
      }
    },
    [statsPath, localToken],
  );

  useEffect(() => {
    if (!localToken) return;
    let live = true;
    api.get<VendorPreset[]>("/config/presets").then(
      (list) => { if (live) setPresets(list); },
      () => { if (live) setPresets([]); },
    );
    return () => { live = false; };
  }, [localToken]);

  useEffect(() => {
    if (!localToken) return;
    let stopped = false;
    const run = ++traceRunId.current;
    async function poll() {
      while (!stopped && run === traceRunId.current) {
        try {
          const res = await api.get<TraceResponse>(
            `/api/trace?after=${traceSeq.current}&wait=1`,
          );
          if (stopped || run !== traceRunId.current) return;
          const restarted = res.seq < traceSeq.current;
          if (restarted) traceSeq.current = 0;
          traceSeq.current = res.seq;
          setTrace((prev) => {
            const merged = new Map<number, RequestRecord>();
            if (!restarted) {
              for (const route of prev?.routes ?? []) merged.set(route.seq ?? 0, route);
            }
            for (const route of res.routes) merged.set(route.seq ?? 0, route);
            const routes = [...merged.values()].sort((a, b) => (a.seq ?? 0) - (b.seq ?? 0));
            return { ...res, routes: routes.slice(-40) };
          });
        } catch {
          await new Promise((r) => setTimeout(r, 3000));
        }
      }
    }
    poll();
    return () => {
      stopped = true;
    };
  }, [localToken]);

  useEffect(() => {
    update(true);
    return () => { statsRunId.current += 1; };
  }, [update]);

  useEffect(() => {
    if (!autoRefresh || !localToken || (view === "requests" && statsOffset > 0)) return;
    const timer = setInterval(() => {
      if (document.visibilityState === "visible") update(true);
    }, 5000);
    return () => clearInterval(timer);
  }, [autoRefresh, localToken, statsOffset, update, view]);

  useEffect(() => {
    let cancelled = false;
    async function check() {
      try {
        const status = await api.get<{ edition?: string }>("/health");
        if (!cancelled) {
          setHealthy(true);
          setEdition(status.edition === "external" ? "external" : "internal");
        }
      } catch {
        if (!cancelled) setHealthy(false);
      }
    }
    check();
    const timer = setInterval(check, 10000);
    return () => {
      cancelled = true;
      clearInterval(timer);
    };
  }, []);

  useEffect(() => {
    setOfflineDismissed(false);
  }, [healthy]);

  const routeOptions = useMemo(() => {
    const values = new Set<string>();
    for (const provider of data.config?.providers ?? []) {
      for (const id of provider.models ?? []) values.add(`${provider.id}/${id}`);
    }
    for (const group of data.config?.groups ?? []) {
      if (group.hidden) continue;
      if (group.auto && RETRIEVAL_GROUP_IDS.has(group.id)) continue;
      values.add(groupRef(group));
    }
    return [...values];
  }, [data.config]);

  const admin = data.stats?.admin !== false;
  const nav: NavItem[] = useMemo(() => {
    const groups = (data.config?.groups ?? []).filter((g) => !g.hidden).length;
    const recent = data.stats?.recent_requests ?? [];
    const recentErrors = recent.filter((r) => r.status !== "ok").length;
    const items: NavItem[] = [
      { id: "overview", labelKey: "nav.overview" },
      {
        id: "requests",
        labelKey: "nav.requests",
        badge: recent.length ? String(recent.length) : undefined,
        alert: recentErrors > 0,
      },
      { id: "chat", labelKey: "nav.chat" },
      { id: "gateway", labelKey: "nav.gateway" },
      {
        id: "providers",
        labelKey: "nav.providers",
        badge: data.config ? String(data.config.providers.length) : undefined,
      },
      { id: "groups", labelKey: "nav.groups", badge: data.config ? String(groups) : undefined },
    ];
    // Management pages edit the gateway configuration; a user token can
    // read the snapshot but not change it.
    return admin ? items : items.filter((item) => item.id !== "providers" && item.id !== "groups");
  }, [data, admin]);

  useEffect(() => {
    if (!admin && (view === "providers" || view === "groups")) {
      window.location.hash = "overview";
    }
  }, [admin, view]);

  const refreshAll = () => update(false);

  useEffect(() => {
    try {
      if (localToken) {
        sessionStorage.setItem(TOKEN_KEY, localToken);
      } else {
        sessionStorage.removeItem(TOKEN_KEY);
      }
      localStorage.removeItem(TOKEN_KEY);
    } catch { /* storage unavailable */ }
  }, [localToken]);

  useEffect(() => {
    const onStorage = (event: StorageEvent) => {
      if (event.key === LOGOUT_EVENT_KEY && event.newValue) {
        setAuthError(false);
        changeToken("");
      }
    };
    window.addEventListener("storage", onStorage);
    return () => window.removeEventListener("storage", onStorage);
  }, [changeToken]);

  useEffect(() => {
    api.setUnauthorizedHandler(() => {
      changeToken("");
      setAuthError(true);
    });
  }, [changeToken]);

  async function loginWithPassword(name: string, password: string) {
    setAuthError(false);
    try {
      const reply = await api.post<{ token: string }>("/auth/login", { name, password });
      if (!reply.token) throw new Error("The gateway did not return a session token.");
      changeToken(reply.token);
    } catch {
      setAuthError(true);
    }
  }

  function loginWithToken(token: string) {
    setAuthError(false);
    changeToken(token);
  }

  if (!localToken || edition === null) {
    return (
      <AuthGate
        authError={authError}
        healthy={healthy}
        theme={theme}
        setTheme={setTheme}
        signIn={edition === null ? null : external
          ? { kind: "account", submit: loginWithPassword }
          : { kind: "token", submit: loginWithToken }}
      />
    );
  }

  return (
    <AppShell
      overlay={<Tooltip />}
      sideNav={
        <Sidebar
          items={nav}
          view={view}
          lastUpdate={data.lastUpdate}
          refreshFailed={refreshFailed}
          gatewayPort={data.config?.port}
          healthy={healthy}
          collapsed={collapsed}
          onToggleCollapse={() => setCollapsed((c) => !c)}
          onSignOut={() => {
            if (external) void api.post("/auth/logout").catch(() => undefined);
            try {
              localStorage.setItem(LOGOUT_EVENT_KEY, String(Date.now()));
            } catch { /* storage unavailable */ }
            setAuthError(false);
            changeToken("");
          }}
        />
      }
      topBar={
        <TopBar
          title={titleByView[view]}
          healthy={healthy}
          lastUpdate={data.lastUpdate}
          refreshFailed={refreshFailed}
          autoRefresh={autoRefresh}
          setAutoRefresh={setAutoRefresh}
          onRefresh={refreshAll}
          refreshing={refreshing}
          busy={busy}
          theme={theme}
          setTheme={setTheme}
        />
      }
    >
      <div className="main-inner">
        {healthy === false && !offlineDismissed ? (
          <NoticeBanner
            tone="bad"
            title={t("banner.offlineTitle")}
            actionLabel={t("common.refresh")}
            onAction={refreshAll}
            onDismiss={() => setOfflineDismissed(true)}
          >
            {t("banner.offlineBody")}
          </NoticeBanner>
        ) : null}
        {message ? (
          <NoticeBanner
            tone="warn"
            title={t("topbar.refreshFailed")}
            actionLabel={t("common.refresh")}
            onAction={refreshAll}
            onDismiss={() => setMessage("")}
          >
            {message}
          </NoticeBanner>
        ) : null}

        <datalist id="agent-model-options">
          {routeOptions.map((route) => (
            <option key={route} value={route} />
          ))}
        </datalist>

        <section className="view view-overview" hidden={view !== "overview"} aria-label="Overview">
          <PageHeader
            title={t("page.overviewTitle")}
            subtitle={t("page.overviewSub")}
          />
          <StatsGauge stats={data.stats} />
          {external && <AccountKeys refreshedAt={data.lastUpdate} />}
          <div className="grid-main-side">
            <Activity stats={data.stats} />
            <ProviderTotals stats={data.stats} config={data.config} presets={presets} />
          </div>
          <Routing trace={trace} config={data.config} stats={data.stats} />
          <UsageByModel stats={data.stats} />
          <UsageByRoute stats={data.stats} />
          {external && <UsageByApiKey stats={data.stats} />}
          <UsageByPrincipal stats={data.stats} />
        </section>

        <section className="view" hidden={view !== "requests"} aria-label={t("page.requestsTitle")}>
          <PageHeader
            title={t("page.requestsTitle")}
            subtitle={t("page.requestsSub")}
          />
          <RecentRequests
            stats={data.stats}
            statsRange={statsRange}
            setStatsRange={(range) => {
              setStatsRange(range);
              setStatsOffset(0);
            }}
            statsOffset={statsOffset}
            setStatsOffset={setStatsOffset}
          />
          <p className="footnote">
            <ShieldCheck size={14} aria-hidden="true" />
            {t("page.secretNote")}
          </p>
        </section>

        <section className="view view-chat" hidden={view !== "chat"} aria-label={t("page.chatTitle")}>
          <PageHeader
            title={t("page.chatTitle")}
            subtitle={t("page.chatSub")}
          />
          <Chat models={data.models} config={data.config} />
        </section>

        <section className="view" hidden={view !== "providers"} aria-label={t("page.providersTitle")}>
          <ProviderConfig config={data.config} presets={presets} busy={busy} setBusy={setBusy} onChanged={refreshAll} />
          <Models models={data.models} />
        </section>

        <section className="view" hidden={view !== "gateway"} aria-label={t("page.gatewayTitle")}>
          <PageHeader
            title={t("page.gatewayTitle")}
            subtitle={t("view.gatewaySub")}
          />
          <Gateway config={data.config} models={data.models} healthy={healthy} />
        </section>

        <section className="view" hidden={view !== "groups"} aria-label={t("page.groupsTitle")}>
          <Groups
            external={external}
            config={data.config}
            models={data.models}
            stats={data.stats}
            busy={busy}
            setBusy={setBusy}
            onChanged={refreshAll}
          />
        </section>
      </div>
    </AppShell>
  );
}
