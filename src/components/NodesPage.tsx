import { useCallback, useEffect, useMemo, useRef, useState } from "react"
import { useNavigate } from "react-router-dom"
import { Activity, ArrowUpDown, Check, Gauge } from "lucide-react"
import { useAlert } from "@/contexts/AlertContext"
import { useEngine } from "@/contexts/EngineContext"
import { useSubs } from "@/contexts/SubsContext"
import type { NodeInfo } from "@/lib/ipc"
import MobileTopBar, { topBarIconBtnClass } from "@/components/MobileTopBar"
import NodeFlag from "@/components/NodeFlag"
import { getAllNodeLatencies, setNodeLatency } from "@/lib/node-latency"
import { nodeKey } from "@/lib/node-selection"
import { getNodeLatencyTone } from "@/lib/node-latency-tone"
import { testNodesLatencyBatch } from "@/lib/node-speed-test"
import { cn } from "@/lib/utils"

type SortBy = "name" | "latency" | "protocol"

/** Latency map keyed by stable node id: undefined = unknown, 0 while testing, >0 ms, -1 timeout. */
type LatencyMap = Record<string, number | undefined>

function sortLabel(sortBy: SortBy): string {
  switch (sortBy) {
    case "latency":
      return "按延迟排序"
    case "protocol":
      return "按协议排序"
    default:
      return "按名称排序"
  }
}

function nextSort(sortBy: SortBy): SortBy {
  if (sortBy === "name") return "latency"
  if (sortBy === "latency") return "protocol"
  return "name"
}

function formatProtocolLabel(node: Pick<NodeInfo, "protocol" | "transport">): string {
  const protocol = node.protocol.trim()
  if (!protocol) return ""
  const transport = node.transport?.trim()
  if (!transport || transport.toLowerCase() === protocol.toLowerCase()) {
    return protocol
  }
  return `${protocol}-${transport}`
}

export default function NodesPage() {
  const navigate = useNavigate()
  const { nodes, syncing } = useSubs()
  const { engine, selectNode } = useEngine()
  const { showError, showErrorFromUnknown } = useAlert()
  const [sortBy, setSortBy] = useState<SortBy>("name")
  const [selecting, setSelecting] = useState(false)
  const [testing, setTesting] = useState(false)
  const [latencies, setLatencies] = useState<LatencyMap>(() => {
    const map: LatencyMap = {}
    for (const [key, ms] of getAllNodeLatencies()) {
      map[key] = ms
    }
    return map
  })

  // Match by stable id: the provider rewrites node names on every sync, so a
  // tag comparison would show the user's own selection as unselected.
  const selectedId = engine.selectedNodeId ?? ""
  const selectedTag = engine.selectedNode ?? ""
  const busy = engine.state === "starting" || engine.state === "stopping" || selecting

  /** Id first; tag only for selections stored before ids existed. */
  const isNodeSelected = (node: NodeInfo) =>
    selectedId && node.id ? node.id === selectedId : !selectedId && node.tag === selectedTag

  // Guard against stale writes from an in-flight speed test after the page
  // unmounts (e.g. user navigates away mid-test).
  const cancelledRef = useRef(false)
  useEffect(() => {
    return () => {
      cancelledRef.current = true
    }
  }, [])

  const sortedNodes = useMemo(() => {
    return [...nodes].sort((a, b) => {
      if (sortBy === "latency") {
        const pa = latencies[nodeKey(a)] ?? latencies[a.tag]
        const pb = latencies[nodeKey(b)] ?? latencies[b.tag]
        // Measured ok first (low→high), then unknown, then timeout at end.
        const rank = (v: number | undefined) => {
          if (v === undefined || v === 0) return 1_000_000
          if (v < 0) return 2_000_000
          return v
        }
        const d = rank(pa) - rank(pb)
        if (d !== 0) return d
        return a.name.localeCompare(b.name, "zh-CN")
      }
      if (sortBy === "protocol") {
        return (
          formatProtocolLabel(a).localeCompare(formatProtocolLabel(b), "zh-CN") ||
          a.name.localeCompare(b.name, "zh-CN")
        )
      }
      return a.name.localeCompare(b.name, "zh-CN")
    })
  }, [nodes, sortBy, latencies])

  const handleSelect = async (node: NodeInfo) => {
    if (busy || testing || isNodeSelected(node)) return
    if (node.compatible === false) {
      showError(node.incompatibleReason || "当前内核不支持该节点协议或传输方式", "节点不兼容")
      return
    }
    setSelecting(true)
    try {
      await selectNode(node.tag, node.id)
    } finally {
      setSelecting(false)
    }
  }

  const handleSpeedTest = useCallback(async () => {
    if (testing || nodes.length === 0) return
    const targetIds = nodes.map((n) => nodeKey(n)).filter(Boolean)
    if (targetIds.length === 0) {
      showError("当前没有可测速的节点", "无法测速")
      return
    }

    setTesting(true)
    const previousLatencies = latencies
    setLatencies((prev) => {
      const next: LatencyMap = { ...prev }
      for (const id of targetIds) next[id] = 0
      return next
    })

    try {
      await testNodesLatencyBatch(targetIds, (key, ms) => {
        if (cancelledRef.current) return
        setNodeLatency(key, ms)
        setLatencies((prev) => ({ ...prev, [key]: ms }))
      })
      if (cancelledRef.current) return
      // After a full run, switch to latency sort so results are easy to scan.
      setSortBy("latency")
    } catch (err) {
      if (!cancelledRef.current) {
        setLatencies(previousLatencies)
        showErrorFromUnknown(err, "测速过程中出现错误，请重试", "测速失败")
      }
    } finally {
      if (!cancelledRef.current) setTesting(false)
    }
  }, [testing, nodes, latencies, showError, showErrorFromUnknown])

  return (
    <div className="flex h-full w-full flex-col overflow-hidden bg-white animate-fade-in dark:bg-background">
      <MobileTopBar
        onBack={() => navigate("/")}
        title="选择节点"
        right={
          <>
            <button
              type="button"
              onClick={() => void handleSpeedTest()}
              disabled={testing || nodes.length === 0 || busy}
              className={cn(topBarIconBtnClass, "disabled:opacity-50")}
              aria-label="延迟测速"
              title="延迟测速"
            >
              <Activity className={cn("size-[18px]", testing && "animate-pulse")} />
            </button>
            <button
              type="button"
              onClick={() => setSortBy((prev) => nextSort(prev))}
              className={cn(
                topBarIconBtnClass,
                sortBy !== "name" &&
                  "bg-[var(--auth-accent)]/10 text-[var(--auth-accent)] hover:bg-[var(--auth-accent)]/15 hover:text-[var(--auth-accent)]",
              )}
              aria-label="排序"
              title={`当前：${sortLabel(sortBy)} · 点击切换`}
            >
              {sortBy === "latency" ? (
                <Gauge className="size-[18px]" />
              ) : (
                <ArrowUpDown className="size-[18px]" />
              )}
            </button>
          </>
        }
      />

      <div className="min-h-0 flex-1 overflow-y-auto no-scrollbar px-5 pb-8 pt-1">
        <div className="mb-2.5 flex items-center justify-between px-0.5">
          <p className="text-xs font-semibold text-[#9aa0a6]">
            {nodes.length > 0 ? `${nodes.length} 个节点` : "节点列表"}
          </p>
          <p className="text-[11px] font-medium text-[#b0b8c4]">
            {testing ? "测速中…" : syncing ? "同步中…" : sortLabel(sortBy)}
          </p>
        </div>

        {sortedNodes.length > 0 ? (
          <section className="flex flex-col gap-3">
            {sortedNodes.map((node) => {
              const isSelected = isNodeSelected(node)
              const incompatible = node.compatible === false
              const ping = latencies[nodeKey(node)] ?? latencies[node.tag]
              const protocolLabel = formatProtocolLabel(node)
              const subtitleTitle = incompatible
                ? node.incompatibleReason || "当前内核不支持该节点"
                : [protocolLabel.toUpperCase(), node.server]
                    .filter(Boolean)
                    .join(" · ")
              return (
                <button
                  type="button"
                  key={nodeKey(node)}
                  disabled={busy || testing}
                  onClick={() => void handleSelect(node)}
                  className={cn(
                    "flex h-16 w-full items-center gap-3 rounded-[1.15rem] px-4 text-left transition-colors",
                    "disabled:cursor-wait disabled:opacity-70",
                    incompatible
                      ? "bg-[#f4f4f5] opacity-65 hover:bg-[#ececef] dark:bg-muted/60"
                      : isSelected
                        ? "bg-[var(--auth-accent)]/10 ring-1 ring-[var(--auth-accent)]/30 dark:bg-[var(--auth-accent)]/15"
                        : "bg-[#f1f2f4] hover:bg-[#e8eaed] dark:bg-muted dark:hover:bg-muted/80",
                  )}
                >
                  <NodeFlag
                    name={node.name}
                    className="flex w-8 shrink-0 items-center justify-center text-center text-2xl leading-none select-none"
                  />

                  <div className="min-w-0 flex-1">
                    <div className="flex items-center gap-1.5">
                      <p
                        className={cn(
                          "truncate text-[15px] font-semibold tracking-tight",
                          "text-[#1a1d21] dark:text-foreground",
                        )}
                        title={node.name}
                      >
                        {node.name}
                      </p>
                      {incompatible ? (
                        <span className="shrink-0 rounded-md bg-amber-500/15 px-1.5 py-0.5 text-[10px] font-semibold text-amber-700 dark:text-amber-400">
                          不兼容
                        </span>
                      ) : null}
                    </div>
                    {incompatible ? (
                      <p
                        className="mt-0.5 truncate text-[11px] font-medium text-amber-700/90 dark:text-amber-400/90"
                        title={subtitleTitle}
                      >
                        {node.incompatibleReason || "当前内核不支持该节点"}
                      </p>
                    ) : protocolLabel || node.server ? (
                      <p
                        className="mt-0.5 flex min-w-0 items-center gap-1 text-[11px] font-medium text-[#9aa0a6]"
                        title={subtitleTitle}
                      >
                        {protocolLabel ? (
                          <span className="shrink-0 font-semibold uppercase text-[var(--auth-accent)]">
                            {protocolLabel}
                          </span>
                        ) : null}
                        {protocolLabel && node.server ? <span aria-hidden="true">·</span> : null}
                        {node.server ? <span className="truncate">{node.server}</span> : null}
                      </p>
                    ) : null}
                  </div>

                  {/* Fixed-width slot so latency always occupies the same place */}
                  <span className="flex w-[3.75rem] shrink-0 items-center justify-end gap-1 font-mono text-xs font-bold tabular-nums">
                    <LatencyBadge testing={testing} ping={ping} />
                  </span>

                  <div
                    className={cn(
                      "flex size-5 shrink-0 items-center justify-center rounded-full transition-all",
                      isSelected
                        ? "bg-[var(--auth-accent)] text-white shadow-[0_1px_3px_rgba(108,92,255,0.35)]"
                        : "bg-transparent",
                    )}
                    aria-hidden
                  >
                    {isSelected ? <Check className="size-3 stroke-[3]" /> : null}
                  </div>
                </button>
              )
            })}
          </section>
        ) : (
          <section className="flex flex-col items-center justify-center rounded-[1.25rem] bg-[#f1f2f4] px-6 py-16 dark:bg-muted">
            <div className="flex size-12 items-center justify-center rounded-2xl bg-white text-[#b0b8c4] shadow-[0_1px_2px_rgba(15,23,42,0.04)] dark:bg-card">
              <Activity className="size-5" />
            </div>
            <p className="mt-4 text-sm font-semibold text-[#6b7280]">
              {syncing ? "订阅同步中" : "暂无节点"}
            </p>
            <p className="mt-1 text-center text-xs font-medium text-[#9aa0a6]">
              {syncing ? "请稍候，节点列表即将出现" : "订阅同步后将显示可用节点"}
            </p>
          </section>
        )}
      </div>
    </div>
  )
}

function LatencyBadge({
  testing,
  ping,
}: {
  testing: boolean
  ping: number | undefined
}) {
  // Always render a single-line placeholder so the column width stays stable.
  if (testing && (ping === undefined || ping === 0)) {
    return <span className="animate-pulse text-[#9aa0a6]">-- ms</span>
  }
  if (ping === undefined || ping === 0) {
    return <span className="text-[#b0b8c4]">-- ms</span>
  }
  if (ping < 0) {
    return <span className="text-destructive">超时</span>
  }
  const tone = getNodeLatencyTone(ping)
  return (
    <span className="inline-flex items-center gap-1">
      <span className={cn("size-1.5 shrink-0 rounded-full", tone.dot)} />
      <span className={tone.text}>{ping}ms</span>
    </span>
  )
}
