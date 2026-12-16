import { pingNodes, type NodePingResult } from "./ipc"

export const NODE_SPEED_TEST_TIMEOUT_SEC = 3
export const NODE_SPEED_TEST_BATCH_SIZE = 5

function toLatencyMs(result: Pick<NodePingResult, "success" | "delayMs">): number {
  if (!result.success || typeof result.delayMs !== "number" || result.delayMs < 0) {
    return -1
  }
  return Math.max(1, result.delayMs)
}

/**
 * Measure node RTT in progressive batches of 5 (`NODE_SPEED_TEST_BATCH_SIZE`) so UI updates
 * immediately after each batch instead of waiting for all nodes.
 */
export async function testNodesLatencyBatch(
  nodeIds: string[],
  onResult: (nodeId: string, ms: number) => void,
  options?: { timeoutSec?: number },
): Promise<Record<string, number>> {
  const uniqueIds = Array.from(new Set(nodeIds.map((id) => id.trim()).filter(Boolean)))
  if (uniqueIds.length === 0) return {}

  const timeoutSec = options?.timeoutSec ?? NODE_SPEED_TEST_TIMEOUT_SEC
  const map: Record<string, number> = {}

  for (let i = 0; i < uniqueIds.length; i += NODE_SPEED_TEST_BATCH_SIZE) {
    const chunk = uniqueIds.slice(i, i + NODE_SPEED_TEST_BATCH_SIZE)
    const results = await pingNodes(chunk, timeoutSec)
    for (const res of results) {
      const ms = toLatencyMs(res)
      map[res.nodeId] = ms
      onResult(res.nodeId, ms)
    }
  }

  return map
}
