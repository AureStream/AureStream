import { isTauri } from "@tauri-apps/api/core"
import { getCurrentWindow } from "@tauri-apps/api/window"
import { Minus, X } from "lucide-react"
import { useAlert } from "@/contexts/AlertContext"
import { useEngine } from "@/contexts/EngineContext"

export default function WindowTitleBar() {
  const { showErrorFromUnknown } = useAlert()
  const { engine } = useEngine()
  if (!isTauri()) return null

  const appWindow = getCurrentWindow()
  const isConnected = engine.state === "running"

  const minimize = async () => {
    try {
      await appWindow.minimize()
      // Some Wayland compositors acknowledge minimize without hiding the window.
      if (!(await appWindow.isMinimized())) await appWindow.hide()
    } catch (err) {
      showErrorFromUnknown(err, "最小化窗口失败")
    }
  }

  return (
    <div
      data-tauri-drag-region
      className="flex h-8 shrink-0 select-none items-center justify-between border-b border-[#eceef1] bg-white px-3 text-[#1a1d21] dark:border-border dark:bg-background dark:text-foreground"
    >
      <div data-tauri-drag-region className="pointer-events-none flex items-center gap-1.5">
        <img
          src={isConnected ? "/logo-connected.png" : "/logo-disconnected.png"}
          alt=""
          className="size-4 rounded-[4px] object-cover transition-opacity duration-200"
          draggable={false}
        />
        <span data-tauri-drag-region className="text-xs font-semibold">
          AureStream
        </span>
      </div>
      <div className="flex h-full items-center gap-1">
        <button
          type="button"
          aria-label="最小化"
          title="最小化"
          onClick={() => void minimize()}
          className="flex h-7 w-8 cursor-pointer items-center justify-center rounded-md text-[#8b93a0] hover:bg-[#f1f2f4] hover:text-[#1a1d21] focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-[var(--auth-accent)]/40 dark:hover:bg-muted dark:hover:text-foreground"
        >
          <Minus className="size-4" aria-hidden />
        </button>
        <button
          type="button"
          aria-label="关闭窗口"
          title="关闭窗口"
          onClick={() => void appWindow.close().catch((err) => showErrorFromUnknown(err, "关闭窗口失败"))}
          className="flex h-7 w-8 cursor-pointer items-center justify-center rounded-md text-[#8b93a0] hover:bg-[#fce8e8] hover:text-[#e11d48] focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-[var(--auth-accent)]/40"
        >
          <X className="size-4" aria-hidden />
        </button>
      </div>
    </div>
  )
}
