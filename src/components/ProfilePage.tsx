import { useCallback, useEffect, useState } from "react"
import { useNavigate } from "react-router-dom"
import { getVersion } from "@tauri-apps/api/app"
import { RefreshCw, Shield, Zap } from "lucide-react"
import { useAlert } from "@/contexts/AlertContext"
import { useAuth } from "@/contexts/AuthContext"
import { useEngine } from "@/contexts/EngineContext"
import { useSubs } from "@/contexts/SubsContext"
import { useUpdateOptional } from "@/components/ForceUpdateGate"
import MobileTopBar from "@/components/MobileTopBar"
import { Switch } from "@/components/ui/switch"
import { APP_VERSION, formatAppVersionLabel } from "@/lib/app-version"
import {
  engineInstallHelper,
  engineProbeTun,
  engineUninstallHelper,
  onSettingsChanged,
  settingsGet,
  settingsSet,
  type AppSettings,
  type AutoConnectMode,
} from "@/lib/ipc"
import { cn } from "@/lib/utils"

const ONE_GB = 1024 * 1024 * 1024
const ONE_TB = 1024 * 1024 * 1024 * 1024

function formatDate(ts: number) {
  if (!ts || ts <= 0) return "永久有效"
  const d = new Date(ts * 1000)
  const y = d.getFullYear()
  const m = String(d.getMonth() + 1).padStart(2, "0")
  const day = String(d.getDate()).padStart(2, "0")
  return `${y}年${m}月${day}日`
}

function getDaysRemaining(ts: number): { text: string; urgent: boolean } | null {
  if (!ts || ts <= 0) return null
  const now = Math.floor(Date.now() / 1000)
  const diff = ts - now
  if (diff <= 0) return { text: "已到期", urgent: true }
  const days = Math.ceil(diff / (24 * 3600))
  if (days <= 7) return { text: `剩余 ${days} 天`, urgent: true }
  return { text: `剩余 ${days} 天`, urgent: false }
}

const Icons = {
  LogOut: () => (
    <svg width="18" height="18" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2">
      <path d="M9 21H5a2 2 0 0 1-2-2V5a2 2 0 0 1 2-2h4" />
      <polyline points="16 17 21 12 16 7" />
      <line x1="21" y1="12" x2="9" y2="12" />
    </svg>
  ),
  Server: () => (
    <svg width="16" height="16" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2">
      <rect width="20" height="8" x="2" y="2" rx="2" ry="2" />
      <rect width="20" height="8" x="2" y="14" rx="2" ry="2" />
      <line x1="6" x2="6.01" y1="6" y2="6" />
      <line x1="6" x2="6.01" y1="18" y2="18" />
    </svg>
  ),
  Info: () => (
    <svg width="16" height="16" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2">
      <circle cx="12" cy="12" r="10" />
      <path d="M12 16v-4" />
      <path d="M12 8h.01" />
    </svg>
  ),
}

export default function ProfilePage() {
  const navigate = useNavigate()
  const { user, authLoading, logout } = useAuth()
  const { subscriptions, activeId, nodes, syncing, syncSubscriptions } = useSubs()
  const { engine, stop } = useEngine()
  const { showConfirm, showErrorFromUnknown, showInfo, showToast } = useAlert()
  const updater = useUpdateOptional()
  const [appVersion, setAppVersion] = useState(APP_VERSION)
  const [settings, setSettings] = useState<AppSettings | null>(null)
  const [savingSettings, setSavingSettings] = useState(false)
  const [tunHelperReady, setTunHelperReady] = useState(false)
  const [installingHelper, setInstallingHelper] = useState(false)
  const [uninstallingHelper, setUninstallingHelper] = useState(false)

  useEffect(() => {
    let cancelled = false
    void getVersion().then(
      (v) => {
        if (!cancelled) setAppVersion(formatAppVersionLabel(v))
      },
      () => {},
    )
    return () => {
      cancelled = true
    }
  }, [])

  const refreshTunHelper = useCallback(async () => {
    try {
      const s = await engineProbeTun()
      setTunHelperReady(s === "ready" || s === "running")
    } catch {
      setTunHelperReady(false)
    }
  }, [])

  useEffect(() => {
    let cancelled = false
    void settingsGet()
      .then((data) => {
        if (!cancelled) setSettings(data)
      })
      .catch((err) => {
        if (!cancelled) showErrorFromUnknown(err, "加载设置失败", "设置错误")
      })
    void refreshTunHelper()

    const unlistenPromise = onSettingsChanged((updated) => {
      if (!cancelled) setSettings(updated)
    })
    return () => {
      cancelled = true
      void unlistenPromise.then((fn) => fn())
    }
  }, [refreshTunHelper, showErrorFromUnknown])

  const handleUpdateSettings = async (patch: Partial<AppSettings>) => {
    if (!settings || savingSettings) return
    setSavingSettings(true)
    try {
      const next = await settingsSet({
        autoConnect: patch.autoConnect,
        autoConnectMode: patch.autoConnectMode,
      })
      setSettings(next)
    } catch (err) {
      showErrorFromUnknown(err, "保存设置失败", "设置错误")
    } finally {
      setSavingSettings(false)
    }
  }

  const handleInstallHelper = async () => {
    if (installingHelper || uninstallingHelper) return
    setInstallingHelper(true)
    try {
      const s = await engineInstallHelper()
      setTunHelperReady(s === "ready" || s === "running")
      showInfo(
        "虚拟网卡组件已安装就绪，可在首页开启虚拟网卡模式使用。",
        "安装完成",
      )
      void refreshTunHelper()
    } catch (err) {
      showErrorFromUnknown(err, "安装虚拟网卡组件失败", "安装失败")
    } finally {
      setInstallingHelper(false)
    }
  }

  const handleUninstallHelper = async () => {
    const ok = await showConfirm({
      title: "卸载虚拟网卡组件",
      message:
        "将卸载虚拟网卡特权组件：\n• macOS：SMJobBless Helper\n• Windows：TUN 系统服务\n• Linux：systemd 服务 + polkit 策略\n\n卸载后可点击「安装」或重新开启虚拟网卡再次安装。",
      kind: "error",
      confirmLabel: "确认卸载",
    })
    if (!ok) return
    setUninstallingHelper(true)
    try {
      await engineUninstallHelper()
      setTunHelperReady(false)
      showInfo(
        "虚拟网卡组件已卸载。删除本应用前建议先执行此操作；若直接删除应用，各平台也会在后台自动清理残留组件。",
        "卸载完成",
      )
      void refreshTunHelper()
    } catch (err) {
      showErrorFromUnknown(err, "卸载虚拟网卡组件失败", "卸载失败")
    } finally {
      setUninstallingHelper(false)
    }
  }

  const modeOptions: { id: AutoConnectMode; label: string }[] = [
    { id: "last", label: "上次使用" },
    { id: "system", label: "系统代理" },
    { id: "tun", label: "虚拟网卡" },
  ]

  const emailUser = user?.email ?? "User"
  const displayName = emailUser.split("@")[0]

  const sub =
    (activeId && subscriptions.find((s) => s.id === activeId)) || subscriptions[0] || null
  const hasSub = Boolean(sub)
  const trafficTotal = hasSub && sub!.trafficTotal > 1 ? sub!.trafficTotal : ONE_TB
  const trafficUsed = hasSub ? sub!.trafficUsed : 0
  const remainingBytes = Math.max(0, trafficTotal - trafficUsed)

  const usedGB = hasSub ? (trafficUsed / ONE_GB).toFixed(2) : "0.00"
  const remainingGB = hasSub ? (remainingBytes / ONE_GB).toFixed(2) : "0.00"
  const totalGB = hasSub ? (trafficTotal / ONE_GB).toFixed(0) : "0"
  const remainingPercent =
    hasSub && trafficTotal > 0
      ? Math.min(100, Math.max(0, (remainingBytes / trafficTotal) * 100))
      : 0
  const expireDateText = hasSub ? formatDate(sub!.expireTime) : "--"
  const daysInfo = hasSub ? getDaysRemaining(sub!.expireTime) : null

  const handleManualSync = async () => {
    if (syncing) return
    await syncSubscriptions({ force: true, interactive: true })
  }

  const handleCheckUpdate = async () => {
    if (!updater || updater.isChecking) return
    try {
      const update = await updater.checkForUpdate({ interactive: true })
      showToast(update
        ? { message: `发现新版本 v${update.version}，点击更新按钮安装`, kind: "success" }
        : { message: `当前已是最新版本 (${appVersion})`, kind: "info" })
    } catch (err) {
      showToast({
        message: `检查更新失败：${err instanceof Error ? err.message : String(err)}。若网络受限，请连接节点后再试。`,
        kind: "error",
      })
    }
  }

  const handleLogout = async () => {
    try {
      if (engine.state === "running" || engine.state === "starting") {
        await stop()
      }
      await logout()
      navigate("/login", { replace: true })
    } catch (err) {
      showErrorFromUnknown(err, "退出登录失败", "退出失败")
    }
  }

  const isSyncBusy = syncing

  return (
    <div className="flex h-full min-h-0 w-full flex-1 flex-col overflow-hidden bg-[#fafbfc] animate-fade-in dark:bg-background">
      <MobileTopBar onBack={() => navigate("/")} title="个人中心" />

      <div className="flex min-h-0 flex-1 flex-col overflow-y-auto px-4 pb-5 pt-2">
        <div className="flex flex-col gap-3.5">
          {/* User Account Header Card */}
          <section className="flex items-center gap-3 rounded-[1.15rem] border border-[#eceef1] bg-white px-4 py-3 shadow-[0_2px_8px_rgba(15,23,42,0.03)] dark:border-border dark:bg-card">
            <div className="relative h-11 w-11 shrink-0 overflow-hidden rounded-full border border-white/80 bg-[#f1f2f4] shadow-sm dark:border-border dark:bg-muted">
              <img src="/avatar.svg" alt="" className="h-full w-full object-cover" />
            </div>
            <div className="min-w-0 flex-1">
              <div className="flex items-center gap-2">
                <h2 className="truncate text-[15px] font-bold tracking-tight text-[#1a1d21] dark:text-foreground">
                  {displayName}
                </h2>
                <span
                  className={cn(
                    "inline-flex shrink-0 items-center rounded-full px-2 py-0.5 text-[10px] font-semibold",
                    hasSub
                      ? "bg-[var(--auth-accent)]/10 text-[var(--auth-accent)]"
                      : "bg-[#8b93a0]/10 text-[#8b93a0]",
                  )}
                >
                  {hasSub ? "订阅有效" : "未激活订阅"}
                </span>
              </div>
              <p className="truncate text-[12px] font-medium text-[#8b93a0]">{emailUser}</p>
            </div>
          </section>

          {/* Plan & Traffic Card */}
          <section className="relative overflow-hidden rounded-[1.15rem] border border-[#eceef1] bg-gradient-to-b from-white to-[#f6f7fa] p-4 shadow-[0_4px_16px_rgba(15,23,42,0.03)] dark:border-border dark:from-card dark:to-muted/60">
            {/* Soft decorative glow */}
            <div
              aria-hidden
              className="pointer-events-none absolute -right-6 -top-6 h-28 w-28 rounded-full bg-[var(--auth-accent)]/10 blur-xl"
            />

            {/* Plan title & status pill */}
            <div className="flex items-center justify-between gap-2">
              <div className="flex items-center gap-1.5">
                <span className="size-2 rounded-full bg-[var(--auth-accent)] animate-pulse" />
                <span className="text-[13px] font-bold tracking-tight text-[#1a1d21] dark:text-foreground">
                  {sub?.name || "当前套餐"}
                </span>
              </div>
              {daysInfo ? (
                <span
                  className={cn(
                    "rounded-full px-2 py-0.5 text-[11px] font-semibold",
                    daysInfo.urgent
                      ? "bg-amber-500/10 text-amber-600 dark:text-amber-400"
                      : "bg-emerald-500/10 text-emerald-600 dark:text-emerald-400",
                  )}
                >
                  {daysInfo.text}
                </span>
              ) : null}
            </div>

            {/* Traffic metrics row */}
            <div className="mt-3 grid grid-cols-3 gap-2 divide-x divide-[#f1f2f4] dark:divide-border/60 text-center">
              <div className="px-1">
                <div className="text-[11px] font-medium text-[#8b93a0]">已用流量</div>
                <div className="mt-0.5 flex items-baseline justify-center gap-0.5">
                  <span className="text-[1.1rem] font-bold tabular-nums text-[#1a1d21] dark:text-foreground">
                    {usedGB}
                  </span>
                  <span className="text-[10px] font-semibold text-[#8b93a0]">GB</span>
                </div>
              </div>
              <div className="px-1">
                <div className="text-[11px] font-medium text-[#8b93a0]">剩余流量</div>
                <div className="mt-0.5 flex items-baseline justify-center gap-0.5">
                  <span className="text-[1.1rem] font-bold tabular-nums text-[var(--auth-accent)]">
                    {remainingGB}
                  </span>
                  <span className="text-[10px] font-semibold text-[#8b93a0]">GB</span>
                </div>
              </div>
              <div className="px-1">
                <div className="text-[11px] font-medium text-[#8b93a0]">总额度</div>
                <div className="mt-0.5 flex items-baseline justify-center gap-0.5">
                  <span className="text-[1.1rem] font-bold tabular-nums text-[#1a1d21] dark:text-foreground">
                    {totalGB}
                  </span>
                  <span className="text-[10px] font-semibold text-[#8b93a0]">GB</span>
                </div>
              </div>
            </div>

            {/* Remaining progress bar */}
            <div className="mt-3">
              <div className="mb-1 flex items-center justify-between text-[11px] font-medium text-[#8b93a0]">
                <span>流量使用情况</span>
                <span className="font-semibold text-[var(--auth-accent)] tabular-nums">
                  剩余 {hasSub ? `${remainingPercent.toFixed(0)}%` : "--"}
                </span>
              </div>
              <div className="h-1.5 w-full overflow-hidden rounded-full bg-[#e8eaef] dark:bg-background/60">
                <div
                  className="h-full rounded-full bg-gradient-to-r from-[#b8aeff] via-[var(--auth-accent)] to-[#4f3fe0] transition-all duration-500"
                  style={{ width: `${hasSub ? remainingPercent : 0}%` }}
                />
              </div>
              <div className="mt-1.5 text-right text-[11px] font-medium text-[#8b93a0]">
                到期时间：{expireDateText}
              </div>
            </div>
          </section>

          {/* Details & Information Card */}
          <section className="relative overflow-hidden rounded-[1.15rem] border border-[#eceef1] bg-gradient-to-b from-white to-[#f6f7fa] p-4 shadow-[0_4px_16px_rgba(15,23,42,0.03)] dark:border-border dark:from-card dark:to-muted/60">
            {/* Soft decorative glow */}
            <div
              aria-hidden
              className="pointer-events-none absolute -bottom-6 -left-6 h-28 w-28 rounded-full bg-[var(--auth-accent)]/8 blur-xl"
            />

            {/* Header row */}
            <div className="flex items-center justify-between gap-2 mb-2">
              <div className="flex items-center gap-1.5">
                <span className="size-2 rounded-full bg-[var(--auth-accent)]" />
                <span className="text-[13px] font-bold tracking-tight text-[#1a1d21] dark:text-foreground">
                  服务与设置
                </span>
              </div>
              <span className="rounded-full bg-[var(--auth-accent)]/10 px-2 py-0.5 text-[11px] font-semibold text-[var(--auth-accent)]">
                {hasSub ? "正常运行" : "暂未连接"}
              </span>
            </div>

            {/* Details list */}
            <div className="flex flex-col divide-y divide-[#f1f2f4] dark:divide-border/60">
              <div className="flex items-center justify-between gap-2 py-2">
                <div className="flex shrink-0 items-center gap-2 whitespace-nowrap text-[#1a1d21] dark:text-foreground">
                  <span className="text-[#8b93a0]">
                    <Icons.Server />
                  </span>
                  <span className="text-[13px] font-medium">可用节点</span>
                </div>
                <div className="flex items-center gap-2">
                  <span className="text-[12px] font-semibold text-[#1a1d21] dark:text-foreground">
                    {nodes.length > 0 ? `${nodes.length} 个节点` : "暂无节点"}
                  </span>
                  <button
                    type="button"
                    onClick={() => void handleManualSync()}
                    disabled={isSyncBusy}
                    aria-label="同步订阅"
                    className="inline-flex shrink-0 cursor-pointer items-center gap-1 rounded-full border border-border bg-white px-2.5 py-0.5 text-[11px] font-medium text-[var(--auth-accent)] transition-all hover:bg-muted focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-[var(--auth-accent)]/40 active:scale-95 disabled:opacity-60 dark:bg-card"
                  >
                    <RefreshCw className={cn("size-3", isSyncBusy && "animate-spin")} />
                    <span>{isSyncBusy ? "同步中…" : "同步订阅"}</span>
                  </button>
                </div>
              </div>

              <div className="py-2">
                <div className="flex items-center justify-between gap-2">
                  <div className="flex shrink-0 items-center gap-2 whitespace-nowrap text-[#1a1d21] dark:text-foreground">
                    <Zap className="size-4 text-[#8b93a0]" />
                    <span className="text-[13px] font-medium">启动时自动连接</span>
                  </div>
                  <Switch
                    size="sm"
                    checked={Boolean(settings?.autoConnect)}
                    disabled={!settings || savingSettings}
                    onCheckedChange={(checked) => void handleUpdateSettings({ autoConnect: checked })}
                    aria-label="启动时自动连接"
                  />
                </div>
                {settings?.autoConnect ? (
                  <div className="mt-2 grid grid-cols-3 gap-1.5">
                    {modeOptions.map((opt) => {
                      const selected = settings.autoConnectMode === opt.id
                      return (
                        <button
                          key={opt.id}
                          type="button"
                          disabled={savingSettings}
                          onClick={() => void handleUpdateSettings({ autoConnectMode: opt.id })}
                          className={cn(
                            "cursor-pointer rounded-lg py-1 text-center text-[11px] font-semibold transition-all",
                            selected
                              ? "bg-[var(--auth-accent)]/10 text-[var(--auth-accent)] ring-1 ring-[var(--auth-accent)]/30"
                              : "bg-[#f3f4f6] text-[#6b7280] hover:bg-[#e9ebef] dark:bg-muted/60 dark:text-muted-foreground",
                          )}
                        >
                          {opt.label}
                        </button>
                      )
                    })}
                  </div>
                ) : null}
              </div>

              <div className="flex items-center justify-between gap-2 py-2">
                <div className="flex shrink-0 items-center gap-2 whitespace-nowrap text-[#1a1d21] dark:text-foreground">
                  <Shield className="size-4 text-[#8b93a0]" />
                  <span className="text-[13px] font-medium">特权网卡组件</span>
                </div>
                <div className="flex items-center gap-2">
                  <span
                    className={cn(
                      "inline-flex items-center rounded-full px-2 py-0.5 text-[11px] font-semibold",
                      tunHelperReady
                        ? "bg-emerald-500/10 text-emerald-600 dark:text-emerald-400"
                        : "bg-amber-500/10 text-amber-600 dark:text-amber-400",
                    )}
                  >
                    {tunHelperReady ? "已就绪" : "未安装"}
                  </span>
                  {tunHelperReady ? (
                    <button
                      type="button"
                      onClick={() => void handleUninstallHelper()}
                      disabled={uninstallingHelper || installingHelper}
                      className="inline-flex shrink-0 cursor-pointer items-center rounded-full border border-border bg-white px-2.5 py-0.5 text-[11px] font-medium text-[#6b7280] transition-all hover:bg-muted active:scale-95 disabled:opacity-60 dark:bg-card dark:text-muted-foreground"
                    >
                      {uninstallingHelper ? "卸载中…" : "卸载"}
                    </button>
                  ) : (
                    <button
                      type="button"
                      onClick={() => void handleInstallHelper()}
                      disabled={installingHelper || uninstallingHelper}
                      className="inline-flex shrink-0 cursor-pointer items-center rounded-full border border-border bg-white px-2.5 py-0.5 text-[11px] font-medium text-[var(--auth-accent)] transition-all hover:bg-muted focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-[var(--auth-accent)]/40 active:scale-95 disabled:opacity-60 dark:bg-card"
                    >
                      {installingHelper ? "安装中…" : "安装"}
                    </button>
                  )}
                </div>
              </div>

              <div className="flex items-center justify-between py-2">
                <div className="flex shrink-0 items-center gap-2 whitespace-nowrap text-[#1a1d21] dark:text-foreground">
                  <span className="text-[#8b93a0]">
                    <Icons.Info />
                  </span>
                  <span className="text-[13px] font-medium">客户端版本</span>
                </div>
                <div className="flex items-center gap-2">
                  <span className="text-[12px] font-semibold text-[#1a1d21] dark:text-foreground">
                    {appVersion}
                  </span>
                  {updater && (
                    <button
                      type="button"
                      onClick={() =>
                        updater.availableUpdate
                          ? updater.openUpdateModal()
                          : void handleCheckUpdate()
                      }
                      disabled={updater.isChecking}
                      className={cn(
                        "inline-flex cursor-pointer items-center gap-1 rounded-full border px-2.5 py-0.5 text-[11px] font-medium transition-all active:scale-95 disabled:opacity-60",
                        updater.availableUpdate
                          ? "border-[#118456]/30 bg-[#e9f8f0] text-[#118456] dark:bg-[#12382b] dark:text-[#5dd39e]"
                          : "border-border bg-white text-[var(--auth-accent)] hover:bg-muted dark:bg-card",
                      )}
                    >
                      <RefreshCw className={cn("size-3", updater.isChecking && "animate-spin")} />
                      <span>
                        {updater.isChecking
                          ? "检测中…"
                          : updater.availableUpdate
                            ? `更新到 v${updater.availableUpdate.version}`
                            : "检查更新"}
                      </span>
                    </button>
                  )}
                </div>
              </div>
            </div>
          </section>
        </div>

        {/* Bottom Single Logout Button */}
        <div className="mx-auto mt-auto w-full max-w-[340px] pt-4">
          <button
            type="button"
            onClick={() => void handleLogout()}
            disabled={authLoading}
            className="flex h-11 w-full cursor-pointer items-center justify-center gap-2 rounded-full bg-[#fce8e8] text-[14px] font-bold text-[#e11d48] transition-all hover:bg-[#fbd5d5] active:scale-[0.98] disabled:opacity-60 dark:bg-rose-950/40 dark:text-rose-400 dark:hover:bg-rose-950/60"
          >
            <Icons.LogOut />
            <span>{authLoading ? "退出中…" : "退出当前账号"}</span>
          </button>
        </div>
      </div>
    </div>
  )
}
