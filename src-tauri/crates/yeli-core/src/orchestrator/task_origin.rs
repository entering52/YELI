use std::future::Future;

tokio::task_local! {
    static ORIGIN: (String, String);
}

// 仅宿主绑定逻辑线程；不从模型参数或当前活跃订阅者推断归属。
pub(crate) async fn scope<F: Future>(session_id: &str, thread_id: &str, future: F) -> F::Output {
    ORIGIN
        .scope((session_id.to_string(), thread_id.to_string()), future)
        .await
}

pub(crate) fn current_thread_id(session_id: &str) -> Option<String> {
    ORIGIN
        .try_with(|(session, thread)| (session == session_id).then(|| thread.clone()))
        .ok()
        .flatten()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn interleaved_threads_keep_their_origin() {
        let read = || async {
            tokio::task::yield_now().await;
            current_thread_id("default")
        };
        let (a, b) = tokio::join!(
            scope("default", "thread-a", read()),
            scope("default", "thread-b", read())
        );
        assert_eq!(a.as_deref(), Some("thread-a"));
        assert_eq!(b.as_deref(), Some("thread-b"));
        assert_eq!(current_thread_id("default"), None);
    }

    #[tokio::test]
    async fn origin_is_session_bound_and_not_inherited_by_detached_work() {
        scope("A", "thread-a", async {
            assert_eq!(current_thread_id("B"), None);
            assert_eq!(current_thread_id("A").as_deref(), Some("thread-a"));
            let detached = tokio::spawn(async { current_thread_id("A") });
            assert_eq!(detached.await.unwrap(), None);
            scope("B", "thread-b", async {
                assert_eq!(current_thread_id("A"), None);
                assert_eq!(current_thread_id("B").as_deref(), Some("thread-b"));
            })
            .await;
            assert_eq!(current_thread_id("A").as_deref(), Some("thread-a"));
        })
        .await;
        assert_eq!(current_thread_id("A"), None);
    }

    #[tokio::test]
    async fn dropping_pending_scope_leaves_no_origin() {
        use futures_util::FutureExt;
        let mut pending = Box::pin(scope("A", "thread-a", async {
            assert_eq!(current_thread_id("A").as_deref(), Some("thread-a"));
            std::future::pending::<()>().await;
        }));
        assert!(pending.as_mut().now_or_never().is_none());
        assert_eq!(current_thread_id("A"), None);
        drop(pending);
        assert_eq!(current_thread_id("A"), None);
    }
}
