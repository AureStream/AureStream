import { useEffect, useState } from "react"
import { useNavigate } from "react-router-dom"
import { getVersion } from "@tauri-apps/api/app"
import { Activity, ChevronRight, Globe, Power, Shield, ShieldCheck, User } from "lucide-react"
import { useEngine } from "@/contexts/EngineContext"
import { useSubs } from "@/contexts/SubsContext"
import MobileTopBar, { topBarIconBtnClass } from "@/components/MobileTopBar"
import { Switch } from "@/components/ui/switch"
import NodeFlag from "@/components/NodeFlag"
import { useUpdateOptional } from "@/components/ForceUpdateGate"
import { formatAppVersionLabel } from "@/lib/app-version"
import { loadProxyPrefs, setEnableTunPref, setSmartRoutingPref } from "@/lib/proxy-prefs"
import { confirmedSelection, resolveSelectedNode } from "@/lib/node-selection"
import { cn } from "@/lib/utils"

const ONE_GB = 1024 * 1024 * 1024
const ONE_TB = 1024 * 1024 * 1024 * 1024

function formatDate(ts: number) {
  if (!ts || ts <= 0) return "--"
  const d = new Date(ts * 1000)
  const y = d.getFullYear()
  const m = String(d.getMonth() + 1).padStart(2, "0")
  const day = String(d.getDate()).padStart(2, "0")
  return `${y}年${m}月${day}日`
}

function formatDuration(totalSeconds: number) {
  const s = Math.max(0, Math.floor(totalSeconds))
  const hh = String(Math.floor(s / 3600)).padStart(2, "0")
  const mm = String(Math.floor((s % 3600) / 60)).padStart(2, "0")
  const ss = String(s % 60).padStart(2, "0")
  return `${hh}:${mm}:${ss}`
}

export default function HomePage() {
  const navigate = useNavigate()
  const { nodes, subscriptions, activeId, syncing } = useSubs()
  const { engine, connectedSeconds, start, stop } = useEngine()
  const updater = useUpdateOptional()

  const [smartRouting, setSmartRouting] = useState(true)
  const [enableTun, setEnableTun] = useState(false)
  const [appVersion, setAppVersion] = useState("")

  useEffect(() => {
    const prefs = loadProxyPrefs()
    setSmartRouting(prefs.smartRouting)
    setEnableTun(prefs.enableTun)
  }, [])

  useEffect(() => {
    let cancelled = false
    void getVersion().then(
      (version) => {
        if (!cancelled) setAppVersion(formatAppVersionLabel(version))
      },
      () => {},
    )
    return () => {
      cancelled = true
    }
  }, [])

  // Reflect engine capture mode when running (tray may have switched).
  useEffect(() => {
    if (engine.state !== "running") return
    if (engine.captureMode === "tun") setEnableTun(true)
    if (engine.captureMode === "system") setEnableTun(false)
  }, [engine.state, engine.captureMode])

  const busy = engine.state === "starting" || engine.state === "stopping"
  const connected = engine.state === "running"
  const failed = engine.state === "failed"
  const nodesEmpty = nodes.length === 0
  const prefsDisabled = busy
  const showNodeEntry = connected
  const durationText = formatDuration(connectedSeconds)

  const selected = resolveSelectedNode(nodes, engine)

  const nodeTitle =
    selected?.name ?? (nodesEmpty ? (syncing ? "订阅同步中" : "暂无节点") : "未选择节点")

  const sub =
    (activeId && subscriptions.find((s) => s.id === activeId)) || subscriptions[0] || null
  const hasSub = Boolean(sub)
  const trafficTotal = hasSub && sub!.trafficTotal > 1 ? sub!.trafficTotal : ONE_TB
  const trafficUsed = hasSub ? sub!.trafficUsed : 0
  const remainingBytes = Math.max(0, trafficTotal - trafficUsed)
  const usedGB = hasSub ? (trafficUsed / ONE_GB).toFixed(2) : "--"
  const remainingGB = hasSub ? (remainingBytes / ONE_GB).toFixed(2) : "--"
  const expireText = hasSub ? formatDate(sub!.expireTime) : "--"
  const remainingPercent =
    hasSub && trafficTotal > 0 ? Math.min(100, (remainingBytes / trafficTotal) * 100) : 0

  const statusLine = (() => {
    if (connected) return { kind: "on" as const, text: durationText }
    if (busy && engine.state === "starting") return { kind: "busy" as const, text: "正在连接…" }
    if (busy && engine.state === "stopping") return { kind: "busy" as const, text: "正在断开…" }
    if (failed) return { kind: "fail" as const, text: "连接失败" }
    return { kind: "off" as const, text: "点击按钮进行连接" }
  })()

  const canToggle = !busy && (connected || !nodesEmpty)

  const handleToggle = () => {
    if (connected) {
      void stop()
      return
    }
    const mode = enableTun ? "tun" : "system"
    const confirmed = confirmedSelection(nodes, engine)
    void start({
      mode,
      smartRouting,
      ...(confirmed ? { nodeId: confirmed.id, nodeTag: confirmed.tag } : {}),
    })
  }

  const handleToggleTun = (next: boolean) => {
    setEnableTun(next)
    setEnableTunPref(next)
  }

  return (
    <div className="flex h-full min-h-0 w-full flex-1 flex-col overflow-hidden bg-[#f5f7fa] animate-fade-in dark:bg-background">
      <MobileTopBar
        right={
          <button
            type="button"
            onClick={() => navigate("/profile")}
            className={cn(topBarIconBtnClass, "hover:bg-slate-200/60 hover:text-slate-900")}
            aria-label="个人中心"
            title="个人中心"
          >
            <User className="size-[19px]" strokeWidth={1.9} />
          </button>
        }
      />

      <div className="flex min-h-0 flex-1 flex-col overflow-hidden px-4 pb-4 pt-2">
        {/* Traffic Card */}
        <section className="shrink-0 rounded-2xl border border-slate-200/80 bg-white px-4 py-3.5 shadow-[0_1px_2px_rgba(15,23,42,0.04)] dark:border-border dark:bg-card">
          <div className="flex items-center justify-between gap-4">
            <div className="min-w-0 flex-1">
              <p className="text-[11.5px] font-medium text-slate-400 dark:text-muted-foreground">
                剩余流量
              </p>
              <div className="mt-1 flex items-baseline gap-1">
                <span className="text-[1.55rem] font-bold tracking-tight text-slate-900 tabular-nums dark:text-foreground">
                  {remainingGB}
                </span>
                <span className="text-xs font-semibold text-slate-400">GB</span>
              </div>
              <p className="mt-1 text-[11px] font-medium leading-snug text-slate-400">
                到期时间 {expireText}
              </p>
            </div>

            <div className="relative h-[4.75rem] w-[7.25rem] shrink-0">
              <svg className="h-full w-full overflow-visible" viewBox="0 0 120 74" aria-hidden>
                <defs>
                  <linearGradient
                    id="trafficGaugeGradient"
                    x1="12"
                    y1="62"
                    x2="108"
                    y2="14"
                    gradientUnits="userSpaceOnUse"
                  >
                    <stop offset="0%" stopColor="#34d399" />
                    <stop offset="55%" stopColor="#10b981" />
                    <stop offset="100%" stopColor="#06b6d4" />
                  </linearGradient>
                </defs>
                <path
                  d="M 12 62 A 48 48 0 0 1 108 62"
                  fill="none"
                  stroke="#e2e8f0"
                  strokeWidth="6"
                  strokeLinecap="round"
                  className="dark:stroke-slate-700"
                />
                <path
                  d="M 12 62 A 48 48 0 0 1 108 62"
                  fill="none"
                  stroke="url(#trafficGaugeGradient)"
                  strokeWidth="6"
                  strokeLinecap="round"
                  pathLength="100"
                  strokeDasharray="100"
                  strokeDashoffset={100 - remainingPercent}
                />
              </svg>
              <div className="pointer-events-none absolute inset-x-[10%] bottom-[4px] flex flex-col items-center">
                <span className="text-[10px] font-medium leading-none text-slate-400">
                  已用流量
                </span>
                <div className="mt-1 flex items-baseline gap-0.5 leading-none">
                  <span className="text-[13px] font-bold tabular-nums text-slate-800 dark:text-foreground">
                    {usedGB}
                  </span>
                  <span className="text-[9px] font-semibold text-slate-400">GB</span>
                </div>
              </div>
            </div>
          </div>
        </section>

        {/* Connection Hero */}
        <div className="flex min-h-0 flex-1 flex-col items-center justify-center">
          <section className="flex shrink-0 flex-col items-center gap-5 py-1">
            {/* Status Pill */}
            <div className="flex h-7 items-center justify-center">
              {statusLine.kind === "on" ? (
                <div
                  className="inline-flex items-center gap-2 rounded-full border border-emerald-200/80 bg-emerald-50 px-3 py-1 text-[13px] font-semibold tabular-nums tracking-wide text-emerald-700 dark:border-emerald-500/30 dark:bg-emerald-500/15 dark:text-emerald-300"
                  aria-live="polite"
                  aria-label={`已连接 ${statusLine.text}`}
                >
                  <span className="relative flex size-2">
                    <span className="absolute inline-flex h-full w-full animate-ping rounded-full bg-emerald-400 opacity-75" />
                    <span className="relative inline-flex size-2 rounded-full bg-emerald-500" />
                  </span>
                  <span>{statusLine.text}</span>
                </div>
              ) : statusLine.kind === "busy" ? (
                <div className="inline-flex items-center gap-2 rounded-full border border-slate-200/80 bg-white px-3 py-1 text-[12.5px] font-medium text-slate-500 shadow-[0_1px_2px_rgba(15,23,42,0.03)] dark:border-border dark:bg-card dark:text-muted-foreground">
                  <span className="size-2 animate-pulse rounded-full bg-emerald-500" />
                  <span>{statusLine.text}</span>
                </div>
              ) : statusLine.kind === "fail" ? (
                <div className="inline-flex max-w-[280px] items-center gap-2 rounded-full border border-rose-200/80 bg-rose-50 px-3 py-1 text-[12.5px] font-medium text-rose-600 dark:border-rose-900/50 dark:bg-rose-950/40 dark:text-rose-400">
                  <span className="size-2 shrink-0 rounded-full bg-rose-500" />
                  <span className="line-clamp-1">{statusLine.text}</span>
                </div>
              ) : (
                <div className="inline-flex items-center gap-2 rounded-full border border-slate-200/80 bg-white px-3 py-1 text-[12.5px] font-medium text-slate-500 shadow-[0_1px_2px_rgba(15,23,42,0.03)] dark:border-border dark:bg-card dark:text-muted-foreground">
                  <span className="size-2 rounded-full bg-slate-300 dark:bg-slate-600" />
                  <span>{statusLine.text}</span>
                </div>
              )}
            </div>

            {/* Tactile Power Button */}
            <div className="relative flex items-center justify-center">
              {connected ? (
                <div
                  aria-hidden
                  className="pointer-events-none absolute inset-0 rounded-full bg-emerald-400/20 blur-2xl transition-opacity duration-500"
                />
              ) : null}
              <div
                className={cn(
                  "relative flex h-[10.75rem] w-[10.75rem] items-center justify-center rounded-full border transition-colors duration-300",
                  connected
                    ? "border-emerald-200/90 bg-emerald-50/70 dark:border-emerald-500/25 dark:bg-emerald-500/10"
                    : "border-slate-200/80 bg-white/50 dark:border-border dark:bg-card/40",
                )}
              >
                <div
                  className={cn(
                    "flex h-[8.5rem] w-[8.5rem] items-center justify-center rounded-full transition-all duration-300",
                    connected
                      ? "bg-gradient-to-br from-emerald-400 via-emerald-500 to-teal-500 shadow-[0_10px_28px_-6px_rgba(16,185,129,0.5)]"
                      : "border border-slate-200/80 bg-slate-100/80 dark:border-border dark:bg-muted/70",
                  )}
                >
                  <button
                    type="button"
                    onClick={() => void handleToggle()}
                    disabled={!canToggle}
                    aria-label={connected ? "断开连接" : "连接"}
                    className={cn(
                      "relative flex h-[6.5rem] w-[6.5rem] cursor-pointer items-center justify-center rounded-full bg-white transition-all duration-300",
                      connected
                        ? "text-emerald-600 shadow-[inset_0_1px_0_rgba(255,255,255,0.9),0_4px_12px_rgba(6,78,59,0.12)] hover:text-emerald-700"
                        : "border border-slate-200/70 text-slate-400 shadow-[0_2px_10px_rgba(15,23,42,0.06)] hover:text-slate-600 dark:border-border dark:bg-card dark:text-slate-400 dark:hover:text-slate-200",
                      "focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-emerald-500/40",
                      "disabled:cursor-not-allowed disabled:opacity-50",
                      "active:scale-[0.96]",
                      busy && !connected && "animate-pulse",
                    )}
                  >
                    <Power className="size-10" strokeWidth={2.2} />
                  </button>
                </div>
              </div>
            </div>

            {/* Tunnel Hint */}
            <div className="flex h-5 items-center justify-center gap-1.5 text-[12px] font-medium text-slate-400 dark:text-muted-foreground">
              {connected ? (
                <ShieldCheck className="size-3.5 text-emerald-500" strokeWidth={2.1} aria-hidden />
              ) : (
                <Shield className="size-3.5 text-slate-300 dark:text-slate-600" strokeWidth={2} aria-hidden />
              )}
              <span className={cn(connected && "text-emerald-700/90 dark:text-emerald-300/90")}>
                {connected
                  ? "数据隧道保护已启用"
                  : nodesEmpty
                    ? syncing
                      ? "订阅同步中…"
                      : "暂无可用节点"
                    : "数据隧道保护未启用"}
              </span>
            </div>
          </section>
        </div>

        {/* Bottom: Node Card (connected) / Grouped Preference Card (idle) + Footer */}
        <div className="flex w-full shrink-0 flex-col gap-5 pt-1">
          <div className="flex h-[4.25rem] w-full items-center justify-center">
            {showNodeEntry ? (
              <button
                type="button"
                onClick={() => navigate("/nodes")}
                aria-label={`当前节点 ${nodeTitle}，点击选择节点`}
                className="flex h-[4rem] w-full cursor-pointer items-center gap-3 rounded-2xl border border-emerald-200/80 bg-white px-3.5 text-left shadow-[0_2px_8px_rgba(16,185,129,0.08)] transition-all hover:border-emerald-300 hover:bg-emerald-50/30 active:scale-[0.99] dark:border-emerald-500/30 dark:bg-card dark:hover:bg-emerald-500/10"
              >
                <NodeFlag
                  name={nodeTitle}
                  className="flex size-9 shrink-0 items-center justify-center rounded-xl bg-slate-50 text-lg leading-none ring-1 ring-slate-200/70 dark:bg-muted dark:ring-border"
                />
                <div className="min-w-0 flex-1">
                  <p
                    className="truncate text-[14.5px] font-semibold text-slate-900 dark:text-foreground"
                    title={nodeTitle}
                  >
                    {nodeTitle}
                  </p>
                  <p className="mt-0.5 text-[11px] font-medium text-emerald-600 dark:text-emerald-400">
                    点击切换节点
                  </p>
                </div>
                <ChevronRight className="size-4 shrink-0 text-emerald-600 dark:text-emerald-400" />
              </button>
            ) : (
              <div className="grid h-[4rem] w-full grid-cols-2 divide-x divide-slate-100 overflow-hidden rounded-2xl border border-slate-200/80 bg-white shadow-[0_1px_2px_rgba(15,23,42,0.03)] dark:divide-border/70 dark:border-border dark:bg-card">
                <label className="flex min-w-0 cursor-pointer select-none items-center justify-between gap-2 px-3">
                  <div className="flex min-w-0 items-center gap-2">
                    <span className="flex size-7 shrink-0 items-center justify-center rounded-lg bg-emerald-500/10 text-emerald-600 dark:text-emerald-400">
                      <Activity className="size-3.5" strokeWidth={2} />
                    </span>
                    <span className="truncate text-[12.5px] font-medium text-slate-800 dark:text-foreground">
                      智能分流
                    </span>
                  </div>
                  <Switch
                    size="sm"
                    checked={smartRouting}
                    disabled={prefsDisabled}
                    onCheckedChange={(v) => {
                      setSmartRouting(v)
                      setSmartRoutingPref(v)
                    }}
                    aria-label="智能分流"
                    className={cn(
                      "focus-visible:ring-emerald-500/30",
                      smartRouting ? "bg-emerald-500" : "bg-slate-200 dark:bg-slate-700",
                    )}
                  />
                </label>

                <label className="flex min-w-0 cursor-pointer select-none items-center justify-between gap-2 px-3">
                  <div className="flex min-w-0 items-center gap-2">
                    <span className="flex size-7 shrink-0 items-center justify-center rounded-lg bg-teal-500/10 text-teal-600 dark:text-teal-400">
                      <Globe className="size-3.5" strokeWidth={2} />
                    </span>
                    <span className="truncate text-[12.5px] font-medium text-slate-800 dark:text-foreground">
                      虚拟网卡
                    </span>
                  </div>
                  <Switch
                    size="sm"
                    checked={enableTun}
                    disabled={prefsDisabled}
                    onCheckedChange={handleToggleTun}
                    aria-label="虚拟网卡"
                    className={cn(
                      "focus-visible:ring-emerald-500/30",
                      enableTun ? "bg-emerald-500" : "bg-slate-200 dark:bg-slate-700",
                    )}
                  />
                </label>
              </div>
            )}
          </div>

          <footer>
            <div className="mx-auto flex max-w-[280px] items-center gap-3">
              <div className="h-px flex-1 bg-slate-200/80 dark:bg-border/60" />
              {updater?.availableUpdate ? (
                <button
                  type="button"
                  onClick={() => updater.openUpdateModal()}
                  className="group inline-flex shrink-0 cursor-pointer items-center gap-1.5 rounded-full border border-emerald-500/30 bg-emerald-50 px-2.5 py-0.5 text-[11px] font-medium text-emerald-700 shadow-xs transition-all hover:bg-emerald-100 active:scale-95 dark:border-emerald-500/20 dark:bg-emerald-950/40 dark:text-emerald-300 dark:hover:bg-emerald-950/60"
                  title={`发现新版本 v${updater.availableUpdate.version}，点击更新`}
                >
                  <span className="relative flex size-1.5">
                    <span className="absolute inline-flex h-full w-full animate-ping rounded-full bg-emerald-400 opacity-75" />
                    <span className="relative inline-flex size-1.5 rounded-full bg-emerald-500" />
                  </span>
                  <span>发现新版本 v{updater.availableUpdate.version}</span>
                  <span className="font-semibold underline decoration-emerald-500/50">立即更新</span>
                </button>
              ) : (
                <div className="flex shrink-0 items-center gap-1.5">
                  <img
                    src={connected ? "/logo-connected.png" : "/logo-disconnected.png"}
                    alt=""
                    className="size-3.5 rounded-[3px] object-contain transition-opacity duration-200"
                    draggable={false}
                  />
                  <span className="text-[11px] font-medium tracking-wide text-slate-400">
                    AureStream
                  </span>
                  {appVersion ? (
                    <>
                      <span className="text-[11px] text-slate-300 dark:text-muted-foreground/40">
                        ·
                      </span>
                      <span className="text-[11px] font-medium tabular-nums text-slate-400">
                        {appVersion}
                      </span>
                    </>
                  ) : null}
                </div>
              )}
              <div className="h-px flex-1 bg-slate-200/80 dark:bg-border/60" />
            </div>
          </footer>
        </div>
      </div>
    </div>
  )
}
