import { contextBridge, ipcRenderer } from "electron";

function appVersionFromArgs(): string {
  for (const arg of process.argv) {
    if (arg.startsWith("--console-app-version=")) {
      return arg.slice("--console-app-version=".length);
    }
  }
  return "0.2.0";
}

contextBridge.exposeInMainWorld("fastRelayDesktop", {
  isDesktop: true,
  platform: process.platform,
  appVersion: appVersionFromArgs(),
  onOpenCommandPalette: (callback: () => void) => {
    ipcRenderer.removeAllListeners("console:open-palette");
    ipcRenderer.on("console:open-palette", () => callback());
  },
});
