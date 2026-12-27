//! 远端 SSH 连接状态、中断写操作记录与重连恢复核对状态机。

use std::collections::HashMap;
use std::sync::Arc;

use crate::ssh::{RemoteRecoverySnapshot, SshConnectionState};
use crate::working_copy::{BranchStatus, StatusParseError, WorkingCopyStatus, parse_status};

use super::operation::OperationDescriptor;
use super::repository_handle::{RepositoryEngineEvent, RepositoryEngineHandle};
use super::write_queue::WriteQueueOutcome;

/// 写入中途因远端断线而结果未知的写操作记录。
#[derive(Debug, Clone, PartialEq)]
pub struct InterruptedWriteRecord {
    /// 结构化操作描述符。
    pub operation: OperationDescriptor,

    /// 写入前状态快照中的分支与 HEAD。
    pub branch: Option<BranchStatus>,

    /// 中断发生时的 Unix 时间戳（秒），仅采用不早于该时刻的核对结果。
    pub interrupted_at_unix_secs: f64,

    /// 写入前快照中的远端跟踪引用映射（完整引用名 → 提交哈希）。
    pub remote_references: HashMap<String, String>,
}

/// 远端重连后从服务器采集的仓库恢复快照记录。
#[derive(Debug, Clone, PartialEq)]
pub struct RemoteRecoveryRecord {
    /// 解析后的工作区状态快照。
    pub status: Arc<WorkingCopyStatus>,

    /// `.git/index.lock` 是否存在。
    pub index_locked: bool,

    /// 仓库是否正处于合并状态。
    pub merging: bool,

    /// 仓库是否正处于变基状态。
    pub rebasing: bool,

    /// 核对完成时的 Unix 时间戳（秒）。
    pub checked_at_unix_secs: f64,

    /// 远端跟踪引用映射（完整引用名 → 提交哈希）。
    pub remote_references: HashMap<String, String>,
}

impl RemoteRecoveryRecord {
    /// 从底层 SSH 恢复快照解析工作区状态并构建恢复记录。
    pub fn from_snapshot(snapshot: &RemoteRecoverySnapshot) -> Result<Self, StatusParseError> {
        let status = Arc::new(parse_status(&snapshot.raw_status_porcelain_v2)?);
        let remote_references = snapshot.remote_references.iter().cloned().collect();

        let checked_at_unix_secs = if snapshot.checked_at_unix_secs_f64 > 0.0 {
            snapshot.checked_at_unix_secs_f64
        } else {
            snapshot.checked_at_unix_secs as f64
        };

        Ok(Self {
            status,
            index_locked: snapshot.index_locked,
            merging: snapshot.merging,
            rebasing: snapshot.rebasing,
            checked_at_unix_secs,
            remote_references,
        })
    }
}

/// 重连核对完成后的结算结果。
#[derive(Debug, Clone, PartialEq)]
pub struct ReconnectionRecoveryOutcome {
    /// 此前登记并被本次结算消费的中断写操作（若存在）。
    pub interrupted_write: Option<InterruptedWriteRecord>,

    /// 当存在中断写操作且核对时间戳不早于中断时刻时返回该核对记录；
    /// 若无新核对或核对早于中断时刻则为 `None`，表示写入未在服务器开始。
    pub verified_recovery: Option<RemoteRecoveryRecord>,

    /// 本次重连写入的最新恢复快照。
    pub recovery: Option<RemoteRecoveryRecord>,

    /// 重连体检后远端服务器是否具备可用废纸篓程序。
    pub server_has_trash: bool,
}

/// 远端连接与断线恢复内部状态（由 `RepositoryEngineHandle` 互斥锁保护）。
#[derive(Default)]
pub(crate) struct SessionConnectionState {
    /// 远端 SSH 连接状态；本机仓库或未打开时为 `None`。
    pub connection_state: Option<SshConnectionState>,

    /// 远端服务器是否有可用废纸篓程序。
    pub server_has_trash: bool,

    /// 断线中断、等待重连核对的写操作记录。
    pub interrupted_write: Option<InterruptedWriteRecord>,

    /// 最近一次重连后采集到的仓库恢复记录。
    pub recovery: Option<RemoteRecoveryRecord>,

    /// 重连核对完成的解锁门槛：为 `true` 时即便底层连接已恢复为 `Connected`，仍禁止新写入。
    pub awaiting_recovery: bool,
}

impl SessionConnectionState {
    /// 清空全部远端连接、废纸篓能力与断线恢复状态。
    pub fn reset(&mut self) {
        self.connection_state = None;
        self.server_has_trash = false;
        self.interrupted_write = None;
        self.recovery = None;
        self.awaiting_recovery = false;
    }

    /// 登记写入中途因断线失败的操作，并锁定重连恢复门槛。
    pub fn record_interrupted_write(&mut self, record: InterruptedWriteRecord) {
        self.interrupted_write = Some(record);
        self.awaiting_recovery = true;
    }

    /// 结算重连后的恢复快照与服务器废纸篓能力，返回连接状态是否变化及核对结果。
    pub fn complete_reconnection_recovery(
        &mut self,
        recovery: Option<RemoteRecoveryRecord>,
        server_has_trash: bool,
    ) -> (bool, ReconnectionRecoveryOutcome) {
        let state_changed = self.connection_state != Some(SshConnectionState::Connected);
        self.connection_state = Some(SshConnectionState::Connected);
        self.server_has_trash = server_has_trash;
        self.recovery = recovery.clone();
        self.awaiting_recovery = false;

        let interrupted_write = self.interrupted_write.take();

        // 仅当核对时间不早于写入中断时刻时，才认为取得了中断后的有效核对结果。
        let verified_recovery = match (&interrupted_write, &recovery) {
            (Some(interrupted), Some(checked))
                if checked.checked_at_unix_secs >= interrupted.interrupted_at_unix_secs =>
            {
                Some(checked.clone())
            }

            _ => None,
        };

        let outcome = ReconnectionRecoveryOutcome {
            interrupted_write,
            verified_recovery,
            recovery,
            server_has_trash,
        };

        (state_changed, outcome)
    }
}

impl RepositoryEngineHandle {
    /// 返回当前远端连接状态。
    pub fn connection_state(&self) -> Option<SshConnectionState> {
        self.with_state(|guard| guard.connection.connection_state)
    }

    /// 返回远端服务器是否具备可用的废纸篓程序。
    pub fn server_has_trash(&self) -> bool {
        self.with_state(|guard| guard.connection.server_has_trash)
    }

    /// 返回当前待核对的中断写操作记录（若有）。
    pub fn interrupted_write(&self) -> Option<InterruptedWriteRecord> {
        self.with_state(|guard| guard.connection.interrupted_write.clone())
    }

    /// 返回最近一次重连核对记录（若有）。
    pub fn recovery(&self) -> Option<RemoteRecoveryRecord> {
        self.with_state(|guard| guard.connection.recovery.clone())
    }

    /// 返回当前是否正等待重连核对完成解锁写入。
    pub fn is_awaiting_recovery(&self) -> bool {
        self.with_state(|guard| guard.connection.awaiting_recovery)
    }

    /// 登记写入中途因远端断线失败的记录，并启用重连核对解锁门槛。
    pub fn record_interrupted_write(&self, record: InterruptedWriteRecord) {
        self.with_state_mut(|guard| {
            if guard.closed || guard.location.is_none() {
                return;
            }

            guard.connection.record_interrupted_write(record);
        });
    }

    /// 在重连成功后结算核对快照、更新服务器能力并解除 `awaiting_recovery` 锁定。
    ///
    /// 若 `request_generation` 与当前会话代次不匹配或句柄已关闭 / 无打开仓库，则丢弃迟到恢复并返回 `None`。
    pub fn complete_reconnection_recovery(
        &self,
        request_generation: u64,
        recovery: Option<RemoteRecoveryRecord>,
        server_has_trash: bool,
    ) -> Option<ReconnectionRecoveryOutcome> {
        let (state_changed, outcome) = self.with_state_mut(|guard| {
            if guard.closed || guard.location.is_none() || guard.generation != request_generation {
                return None;
            }

            Some(
                guard
                    .connection
                    .complete_reconnection_recovery(recovery, server_has_trash),
            )
        })?;

        self.staging.drop_overrides_if_not_waiting();

        if state_changed {
            self.emit_event(RepositoryEngineEvent::ConnectionStateChanged(Some(
                SshConnectionState::Connected,
            )));
        }

        Some(outcome)
    }

    /// 更新远端连接状态；若从 `Connected` 切换到其它非 `None` 断线状态，则自动取消当前仓库未执行的写队列条目。
    pub fn update_connection_state(
        &self,
        state: Option<SshConnectionState>,
    ) -> Option<WriteQueueOutcome> {
        let (previous, current_loc) = self.with_state_mut(|guard| {
            if guard.connection.connection_state == state {
                return None;
            }

            let previous = guard.connection.connection_state;
            guard.connection.connection_state = state;
            Some((previous, guard.location.clone()))
        })?;

        self.emit_event(RepositoryEngineEvent::ConnectionStateChanged(state));

        // 置为 `None` 代表关闭仓库而非连接断开，不触发断线级联取消。
        if previous == Some(SshConnectionState::Connected)
            && state.is_some()
            && state != Some(SshConnectionState::Connected)
            && let Some(loc) = current_loc
        {
            return Some(self.write_queue_disconnected(&loc));
        }

        None
    }
}
