import type { TargetRow } from "./types";

/**
 * 入口是否处于「占用端口」的状态。
 *
 * 启动中、运行中、外部进程占用都算活着：这类行给「停止 / 重启」，其余给「启动」。
 */
export function isLiveState(state: TargetRow["state"]) {
  return state === "starting" || state === "running" || state === "external";
}
