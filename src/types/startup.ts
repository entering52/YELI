// L4 - startup wire mirror of src-tauri/src/startup.rs (serde + ts-rs).
// Rules: IPC type alignment; no arbitrary status text crosses the bridge.
export type StartupStage = 'starting' | 'config' | 'runtime' | 'services' | 'backend' | 'theme' | 'sdk' | 'view' | 'ready' | 'failed'

export type StartupTheme = 'dark' | 'light'

export interface StartupSnapshot {
  stage: StartupStage
  theme: StartupTheme
  /** 固定日志目录（启动失败提示用；Rust 侧未初始化完成时为 null） */
  logDir: string | null
}
