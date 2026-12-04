use super::*;

/// 测试专用：初始化 SECRETS_DIR 到一个固定临时目录（OnceLock 单次生效，
/// 所有测试共用同一路径，用唯一 provider_id 隔离）。返回该目录。
pub(crate) fn init_test_secrets_dir() -> PathBuf {
    let dir = std::env::temp_dir().join("yeli-keyring-tests");
    let _ = std::fs::create_dir_all(&dir);
    KeychainManager::init(&dir);
    dir
}

/// 进用例先扫掉**自己前缀**的历史残留：用例 panic 时尾部的 `drop` + 清理不会跑 ⇒
/// 红一轮就在共享临时目录里多留一个假"密钥文件"（评审批次 80 的 M3 已因此积过 6 个；
/// 本批做变异演示时又留下 2 个 `delete-tmp-*.bin.tmp`，因为那时 `.tmp` 那条还没套这条规矩）。
/// 扫不动的（仍被句柄占住）打印出来，不静默吞。
fn sweep_own_leftovers(secrets: &std::path::Path, prefix: &str) {
    let Ok(rd) = std::fs::read_dir(secrets) else {
        return;
    };
    for e in rd.flatten() {
        if !e.file_name().to_string_lossy().starts_with(prefix) {
            continue;
        }
        let p = e.path();
        if std::fs::remove_file(&p).is_err() {
            println!("[keyring-test] 残留清不掉（被占住或是目录），需手工处理: {p:?}");
            let _ = std::fs::remove_dir(&p);
        }
    }
}

/// 另一族残留：有些用例把文件写在**自己的**临时目录（`yeli-keyring-fs-<uuid>` 等）而不是共享
/// SECRETS_DIR —— 目录名每次都不一样，上面那个按前缀扫共享目录的 helper 救不到它。用例中途
/// panic ⇒ 目录永久留在 %TEMP%（评审批次 94+95 的 m-3）。进这类用例前按前缀清掉历史份。
/// 前缀是本 crate 专有的 `yeli-keyring-*`，碰不到别人的临时文件；清不掉会打印，不静默吞。
fn sweep_stale_test_dirs(prefixes: &[&str]) {
    let tmp = std::env::temp_dir();
    let Ok(rd) = std::fs::read_dir(&tmp) else {
        return;
    };
    for e in rd.flatten() {
        let name = e.file_name().to_string_lossy().to_string();
        if !prefixes.iter().any(|p| name.starts_with(p)) {
            continue;
        }
        let p = e.path();
        if let Err(err) = std::fs::remove_dir_all(&p) {
            println!("[keyring-test] 历史临时目录清不掉（多半被占住），需手工处理: {p:?} — {err}");
        }
    }
}

#[test]
fn test_service_name_not_empty() {
    // SERVICE_NAME is a private constant; verify via behavior that
    // empty API key triggers early return without keychain access.
    let result = KeychainManager::set_api_key("__test_provider__", "");
    assert!(result.is_ok());
}

#[test]
fn test_keychain_errors_are_displayable() {
    // AppError (used instead of a separate KeychainError) should implement Display
    let err = AppError::Internal("keyring get_password failed: no entry".to_string());
    let msg = format!("{}", err);
    assert!(!msg.is_empty());
    assert!(msg.contains("内部错误"));
}

#[test]
fn test_keychain_errors_are_debuggable() {
    let err = AppError::Internal("keyring get_password failed: no entry".to_string());
    let msg = format!("{:?}", err);
    assert!(!msg.is_empty());
    assert!(msg.contains("keyring get_password failed"));
}

/// SECRETS_DIR 未初始化时 get 不得 panic，仅返回 keyring 结果。
/// 注意：本测试运行在**已初始化**的环境（并行测试可能已 init），
/// 因此改为验证「不 panic + 返回 Result」。真正的"未初始化"行为无法
/// 在 OnceLock 单次设置下复现，此处保留语义检查。
#[test]
fn test_get_api_key_never_panics() {
    let result = KeychainManager::get_api_key("__never_initialized__");
    assert!(result.is_ok(), "get_api_key 不得 panic，应返回 Result");
}

/// sanitize 确定性：同一输入 → 同一文件名；不含路径分隔符；以 .bin 结尾
#[test]
fn test_sanitize_provider_id_deterministic() {
    let a = secret_file_name("ai/1");
    let b = secret_file_name("ai/1");
    assert_eq!(a, b, "同一输入必须确定性产出同一文件名");
    assert!(!a.contains('/') && !a.contains('\\'), "不得含路径分隔符");
    assert!(a.ends_with(".bin"), "文件名必须以 .bin 结尾");
    // 不同输入（sanitize 后相同）必须产出不同文件名（哈希后缀防碰撞）
    assert_ne!(
        secret_file_name("a/b"),
        secret_file_name("a_b"),
        "sanitize 碰撞必须被哈希后缀区分"
    );
}

/// DPAPI 文件层 roundtrip（注入 tempfile 目录，绕开全局 SECRETS_DIR）
#[cfg(windows)]
#[test]
fn test_secret_file_roundtrip_injected_dir() {
    // 这两个用例把文件写在**自己**的临时目录里（不是共享 SECRETS_DIR）⇒ 前一族的 sweep 覆盖不到它们：
    // 中途 panic 就永久留下一个 `yeli-keyring-fs-<uuid>` 目录（评审批次 94+95 的 m-3）。
    sweep_stale_test_dirs(&["yeli-keyring-fs-"]);
    let dir = std::env::temp_dir().join(format!("yeli-keyring-fs-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).expect("create dir");
    let id = format!("provider/{}", uuid::Uuid::new_v4());

    write_secret_file(&dir, &id, "sk-dpapi-key").expect("write");
    let got = read_secret_file(&dir, &id).expect("read");
    assert_eq!(got, Some("sk-dpapi-key".into()));

    // 覆写时旧文件正被一个普通读句柄开着：必须直接替换成功（write_secret_file 不再先删再改名），
    // 且不留 .tmp。钉的是它依赖的 rename 语义，不是「先删」的那个空窗（后者没法确定性造出来）。
    let reader = std::fs::File::open(dir.join(secret_file_name(&id))).expect("open reader");
    write_secret_file(&dir, &id, "sk-dpapi-key-2").expect("overwrite while held");
    drop(reader);
    let got = read_secret_file(&dir, &id).expect("read after overwrite");
    assert_eq!(got, Some("sk-dpapi-key-2".into()));
    assert!(
        !dir.join(format!("{}.tmp", secret_file_name(&id))).exists(),
        "覆写成功后不得留 .tmp"
    );

    delete_secret_file(&dir, &id).expect("delete");
    let gone = read_secret_file(&dir, &id).expect("read after delete");
    assert_eq!(gone, None, "删除后文件必须不可见");

    let _ = std::fs::remove_dir_all(&dir);
}

/// 未写入的文件读取返回 None（不报错）
#[cfg(windows)]
#[test]
fn test_secret_file_missing_reads_none() {
    sweep_stale_test_dirs(&["yeli-keyring-miss-"]);
    let dir = std::env::temp_dir().join(format!("yeli-keyring-miss-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).expect("create dir");
    let got = read_secret_file(&dir, "nonexistent").expect("read missing");
    assert_eq!(got, None);
    let _ = std::fs::remove_dir_all(&dir);
}

/// 持久化语义：set 后 get_api_key 必须读回同一 key。
/// 落点不固定——Credential Manager 可用则 keyring 持有，否则 DPAPI 文件兜底；
/// 断言只关心「set → get 往返一致」，且不 panic。
#[cfg(windows)]
#[test]
fn test_set_api_key_reads_back() {
    let dir = init_test_secrets_dir();
    // 这台机器上 set 会走 keyring、不落文件；CredMan 不可用的机器上它就落文件 ⇒ 一样得自扫
    sweep_own_leftovers(&dir.join("secrets"), "persist-");
    let id = format!("persist-{}", uuid::Uuid::new_v4());
    KeychainManager::set_api_key(&id, "sk-persist-key").expect("set");
    let got = KeychainManager::get_api_key(&id).expect("get");
    assert_eq!(got, Some("sk-persist-key".into()), "set 后必须能读回");
    // 清理：delete_api_key 现在会回读终态，删不干净就返回 Err（不再是 best-effort）
    KeychainManager::delete_api_key(&id).expect("delete");
    let _ = dir;
}

/// 运维建议（写入测试注释）：卸载/重装应用后，Windows Credential Manager 可能
/// 残留 SERVICE=yeli 的凭据条目（卸载程序不走本模块，不清理系统凭据），需手动清理：
/// 控制面板 → 凭据管理器 → Windows 凭据 → 删除「yeli」条目。
///
/// delete_api_key 双删语义验证：set → get 读回 → delete → get 必须返回 None
/// （keyring 条目 + DPAPI 文件双删，凭据全清，无残留）。落点不固定（Credential
/// Manager 或 DPAPI 文件兜底），断言只关心「delete 后读不到任何 key」。
#[cfg(windows)]
#[test]
fn test_delete_api_key_clears_credentials() {
    let dir = init_test_secrets_dir();
    sweep_own_leftovers(&dir.join("secrets"), "delete-clears-");
    let id = format!("delete-clears-{}", uuid::Uuid::new_v4());
    KeychainManager::set_api_key(&id, "sk-delete-key").expect("set");
    assert_eq!(
        KeychainManager::get_api_key(&id).expect("get after set"),
        Some("sk-delete-key".into()),
        "set 后必须能读回"
    );
    KeychainManager::delete_api_key(&id).expect("delete");
    assert_eq!(
        KeychainManager::get_api_key(&id).expect("get after delete"),
        None,
        "delete 后凭据必须全清（keyring 条目与 DPAPI 文件双删）"
    );
    let _ = dir;
}

/// delete 对不存在的 key 幂等：keyring NoEntry 与文件 NotFound 均视为成功，
/// 返回 Ok、不 panic。未 set 过的 provider_id 直接 delete 必须可安全重入。
#[cfg(windows)]
#[test]
fn test_delete_api_key_idempotent_for_missing() {
    let dir = init_test_secrets_dir();
    let id = format!("delete-missing-{}", uuid::Uuid::new_v4());
    KeychainManager::delete_api_key(&id).expect("delete missing key must be Ok");
    let _ = dir;
}

/// **删除失败不得谎报成功**：密钥文件仍在、但删不掉 ⇒ 判据（终态回读）必须给 Err 并点名
/// 是哪一层。旧实现两层删除都写 `let _ =` 后无条件 `Ok(())` ⇒ 撤销变成一句提示框。
/// ⚠️ 这条用例钉的是"判住残留 + 点名层级"，**不是**"密文仍可被解出"：探针文件是 0 字节，
/// DPAPI 解空串 ⇒ `get_api_key` 读到 `Some("")` ⇒ 终态判据照样判残留；真实密钥的读取路径
/// 由 `test_secret_file_roundtrip_injected_dir` 与 `test_delete_api_key_clears_credentials` 覆盖。
///
/// 失败造法：另开一个不给 `FILE_SHARE_DELETE` 的句柄占住文件 ⇒ DeleteFileW 报
/// sharing 类错误、**不是** NotFound ⇒ 走的确实是真·失败臂。（`share_mode(0)` 不行：
/// std 把 0 当"未设置"换成全共享。先试过「同名目录占位」，那是**假探针**：std 给路径
/// 补尾随 `\` 让目录场景失败，拿回来的是 ERROR_FILE_NOT_FOUND → ErrorKind::NotFound
/// → 被折叠成 Ok，压根没进失败臂。）
/// 两层都必须尝试（不早退）⇒ 错误里点名每一层；只带 provider_id 与 io 错误，
/// 不带密钥内容（R2.4.1）。**判别边界**：本用例只造得出"文件层失败"，
/// keyring 层的失败臂由 `test_delete_api_key_ok_when_keyring_errors_but_nothing_remains`
/// 钉住（超长 id ⇒ 确定性非 NoEntry 错误）；文件层的失败臂由本用例与
/// `test_delete_api_key_clears_the_tmp_sibling_too` 钉住。
/// ✅ 评审 M2 说的"两层都不早退没有用例能区分"已经补了一半：
/// `test_delete_api_key_sweeps_every_carrier_even_when_one_is_stuck` 钉住"一个载体删不掉
/// 不许阻止扫另一个"（把 `delete_secret_file` 改成早退 ⇒ 恰好那一条红）。
/// ⚠️ 另一半"**keyring 报错时仍要扫文件层**"在本机不可构造（唯一杠杆是超长 id，而它的
/// secrets 文件名会撞单段 255 字符上限，实测 `ERROR_INVALID_NAME`）⇒ 那一句只有类型系统
/// 担保（`Revocation` 让"问不到"无法伪装成 `Verified`），红仍然给不出来。
#[cfg(windows)]
#[test]
fn test_delete_api_key_reports_residue_when_file_removal_fails() {
    use std::os::windows::fs::OpenOptionsExt;
    // FILE_SHARE_READ(0x1) | FILE_SHARE_WRITE(0x2)，**故意不给** FILE_SHARE_DELETE(0x4)
    const DENY_DELETE: u32 = 0x1 | 0x2;
    // `init` 会在传入目录后再拼一层 `secrets` ⇒ init_test_secrets_dir() 的返回值
    // 是 app_data_dir，**不是** delete_secret_file 实际使用的目录（踩过一次：探针
    // 把文件造在上层，delete_api_key 在 `secrets/` 里查不到东西、按 NotFound 返回 Ok）。
    let secrets = init_test_secrets_dir().join("secrets");
    std::fs::create_dir_all(&secrets).expect("secrets 目录");
    // 红一轮就会在共享目录里留下一个占住的"密钥文件"（评审 M3）⇒ 进用例先扫自己的前缀。
    sweep_own_leftovers(&secrets, "delete-residue-");
    let id = format!("delete-residue-{}", uuid::Uuid::new_v4());
    let path = secrets.join(secret_file_name(&id));
    let _held = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .share_mode(DENY_DELETE)
        .open(&path)
        .expect("以不给 FILE_SHARE_DELETE 的模式占住密钥文件");
    // 前提自证：探针没造出"删不掉"的话，本用例的结论就是空的 ⇒ 直接响，别让它绿着骗人。
    let premise =
        delete_secret_file(&secrets, &id).expect_err("前提不成立：独占句柄没能令 remove_file 失败");
    assert!(
        path.exists(),
        "前提不成立：remove_file 报「失败」却把文件删掉了，实际: {premise}"
    );

    let err =
        KeychainManager::delete_api_key(&id).expect_err("文件删不掉时必须返回 Err，不能谎报已删除");
    let msg = err.to_string();
    assert!(
        msg.contains("secrets 文件"),
        "错误必须点名失败的那一层，实际: {msg}"
    );

    drop(_held);
    KeychainManager::delete_api_key(&id).expect("句柄释放后必须能真正删掉并返回 Ok");
    assert!(!path.exists(), "Ok 的前提是文件真的没了");
}

/// 反向缺陷（评审批次 80 B1）：**keyring 层报错 ≠ 那里有残留**。
/// 本模块自己支持"Credential Manager 不可用 ⇒ key 只存 DPAPI 文件"的形态（见文件头
/// B4 说明与 `get_api_key` 的兜底臂），而 `windows-native` 只把 `ERROR_NOT_FOUND` 折成
/// `NoEntry`：无桌面会话拿到的 `NoStorageAccess` / `PlatformFailure` 都是"其它错误"。
/// 上一批把"任何非 NoEntry"当成残留 ⇒ 那种机器上文件明明删掉了、密钥确实没了，却每次
/// 撤销都返回 Err，用户看到的是「密钥可能仍在本机可读」—— 与谎报成功是同一枚硬币的反面。
///
/// 这里用 600 字符的 provider_id 做**代理**：`windows-native` 对超长 user 直接 `TooLong`
/// （既不是 NoEntry 也不是"那里有东西"），本机可确定性复现 ⇒ 真正测的是判据形态，
/// 不是凭据长度。终态判据应为"本机读不到任何 key ⇒ Ok"。
#[cfg(windows)]
#[test]
fn test_delete_api_key_ok_when_keyring_errors_but_nothing_remains() {
    init_test_secrets_dir();
    let id = format!("no-residue-{}", "x".repeat(600));
    assert_eq!(
        KeychainManager::get_api_key(&id).expect("keyring 报错时 get 必须回落到文件层"),
        None,
        "前提：本机两层都读不到这个 key"
    );
    // 三值：既不能谎报失败（不是 Err），也**不能谎报成功**（不是 Verified）—— 那一层没被看见。
    let outcome = KeychainManager::delete_api_key(&id)
        .expect("两层都没有残留时，keyring 层的错误不得被当成删除失败");
    assert!(
        matches!(&outcome, Revocation::Unverified(note) if note.contains("keyring")),
        "keyring 报错时必须给 Unverified 并点名是哪一层，实际: {outcome:?}"
    );
}

/// 撤销必须连**写失败的中间态**一起清掉：`write_secret_file` 先落 `<name>.bin.tmp`
/// 再 rename，rename 失败（目标被别的进程占住 —— 正是上面那条用例造的场景）时密文就留在
/// `.tmp` 里。旧 `delete_secret_file` 只删 `<name>.bin` ⇒ 用户点「删除密钥」、终态回读是
/// `None`、界面报"已删除"，而 DPAPI 密文还在盘上（用户级加密，同用户任意进程可解）。
/// 评审批次 81-82 的 N1：这是"终态判据"自己没看到的第三条残留路径。
#[cfg(windows)]
#[test]
fn test_delete_api_key_clears_the_tmp_sibling_too() {
    let secrets = init_test_secrets_dir().join("secrets");
    std::fs::create_dir_all(&secrets).expect("secrets 目录");
    // 这条用例正是"红一轮就留一个 .bin.tmp"的那一个（本批变异演示留下 2 个）⇒ 补上同一规矩
    sweep_own_leftovers(&secrets, "delete-tmp-");
    let id = format!("delete-tmp-{}", uuid::Uuid::new_v4());
    let tmp = secrets.join(format!("{}.tmp", secret_file_name(&id)));
    std::fs::write(&tmp, b"\x01\x02 not-a-real-credential").expect("造出 rename 失败的 .tmp 残留");
    assert!(tmp.exists(), "前提：.tmp 得先在");

    let outcome = KeychainManager::delete_api_key(&id)
        .expect("含 .tmp 在内的所有载体都清了，才允许报删除成功");
    assert!(!tmp.exists(), "撤销后 .tmp 里的密文不得留在盘上");
    assert_eq!(
        outcome,
        Revocation::Verified,
        "两层都可观测且都干净 ⇒ Verified"
    );
}

/// 队列①（评审批次 81-82 的 M2）：**"一个载体删不掉"不许阻止扫另一个载体**。
/// 形状：`<name>.bin` 被一个不给 `FILE_SHARE_DELETE` 的句柄占住（删不动），同目录另有
/// 一份可正常删除的 `<name>.bin.tmp`。正确结论是两件事同时成立：返回 `Err`（点名 `.bin`）
/// **且** `.tmp` 真的没了。
/// 为什么需要这条：批 85 那条只造了一个载体，把 `delete_secret_file` 改成"第一个失败就
/// return"仍然全绿 —— 那正是"我测过了"≠"改了会有东西变红"。
/// ⚠️ **同族的另一格在本机不可构造，明写不覆盖**："`keyring 报错时仍要扫文件层`"要的是
/// 超长 id（唯一能确定性拿到非 `NoEntry` keyring 错误的杠杆）+ 一个真实存在的 secrets 文件，
/// 而超长 id 的文件名会撞 Windows 单段 255 字符上限 —— 实测 `OpenOptions::open` 报
/// `code 123 / ERROR_INVALID_NAME`，所以那一句仍只有文档担保，没有红可给。
#[cfg(windows)]
#[test]
fn test_delete_api_key_sweeps_every_carrier_even_when_one_is_stuck() {
    use std::os::windows::fs::OpenOptionsExt;
    const DENY_DELETE: u32 = 0x1 | 0x2;
    let secrets = init_test_secrets_dir().join("secrets");
    std::fs::create_dir_all(&secrets).expect("secrets 目录");
    sweep_own_leftovers(&secrets, "delete-stuck-");
    let id = format!("delete-stuck-{}", uuid::Uuid::new_v4());
    let stem = secret_file_name(&id);
    let main = secrets.join(&stem);
    let tmp = secrets.join(format!("{stem}.tmp"));
    std::fs::write(&tmp, b"\x01\x02 tmp-carrier").expect("造出可删的 .tmp 载体");
    let held = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .share_mode(DENY_DELETE)
        .open(&main)
        .expect("以不给 FILE_SHARE_DELETE 的模式占住主文件");
    // 前提自证：句柄没让 remove 失败的话，这条用例的结论同样是空的
    let premise = delete_secret_file(&secrets, &id).expect_err("前提：独占句柄应令删除失败");
    assert!(
        main.exists(),
        "前提不成立：删除报了失败却把主文件删掉了，实际: {premise}"
    );
    assert!(
        !tmp.exists(),
        "「一个载体删不掉」不许阻止扫另一个载体 —— delete_secret_file 里改成早退就在这格红"
    );

    // 再造一份可删载体，问整条 delete_api_key：报残留的同时也必须把 .tmp 清掉
    std::fs::write(&tmp, b"\x01\x02 tmp-carrier-2").expect("重造 .tmp 载体");
    let err = KeychainManager::delete_api_key(&id).expect_err("主载体还在 ⇒ 必须判残留，不得 Ok");
    assert!(
        err.to_string().contains(&format!("`{stem}`")),
        "错误要点名到**真实文件名**（占位写法 `<name>.bin` 对任何 provider 都长一样），实际: {err}"
    );
    assert!(
        !tmp.exists(),
        "撤销必须把所有可删载体清干净，即使同一层里另一个载体失败了，实际: {err}"
    );

    drop(held);
    std::fs::remove_file(&main).ok();
    std::fs::remove_file(&tmp).ok();
}

/// 两个载体**都**删不动时，诊断必须两条都点名（评审批次 89 的 m2，给批 87 的 m3 修上牙）。
/// 为什么单独立一条：批 87 把 `failed = Some(e)` 换成 `Vec` 之后，**没有任何用例会为"少报一条"
/// 变红** —— 已有的那条只占住一个载体，另一个是"可删"的，所以把 `Vec` 退回 `Option` 依然全绿。
/// 判据落在**文案**上（两个真实文件名都必须在），不落在"报没报错"上。
/// 清理放在**开头**（`sweep_own_leftovers`）：这条用例有 `expect_err`，中间任何断言失败都会
/// 直接展开、尾部清理不执行 ⇒ 否则每红一轮就在共享临时目录里多留两个 DPAPI 形状的残留。
#[cfg(windows)]
#[test]
fn test_delete_secret_file_names_every_carrier_when_both_are_stuck() {
    use std::os::windows::fs::OpenOptionsExt;
    const DENY_DELETE: u32 = 0x1 | 0x2;
    let secrets = init_test_secrets_dir().join("secrets");
    std::fs::create_dir_all(&secrets).expect("secrets 目录");
    sweep_own_leftovers(&secrets, "both-stuck-");
    let id = format!("both-stuck-{}", uuid::Uuid::new_v4());
    let stem = secret_file_name(&id);
    let mut held = Vec::new();
    for suffix in ["", ".tmp"] {
        let path = secrets.join(format!("{stem}{suffix}"));
        held.push(
            std::fs::OpenOptions::new()
                .write(true)
                .create(true)
                .share_mode(DENY_DELETE)
                .open(&path)
                .unwrap_or_else(|e| panic!("前提：占住 {path:?} 要成功，实际 {e}")),
        );
    }
    let err = delete_secret_file(&secrets, &id).expect_err("两个载体都被独占 ⇒ 必须失败，不得 Ok");
    let msg = err.to_string();
    assert!(
        msg.contains(&format!("`{stem}`")),
        "主载体没被点名（少报一条）：{msg}"
    );
    assert!(
        msg.contains(&format!("`{stem}.tmp`")),
        "rename 失败的中间态没被点名（少报另一条）：{msg}"
    );
    for h in held {
        drop(h);
    }
    for suffix in ["", ".tmp"] {
        std::fs::remove_file(secrets.join(format!("{stem}{suffix}"))).ok();
    }
}

/// `Verified` 那一侧：只有两层都被看见过且都干净，才许说「已清除」。
#[test]
fn test_cleared_wording_says_done_only_when_verified() {
    assert_eq!(cleared_wording(&Revocation::Verified), "已清除");
}

/// `Unverified` 那一侧（评审批次 89 的 B89-1，口径由评审批次 91 的 m 项收紧）：**全等**断言。
///
/// 为什么不再是两条 `contains`：旧写法断 `w.contains("问不到")`，而夹具自己给的 note 就写着
/// 「目录状态当前问不到」⇒ 把 `cleared_wording` 的 Unverified 分支改成 `"问不到"` 也全绿，
/// 断言被夹具喂饱（评审批次 91 实测）。夹具的 note 现在故意取一个既不含「已清除」也不含
/// 「问不到」的文本，让这条断言只能由**措辞本身**满足。
///
/// 全等意味着改这句要同时改这里 —— 这是有意的：这句是用户看得见的事实陈述，
/// 「问不到那一层」到底怎么说，归 `keyring` 所有，改它必须是一次有意识的编辑。
#[test]
fn test_cleared_wording_keeps_the_doubt_when_a_layer_is_unaskable() {
    let w = cleared_wording(&Revocation::Unverified(
        "carrier `media-gen.bin.tmp`: 拒绝访问 (os error 5)".to_string(),
    ));
    assert_eq!(w, "从可确认的位置清除（有一层当前问不到）");
}
