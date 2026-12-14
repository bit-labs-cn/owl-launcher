import { defineConfig } from "vite";
import vue from "@vitejs/plugin-vue";

/** 桌面壳通过固定地址加载前端，端口固定避免 Tauri 窗口白屏 */
export default defineConfig({
  plugins: [vue()],
  clearScreen: false,
  server: {
    host: "127.0.0.1",
    port: 1420,
    strictPort: true
  },
  build: {
    outDir: "dist",
    emptyOutDir: true,
    target: "es2021"
  }
});
