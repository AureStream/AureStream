import { beforeEach, describe, expect, it, vi } from "vitest"
import {
  NODE_SPEED_TEST_TIMEOUT_SEC,
  testNodesLatencyBatch,
} from "./node-speed-test"

const invokeMock = vi.fn()

vi.mock("@tauri-apps/api/core", () => ({
  invoke: (...args: unknown[]) => invokeMock(...args),
}))

describe("node speed test via ping_nodes", () => {
  beforeEach(() => {
    invokeMock.mockReset()
  })

  it("calls ping_nodes once with deduplicated nodeIds and default timeoutSec", async () => {
    invokeMock.mockResolvedValue([
      { nodeId: "id-1", success: true, delayMs: 42 },
      { nodeId: "id-2", success: false, delayMs: -1, error: "timeout" },
    ])

    const seen: Record<string, number> = {}
    const map = await testNodesLatencyBatch(
      ["id-1", " ", "id-2", "id-1"],
      (nodeId, ms) => {
        seen[nodeId] = ms
      },
    )

    expect(invokeMock).toHaveBeenCalledTimes(1)
    expect(invokeMock).toHaveBeenCalledWith("ping_nodes", {
      nodeIds: ["id-1", "id-2"],
      timeoutSec: NODE_SPEED_TEST_TIMEOUT_SEC,
    })
    expect(seen).toEqual({ "id-1": 42, "id-2": -1 })
    expect(map).toEqual({ "id-1": 42, "id-2": -1 })
  })

  it("skips invoke when nodeIds is empty", async () => {
    const onResult = vi.fn()
    const map = await testNodesLatencyBatch(["", "  "], onResult)
    expect(map).toEqual({})
    expect(onResult).not.toHaveBeenCalled()
    expect(invokeMock).not.toHaveBeenCalled()
  })

  it("maps failed items to -1 and clamps 0ms success to 1ms", async () => {
    invokeMock.mockResolvedValue([
      { nodeId: "id-fast", success: true, delayMs: 0 },
      { nodeId: "id-fail", success: false, delayMs: 50, error: "bad_status" },
    ])

    const map = await testNodesLatencyBatch(
      ["id-fast", "id-fail"],
      () => {},
      { timeoutSec: 10 },
    )

    expect(invokeMock).toHaveBeenCalledWith("ping_nodes", {
      nodeIds: ["id-fast", "id-fail"],
      timeoutSec: 10,
    })
    expect(map).toEqual({ "id-fast": 1, "id-fail": -1 })
  })

  it("propagates backend errors such as connected state rejection", async () => {
    invokeMock.mockRejectedValue("请先断开连接后再测速")
    await expect(
      testNodesLatencyBatch(["id-1"], () => {}),
    ).rejects.toBe("请先断开连接后再测速")
  })

  it("chunks more than 5 nodes into batches of 5 and reports progressively", async () => {
    invokeMock
      .mockResolvedValueOnce([
        { nodeId: "n1", success: true, delayMs: 10 },
        { nodeId: "n2", success: true, delayMs: 20 },
        { nodeId: "n3", success: true, delayMs: 30 },
        { nodeId: "n4", success: true, delayMs: 40 },
        { nodeId: "n5", success: true, delayMs: 50 },
      ])
      .mockResolvedValueOnce([{ nodeId: "n6", success: true, delayMs: 60 }])

    const reported: string[] = []
    const map = await testNodesLatencyBatch(
      ["n1", "n2", "n3", "n4", "n5", "n6"],
      (id) => reported.push(id),
    )

    expect(invokeMock).toHaveBeenCalledTimes(2)
    expect(invokeMock).toHaveBeenNthCalledWith(1, "ping_nodes", {
      nodeIds: ["n1", "n2", "n3", "n4", "n5"],
      timeoutSec: NODE_SPEED_TEST_TIMEOUT_SEC,
    })
    expect(invokeMock).toHaveBeenNthCalledWith(2, "ping_nodes", {
      nodeIds: ["n6"],
      timeoutSec: NODE_SPEED_TEST_TIMEOUT_SEC,
    })
    expect(reported).toEqual(["n1", "n2", "n3", "n4", "n5", "n6"])
    expect(map.n6).toBe(60)
  })
})
