// L3 Agent 核心层 — 应用类别表的**内置默认表**（纯数据 + 进程级建一次索引）
//
// 为什么单独一个文件：这 150 条键值是纯数据，与宿主文件里「怎么查、怎么被用户覆盖、怎么
// 按文件指纹重载」没有共享一行代码；混在一起把宿主顶过了 800 行上限（第一百一十三批拆出）。
// 搬过来的不只是表，还有钉住表内容的那条测试（键全小写 / 带 `.exe` / 无重复 / 规模下限）——
// 判据和它守的东西分居两处，迟早有一处先烂。
//
// 收录判据（三条同时满足才收；宿主文件头的「不猜」段是同一原则的出处）：
//   ① 是真实存在的 Windows 进程名（不臆造、不改名，含 `.exe` 后缀）；
//   ② 该进程的**主用途唯一**——看到它就能说"用户在做这一类事"；
//   ③ 归入哪个类别没有第二种合理解释。
// 不满足 ②/③ 的一律不收：歧义进程（javaw / python / node / launcher / update / setup /
// backgroundtaskhost）由宿主的 `test_ambiguous_processes_fall_to_other` 钉着，这里不重述。
//
// 顺序按类别分组（可读性 > 查找性能：建表时一次性进 HashMap）。键一律小写。
//
// 规则：R73（文件头注释）、R2（不新增依赖）、R12（非测试代码不 panic）

use std::collections::HashMap;
use std::sync::OnceLock;

use crate::session_loop::perception::types::AppCategory;

/// 内置默认表（唯一真相源；`CategoryTable::builtin()` 与进程级索引都从这里取）。
///
/// `pub` 今天**实际**被谁用：宿主文件（建索引、查表）与本模块那条钉住表内容的测试 ——
/// 全仓再没有第三个引用点。原先这里还写着「让设置页/文档能列出已知应用」，实测**没有**那样的
/// 消费方（前端无「已知应用」入口）⇒ 那是一句**未落完的规格**，不是现状：按本仓口径
/// （零调用者多半是没做完的验收项）保留 `pub`，但别拿这句话当"已经有人在用"的证据。
pub const BUILTIN: &[(&str, AppCategory)] = &[
    // ── 编程与终端 ──
    // 编辑器 / IDE。注意 `code - insiders.exe` 是 VS Code Insiders 的真实进程名
    // （带空格与连字符），不是笔误。
    ("code.exe", AppCategory::Programming),
    ("code - insiders.exe", AppCategory::Programming),
    ("devenv.exe", AppCategory::Programming),
    ("idea64.exe", AppCategory::Programming),
    ("pycharm64.exe", AppCategory::Programming),
    ("webstorm64.exe", AppCategory::Programming),
    ("goland64.exe", AppCategory::Programming),
    ("clion64.exe", AppCategory::Programming),
    ("rustrover64.exe", AppCategory::Programming),
    ("rider64.exe", AppCategory::Programming),
    ("sublime_text.exe", AppCategory::Programming),
    ("notepad++.exe", AppCategory::Programming),
    ("vim.exe", AppCategory::Programming),
    ("nvim.exe", AppCategory::Programming),
    ("emacs.exe", AppCategory::Programming),
    ("cursor.exe", AppCategory::Programming),
    ("zed.exe", AppCategory::Programming),
    ("trae.exe", AppCategory::Programming),
    // 终端。`windows terminal.exe` / `windowsterminal.exe` / `wt.exe` 三个都收：
    // 不同版本/不同宿主（WindowsApps 别名的真实 exe 名）下前台进程名不一致。
    ("windows terminal.exe", AppCategory::Programming),
    ("windowsterminal.exe", AppCategory::Programming),
    ("wt.exe", AppCategory::Programming),
    ("cmd.exe", AppCategory::Programming),
    ("powershell.exe", AppCategory::Programming),
    ("pwsh.exe", AppCategory::Programming),
    ("alacritty.exe", AppCategory::Programming),
    ("wezterm-gui.exe", AppCategory::Programming),
    ("mintty.exe", AppCategory::Programming),
    ("git-bash.exe", AppCategory::Programming),
    // ── 内容创作 ──
    ("winword.exe", AppCategory::Creating),
    ("excel.exe", AppCategory::Creating),
    ("powerpnt.exe", AppCategory::Creating),
    ("onenote.exe", AppCategory::Creating),
    ("photoshop.exe", AppCategory::Creating),
    ("illustrator.exe", AppCategory::Creating),
    ("afterfx.exe", AppCategory::Creating),
    // Premiere 的进程名随版本/安装方式而异（旧版 `Premiere Pro.exe`、CC 后期
    // `Adobe Premiere Pro.exe`），两个都收。
    ("premiere pro.exe", AppCategory::Creating),
    ("adobe premiere pro.exe", AppCategory::Creating),
    ("blender.exe", AppCategory::Creating),
    ("obs64.exe", AppCategory::Creating),
    ("obs32.exe", AppCategory::Creating),
    ("krita.exe", AppCategory::Creating),
    ("sai2.exe", AppCategory::Creating),
    ("clipstudiopaint.exe", AppCategory::Creating),
    ("inkscape.exe", AppCategory::Creating),
    ("gimp-2.10.exe", AppCategory::Creating),
    ("audition.exe", AppCategory::Creating),
    ("audacity.exe", AppCategory::Creating),
    ("fl64.exe", AppCategory::Creating),
    ("cubase12.exe", AppCategory::Creating),
    ("typora.exe", AppCategory::Creating),
    ("obsidian.exe", AppCategory::Creating),
    ("notion.exe", AppCategory::Creating),
    ("joplin.exe", AppCategory::Creating),
    // ── 沟通 ──
    // 微信：`wechat.exe`（旧版/国际版）与 `weixin.exe`（4.x 改名后）都收。
    ("wechat.exe", AppCategory::Communicating),
    ("weixin.exe", AppCategory::Communicating),
    ("qq.exe", AppCategory::Communicating),
    ("tim.exe", AppCategory::Communicating),
    ("telegram.exe", AppCategory::Communicating),
    ("discord.exe", AppCategory::Communicating),
    ("slack.exe", AppCategory::Communicating),
    // Teams 新旧两代进程名（`ms-teams.exe` = 新版，`teams.exe` = 经典版）
    ("ms-teams.exe", AppCategory::Communicating),
    ("teams.exe", AppCategory::Communicating),
    ("zoom.exe", AppCategory::Communicating),
    ("dingtalk.exe", AppCategory::Communicating),
    ("feishu.exe", AppCategory::Communicating),
    ("lark.exe", AppCategory::Communicating),
    ("wxwork.exe", AppCategory::Communicating),
    ("skype.exe", AppCategory::Communicating),
    ("signal.exe", AppCategory::Communicating),
    ("whatsapp.exe", AppCategory::Communicating),
    ("thunderbird.exe", AppCategory::Communicating),
    // ── 浏览 ──
    ("chrome.exe", AppCategory::Browsing),
    ("msedge.exe", AppCategory::Browsing),
    ("firefox.exe", AppCategory::Browsing),
    ("brave.exe", AppCategory::Browsing),
    ("opera.exe", AppCategory::Browsing),
    ("vivaldi.exe", AppCategory::Browsing),
    ("arc.exe", AppCategory::Browsing),
    ("360chrome.exe", AppCategory::Browsing),
    ("360se.exe", AppCategory::Browsing),
    ("sogouexplorer.exe", AppCategory::Browsing),
    ("maxthon.exe", AppCategory::Browsing),
    ("iexplore.exe", AppCategory::Browsing),
    // ── 影音 ──
    ("potplayermini64.exe", AppCategory::Media),
    ("potplayermini.exe", AppCategory::Media),
    ("mpv.exe", AppCategory::Media),
    ("vlc.exe", AppCategory::Media),
    ("mpc-hc64.exe", AppCategory::Media),
    ("mpc-be64.exe", AppCategory::Media),
    ("kmplayer.exe", AppCategory::Media),
    ("qqplayer.exe", AppCategory::Media),
    ("iqiyi.exe", AppCategory::Media),
    ("qqlive.exe", AppCategory::Media),
    ("cloudmusic.exe", AppCategory::Media),
    ("qqmusic.exe", AppCategory::Media),
    ("spotify.exe", AppCategory::Media),
    ("foobar2000.exe", AppCategory::Media),
    ("aimp.exe", AppCategory::Media),
    ("musicbee.exe", AppCategory::Media),
    ("smplayer.exe", AppCategory::Media),
    ("kodi.exe", AppCategory::Media),
    ("bilibili.exe", AppCategory::Media),
    // ── 游戏（含平台启动器）──
    ("steam.exe", AppCategory::Gaming),
    ("steamwebhelper.exe", AppCategory::Gaming),
    ("epicgameslauncher.exe", AppCategory::Gaming),
    ("galaxyclient.exe", AppCategory::Gaming),
    ("battle.net.exe", AppCategory::Gaming),
    ("riotclientservices.exe", AppCategory::Gaming),
    ("origin.exe", AppCategory::Gaming),
    ("eadesktop.exe", AppCategory::Gaming),
    ("ubisoftconnect.exe", AppCategory::Gaming),
    ("goggalaxy.exe", AppCategory::Gaming),
    ("wegame.exe", AppCategory::Gaming),
    ("uplay.exe", AppCategory::Gaming),
    ("hoyoplay.exe", AppCategory::Gaming),
    ("genshinimpact.exe", AppCategory::Gaming),
    ("yuanshen.exe", AppCategory::Gaming),
    ("starrail.exe", AppCategory::Gaming),
    ("cs2.exe", AppCategory::Gaming),
    ("csgo.exe", AppCategory::Gaming),
    ("valorant.exe", AppCategory::Gaming),
    ("league of legends.exe", AppCategory::Gaming),
    ("dota2.exe", AppCategory::Gaming),
    ("tslgame.exe", AppCategory::Gaming),
    ("minecraft.exe", AppCategory::Gaming),
    ("wow.exe", AppCategory::Gaming),
    ("wowclassic.exe", AppCategory::Gaming),
    ("diablo iv.exe", AppCategory::Gaming),
    ("pathofexile.exe", AppCategory::Gaming),
    ("eldenring.exe", AppCategory::Gaming),
    ("ffxiv_dx11.exe", AppCategory::Gaming),
    ("overwatch.exe", AppCategory::Gaming),
    ("r5apex.exe", AppCategory::Gaming),
    ("cyberpunk2077.exe", AppCategory::Gaming),
    // ── 办公与文件管理 ──
    ("explorer.exe", AppCategory::Working),
    ("notepad.exe", AppCategory::Working),
    ("winrar.exe", AppCategory::Working),
    ("7zfm.exe", AppCategory::Working),
    ("everything.exe", AppCategory::Working),
    ("mstsc.exe", AppCategory::Working),
    ("taskmgr.exe", AppCategory::Working),
    ("calc.exe", AppCategory::Working),
    ("snipaste.exe", AppCategory::Working),
    ("mspaint.exe", AppCategory::Working),
    ("acrobat.exe", AppCategory::Working),
    ("acrord32.exe", AppCategory::Working),
    ("sumatrapdf.exe", AppCategory::Working),
    ("wps.exe", AppCategory::Working),
    ("et.exe", AppCategory::Working),
    ("wpp.exe", AppCategory::Working),
];

/// 内置表 → HashMap（进程级一次构建；`OnceLock` 保证并发只建一次）。
///
/// 为什么不在 `const` 里直接写字面 HashMap：`HashMap` 无 `const` 构造，
/// 而 150 条键值在每次查询时重建是不可接受的（热路径每次前台变化都查表）。
pub(super) fn builtin_map() -> &'static HashMap<&'static str, AppCategory> {
    static MAP: OnceLock<HashMap<&'static str, AppCategory>> = OnceLock::new();
    MAP.get_or_init(|| BUILTIN.iter().copied().collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 表自身的完整性：键全小写、非空、无重复。
    /// 重复键在 HashMap 里是静默覆盖（后写胜），会把一个有意的分类悄悄改成另一个，
    /// 故用测试而不是 `debug_assert`（R12：非测试代码不 panic）。
    #[test]
    fn test_builtin_table_keys_are_lowercase_unique_and_nonempty() {
        let mut seen = std::collections::HashSet::new();
        for (key, cat) in BUILTIN {
            assert!(!key.is_empty(), "空键");
            assert!(
                *key == key.to_lowercase(),
                "内置表键必须小写: {key:?}（查表键已小写化，大写键永远不会被命中）"
            );
            assert!(!key.contains(['\\', '/']), "键不得含路径分隔符: {key:?}");
            assert!(
                key.ends_with(".exe"),
                "内置表键一律带 .exe 后缀: {key:?}（对齐 normalize_key 的契约）"
            );
            assert!(
                seen.insert(*key),
                "重复键 {key:?}（HashMap 会静默覆盖，{cat:?} 被丢掉）"
            );
        }
        // 规模锚：防止将来误删整段（数量只增不减的正常演进见 git 记录）
        assert!(
            BUILTIN.len() >= 140,
            "内置表疑似被误删，当前 {} 条",
            BUILTIN.len()
        );
        assert_eq!(builtin_map().len(), BUILTIN.len(), "建表不得丢条目");
    }
}
