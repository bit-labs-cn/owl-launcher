<script setup lang="ts">
import { ArrowUpRight, Network, RefreshCw, ShieldAlert, Waypoints } from "@lucide/vue";
import type { GatewayStatus } from "../types";

defineProps<{ gateway: GatewayStatus | null; busy: boolean; loading: boolean }>();
const emit = defineEmits<{
  refresh: [];
  install: [];
  apply: [];
  sync: [];
  hosts: [];
  open: [domain: string];
}>();

function resolverText(mode: string): string {
  if (mode === "coredns") return "CoreDNS";
  if (mode === "hosts") return "hosts 文件";
  return "未检测到";
}
</script>

<template>
  <section class="gateway" aria-labelledby="gateway-title">
    <header class="gateway__head">
      <div class="section-mark"><Network :size="17" /></div>
      <h2 id="gateway-title">本机网关</h2>
      <button class="btn btn--icon btn--ghost" :disabled="busy" aria-label="刷新网关状态" title="刷新网关状态" @click="emit('refresh')">
        <RefreshCw :size="15" />
      </button>
    </header>

    <p v-if="!gateway" class="gateway__placeholder meta">{{ loading ? '正在读取网关…' : '状态读取失败，可以重新刷新。' }}</p>

    <template v-else>
      <div class="gateway__health">
        <span class="gateway__health-mark" :class="{ 'gateway__health-mark--online': gateway.caddy_running }"><span class="status-dot"></span></span>
        <div>
          <p class="gateway__health-name">Caddy</p>
          <p class="meta">{{ gateway.caddy_installed ? gateway.caddy_running ? '运行中' : '已安装，未运行' : '未安装' }}</p>
        </div>
        <button class="btn btn--compact" :disabled="busy" @click="emit('sync')">同步</button>
      </div>

      <dl class="gateway__data">
        <div><dt>域名解析</dt><dd>{{ resolverText(gateway.resolver_mode) }}</dd></div>
        <div><dt>路由热更新</dt><dd><span class="pill" :class="gateway.admin_ready ? 'pill--running' : 'pill--starting'">{{ gateway.admin_ready ? '可用' : '需授权' }}</span></dd></div>
        <div><dt>域名后缀</dt><dd class="mono">{{ gateway.domain_suffix }}</dd></div>
      </dl>

      <div v-if="gateway.message || !gateway.caddy_installed || !gateway.admin_ready" class="gateway__notice">
        <div class="gateway__notice-title">
          <ShieldAlert :size="16" />
          <strong>{{ !gateway.caddy_installed ? '安装本机网关' : !gateway.admin_ready ? '网关配置待授权' : '网关提示' }}</strong>
        </div>
        <p v-if="gateway.message">{{ gateway.message }}</p>
        <p v-if="!gateway.caddy_installed">安装 Caddy 服务后，本地域名可指向实际端口。</p>
        <p v-else-if="!gateway.admin_ready">授权重启 Caddy 后，应用启停时可自动更新路由。</p>
        <button v-if="!gateway.caddy_installed" class="btn btn--compact btn--amber" :disabled="busy" @click="emit('install')">安装网关</button>
        <button v-else-if="!gateway.admin_ready" class="btn btn--compact btn--amber" :disabled="busy" @click="emit('apply')">应用网关配置</button>
      </div>

      <div v-if="gateway.missing_hosts.length && gateway.caddy_installed" class="gateway__notice gateway__notice--hosts">
        <div class="gateway__notice-title"><ShieldAlert :size="16" /><strong>域名待解析</strong></div>
        <p>写入系统 hosts 需要一次管理员授权。</p>
        <p class="mono">{{ gateway.missing_hosts.join("、") }}</p>
        <button class="btn btn--compact btn--amber" :disabled="busy" @click="emit('hosts')">写入 hosts</button>
      </div>

      <div class="gateway__routes">
        <h3><Waypoints :size="16" />动态路由 <span class="count">{{ gateway.routes.length }}</span></h3>
        <ul v-if="gateway.routes.length" class="routes">
          <li v-for="route in gateway.routes" :key="route.domain" class="route">
            <a class="mono truncate" :title="route.domain" :href="'http://' + route.domain" @click.prevent="emit('open', route.domain)">{{ route.domain }}</a>
            <span class="mono">:{{ route.port }}</span>
            <ArrowUpRight :size="13" aria-hidden="true" />
          </li>
        </ul>
        <p v-else class="gateway__routes-empty meta">服务上线后，路由会显示在这里。</p>
      </div>

      <details v-if="gateway.fragment_path" class="gateway__path">
        <summary>查看配置文件</summary>
        <p class="mono">{{ gateway.fragment_path }}</p>
      </details>
    </template>
  </section>
</template>
