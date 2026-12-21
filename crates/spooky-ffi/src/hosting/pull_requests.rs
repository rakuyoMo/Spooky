//! Pull Request / Merge Request、评论、合并选项、CI/CD 检查与日志的 FFI 值类型与同步辅助函数。

use spooky_core::hosting::{
    PullRequest, PullRequestBranch, PullRequestCheck, PullRequestCheckLog, PullRequestCheckState,
    PullRequestCheckStep, PullRequestChecks, PullRequestComment, PullRequestDraft, PullRequestId,
    PullRequestLabel, PullRequestMergeBlock, PullRequestMergeMethod, PullRequestMergeOptions,
    PullRequestMergeResult, PullRequestPage, PullRequestState, clean_check_log, head_reference,
};

use super::{FfiHostingInstance, FfiHostingService, FfiHostingUser};

/// Pull Request 或 Merge Request 身份的 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, Hash, uniffi::Record)]
pub struct FfiPullRequestId {
    /// 所在的托管实例。
    pub instance: FfiHostingInstance,

    /// 目标项目的路径，例如 `owner/repo`。
    pub project: String,

    /// 项目内的编号：GitHub 为 number，GitLab 为 iid。
    pub number: i64,
}

impl From<PullRequestId> for FfiPullRequestId {
    fn from(id: PullRequestId) -> Self {
        Self {
            instance: id.instance.into(),
            project: id.project,
            number: id.number,
        }
    }
}

impl From<FfiPullRequestId> for PullRequestId {
    fn from(id: FfiPullRequestId) -> Self {
        Self {
            instance: id.instance.into(),
            project: id.project,
            number: id.number,
        }
    }
}

/// 请求状态的 FFI 表示。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, uniffi::Enum)]
pub enum FfiPullRequestState {
    /// 打开着，可以合并或关闭。
    Open,

    /// 已关闭，没有合并。
    Closed,

    /// 已合并。
    Merged,
}

impl From<PullRequestState> for FfiPullRequestState {
    fn from(state: PullRequestState) -> Self {
        match state {
            PullRequestState::Open => Self::Open,
            PullRequestState::Closed => Self::Closed,
            PullRequestState::Merged => Self::Merged,
        }
    }
}

impl From<FfiPullRequestState> for PullRequestState {
    fn from(state: FfiPullRequestState) -> Self {
        match state {
            FfiPullRequestState::Open => Self::Open,
            FfiPullRequestState::Closed => Self::Closed,
            FfiPullRequestState::Merged => Self::Merged,
        }
    }
}

/// 请求一侧分支信息的 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, Hash, uniffi::Record)]
pub struct FfiPullRequestBranch {
    /// 分支所在的项目路径；Fork 已被删除时为 `None`。
    pub project: Option<String>,

    /// 分支名。
    pub branch: String,

    /// 分支当前的提交；托管服务没有给出时为空字符串。
    pub sha: String,
}

impl From<PullRequestBranch> for FfiPullRequestBranch {
    fn from(branch: PullRequestBranch) -> Self {
        Self {
            project: branch.project,
            branch: branch.branch,
            sha: branch.sha,
        }
    }
}

impl From<FfiPullRequestBranch> for PullRequestBranch {
    fn from(branch: FfiPullRequestBranch) -> Self {
        Self {
            project: branch.project,
            branch: branch.branch,
            sha: branch.sha,
        }
    }
}

/// 请求或项目标签的 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, Hash, uniffi::Record)]
pub struct FfiPullRequestLabel {
    /// 标签名称。
    pub name: String,

    /// 底色：6 位小写十六进制，不带 “#”；托管服务未提供或无法识别时为 `None`。
    pub color: Option<String>,

    /// 标签说明；没有时为空字符串。
    pub description: String,
}

impl From<PullRequestLabel> for FfiPullRequestLabel {
    fn from(label: PullRequestLabel) -> Self {
        Self {
            name: label.name,
            color: label.color,
            description: label.description,
        }
    }
}

impl From<FfiPullRequestLabel> for PullRequestLabel {
    fn from(label: FfiPullRequestLabel) -> Self {
        Self {
            name: label.name,
            color: label.color,
            description: label.description,
        }
    }
}

/// 托管服务 Pull Request 或 Merge Request 的 FFI 表示。
#[derive(Debug, Clone, PartialEq, uniffi::Record)]
pub struct FfiPullRequest {
    /// 请求身份。
    pub id: FfiPullRequestId,

    /// 标题。
    pub title: String,

    /// 描述；没有描述时为空字符串。
    pub body: String,

    /// 状态。
    pub state: FfiPullRequestState,

    /// 是否为草稿。
    pub is_draft: bool,

    /// 作者。
    pub author: FfiHostingUser,

    /// 创建时刻的 Unix 纪元秒数。
    pub created_at_epoch_secs: f64,

    /// 最后更新时刻的 Unix 纪元秒数。
    pub updated_at_epoch_secs: f64,

    /// 源分支。
    pub source: FfiPullRequestBranch,

    /// 目标分支。
    pub target: FfiPullRequestBranch,

    /// 指派的用户。
    pub assignees: Vec<FfiHostingUser>,

    /// 标签，按托管服务给出的顺序。
    pub labels: Vec<FfiPullRequestLabel>,

    /// 网页地址。
    pub web_url: Option<String>,

    /// 托管服务算出的合并基准；GitHub 不提供时为 `None`。
    pub merge_base: Option<String>,
}

impl From<PullRequest> for FfiPullRequest {
    fn from(request: PullRequest) -> Self {
        Self {
            id: request.id.into(),
            title: request.title,
            body: request.body,
            state: request.state.into(),
            is_draft: request.is_draft,
            author: request.author.into(),
            created_at_epoch_secs: request.created_at_epoch_secs,
            updated_at_epoch_secs: request.updated_at_epoch_secs,
            source: request.source.into(),
            target: request.target.into(),
            assignees: request.assignees.into_iter().map(Into::into).collect(),
            labels: request.labels.into_iter().map(Into::into).collect(),
            web_url: request.web_url,
            merge_base: request.merge_base,
        }
    }
}

impl From<FfiPullRequest> for PullRequest {
    fn from(request: FfiPullRequest) -> Self {
        Self {
            id: request.id.into(),
            title: request.title,
            body: request.body,
            state: request.state.into(),
            is_draft: request.is_draft,
            author: request.author.into(),
            created_at_epoch_secs: request.created_at_epoch_secs,
            updated_at_epoch_secs: request.updated_at_epoch_secs,
            source: request.source.into(),
            target: request.target.into(),
            assignees: request.assignees.into_iter().map(Into::into).collect(),
            labels: request.labels.into_iter().map(Into::into).collect(),
            web_url: request.web_url,
            merge_base: request.merge_base,
        }
    }
}

/// 一页请求列表及下一页页码的 FFI 表示。
#[derive(Debug, Clone, PartialEq, uniffi::Record)]
pub struct FfiPullRequestPage {
    /// 当前页的请求列表。
    pub items: Vec<FfiPullRequest>,

    /// 下一页页码；无下一页时为 `None`。
    pub next_page: Option<i64>,
}

impl From<PullRequestPage> for FfiPullRequestPage {
    fn from(page: PullRequestPage) -> Self {
        Self {
            items: page.items.into_iter().map(Into::into).collect(),
            next_page: page.next_page,
        }
    }
}

/// 请求评论的 FFI 表示。
#[derive(Debug, Clone, PartialEq, uniffi::Record)]
pub struct FfiPullRequestComment {
    /// 托管服务上的评论编号。
    pub id: i64,

    /// 作者。
    pub author: FfiHostingUser,

    /// 内容，Markdown。
    pub body: String,

    /// 发表时刻的 Unix 纪元秒数。
    pub created_at_epoch_secs: f64,

    /// 最后更新时刻的 Unix 纪元秒数；托管服务未提供时为 `None`。
    pub updated_at_epoch_secs: Option<f64>,
}

impl From<PullRequestComment> for FfiPullRequestComment {
    fn from(comment: PullRequestComment) -> Self {
        Self {
            id: comment.id,
            author: comment.author.into(),
            body: comment.body,
            created_at_epoch_secs: comment.created_at_epoch_secs,
            updated_at_epoch_secs: comment.updated_at_epoch_secs,
        }
    }
}

/// 合并方式的 FFI 表示。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, uniffi::Enum)]
pub enum FfiPullRequestMergeMethod {
    /// 生成合并提交。
    Merge,

    /// 把提交变基到目标分支上。
    Rebase,

    /// 压缩成一个提交。
    Squash,
}

impl From<PullRequestMergeMethod> for FfiPullRequestMergeMethod {
    fn from(method: PullRequestMergeMethod) -> Self {
        match method {
            PullRequestMergeMethod::Merge => Self::Merge,
            PullRequestMergeMethod::Rebase => Self::Rebase,
            PullRequestMergeMethod::Squash => Self::Squash,
        }
    }
}

impl From<FfiPullRequestMergeMethod> for PullRequestMergeMethod {
    fn from(method: FfiPullRequestMergeMethod) -> Self {
        match method {
            FfiPullRequestMergeMethod::Merge => Self::Merge,
            FfiPullRequestMergeMethod::Rebase => Self::Rebase,
            FfiPullRequestMergeMethod::Squash => Self::Squash,
        }
    }
}

/// 当前不能合并原因的 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, Hash, uniffi::Enum)]
pub enum FfiPullRequestMergeBlock {
    /// 请求已关闭或已合并。
    NotOpen,

    /// 当前账号没有合并权限。
    Permission,

    /// 是草稿。
    Draft,

    /// 与目标分支有冲突。
    Conflicts,

    /// 托管服务按项目规则拒绝合并；附带服务端给出的状态。
    Policy {
        /// 服务端给出的策略阻塞状态。
        status: String,
    },

    /// 托管服务还在计算能否合并。
    Checking,
}

impl From<PullRequestMergeBlock> for FfiPullRequestMergeBlock {
    fn from(block: PullRequestMergeBlock) -> Self {
        match block {
            PullRequestMergeBlock::NotOpen => Self::NotOpen,
            PullRequestMergeBlock::Permission => Self::Permission,
            PullRequestMergeBlock::Draft => Self::Draft,
            PullRequestMergeBlock::Conflicts => Self::Conflicts,
            PullRequestMergeBlock::Policy(status) => Self::Policy { status },
            PullRequestMergeBlock::Checking => Self::Checking,
        }
    }
}

/// 合并选项的 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FfiPullRequestMergeOptions {
    /// 可选的合并方式，第一项为默认方式。
    pub methods: Vec<FfiPullRequestMergeMethod>,

    /// GitLab 可以在合并时压缩提交；GitHub 为 `false`。
    pub allows_squash_option: bool,

    /// GitLab 默认压缩提交。
    pub squashes_by_default: bool,

    /// GitLab 项目要求压缩，不能取消。
    pub requires_squash: bool,

    /// 合并后默认删除源分支。
    pub deletes_source_branch_by_default: bool,

    /// 可以在合并时删除源分支。
    pub can_delete_source_branch: bool,

    /// GitLab 项目的合并策略；GitHub 为 `None`。
    pub project_merge_method: Option<String>,

    /// 现在不能合并的原因；可以合并时为 `None`。
    pub block: Option<FfiPullRequestMergeBlock>,
}

impl From<PullRequestMergeOptions> for FfiPullRequestMergeOptions {
    fn from(options: PullRequestMergeOptions) -> Self {
        Self {
            methods: options.methods.into_iter().map(Into::into).collect(),
            allows_squash_option: options.allows_squash_option,
            squashes_by_default: options.squashes_by_default,
            requires_squash: options.requires_squash,
            deletes_source_branch_by_default: options.deletes_source_branch_by_default,
            can_delete_source_branch: options.can_delete_source_branch,
            project_merge_method: options.project_merge_method,
            block: options.block.map(Into::into),
        }
    }
}

/// 平台合并结果的 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FfiPullRequestMergeResult {
    /// 合并后的提交；服务端未给出时为 `None`。
    pub sha: Option<String>,

    /// 服务端的说明。
    pub message: String,
}

impl From<PullRequestMergeResult> for FfiPullRequestMergeResult {
    fn from(result: PullRequestMergeResult) -> Self {
        Self {
            sha: result.sha,
            message: result.message,
        }
    }
}

/// 新建请求草稿参数的 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FfiPullRequestDraft {
    /// 源分支所在的项目路径。
    pub source_project: String,

    /// 源分支。
    pub source_branch: String,

    /// 目标项目路径。
    pub target_project: String,

    /// 目标分支。
    pub target_branch: String,

    /// 标题。
    pub title: String,

    /// 描述。
    pub body: String,
}

impl From<PullRequestDraft> for FfiPullRequestDraft {
    fn from(draft: PullRequestDraft) -> Self {
        Self {
            source_project: draft.source_project,
            source_branch: draft.source_branch,
            target_project: draft.target_project,
            target_branch: draft.target_branch,
            title: draft.title,
            body: draft.body,
        }
    }
}

impl From<FfiPullRequestDraft> for PullRequestDraft {
    fn from(draft: FfiPullRequestDraft) -> Self {
        Self {
            source_project: draft.source_project,
            source_branch: draft.source_branch,
            target_project: draft.target_project,
            target_branch: draft.target_branch,
            title: draft.title,
            body: draft.body,
        }
    }
}

/// 检查项或 CI/CD 整体状态的 FFI 表示。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, uniffi::Enum)]
pub enum FfiPullRequestCheckState {
    /// 没有通过：失败、出错或超时。
    Failure,

    /// 被取消。
    Cancelled,

    /// 等待人工处理。
    Manual,

    /// 正在运行。
    Running,

    /// 尚未开始：排队、等待资源或已安排。
    Pending,

    /// 通过。
    Success,

    /// 已结束，既不算通过也不算失败。
    Neutral,

    /// 被跳过。
    Skipped,
}

impl From<PullRequestCheckState> for FfiPullRequestCheckState {
    fn from(state: PullRequestCheckState) -> Self {
        match state {
            PullRequestCheckState::Failure => Self::Failure,
            PullRequestCheckState::Cancelled => Self::Cancelled,
            PullRequestCheckState::Manual => Self::Manual,
            PullRequestCheckState::Running => Self::Running,
            PullRequestCheckState::Pending => Self::Pending,
            PullRequestCheckState::Success => Self::Success,
            PullRequestCheckState::Neutral => Self::Neutral,
            PullRequestCheckState::Skipped => Self::Skipped,
        }
    }
}

impl From<FfiPullRequestCheckState> for PullRequestCheckState {
    fn from(state: FfiPullRequestCheckState) -> Self {
        match state {
            FfiPullRequestCheckState::Failure => Self::Failure,
            FfiPullRequestCheckState::Cancelled => Self::Cancelled,
            FfiPullRequestCheckState::Manual => Self::Manual,
            FfiPullRequestCheckState::Running => Self::Running,
            FfiPullRequestCheckState::Pending => Self::Pending,
            FfiPullRequestCheckState::Success => Self::Success,
            FfiPullRequestCheckState::Neutral => Self::Neutral,
            FfiPullRequestCheckState::Skipped => Self::Skipped,
        }
    }
}

/// CI/CD 检查项或作业条目的 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FfiPullRequestCheck {
    /// 身份标识：种类加托管服务上的编号。
    pub id: String,

    /// 名称。
    pub name: String,

    /// 所属分组（如 GitHub 应用名或 GitLab 阶段名）；无分组时为 `None`。
    pub group: Option<String>,

    /// 状态。
    pub state: FfiPullRequestCheckState,

    /// 读取日志的 API 路径；不可用时为 `None`。
    pub log_path: Option<String>,

    /// 读取步骤的 API 路径；不可用时为 `None`。
    pub steps_path: Option<String>,

    /// 托管服务网页地址。
    pub web_url: Option<String>,
}

impl From<PullRequestCheck> for FfiPullRequestCheck {
    fn from(check: PullRequestCheck) -> Self {
        Self {
            id: check.id,
            name: check.name,
            group: check.group,
            state: check.state.into(),
            log_path: check.log_path,
            steps_path: check.steps_path,
            web_url: check.web_url,
        }
    }
}

impl From<FfiPullRequestCheck> for PullRequestCheck {
    fn from(check: FfiPullRequestCheck) -> Self {
        Self {
            id: check.id,
            name: check.name,
            group: check.group,
            state: check.state.into(),
            log_path: check.log_path,
            steps_path: check.steps_path,
            web_url: check.web_url,
        }
    }
}

/// GitHub Actions 作业单个步骤的 FFI 表示。
#[derive(Debug, Clone, PartialEq, uniffi::Record)]
pub struct FfiPullRequestCheckStep {
    /// 作业内唯一的步骤编号。
    pub number: i64,

    /// 步骤名称。
    pub name: String,

    /// 步骤状态。
    pub state: FfiPullRequestCheckState,

    /// 步骤开始的 Unix 纪元秒数；服务端未提供时为 `None`。
    pub started_at_epoch_secs: Option<f64>,

    /// 步骤结束的 Unix 纪元秒数；服务端未提供时为 `None`。
    pub completed_at_epoch_secs: Option<f64>,
}

impl From<PullRequestCheckStep> for FfiPullRequestCheckStep {
    fn from(step: PullRequestCheckStep) -> Self {
        Self {
            number: step.number,
            name: step.name,
            state: step.state.into(),
            started_at_epoch_secs: step.started_at_epoch_secs,
            completed_at_epoch_secs: step.completed_at_epoch_secs,
        }
    }
}

/// 请求 CI/CD 整体状态与条目列表的 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FfiPullRequestChecks {
    /// 整体状态；没有检查或流水线时为 `None`。
    pub state: Option<FfiPullRequestCheckState>,

    /// 检查运行、提交状态或流水线作业列表。
    pub items: Vec<FfiPullRequestCheck>,
}

impl From<PullRequestChecks> for FfiPullRequestChecks {
    fn from(checks: PullRequestChecks) -> Self {
        Self {
            state: checks.state.map(Into::into),
            items: checks.items.into_iter().map(Into::into).collect(),
        }
    }
}

/// 清理后作业日志各行文本的 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FfiPullRequestCheckLog {
    /// 清理后的各行日志。
    pub lines: Vec<String>,
}

impl From<PullRequestCheckLog> for FfiPullRequestCheckLog {
    fn from(log: PullRequestCheckLog) -> Self {
        Self { lines: log.lines }
    }
}

/// 清理作业日志原文中的时间戳、控制码与分组标记，返回可展示的各行文本。
#[uniffi::export]
pub fn hosting_clean_check_log(text: String, service: FfiHostingService) -> Vec<String> {
    clean_check_log(&text, service.into()).lines
}

/// 返回托管服务在目标项目里为请求保留的源分支引用名称。
#[uniffi::export]
pub fn hosting_pull_request_head_reference(service: FfiHostingService, number: i64) -> String {
    head_reference(service.into(), number)
}

#[cfg(test)]
mod tests {
    use spooky_core::hosting::HostingInstance;

    use super::*;

    #[test]
    fn pull_request_value_round_trips_and_sync_helpers_work() {
        let core_pr = PullRequest {
            id: PullRequestId {
                instance: HostingInstance::github(),
                project: "owner/repo".to_owned(),
                number: 42,
            },
            title: "Fix bug".to_owned(),
            body: "Details".to_owned(),
            state: PullRequestState::Open,
            is_draft: false,
            author: spooky_core::hosting::HostingUser {
                username: "alice".to_owned(),
                name: Some("Alice".to_owned()),
                avatar_url: Some("https://example.com/a.png".to_owned()),
            },
            created_at_epoch_secs: 100.0,
            updated_at_epoch_secs: 200.0,
            source: PullRequestBranch {
                project: Some("fork/repo".to_owned()),
                branch: "feat".to_owned(),
                sha: "1111111111111111111111111111111111111111".to_owned(),
            },
            target: PullRequestBranch {
                project: Some("owner/repo".to_owned()),
                branch: "main".to_owned(),
                sha: "2222222222222222222222222222222222222222".to_owned(),
            },
            assignees: vec![spooky_core::hosting::HostingUser {
                username: "bob".to_owned(),
                name: None,
                avatar_url: None,
            }],
            labels: vec![PullRequestLabel {
                name: "bug".to_owned(),
                color: Some("d73a4a".to_owned()),
                description: "Something broken".to_owned(),
            }],
            web_url: Some("https://github.com/owner/repo/pull/42".to_owned()),
            merge_base: None,
        };

        let ffi_pr = FfiPullRequest::from(core_pr.clone());
        assert_eq!(PullRequest::from(ffi_pr), core_pr);

        let core_check = PullRequestCheck {
            id: "run-9".to_owned(),
            name: "test".to_owned(),
            group: Some("CI".to_owned()),
            state: PullRequestCheckState::Running,
            log_path: None,
            steps_path: Some("repos/owner/repo/actions/jobs/9".to_owned()),
            web_url: Some("https://github.com/owner/repo/actions/runs/1".to_owned()),
        };

        let ffi_check = FfiPullRequestCheck::from(core_check.clone());
        assert_eq!(PullRequestCheck::from(ffi_check), core_check);

        let ffi_block = FfiPullRequestMergeBlock::from(PullRequestMergeBlock::Policy(
            "ci_must_pass".to_owned(),
        ));
        assert_eq!(
            ffi_block,
            FfiPullRequestMergeBlock::Policy {
                status: "ci_must_pass".to_owned(),
            }
        );

        assert_eq!(
            hosting_pull_request_head_reference(FfiHostingService::GitHub, 7),
            "refs/pull/7/head"
        );
        assert_eq!(
            hosting_pull_request_head_reference(FfiHostingService::GitLab, 7),
            "refs/merge-requests/7/head"
        );
        assert_eq!(
            hosting_clean_check_log(
                "2026-11-24T05:12:03.1Z hello\n".to_owned(),
                FfiHostingService::GitHub
            ),
            vec!["hello"]
        );
    }
}
