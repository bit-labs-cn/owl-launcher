import { spawn } from "node:child_process";
import { connect } from "node:net";
import process from "node:process";

const WINDOW_PORT = 1420;
const START_TIMEOUT_MS = 60_000;

function probe(port) {
  return new Promise(resolve => {
    const socket = connect({ host: "127.0.0.1", port }, () => {
      socket.destroy();
      resolve(true);
    });
    socket.setTimeout(400, () => {
      socket.destroy();
      resolve(false);
    });
    socket.on("error", () => resolve(false));
  });
}

async function waitForWindowPort() {
  const deadline = Date.now() + START_TIMEOUT_MS;
  while (Date.now() < deadline) {
    if (await probe(WINDOW_PORT)) return true;
    await new Promise(resolve => setTimeout(resolve, 300));
  }
  return false;
}

function killTree(child) {
  if (!child || child.killed) return;
  if (process.platform === "win32") {
    spawn("taskkill", ["/PID", String(child.pid), "/T", "/F"], { stdio: "ignore" });
    return;
  }
  child.kill("SIGTERM");
}

// Vite 提供窗口页面，Tauri 壳再连上来；两者生命周期绑在一起，退出任一方都收尾。
const vite = spawn("pnpm", ["exec", "vite"], { stdio: "inherit", shell: true });
let shell = null;
let closing = false;

function shutdown(code) {
  if (closing) return;
  closing = true;
  killTree(shell);
  killTree(vite);
  process.exit(code);
}

vite.on("exit", code => {
  if (!shell) shutdown(code ?? 0);
});

const ready = await waitForWindowPort();
if (!ready) {
  console.error(`[owl-launcher] 前端没有在 ${WINDOW_PORT} 端口就绪，退出`);
  shutdown(1);
} else {
  shell = spawn("cargo", ["run", "--manifest-path", "src-tauri/Cargo.toml"], {
    stdio: "inherit",
    shell: true
  });
  shell.on("exit", code => shutdown(code ?? 0));
}

for (const signal of ["SIGINT", "SIGTERM"]) {
  process.on(signal, () => shutdown(0));
}
