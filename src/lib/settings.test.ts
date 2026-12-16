import { describe, expect, it } from "vitest";
import type { AppSettings, AppSettingsUpdate, AutoConnectMode } from "./ipc";

describe("settings data contracts", () => {
  it("verifies default AppSettings fields without removed autostart fields", () => {
    const defaultSettings: AppSettings = {
      autoConnect: false,
      autoConnectMode: "last",
      lastCaptureMode: null,
    };

    expect(defaultSettings.autoConnect).toBe(false);
    expect(defaultSettings.autoConnectMode).toBe("last");
    expect(defaultSettings.lastCaptureMode).toBeNull();
    expect("autostart" in defaultSettings).toBe(false);
    expect("silentStart" in defaultSettings).toBe(false);
  });

  it("handles autoConnectMode values properly", () => {
    const modes: AutoConnectMode[] = ["last", "system", "tun"];
    expect(modes).toContain("last");
    expect(modes).toContain("system");
    expect(modes).toContain("tun");
  });

  it("safely accepts partial update payloads", () => {
    const base: AppSettings = {
      autoConnect: false,
      autoConnectMode: "last",
      lastCaptureMode: "system",
    };

    const patch: AppSettingsUpdate = {
      autoConnect: true,
      autoConnectMode: "tun",
    };

    const updated: AppSettings = {
      ...base,
      ...patch,
    };

    expect(updated.autoConnect).toBe(true);
    expect(updated.autoConnectMode).toBe("tun");
    expect(updated.lastCaptureMode).toBe("system");
  });
});
