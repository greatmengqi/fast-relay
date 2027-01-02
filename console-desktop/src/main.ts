import { app, BrowserWindow, Menu, dialog, protocol } from "electron";
import type { MenuItemConstructorOptions } from "electron";
import fs from "node:fs";
import path from "node:path";
import {
  allowedNavigationFor,
  CONSOLE_SCHEME,
  isAllowedNavigationTarget,
  resolveConsoleDevUrl,
} from "./security";

// The Director address is operator-configurable (it may be another host/port),
// so connect-src intentionally permits http(s)/ws(s) origins. Navigation and
// window.open are restricted to the configured console origin/custom scheme
// below, which bounds the residual risk of this wider connect-src.
const CONTENT_SECURITY_POLICY = [
  "default-src 'self'",
  "script-src 'self'",
  "style-src 'self' 'unsafe-inline'",
  "img-src 'self' data:",
  "font-src 'self' data:",
  "connect-src 'self' fast-relay-console: http: https: ws: wss:",
].join("; ");

protocol.registerSchemesAsPrivileged([
  {
    scheme: CONSOLE_SCHEME,
    privileges: {
      standard: true,
      secure: true,
      supportFetchAPI: true,
      corsEnabled: true,
      stream: true,
    },
  },
]);

function resolveConsoleDistDir(): string {
  if (app.isPackaged) {
    return path.join(process.resourcesPath, "console-web");
  }
  return path.resolve(__dirname, "../../console-web/dist");
}

function contentTypeFor(extension: string): string {
  switch (extension) {
    case ".html":
      return "text/html; charset=utf-8";
    case ".js":
    case ".mjs":
      return "text/javascript; charset=utf-8";
    case ".css":
      return "text/css; charset=utf-8";
    case ".json":
    case ".map":
      return "application/json; charset=utf-8";
    case ".svg":
      return "image/svg+xml";
    case ".png":
      return "image/png";
    case ".jpg":
    case ".jpeg":
      return "image/jpeg";
    case ".webp":
      return "image/webp";
    case ".ico":
      return "image/x-icon";
    case ".woff":
      return "font/woff";
    case ".woff2":
      return "font/woff2";
    default:
      return "application/octet-stream";
  }
}

function registerConsoleProtocol(): void {
  const distDir = resolveConsoleDistDir();
  protocol.handle(CONSOLE_SCHEME, async (request) => {
    const url = new URL(request.url);
    let relative = decodeURIComponent(url.pathname).replace(/^\/+/, "");
    if (relative.startsWith("ui/")) {
      relative = relative.slice(3);
    }
    if (!relative || relative === "ui") {
      relative = "index.html";
    }
    const normalized = path.normalize(relative);
    if (normalized.startsWith("..") || path.isAbsolute(normalized)) {
      return new Response("Not found", { status: 404 });
    }
    let filePath = path.join(distDir, normalized);
    try {
      const stat = await fs.promises.stat(filePath);
      if (stat.isDirectory()) {
        filePath = path.join(filePath, "index.html");
      }
    } catch {
      if (!path.extname(normalized)) {
        filePath = path.join(distDir, "index.html");
      } else {
        return new Response("Not found", { status: 404 });
      }
    }
    try {
      const data = await fs.promises.readFile(filePath);
      return new Response(new Uint8Array(data), {
        status: 200,
        headers: {
          "content-type": contentTypeFor(path.extname(filePath).toLowerCase()),
          "cache-control": "no-cache",
          "content-security-policy": CONTENT_SECURITY_POLICY,
        },
      });
    } catch {
      return new Response("Not found", { status: 404 });
    }
  });
}

function menuTemplate(win: BrowserWindow): MenuItemConstructorOptions[] {
  const isMac = process.platform === "darwin";
  const appMenu: MenuItemConstructorOptions[] = isMac
    ? [
        {
          label: app.name,
          submenu: [
            { role: "about" },
            { type: "separator" },
            { role: "hide" },
            { role: "hideOthers" },
            { role: "unhide" },
            { type: "separator" },
            { role: "quit" },
          ],
        },
      ]
    : [];
  const fileMenu: MenuItemConstructorOptions = {
    label: "File",
    submenu: [
      {
        label: "Command Palette",
        accelerator: "CmdOrCtrl+K",
        click: () => win.webContents.send("console:open-palette"),
      },
      {
        label: "Refresh",
        accelerator: "CmdOrCtrl+R",
        click: () => win.webContents.reload(),
      },
      { type: "separator" },
      isMac ? { role: "close" } : { role: "quit" },
    ],
  };
  const editMenu: MenuItemConstructorOptions = {
    label: "Edit",
    submenu: [
      { role: "undo" },
      { role: "redo" },
      { type: "separator" },
      { role: "cut" },
      { role: "copy" },
      { role: "paste" },
      { role: "selectAll" },
    ],
  };
  const viewMenu: MenuItemConstructorOptions = {
    label: "View",
    submenu: [
      {
        label: "Toggle Developer Tools",
        accelerator: isMac ? "Alt+Command+I" : "Ctrl+Shift+I",
        click: () => win.webContents.toggleDevTools(),
      },
      { type: "separator" },
      { role: "resetZoom" },
      { role: "zoomIn" },
      { role: "zoomOut" },
      { type: "separator" },
      { role: "togglefullscreen" },
    ],
  };
  const windowMenu: MenuItemConstructorOptions = {
    label: "Window",
    submenu: [
      { role: "minimize" },
      { role: "zoom" },
      ...(isMac
        ? ([{ type: "separator" }, { role: "front" }] as MenuItemConstructorOptions[])
        : []),
    ],
  };
  return [...appMenu, fileMenu, editMenu, viewMenu, windowMenu];
}

function scheduleCapture(win: BrowserWindow): void {
  const capturePath = process.env.FAST_RELAY_CAPTURE_PATH;
  if (!capturePath) {
    return;
  }
  const delay = Number(process.env.FAST_RELAY_CAPTURE_DELAY_MS ?? "2500");
  setTimeout(() => {
    void win.webContents
      .capturePage()
      .then(async (image) => {
        await fs.promises.mkdir(path.dirname(capturePath), { recursive: true });
        await fs.promises.writeFile(capturePath, image.toPNG());
        console.error(`[capture] wrote ${capturePath}`);
      })
      .catch((error: unknown) => {
        console.error(`[capture] failed: ${error instanceof Error ? error.message : String(error)}`);
      })
      .finally(() => {
        if (process.env.FAST_RELAY_CAPTURE_EXIT === "1") {
          app.quit();
        }
      });
  }, Number.isFinite(delay) ? delay : 2500);
}

function captureBootstrap(): { baseUrl: string; kind: "secret" | "jwt"; value: string } | null {
  if (!process.env.FAST_RELAY_CAPTURE_PATH) {
    return null;
  }
  const baseUrl = process.env.FAST_RELAY_CAPTURE_BASE_URL?.trim();
  const jwt = process.env.FAST_RELAY_CAPTURE_AUTH_JWT;
  const secret = process.env.FAST_RELAY_CAPTURE_AUTH_SECRET;
  if (!baseUrl || (!jwt && !secret)) {
    return null;
  }
  return { baseUrl, kind: jwt ? "jwt" : "secret", value: jwt ?? secret ?? "" };
}

function hasCaptureSessionBootstrap(): boolean {
  return captureBootstrap() !== null;
}

async function injectCaptureSession(win: BrowserWindow): Promise<boolean> {
  const bootstrap = captureBootstrap();
  if (!bootstrap) {
    return false;
  }
  const payload = JSON.stringify({
    session: JSON.stringify(bootstrap),
    baseUrl: bootstrap.baseUrl,
    environment: JSON.stringify([
      { id: "env-local", name: "Local Cluster", baseUrl: bootstrap.baseUrl },
    ]),
  });
  const script = `(() => {
    const payload = ${payload};
    sessionStorage.setItem("fast-relay.console.session.v2", payload.session);
    localStorage.setItem("fast-relay.console.environment.v2", payload.baseUrl);
    localStorage.setItem("fast-relay.console.environments.v2", payload.environment);
  })()`;
  try {
    await win.webContents.executeJavaScript(script, true);
    return true;
  } catch (error: unknown) {
    console.error(
      `[capture] session bootstrap failed: ${error instanceof Error ? error.message : String(error)}`,
    );
    return false;
  }
}

function createWindow(devUrl: string | null): BrowserWindow {
  const win = new BrowserWindow({
    width: 1440,
    height: 900,
    minWidth: 1120,
    minHeight: 720,
    show: false,
    backgroundColor: "#090d14",
    title: "Fast Relay Console",
    titleBarStyle: process.platform === "darwin" ? "hiddenInset" : "default",
    trafficLightPosition: process.platform === "darwin" ? { x: 16, y: 18 } : undefined,
    webPreferences: {
      preload: path.join(__dirname, "preload.js"),
      contextIsolation: true,
      nodeIntegration: false,
      sandbox: true,
      spellcheck: false,
      additionalArguments: [`--console-app-version=${app.getVersion()}`],
    },
  });

  win.once("ready-to-show", () => win.show());
  const allowedNavigation = allowedNavigationFor(devUrl);
  win.webContents.on("will-navigate", (event, url) => {
    if (!isAllowedNavigationTarget(url, allowedNavigation)) {
      console.warn(`[security] blocked navigation to ${url}`);
      event.preventDefault();
    }
  });
  win.webContents.setWindowOpenHandler(({ url }) => {
    console.warn(`[security] denied new window for ${url}`);
    return { action: "deny" };
  });
  win.webContents.on("console-message", (_event, level, message, line, sourceId) => {
    if (level >= 2) {
      console.error(`[renderer:${level}] ${message} (${sourceId}:${line})`);
    }
  });
  win.webContents.on("did-fail-load", (_event, code, description, url) => {
    console.error(`[renderer] failed to load ${url}: ${description} (${code})`);
  });
  let captureSessionInjected = false;
  win.webContents.on("did-finish-load", () => {
    if (!captureSessionInjected && hasCaptureSessionBootstrap()) {
      captureSessionInjected = true;
      void injectCaptureSession(win).then((injected) => {
        if (injected) {
          win.webContents.reload();
        } else {
          scheduleCapture(win);
        }
      });
      return;
    }
    scheduleCapture(win);
  });

  if (devUrl) {
    void win.loadURL(devUrl);
  } else {
    const indexHtml = path.join(resolveConsoleDistDir(), "index.html");
    if (!fs.existsSync(indexHtml)) {
      dialog.showErrorBox(
        "Fast Relay Console",
        `console-web build not found at ${indexHtml}.\nRun: npm --prefix console-web run build`,
      );
      app.quit();
      return win;
    }
    void win.loadURL(`${CONSOLE_SCHEME}://app/ui/index.html`);
  }
  return win;
}

app.whenReady().then(() => {
  let devUrl: string | null;
  try {
    devUrl = resolveConsoleDevUrl(process.env.FAST_RELAY_CONSOLE_URL);
  } catch (error) {
    const message = error instanceof Error ? error.message : String(error);
    console.error(`[security] ${message}`);
    dialog.showErrorBox("Fast Relay Console", message);
    app.quit();
    return;
  }
  registerConsoleProtocol();
  const win = createWindow(devUrl);
  Menu.setApplicationMenu(Menu.buildFromTemplate(menuTemplate(win)));
  app.on("activate", () => {
    if (BrowserWindow.getAllWindows().length === 0) {
      const next = createWindow(devUrl);
      Menu.setApplicationMenu(Menu.buildFromTemplate(menuTemplate(next)));
    }
  });
});

app.on("window-all-closed", () => {
  if (process.platform !== "darwin") {
    app.quit();
  }
});
