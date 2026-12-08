import { pingNodes, type NodePingResult } from "./ipc"

export const NODE_SPEED_TEST_TIMEOUT_SEC = 5

function toLatencyMs(result: Pick<NodePingResult, "success" | "delayMs">): number {
  if (!result.success || typeof result.delayMs !== "number" || result.delayMs < 0) {
    return -1
  }
  return Math.max(1, result.delayMs)
}

/**
 * Measure real proxy RTT for a list of node IDs in a single `ping_nodes` batch call.
 * Calls `onResult(nodeId, ms)` for each node (`> 0` ms on success, `-1` on failure).
 * Propagates IPC rejections (e.g. when the core is connected) so the caller can alert the user.
 */
export async function testNodesLatencyBatch(
  nodeIds: string[],
  onResult: (nodeId: string, ms: number) => void,
  options?: { timeoutSec?: number },
): Promise<Record<string, number>> {
  const uniqueIds = Array.from(new Set(nodeIds.map((id) => id.trim()).filter(Boolean)))
  if (uniqueIds.length === 0) return {}

  const results = await pingNodes(uniqueIds, options?.timeoutSec ?? NODE_SPEED_TEST_TIMEOUT_SEC)
  const map: Record<string, number> = {}
  for (const res of results) {
    const ms = toLatencyMs(res)
    map[res.nodeId] = ms
    onResult(res.nodeId, ms)
  }
  return map
}
