import { useCallback, useEffect, useState } from "react"
import { useNavigate } from "react-router-dom"
import { getVersion } from "@tauri-apps/api/app"
import { Cpu, Info, LogOut, RefreshCw, Server, Shield, Zap } from "lucide-react"
import { useAlert } from "@/contexts/AlertContext"
import { useAuth } from "@/contexts/AuthContext"
import { useEngine } from "@/contexts/EngineContext"
import { useSubs } from "@/contexts/SubsContext"
import { useUpdateOptional } from "@/components/ForceUpdateGate"
import MobileTopBar from "@/components/MobileTopBar"
import { Switch } from "@/components/ui/switch"
import { APP_VERSION, formatAppVersionLabel } from "@/lib/app-version"
import {
  engineProbeTun,
  engineUninstallHelper,
  kernelGetStatus,
  onKernelStatusChanged,
  onSettingsChanged,
  settingsGet,
  settingsSet,
  type AppSettings,
  type AutoConnectMode,
  type KernelStatusInfo,
} from "@/lib/ipc"
import { cn } from "@/lib/utils"

const MODE_OPTIONS: { id: AutoConnectMode; label: string }[] = [
  { id: "last", label: "上次使用" },
  { id: "system", label: "系统代理" },
  { id: "tun", label: "虚拟网卡" },
]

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
  const [uninstallingHelper, setUninstallingHelper] = useState(false)
  const [kernelStatus, setKernelStatus] = useState<KernelStatusInfo | null>(null)

  useEffect(() => {
    let cancelled = false
    let unlisten: (() => void) | undefined
    void kernelGetStatus().then(
      (info) => {
        if (!cancelled) setKernelStatus(info)
      },
      () => {},
    )
    void onKernelStatusChanged((list) => {
      if (!cancelled) setKernelStatus(list.find((k) => k.active) ?? list[0] ?? null)
    }).then((fn) => {
      unlisten = fn
    })
    return () => {
      cancelled = true
      unlisten?.()
    }
  }, [])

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

  const handleUninstallHelper = async () => {
    const ok = await showConfirm({
      title: "卸载虚拟网卡组件",
      message:
        "将卸载虚拟网卡特权组件：\n• macOS：SMJobBless Helper\n• Windows：TUN 系统服务\n• Linux：pkexec Helper + polkit\n\n卸载后需重新开启虚拟网卡才会再次安装。",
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

  const emailUser = user?.email ?? "User"
  const displayName = emailUser.split("@")[0]

  const sub =
    (activeId && subscriptions.find((s) => s.id === activeId)) || subscriptions[0] || null
  const hasSub = Boolean(sub)

  const activeAutoModeLabel =
    MODE_OPTIONS.find((opt) => opt.id === settings?.autoConnectMode)?.label ?? "上次使用"

  const handleManualSync = async () => {
    if (syncing) return
    await syncSubscriptions({ force: true, interactive: true })
  }

  const handleCheckUpdate = async () => {
    if (!updater || updater.isChecking) return
    try {
      const update = await updater.checkForUpdate({ interactive: true })
      showToast(
        update
          ? { message: `发现新版本 v${update.version}，点击更新按钮安装`, kind: "success" }
          : { message: `当前已是最新版本 (${appVersion})`, kind: "info" },
      )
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
    <div className="flex h-full min-h-0 w-full flex-1 flex-col overflow-hidden bg-[#f5f7fa] animate-fade-in dark:bg-background">
      <MobileTopBar onBack={() => navigate("/")} title="个人中心" />

      <div className="flex min-h-0 flex-1 flex-col gap-4 overflow-y-auto px-4 pb-5 pt-3">
        {/* Account Card */}
        <section className="flex items-center gap-3.5 rounded-2xl border border-slate-200/80 bg-white px-4 py-3.5 shadow-[0_1px_2px_rgba(15,23,42,0.04)] dark:border-border dark:bg-card">
          <div className="relative size-11 shrink-0">
            <div className="size-11 overflow-hidden rounded-full bg-slate-50 ring-1 ring-slate-200/80 dark:bg-muted dark:ring-border">
              <img src="/avatar.svg" alt="" className="h-full w-full object-cover" />
            </div>
            <span
              className={cn(
                "absolute -bottom-0.5 -right-0.5 size-3 rounded-full ring-2 ring-white dark:ring-card",
                hasSub ? "bg-emerald-500" : "bg-slate-300 dark:bg-slate-600",
              )}
              aria-hidden
            />
          </div>
          <div className="min-w-0 flex-1">
            <h2 className="truncate text-[15px] font-semibold tracking-tight text-slate-900 dark:text-foreground">
              {displayName}
            </h2>
            <p className="mt-0.5 truncate text-[12px] text-slate-400 dark:text-muted-foreground">
              {emailUser}
            </p>
          </div>
          <span
            className={cn(
              "inline-flex shrink-0 items-center rounded-full px-2.5 py-0.5 text-[11px] font-medium",
              hasSub
                ? "bg-emerald-50 text-emerald-700 dark:bg-emerald-500/15 dark:text-emerald-300"
                : "bg-slate-100 text-slate-500 dark:bg-muted dark:text-muted-foreground",
            )}
          >
            {hasSub ? "订阅有效" : "未激活"}
          </span>
        </section>

        {/* Connection & Subscription Group */}
        <section>
          <h3 className="mb-1.5 px-1.5 text-[11px] font-medium tracking-wide text-slate-400 dark:text-muted-foreground">
            连接与订阅
          </h3>
          <div className="divide-y divide-slate-100 overflow-hidden rounded-2xl border border-slate-200/80 bg-white shadow-[0_1px_2px_rgba(15,23,42,0.03)] dark:divide-border/70 dark:border-border dark:bg-card">
            {/* Nodes Sync Row */}
            <div className="flex items-center gap-3 px-3.5 py-3">
              <div className="flex size-8 shrink-0 items-center justify-center rounded-xl bg-emerald-500/10 text-emerald-600 dark:text-emerald-400">
                <Server className="size-4" strokeWidth={1.9} />
              </div>
              <div className="min-w-0 flex-1">
                <div className="text-[13.5px] font-medium text-slate-900 dark:text-foreground">
                  节点订阅
                </div>
                <div className="text-[11.5px] text-slate-400 dark:text-muted-foreground">
                  {nodes.length > 0 ? `${nodes.length} 个可用节点` : "暂无可用节点"}
                </div>
              </div>
              <button
                type="button"
                onClick={() => void handleManualSync()}
                disabled={isSyncBusy}
                aria-label="同步订阅"
                className="inline-flex h-7 shrink-0 cursor-pointer items-center gap-1 rounded-lg bg-emerald-50 px-2.5 text-[12px] font-medium text-emerald-700 transition-colors hover:bg-emerald-100/80 active:scale-[0.97] disabled:opacity-60 dark:bg-emerald-500/15 dark:text-emerald-300 dark:hover:bg-emerald-500/25"
              >
                <RefreshCw className={cn("size-3.5", isSyncBusy && "animate-spin")} />
                <span>{isSyncBusy ? "同步中" : "同步"}</span>
              </button>
            </div>

            {/* Auto-connect Row */}
            <div className="px-3.5 py-3">
              <div className="flex items-center gap-3">
                <div className="flex size-8 shrink-0 items-center justify-center rounded-xl bg-sky-500/10 text-sky-600 dark:text-sky-400">
                  <Zap className="size-4" strokeWidth={1.9} />
                </div>
                <div className="min-w-0 flex-1">
                  <div className="text-[13.5px] font-medium text-slate-900 dark:text-foreground">
                    启动时自动连接
                  </div>
                  <div className="text-[11.5px] text-slate-400 dark:text-muted-foreground">
                    {settings?.autoConnect ? `默认模式：${activeAutoModeLabel}` : "启动后手动连接"}
                  </div>
                </div>
                <Switch
                  size="sm"
                  checked={Boolean(settings?.autoConnect)}
                  disabled={!settings || savingSettings}
                  onCheckedChange={(checked) => void handleUpdateSettings({ autoConnect: checked })}
                  aria-label="启动时自动连接"
                  className={cn(
                    "focus-visible:ring-emerald-500/30",
                    settings?.autoConnect ? "bg-emerald-500" : "bg-slate-200 dark:bg-slate-700",
                  )}
                />
              </div>

              {settings?.autoConnect ? (
                <div className="mt-2.5 grid grid-cols-3 gap-0.5 rounded-xl bg-slate-100 p-0.5 dark:bg-muted/70">
                  {MODE_OPTIONS.map((opt) => {
                    const selected = settings.autoConnectMode === opt.id
                    return (
                      <button
                        key={opt.id}
                        type="button"
                        disabled={savingSettings}
                        onClick={() => void handleUpdateSettings({ autoConnectMode: opt.id })}
                        className={cn(
                          "cursor-pointer rounded-[10px] py-1.5 text-center text-[12px] font-medium transition-all",
                          selected
                            ? "bg-white text-slate-900 shadow-xs dark:bg-card dark:text-foreground"
                            : "text-slate-500 hover:text-slate-700 dark:text-muted-foreground dark:hover:text-foreground",
                        )}
                      >
                        {opt.label}
                      </button>
                    )
                  })}
                </div>
              ) : null}
            </div>
          </div>
        </section>

        {/* System & Kernel Group */}
        <section>
          <h3 className="mb-1.5 px-1.5 text-[11px] font-medium tracking-wide text-slate-400 dark:text-muted-foreground">
            系统与内核
          </h3>
          <div className="divide-y divide-slate-100 overflow-hidden rounded-2xl border border-slate-200/80 bg-white shadow-[0_1px_2px_rgba(15,23,42,0.03)] dark:divide-border/70 dark:border-border dark:bg-card">
            {/* Kernel Status Row */}
            <div className="flex items-center gap-3 px-3.5 py-3">
              <div className="flex size-8 shrink-0 items-center justify-center rounded-xl bg-teal-500/10 text-teal-600 dark:text-teal-400">
                <Cpu className="size-4" strokeWidth={1.9} />
              </div>
              <div className="min-w-0 flex-1">
                <div className="text-[13.5px] font-medium text-slate-900 dark:text-foreground">
                  代理内核
                </div>
                <div className="truncate font-mono text-[11.5px] text-slate-400 dark:text-muted-foreground">
                  {kernelStatus?.displayName ?? "sing-box"}
                  {kernelStatus?.version ? ` ${kernelStatus.version}` : ""}
                </div>
              </div>
              <div className="flex shrink-0 items-center gap-1.5">
                <span
                  className={cn(
                    "size-1.5 rounded-full",
                    kernelStatus?.installed ? "bg-emerald-500" : "bg-amber-500",
                  )}
                  aria-hidden
                />
                <span
                  className={cn(
                    "text-[12px] font-medium",
                    kernelStatus?.installed
                      ? "text-emerald-600 dark:text-emerald-400"
                      : "text-amber-600 dark:text-amber-400",
                  )}
                >
                  {kernelStatus?.installed ? "已就绪" : "未下载"}
                </span>
              </div>
            </div>

            {/* Privileged TUN Helper Row */}
            <div className="flex items-center gap-3 px-3.5 py-3">
              <div className="flex size-8 shrink-0 items-center justify-center rounded-xl bg-slate-100 text-slate-600 dark:bg-muted dark:text-slate-300">
                <Shield className="size-4" strokeWidth={1.9} />
              </div>
              <div className="min-w-0 flex-1">
                <div className="text-[13.5px] font-medium text-slate-900 dark:text-foreground">
                  虚拟网卡组件
                </div>
                <div className="text-[11.5px] text-slate-400 dark:text-muted-foreground">
                  {tunHelperReady ? "系统特权服务已就绪" : "尚未安装"}
                </div>
              </div>
              {tunHelperReady ? (
                <button
                  type="button"
                  onClick={() => void handleUninstallHelper()}
                  disabled={uninstallingHelper}
                  className="shrink-0 cursor-pointer rounded-lg px-2.5 py-1 text-[12px] font-medium text-slate-500 transition-colors hover:bg-rose-50 hover:text-rose-600 active:scale-[0.97] disabled:opacity-60 dark:text-muted-foreground dark:hover:bg-rose-950/40 dark:hover:text-rose-400"
                >
                  {uninstallingHelper ? "卸载中…" : "卸载"}
                </button>
              ) : (
                <div className="flex shrink-0 items-center gap-1.5">
                  <span className="size-1.5 rounded-full bg-amber-500" aria-hidden />
                  <span className="text-[12px] font-medium text-amber-600 dark:text-amber-400">
                    未安装
                  </span>
                </div>
              )}
            </div>

            {/* App Version Row */}
            <div className="flex items-center gap-3 px-3.5 py-3">
              <div className="flex size-8 shrink-0 items-center justify-center rounded-xl bg-slate-100 text-slate-600 dark:bg-muted dark:text-slate-300">
                <Info className="size-4" strokeWidth={1.9} />
              </div>
              <div className="min-w-0 flex-1">
                <div className="text-[13.5px] font-medium text-slate-900 dark:text-foreground">
                  客户端版本
                </div>
                <div className="font-mono text-[11.5px] text-slate-400 dark:text-muted-foreground">
                  {appVersion}
                </div>
              </div>
              {updater ? (
                <button
                  type="button"
                  onClick={() =>
                    updater.availableUpdate ? updater.openUpdateModal() : void handleCheckUpdate()
                  }
                  disabled={updater.isChecking}
                  className={cn(
                    "inline-flex h-7 shrink-0 cursor-pointer items-center gap-1 rounded-lg px-2.5 text-[12px] font-medium transition-colors active:scale-[0.97] disabled:opacity-60",
                    updater.availableUpdate
                      ? "bg-emerald-500 text-white hover:bg-emerald-600"
                      : "bg-slate-100 text-slate-700 hover:bg-slate-200/80 dark:bg-muted dark:text-foreground dark:hover:bg-muted/80",
                  )}
                >
                  {updater.isChecking ? (
                    <RefreshCw className="size-3.5 animate-spin" />
                  ) : null}
                  <span>
                    {updater.isChecking
                      ? "检查中"
                      : updater.availableUpdate
                        ? `更新 v${updater.availableUpdate.version}`
                        : "检查更新"}
                  </span>
                </button>
              ) : null}
            </div>
          </div>
        </section>

        {/* Logout Action Card */}
        <div className="mt-auto pt-2">
          <button
            type="button"
            onClick={() => void handleLogout()}
            disabled={authLoading}
            className="flex h-11 w-full cursor-pointer items-center justify-center gap-2 rounded-2xl border border-slate-200/80 bg-white text-[13.5px] font-semibold text-rose-600 shadow-[0_1px_2px_rgba(15,23,42,0.03)] transition-all hover:border-rose-200 hover:bg-rose-50/70 active:scale-[0.99] disabled:opacity-60 dark:border-border dark:bg-card dark:text-rose-400 dark:hover:border-rose-900/60 dark:hover:bg-rose-950/30"
          >
            <LogOut className="size-4" strokeWidth={2} />
            <span>{authLoading ? "退出中…" : "退出当前账号"}</span>
          </button>
        </div>
      </div>
    </div>
  )
}
