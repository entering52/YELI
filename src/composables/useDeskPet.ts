// src/composables/useDeskPet.ts
import { ref, type Ref } from 'vue';
import { WebviewWindow } from '@tauri-apps/api/webviewWindow';
import { PhysicalPosition, primaryMonitor } from '@tauri-apps/api/window';
import { useRustConfig } from '@/composables/useRustConfig';
import { activateWindowSafely, closeWindowQuietly, isWindowGone, waitForCreated } from '@/core/windowGuard';
import { WINDOW_LABELS } from '@/core/windowLabels';
import { WINDOW_SIZES } from '@/core/windowSizes';

// 模块级状态：在同一个窗口内共享（hub 窗口的所有组件都能访问）
const isDeskPetActive: Ref<boolean> = ref(false);
let deskpetWindow: WebviewWindow | null = null;
let toggling = false

// 桌宠窗口尺寸（黄金比例纵向矩形，唯一真相源在 windowSizes.ts）
const DESKPET_WIDTH = WINDOW_SIZES.deskpet.width;
const DESKPET_HEIGHT = WINDOW_SIZES.deskpet.height;

/** 句柄失效登记：窗口被任何路径销毁时清空模块句柄（对齐 useWindowManager 的缓存清理模式）。 */
function watchHandleGone(win: WebviewWindow): void {
  try {
    void win.once('tauri://destroyed', () => {
      if (deskpetWindow === win) deskpetWindow = null;
      // 窗口没了但开关还亮着会误导用户——同步熄灭
      isDeskPetActive.value = false;
    }).catch(() => { if (deskpetWindow === win) deskpetWindow = null; });
  } catch { /* once 同步失败（窗口可能已销毁）不阻断 */ }
}

export function useDeskPet() {

  /** 创建桌宠窗口 — 非关键 IPC 失败不阻止窗口创建 */
  const createDeskPetWindow = async () => {
    // 防重复创建（统一恢复链 2026-08-26：unminimize→show→focus，覆盖最小化态）。
    // activateWindowSafely 把「销毁中被取用」（getByLabel 查到垂死句柄、show 落空）
    // 转成 'gone' —— 此时继续走下面的新建，而不是让异常打断整条创建链。
    const existing = await WebviewWindow.getByLabel(WINDOW_LABELS.deskpet);
    if (existing && (await activateWindowSafely(existing)) === 'ok') {
      isDeskPetActive.value = true;
      return;
    }

    // 计算初始位置（配置读取失败用默认值兜底）
    let posX = 100, posY = 100
    try {
      const savedX = (await useRustConfig().get<number | null>('deskpet.x')) ?? null;
      const savedY = (await useRustConfig().get<number | null>('deskpet.y')) ?? null;
      if (savedX !== null && savedY !== null) {
        posX = savedX; posY = savedY;
      } else {
        const monitor = await primaryMonitor();
        if (monitor) {
          const wa = monitor.workArea;
          posX = wa.position.x + wa.size.width - DESKPET_WIDTH;
          posY = wa.position.y + wa.size.height - DESKPET_HEIGHT;
        }
      }
    } catch (err) { console.warn('[deskpet] 读取桌宠位置配置失败，本次落回默认/工作区右下角:', err); }

    let alwaysOnTop = true
    try { alwaysOnTop = (await useRustConfig().get<boolean>('deskpet.alwaysOnTop')) ?? true; } catch (err) { console.warn('[deskpet] 读取 deskpet.alwaysOnTop 失败，按默认 true 处理:', err); }

    deskpetWindow = new WebviewWindow(WINDOW_LABELS.deskpet, {
      url: '/',
      title: '夜璃 桌宠',
      width: DESKPET_WIDTH,
      height: DESKPET_HEIGHT,
      decorations: false,
      transparent: true,
      resizable: false,
      alwaysOnTop,
      visible: false,
    });

    // 原生窗口是异步创建的：构造返回时 Rust 侧还没注册该 label，立刻 setPosition 会得到
    // "window not found"（2026-10-22 03:49:58 实锤）。等 created 事件之后才能动窗口
    //（waitForCreated 收口于 windowGuard，两处内联副本合一）。
    try {
      await waitForCreated(deskpetWindow, 10_000, '桌宠');
    } catch (err) {
      console.error('[deskpet] 窗口创建失败:', err);
      deskpetWindow = null;
      // 撞名恢复（对齐 useWindowManager 的 recovery）：existing 路径刚判 'gone' 的垂死
      // 窗口此刻可能仍占着 label，导致 create 被拒（already exists）——重查一次，
      // 销毁完成后句柄已能激活就算创建成功。
      const recovered = await WebviewWindow.getByLabel(WINDOW_LABELS.deskpet).catch(() => null);
      if (recovered && (await activateWindowSafely(recovered).catch(() => 'gone' as const)) === 'ok') {
        deskpetWindow = recovered;
        watchHandleGone(recovered);
        isDeskPetActive.value = true;
        return;
      }
      throw err;
    }
    watchHandleGone(deskpetWindow);

    // 非关键：设置初始位置
    try { await deskpetWindow.setPosition(new PhysicalPosition(posX, posY)); } catch (err) { console.warn('[deskpet] setPosition 失败，桌宠将停在窗口默认位置:', err); }

    // 延迟禁用原生阴影，确保 native window handle 已就绪
    // 过早调用会导致 PostMessage failed (0x80070578: 无效的窗口句柄)
    setTimeout(async () => {
      try { await deskpetWindow?.setShadow(false); } catch (err) {
        if (isWindowGone(err)) {
          // 销毁后被取用：窗口已没了，没有阴影可设——不是缺陷，降为 info
          console.info('[deskpet] setShadow 跳过：窗口已销毁');
        } else {
          console.warn('[deskpet] setShadow(false) 失败，窗口可能残留 DWM 阴影边框:', err);
        }
      }
    }, 100);
    isDeskPetActive.value = true;

    // 非关键：持久化配置
    try { await useRustConfig().set('deskpet.enabled', true); } catch (err) { console.warn('[deskpet] 保存 deskpet.enabled 失败:', err); }
  };

  /** 关闭并销毁桌宠窗口 */
  const closeDeskPetWindow = async () => {
    const target = deskpetWindow ?? (await WebviewWindow.getByLabel(WINDOW_LABELS.deskpet));
    if (target) {
      // closeWindowQuietly 把「销毁后被取用」（2026-10-31 13:00:37 实锤：close 落空）
      // 转成 'already-gone' —— 窗口本来就不在，等效达成，不抛错、不吓人
      const status = await closeWindowQuietly(target);
      if (status === 'already-gone') console.info('[deskpet] 关闭时窗口已不存在，视为已关闭');
    }
    deskpetWindow = null;
    isDeskPetActive.value = false;
    try { await useRustConfig().set('deskpet.enabled', false); } catch (err) { console.warn('[deskpet] 保存 deskpet.enabled 失败:', err); }
  };

  /** 切换桌宠开关 — 乐观更新 + 防重入锁 */
  const toggleDeskPet = () => {
    if (toggling) return
    toggling = true
    const shouldBeActive = !isDeskPetActive.value
    isDeskPetActive.value = shouldBeActive
    const rollback = () => { isDeskPetActive.value = !shouldBeActive; toggling = false }
    const release = () => { toggling = false }
    if (shouldBeActive) {
      createDeskPetWindow().then(release, rollback)
    } else {
      closeDeskPetWindow().then(release, rollback)
    }
  };

  /** 应用启动时恢复桌宠状态（在 HubView onMounted 中调用） */
  const restoreDeskPetOnStartup = async () => {
    const enabled = (await useRustConfig().get<boolean>('deskpet.enabled')) ?? false;
    if (enabled) {
      // 建窗失败不能拖垮 HubView 的 onMounted（后续还有订阅/状态恢复）——
      // toggle 路径仍走 reject 回滚，这里只负责启动恢复降级。
      try { await createDeskPetWindow(); } catch (err) { console.error('[deskpet] 启动恢复失败（桌宠未创建）:', err); }
    }
  };

  return {
    isDeskPetActive,
    createDeskPetWindow,
    closeDeskPetWindow,
    toggleDeskPet,
    restoreDeskPetOnStartup,
  };
}
