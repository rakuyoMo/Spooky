//! 协调器开关短路、指纹 LRU 去重、非阻塞作用域抢占与确定性门禁取消测试。

use std::sync::{Arc, Condvar, Mutex};

use crate::runtime::{CancelToken, runtime};

use super::{
    DiffSyntaxHighlightRequest, SyntaxHighlightCoordinator, SyntaxHighlightRequest, SyntaxStyle,
    decode_syntax_lines,
};

#[test]
fn coordinator_short_circuits_and_deduplicates_by_fingerprint() {
    assert!(SyntaxHighlightCoordinator::effective_enabled(
        true, false, false
    ));
    assert!(!SyntaxHighlightCoordinator::effective_enabled(
        false, false, false
    ));
    assert!(!SyntaxHighlightCoordinator::effective_enabled(
        true, true, false
    ));
    assert!(SyntaxHighlightCoordinator::effective_enabled(
        true, true, true
    ));

    let coordinator = SyntaxHighlightCoordinator::new();

    runtime().block_on(async {
        let cancel = CancelToken::new();

        // 禁用或超出字节上限时直接短路返回空缓冲
        let disabled = coordinator
            .highlight_encoded(
                SyntaxHighlightRequest {
                    scope: Some("s1".to_owned()),
                    fingerprint: vec![1],
                    text: "let x = 1".to_owned(),
                    language: "swift".to_owned(),
                    syntax_enabled: false,
                    max_bytes: None,
                },
                cancel.clone(),
            )
            .await;
        assert!(disabled.is_empty());

        let oversized = coordinator
            .highlight_encoded(
                SyntaxHighlightRequest {
                    scope: Some("s1".to_owned()),
                    fingerprint: vec![2],
                    text: "let x = 1".to_owned(),
                    language: "swift".to_owned(),
                    syntax_enabled: true,
                    max_bytes: Some(4),
                },
                cancel.clone(),
            )
            .await;
        assert!(oversized.is_empty());

        // 相同指纹命中缓存直接返回同一份 Arc 缓冲区
        let first = coordinator
            .highlight_encoded(
                SyntaxHighlightRequest {
                    scope: Some("s1".to_owned()),
                    fingerprint: vec![9, 9],
                    text: "let x = 1".to_owned(),
                    language: "swift".to_owned(),
                    syntax_enabled: true,
                    max_bytes: None,
                },
                cancel.clone(),
            )
            .await;

        let second = coordinator
            .highlight_encoded(
                SyntaxHighlightRequest {
                    scope: Some("s2".to_owned()),
                    fingerprint: vec![9, 9],
                    text: "let x = 1".to_owned(),
                    language: "swift".to_owned(),
                    syntax_enabled: true,
                    max_bytes: None,
                },
                cancel,
            )
            .await;

        assert!(!first.is_empty());
        assert!(Arc::ptr_eq(&first, &second));
    });
}

/// 测试用线程门禁状态：仅阻塞第一次进入的后台工作线程并等待外部放行。
struct GateState {
    /// 首次请求是否已经进入门禁。
    entered: bool,

    /// 门禁是否已放行。
    released: bool,
}

#[test]
fn scope_preemption_does_not_block_new_request_and_prevents_cache_pollution() {
    let coordinator = Arc::new(SyntaxHighlightCoordinator::new());
    let gate = Arc::new((
        Mutex::new(GateState {
            entered: false,
            released: false,
        }),
        Condvar::new(),
    ));

    let gate_hook = Arc::clone(&gate);
    let armed = Arc::new(std::sync::atomic::AtomicBool::new(true));
    let armed_hook = Arc::clone(&armed);

    coordinator.set_test_gate(Some(Arc::new(move || {
        // 仅拦住首个请求，后续抢占请求直接穿行
        if !armed_hook.swap(false, std::sync::atomic::Ordering::SeqCst) {
            return;
        }

        let (lock, cvar) = &*gate_hook;
        let mut state = lock.lock().expect("gate lock");
        state.entered = true;
        cvar.notify_all();

        while !state.released {
            state = cvar.wait(state).expect("gate wait");
        }
    })));

    runtime().block_on(async {
        let req1_coordinator = Arc::clone(&coordinator);
        let req1_handle = tokio::spawn(async move {
            req1_coordinator
                .highlight_encoded(
                    SyntaxHighlightRequest {
                        scope: Some("editor".to_owned()),
                        fingerprint: vec![10, 1],
                        text: "let stale = 1".to_owned(),
                        language: "swift".to_owned(),
                        syntax_enabled: true,
                        max_bytes: None,
                    },
                    CancelToken::new(),
                )
                .await
        });

        // 在 Tokio 阻塞池之外等待请求 1 确定性进入门禁
        let wait_gate = Arc::clone(&gate);
        tokio::task::spawn_blocking(move || {
            let (lock, cvar) = &*wait_gate;
            let mut state = lock.lock().expect("gate lock");
            while !state.entered {
                state = cvar.wait(state).expect("wait entered");
            }
        })
        .await
        .expect("gate wait join");

        // 请求 1 仍停在门禁中时，同作用域请求 2 必须非阻塞完成并拿到正确着色结果
        let req2_blob = coordinator
            .highlight_encoded(
                SyntaxHighlightRequest {
                    scope: Some("editor".to_owned()),
                    fingerprint: vec![10, 2],
                    text: "let fresh = 2".to_owned(),
                    language: "swift".to_owned(),
                    syntax_enabled: true,
                    max_bytes: None,
                },
                CancelToken::new(),
            )
            .await;

        let decoded2 = decode_syntax_lines(&req2_blob).expect("req2 valid");
        assert_eq!(
            decoded2[0].first().and_then(|s| s.style),
            Some(SyntaxStyle::Keyword)
        );

        // 放行门禁，让请求 1 退出并验证其被取消、不污染缓存
        {
            let (lock, cvar) = &*gate;
            let mut state = lock.lock().expect("gate lock");
            state.released = true;
            cvar.notify_all();
        }

        let req1_blob = req1_handle.await.expect("req1 join");
        assert!(req1_blob.is_empty());

        // 请求 1 的指纹未被写入缓存：用新请求以相同指纹与不同内容不会命中旧空壳或旧数据
        let after_blob = coordinator
            .highlight_encoded(
                SyntaxHighlightRequest {
                    scope: Some("editor".to_owned()),
                    fingerprint: vec![10, 1],
                    text: "let freshAfter = 3".to_owned(),
                    language: "swift".to_owned(),
                    syntax_enabled: true,
                    max_bytes: None,
                },
                CancelToken::new(),
            )
            .await;

        assert!(!after_blob.is_empty());
        assert!(!Arc::ptr_eq(&after_blob, &req2_blob));
    });
}

#[test]
fn diff_highlight_shares_identical_sides_and_short_circuits_plaintext() {
    let coordinator = SyntaxHighlightCoordinator::new();

    runtime().block_on(async {
        let cancel = CancelToken::new();

        let plaintext_only = coordinator
            .highlight_diff_encoded(
                DiffSyntaxHighlightRequest {
                    scope: None,
                    fingerprint: Vec::new(),
                    old_path: "a.txt".to_owned(),
                    old_text: "hello".to_owned(),
                    new_path: "b.txt".to_owned(),
                    new_text: "world".to_owned(),
                    syntax_enabled: true,
                    diff_syntax_enabled: true,
                    max_bytes: None,
                },
                cancel.clone(),
            )
            .await;
        assert!(plaintext_only.is_none());

        let identical = coordinator
            .highlight_diff_encoded(
                DiffSyntaxHighlightRequest {
                    scope: Some("diff".to_owned()),
                    fingerprint: Vec::new(),
                    old_path: "a.swift".to_owned(),
                    old_text: "let x = 1".to_owned(),
                    new_path: "a.swift".to_owned(),
                    new_text: "let x = 1".to_owned(),
                    syntax_enabled: true,
                    diff_syntax_enabled: true,
                    max_bytes: None,
                },
                cancel,
            )
            .await
            .expect("diff should highlight");

        assert!(Arc::ptr_eq(&identical.old_blob, &identical.new_blob));
    });
}
