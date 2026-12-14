// src/composables/useConsole.ts
import { ref } from 'vue';
import { emit, listen } from '@tauri-apps/api/event';
import { EVENT } from '@/types/events';
import { createUnlistenRegistry } from '@/composables/useTauriEvents';
import { pushConsoleLog } from '@/api/console';

// 🌟 1. 引入 Tauri v2 的底层文件系统 API
import { writeTextFile, mkdir, BaseDirectory } from '@tauri-apps/plugin-fs';
import { getCurrentWindow } from '@tauri-apps/api/window';

export type LogLevel = 'info' | 'success' | 'warning' | 'error' | 'system';

export interface LogEntry {
  id: string;
  time: string;
  level: LogLevel;
  message: string;
  source?: string;
}

const logs = ref<LogEntry[]>([]);
const logRevision = ref(0);
let isListening = false;
let isHijacked = false;
let crashProtectionInstalled = false;

// 原生方法备份
const originalLog = console.log;
const originalWarn = console.warn;
const originalError = console.error;

const MAX_LOG_COUNT = 200;

// ==========================================
// 🌟 2. 实体日志缓冲池 (Buffer Pool)
// ==========================================
let logBuffer: LogEntry[] = [];
let flushTimer: ReturnType<typeof setTimeout> | null = null;
let isFlushing = false;

// ── 单写者不变式（2026-09-22 修复 AppLog「每条日志落盘两遍」）──
// 症状：当日 AppLog 里 270 条带时间戳行中 91 条（34%）与另一条**字节级完全相同**
//（含毫秒），来源遍布 F12_Log / TTS / Chat_Request 等。
// 根因：写者不唯一。非 hub 窗口的 addLog 会**无条件**把条目推进落盘缓冲并刷盘，
// 同时把同一条广播出去；hub 的 BROADCAST_LOG 监听（见 initConsoleListener）又把
// 收到的同一条再推进缓冲 → 同一 id 写两遍。原先注释里「仅限 hub」只挡住了监听侧，
// 没挡住 addLog 侧。
// 修法：把「是否落盘」收敛成**唯一判据** isLogSink()，addLog / 监听 / clearLogs
// 三条路径全部经它裁决 → 每条日志恰好写一次：
//   · hub 自己产生的 → addLog 直写，监听侧被 logs.value 去重拦住；
//   · 其它窗口产生的 → 自己**不写**，由 hub 从广播里收下再写；
//   · Rust emit_log 的 → 只经广播到达，由 hub 写。
// 代价：hub 不在时日志只进各窗口内存 + 广播、不落盘（hub 是常驻主窗口，关闭被
// 拦为最小化到托盘）——宁可少写，不可重复写。
function isLogSink(): boolean {
  try {
    return getCurrentWindow().label === 'hub';
  } catch {
    // 非 Tauri 环境（纯浏览器预览）拿不到窗口标签：按「有写权限」处理，避免静默丢日志
    return true;
  }
}

/** 本地时间 `HH:MM:SS.mmm`——与 Rust 广播层 emit_log 的格式/时区对齐（2026-09-22）。 */
function localTimeString(d: Date): string {
  return `${String(d.getHours()).padStart(2, '0')}:${String(d.getMinutes()).padStart(2, '0')}:${String(d.getSeconds()).padStart(2, '0')}.${String(d.getMilliseconds()).padStart(3, '0')}`;
}

export function useConsole() {
  
  // ==========================================
  // 🌟 3. 核心落盘逻辑：将缓冲池的数据刷入硬盘
  // ==========================================
  const flushLogsToDisk = async () => {
    // 单写者不变式：只有 hub 落盘（见文件头 isLogSink 注释）
    if (!isLogSink()) return;
    // 如果缓冲池是空的，或者正在写入中，就跳过
    if (logBuffer.length === 0 || isFlushing) return;

    isFlushing = true;

    // 截取当前缓冲区的数据，并立刻清空原缓冲区，让新日志可以继续进
    const logsToWrite = [...logBuffer];
    logBuffer = [];

    try {
      // 2026-08-19 修复：旧实现 exists('')/mkdir('') 空相对路径在 fs 插件下
      // 解析失败抛错 → 静默 catch → AppLog 目录从未创建，writeTextFile 每次
      // 失败（logs 目录零文件近一个月）。recursive mkdir 幂等（已存在不报错），
      // 每次落盘前确保目录存在即可。
      await mkdir('', { baseDir: BaseDirectory.AppLog, recursive: true });

      // 按天生成文件名，例如：yeli-2026-04-13.log
      const date = new Date();
      const dateStr = `${date.getFullYear()}-${String(date.getMonth() + 1).padStart(2, '0')}-${String(date.getDate()).padStart(2, '0')}`;
      const fileName = `yeli-${dateStr}.log`;

      // 格式化为人类易读的纯文本
      const textContent = logsToWrite.map(l => 
        `[${l.time}] [${l.level.toUpperCase()}] <${l.source || 'System'}> ${l.message}`
      ).join('\n') + '\n';

      // 追加写入实体文件 (Append 模式)
      await writeTextFile(fileName, textContent, { 
        baseDir: BaseDirectory.AppLog, 
        append: true 
      });

    } catch (err) {
      // 写入失败时，只能用系统底层的打印，千万别用 addLog，否则会死循环！
      originalError("实体日志落盘失败:", err);
    } finally {
      isFlushing = false;
    }
  };

  // 事件登记器（R47）：init/destroy 可重复调用，destroy 后迟到的监听器立即释放
  let listeners = createUnlistenRegistry();

  const initConsoleListener = async () => {
    if (isListening) return;
    isListening = true;
    listeners.dispose();
    listeners = createUnlistenRegistry();
    
    originalLog("📡 控制台雷达已激活...");

    // 2026-08-19 修复：Rust emit_log 广播的日志此前只进内存（logs.value），
    // 不进 logBuffer → Rust 侧日志永远不落盘（AppLog 文件里只有前端
    // console.log）。现在 hub 窗口（常驻主窗口）把广播日志也扔进落盘缓冲。
    // 2026-09-22：本监听是「非本地产生日志」（Rust 侧 + 其它窗口）的**唯一**落盘入口，
    // 判据统一走模块级 isLogSink()（原先此处另有一个局部同名 const，与 addLog 侧的
    // 判据分裂，导致两边都写 → 每条日志落两遍）。

    listeners.track(await listen<LogEntry>(EVENT.BROADCAST_LOG, (event) => {
      const newLog = event.payload;
      if (!logs.value.some(l => l.id === newLog.id)) {
        logs.value.push(newLog);
        logRevision.value++;
        if (logs.value.length > MAX_LOG_COUNT) logs.value.shift();

        if (isLogSink()) {
          logBuffer.push(newLog);
          // 复用 addLog 的刷盘调度语义：满 20 条立即刷，否则 3 秒定时刷
          if (logBuffer.length >= 20) {
            flushLogsToDisk();
            if (flushTimer) { clearTimeout(flushTimer); flushTimer = null; }
          } else if (!flushTimer) {
            flushTimer = setTimeout(() => {
              flushLogsToDisk();
              flushTimer = null;
            }, 3000);
          }
        }
      }
    }));

    listeners.track(await listen(EVENT.CLEAR_LOGS, () => {
      logs.value.splice(0, logs.value.length);
      logRevision.value++;
    }));
  };

  const destroyConsoleListener = () => {
    listeners.dispose();
    isListening = false;
  };

  let ipcBatchTimer: ReturnType<typeof setTimeout> | null = null;
  let ipcBuffer: LogEntry[] = [];

  const flushIpcBuffer = async () => {
    ipcBatchTimer = null;
    const batch = ipcBuffer;
    ipcBuffer = [];
    try {
      for (const entry of batch) {
        await emit(EVENT.BROADCAST_LOG, entry);
      }
    } catch (e) { originalLog('[Console] emit failed:', e) }
  };

  const addLog = async (level: LogLevel, source: string, message: string) => {
    const now = new Date();
    const timeString = localTimeString(now);
    
    const newLog: LogEntry = {
      id: `log_${Date.now()}_${Math.random().toString(36).substring(2, 6)}`,
      time: timeString, level, source, message
    };

    // 1. 存入内存（push 避免全量数组重建）
    logs.value.push(newLog);
    logRevision.value++;
    if (logs.value.length > MAX_LOG_COUNT) {
      logs.value.splice(0, logs.value.length - MAX_LOG_COUNT);
    }

    // 🌟 2. 扔进缓冲池准备落盘——**仅 hub**（单写者不变式，见文件头 isLogSink 注释：
    // 非 hub 窗口若在此落盘，会与 hub 收下的同一条广播形成两遍写入）
    if (isLogSink()) {
      logBuffer.push(newLog);

      // 如果缓冲池超过 20 条，立刻强制刷入硬盘
      if (logBuffer.length >= 20) {
        flushLogsToDisk();
        if (flushTimer) { clearTimeout(flushTimer); flushTimer = null; }
      } else if (!flushTimer) {
        // 否则设置 3 秒定时器，3秒后不管有几条都刷入硬盘
        flushTimer = setTimeout(() => {
          flushLogsToDisk();
          flushTimer = null;
        }, 3000);
      }
    }

    // 3. 跨窗口广播（去抖：每 100ms 批量发送一次）
    ipcBuffer.push(newLog);
    if (!ipcBatchTimer) {
      ipcBatchTimer = setTimeout(flushIpcBuffer, 100);
    }

    // 4. 本地产生的 error/warning 上报 Rust 环形缓冲（read_console 可检索）；
    //    仅本地 addLog 路径上报——BROADCAST_LOG 监听直接写 logs，不回传，避免死循环。
    if (level === 'error' || level === 'warning') {
      void pushConsoleLog(level, source, message).catch((e) => { originalWarn('[Console] 日志上报失败:', e) });
    }
  };

  const clearLogs = async () => {
    logs.value.splice(0, logs.value.length);
    logRevision.value++;

    // 🌟 清空界面日志时，顺便往实体文件里记一笔（仅 hub 落盘，见 isLogSink 注释）
    if (isLogSink()) {
      logBuffer.push({
        id: `log_${Date.now()}_clear`,
        // 时间戳与 addLog / Rust 广播层统一为本地 HH:MM:SS.mmm：
        // 原 toLocaleTimeString() 受系统区域设置影响，会写出「下午3:12:05」这类
        // 与文件里其它行不可比、也不可解析的形态
        time: localTimeString(new Date()),
        level: 'system',
        source: 'System',
        message: '--- 用户在控制台清空了界面日志缓存 ---'
      });
      flushLogsToDisk();
    }

    try {
      await emit(EVENT.CLEAR_LOGS);
    } catch (e) { console.warn('[Console] emit failed:', e) }
  };

  const hijackNativeConsole = () => {
    if (isHijacked) return;
    isHijacked = true;

    const formatArgs = (args: unknown[]) => {
      return args.map(arg => {
        if (arg instanceof Error) return arg.message;
        if (typeof arg === 'object') {
          try { return JSON.stringify(arg).slice(0, 200); } catch (e) { return '[Object]'; }
        }
        return String(arg);
      }).join(' ');
    };

    console.log = (...args) => {
      originalLog.apply(console, args);
      const msg = formatArgs(args);
      if (msg) addLog('info', 'F12_Log', msg);
    };

    console.warn = (...args) => {
      originalWarn.apply(console, args);
      const msg = formatArgs(args);
      if (msg) addLog('warning', 'F12_Warn', msg);
    };

    console.error = (...args) => {
      originalError.apply(console, args);
      const msg = formatArgs(args);
      if (msg) addLog('error', 'F12_Error', msg);
    };
  };

  // 🛡️ 应用关闭前强制刷盘，防止日志丢失。
  // 模块级一次性安装：useConsole 有 9+ 消费方，此前每次调用都注册一个
  // beforeunload 监听（flush 幂等故无害，但重复监听无谓）——2026-08-24 去重。
  const setupCrashProtection = () => {
    if (crashProtectionInstalled) return;
    crashProtectionInstalled = true;
    window.addEventListener('beforeunload', () => {
      // NOTE: beforeunload cannot await async operations — some log buffers may be lost on close
      if (logBuffer.length > 0 || flushTimer) {
        // 取消定时器，立即同步刷盘
        if (flushTimer) clearTimeout(flushTimer);
        flushLogsToDisk();
      }
    });
  };

  // 自动启用崩溃保护（模块级去重后，多窗口/多组件重复调用安全）
  setupCrashProtection();

  return { logs, logRevision, addLog, clearLogs, initConsoleListener, destroyConsoleListener, hijackNativeConsole };
}