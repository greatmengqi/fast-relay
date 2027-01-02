export interface FastRelayDesktopBridge {
  isDesktop: boolean;
  platform: string;
  appVersion: string;
  onOpenCommandPalette: (callback: () => void) => void;
}

declare global {
  interface Window {
    fastRelayDesktop?: FastRelayDesktopBridge;
  }
}

export function getDesktopBridge(): FastRelayDesktopBridge | null {
  if (typeof window === "undefined") {
    return null;
  }
  return window.fastRelayDesktop ?? null;
}

export function applyDesktopDocumentFlags(): void {
  const bridge = getDesktopBridge();
  if (!bridge) {
    return;
  }
  const root = document.documentElement;
  root.dataset.desktop = "electron";
  root.dataset.platform = bridge.platform;
  root.dataset.appVersion = bridge.appVersion;
}
