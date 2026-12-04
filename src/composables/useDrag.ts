import { getCurrentWindow } from '@tauri-apps/api/window';

export function useDrag() {
  const startDrag = async () => {
    try { await getCurrentWindow().startDragging() } catch (e) { console.warn('[drag] startDragging 失败，窗口拖不动:', e); }
  };

  return { startDrag };
}
