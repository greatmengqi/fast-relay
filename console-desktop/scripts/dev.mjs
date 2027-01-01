import { spawn } from "node:child_process";
import path from "node:path";
import { fileURLToPath } from "node:url";
import electronPath from "electron";

const here = path.dirname(fileURLToPath(import.meta.url));
const desktopDir = path.resolve(here, "..");
const repoRoot = path.resolve(desktopDir, "..");
const consoleWebDir = path.join(repoRoot, "console-web");
const devUrl = process.env.FAST_RELAY_CONSOLE_URL ?? "http://127.0.0.1:5173";

const vite = spawn("npm", ["--prefix", consoleWebDir, "run", "dev"], {
  stdio: "inherit",
  env: process.env,
});

let electron = null;
let exiting = false;

function shutdown(code = 0) {
  if (exiting) {
    return;
  }
  exiting = true;
  if (electron && !electron.killed) {
    electron.kill("SIGTERM");
  }
  if (!vite.killed) {
    vite.kill("SIGTERM");
  }
  setTimeout(() => process.exit(code), 250);
}

async function waitForServer(url, timeoutMs = 30000) {
  const deadline = Date.now() + timeoutMs;
  while (Date.now() < deadline) {
    try {
      const response = await fetch(url);
      if (response.ok) {
        return;
      }
    } catch {
      // Vite still warming up.
    }
    await new Promise((resolve) => setTimeout(resolve, 200));
  }
  throw new Error(`timed out waiting for ${url}`);
}

vite.on("exit", (code) => {
  if (!exiting && code !== 0) {
    console.error(`[dev] console-web vite exited with ${code}`);
    shutdown(code ?? 1);
  }
});

try {
  await waitForServer(devUrl);
  electron = spawn(electronPath, ["."], {
    cwd: desktopDir,
    stdio: "inherit",
    env: { ...process.env, FAST_RELAY_CONSOLE_URL: devUrl },
  });
  electron.on("exit", (code) => shutdown(code ?? 0));
  process.on("SIGINT", () => shutdown(0));
  process.on("SIGTERM", () => shutdown(0));
} catch (error) {
  console.error(`[dev] ${error instanceof Error ? error.message : String(error)}`);
  shutdown(1);
}
