//! ImManager 并发治理用例（阶段四审计 P0/P1）：单飞轮询、登录取消、boot 取消、启停串行、停机终态、
//! 发送超时语义。从 `manager/tests.rs` 拆出（文件体量门禁），夹具与探针适配器复用父模块。

use super::*;

fn spawn_poll(f: &Fx, channel: &'static str) -> tokio::task::JoinHandle<()> {
    let m = f.mgr.clone();
    tokio::spawn(async move { m.poll_login(channel).await })
}

fn spawn_login(f: &Fx, channel: &'static str) -> tokio::task::JoinHandle<()> {
    let m = f.mgr.clone();
    tokio::spawn(async move { m.login(channel).await })
}

#[tokio::test(start_paused = true)]
async fn send_timeout_reports_outcome_unknown() {
    let f = fx();
    let stub = Arc::new(crate::im::test_doubles::StubAdapter::new("qq", "QQ"));
    stub.delays.lock().push_back(Duration::from_secs(120));
    f.registry.register_adapter(stub);
    let out = f.mgr.send(req("qq", "hi")).await;
    assert!(!out.ok);
    let err = out.error.unwrap_or_default();
    assert!(
        is_send_outcome_unknown(&err),
        "超时文案必须带「发送结果未知」关键词（spontaneous L11 防重发依赖它）: {err}"
    );
    assert!(err.contains("25"), "{err}");
    // 普通失败文案不得误判为结果未知
    assert!(!is_send_outcome_unknown("QQ API 403"));
}

#[tokio::test(start_paused = true)]
async fn poll_login_is_single_flight_per_channel() {
    let f = fx();
    let p = ProbeAdapter::new("wechat", true);
    *p.poll_delay.lock() = Duration::from_secs(35);
    f.registry.register_adapter(p.clone());
    f.mgr.login("wechat").await;

    // 前端 2s 定时器在 35s 长轮询期间不断触发：只有第一次真正发出
    let mut ticks = Vec::new();
    for _ in 0..5 {
        ticks.push(spawn_poll(&f, "wechat"));
        tokio::time::sleep(Duration::from_secs(2)).await;
    }
    for t in ticks {
        t.await.expect("join");
    }
    assert_eq!(
        p.poll_calls.load(Ordering::SeqCst),
        1,
        "在飞期间的重复触发被忽略"
    );
    assert_eq!(payloads(&f.events, EVENT_IM_LOGIN_RESULT).len(), 1);

    // 守卫释放后可以再轮询
    f.mgr.poll_login("wechat").await;
    assert_eq!(p.poll_calls.load(Ordering::SeqCst), 2);
}

#[tokio::test(start_paused = true)]
async fn cancel_login_aborts_the_in_flight_poll_without_emitting() {
    let f = fx();
    let p = ProbeAdapter::new("wechat", true);
    *p.poll_delay.lock() = Duration::from_secs(35);
    p.poll_results.lock().push(Ok(LoginPollOutcome {
        confirmed: true,
        ..Default::default()
    }));
    f.registry.register_adapter(p.clone());
    f.mgr.login("wechat").await;
    let h = spawn_poll(&f, "wechat");
    tokio::time::sleep(Duration::from_secs(1)).await;

    f.mgr.cancel_login("wechat");
    h.await.expect("join");
    assert!(
        payloads(&f.events, EVENT_IM_LOGIN_RESULT).is_empty(),
        "取消后不再广播结果"
    );
    assert_eq!(
        p.boots.load(Ordering::SeqCst),
        0,
        "取消的轮询不得触发确认后的重启"
    );
    // 守卫已释放、会话已作废：再轮询无任何动作
    f.mgr.poll_login("wechat").await;
    assert_eq!(p.poll_calls.load(Ordering::SeqCst), 1);
}

#[tokio::test(start_paused = true)]
async fn cancel_login_aborts_the_in_flight_login_and_never_pops_the_prompt_back() {
    let f = fx();
    let p = ProbeAdapter::new("wechat", true);
    *p.login_delay.lock() = Duration::from_secs(10);
    f.registry.register_adapter(p.clone());
    let h = spawn_login(&f, "wechat");
    tokio::time::sleep(Duration::from_secs(1)).await;

    f.mgr.cancel_login("wechat");
    h.await.expect("join");
    assert!(
        payloads(&f.events, EVENT_IM_LOGIN_PROMPT).is_empty(),
        "已关闭的弹窗不得被事后的 login-prompt 弹回"
    );
    assert!(payloads(&f.events, EVENT_IM_LOGIN_FAIL).is_empty());
    f.mgr.poll_login("wechat").await;
    assert_eq!(
        p.poll_calls.load(Ordering::SeqCst),
        0,
        "待确认提示也不得残留"
    );
}

#[tokio::test(start_paused = true)]
async fn a_newer_login_supersedes_the_older_in_flight_one() {
    let f = fx();
    let p = ProbeAdapter::new("wechat", true);
    *p.login_delay.lock() = Duration::from_secs(10);
    f.registry.register_adapter(p.clone());
    let first = spawn_login(&f, "wechat");
    tokio::time::sleep(Duration::from_secs(1)).await;
    *p.login_result.lock() = Ok(LoginPrompt {
        prompt_url: "qr://2".into(),
        payload: json!("P2"),
    });
    f.mgr.login("wechat").await;
    first.await.expect("join");
    assert_eq!(
        payloads(&f.events, EVENT_IM_LOGIN_PROMPT),
        vec![json!({ "channel": "wechat", "promptUrl": "qr://2" })],
        "只有最新一次登录的提示被广播"
    );
}

static SLOW_PROBE: OnceLock<Arc<ProbeAdapter>> = OnceLock::new();

fn slow_factory_create() -> Result<Arc<dyn ImChannelAdapter>, String> {
    let p = SLOW_PROBE.get_or_init(|| {
        let p = ProbeAdapter::new("slow-probe", true);
        *p.boot_delay.lock() = Duration::from_secs(60);
        p
    });
    Ok(p.clone())
}

#[tokio::test(start_paused = true)]
async fn cancel_login_also_cancels_the_on_demand_boot() {
    let f = fx();
    f.registry.register_factory(ChannelFactory {
        channel_id: "slow-probe",
        label: "慢探针",
        create: slow_factory_create,
    });
    let h = spawn_login(&f, "slow-probe");
    tokio::time::sleep(Duration::from_secs(1)).await;
    f.mgr.cancel_login("slow-probe");
    h.await.expect("join");

    let probe = SLOW_PROBE.get().expect("工厂已创建").clone();
    assert!(
        payloads(&f.events, EVENT_IM_LOGIN_FAIL).is_empty(),
        "登录被取消时不应再报「渠道启动失败」"
    );
    assert!(
        probe.stops.load(Ordering::SeqCst) >= 1,
        "被取消的 boot 要回收适配器"
    );
    assert_eq!(probe.active_boots.load(Ordering::SeqCst), 0);
    assert_eq!(probe.status(), ImChannelStatus::Disconnected);
}

#[tokio::test(start_paused = true)]
async fn stop_cancels_an_in_flight_boot_and_reclaims_the_adapter() {
    let f = fx();
    let p = ProbeAdapter::new("qq", false);
    *p.boot_delay.lock() = Duration::from_secs(60);
    f.registry.register_adapter(p.clone());
    let m = f.mgr.clone();
    let start = tokio::spawn(async move { m.start_channel("qq").await });
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert_eq!(p.active_boots.load(Ordering::SeqCst), 1);

    f.mgr.stop_channel("qq").await;
    assert_eq!(
        start.await.expect("join"),
        Err(BOOT_CANCELLED.to_string()),
        "stop 要真正取消在飞的 boot，而不是等它自然结束"
    );
    assert_eq!(p.active_boots.load(Ordering::SeqCst), 0);
    assert!(p.stops.load(Ordering::SeqCst) >= 1);
    assert_eq!(f.mgr.status("qq"), ImChannelStatus::Disconnected);
}

#[tokio::test(start_paused = true)]
async fn concurrent_restarts_are_serialized_and_never_overlap_boots() {
    let f = fx();
    let p = ProbeAdapter::new("qq", false);
    *p.boot_delay.lock() = Duration::from_secs(5);
    f.registry.register_adapter(p.clone());

    // setup 自启动 / 自动重登 / 设置页 imRestart 同时压过来
    let (a, b, c) = tokio::join!(
        f.mgr.restart("qq"),
        f.mgr.restart("qq"),
        f.mgr.restart("qq")
    );
    assert_eq!(
        p.max_active_boots.load(Ordering::SeqCst),
        1,
        "同一渠道任何时刻只允许一个 boot 在飞（否则形成孤儿连接）"
    );
    assert_eq!(a, Err(BOOT_CANCELLED.to_string()), "先来者被后来者覆盖");
    assert_eq!(b, Ok(()));
    assert_eq!(c, Ok(()));
    assert_eq!(f.mgr.status("qq"), ImChannelStatus::Connected);
    assert_eq!(p.active_boots.load(Ordering::SeqCst), 0);
}

#[tokio::test(start_paused = true)]
async fn shutdown_cancels_in_flight_boot_and_is_terminal() {
    let f = fx();
    let p = ProbeAdapter::new("qq", false);
    *p.boot_delay.lock() = Duration::from_secs(60);
    f.registry.register_adapter(p.clone());
    let m = f.mgr.clone();
    let start = tokio::spawn(async move { m.start_channel("qq").await });
    tokio::time::sleep(Duration::from_secs(1)).await;

    f.mgr.shutdown().await;
    assert_eq!(
        start.await.expect("join"),
        Err(BOOT_CANCELLED.to_string()),
        "停机要取消正在 boot 的渠道"
    );
    assert_eq!(p.active_boots.load(Ordering::SeqCst), 0);
    assert_eq!(f.mgr.status("qq"), ImChannelStatus::Disconnected);

    // 停机是终态：ordered_shutdown 之后不得再被异步拉起
    let boots = p.boots.load(Ordering::SeqCst);
    assert_eq!(
        f.mgr.start_channel("qq").await,
        Err(MANAGER_STOPPED.to_string())
    );
    assert_eq!(f.mgr.restart("qq").await, Err(MANAGER_STOPPED.to_string()));
    f.mgr.start().await;
    f.mgr.login("qq").await;
    assert_eq!(p.boots.load(Ordering::SeqCst), boots, "停机后不得再 boot");
    assert!(payloads(&f.events, EVENT_IM_LOGIN_PROMPT).is_empty());
    assert!(payloads(&f.events, EVENT_IM_LOGIN_FAIL).is_empty());
}
