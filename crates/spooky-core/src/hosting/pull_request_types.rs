//! Pull Request / Merge Request、评论、合并选项与 CI/CD 检查的跨平台领域类型定义。

use super::types::{HostingInstance, HostingUser};

/// 一个 Pull Request 或 Merge Request 的身份：实例、目标项目与项目内编号，不同项目的同号请求不会混淆。
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct PullRequestId {
    /// 所在的托管实例。
    pub instance: HostingInstance,

    /// 目标项目的路径，如 `owner/repo` 或 `group/subgroup/project`。
    pub project: String,

    /// 项目内的编号：GitHub 的 number，GitLab 的 iid。
    pub number: i64,
}

/// 请求的状态。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PullRequestState {
    /// 打开着，可以合并或关闭。
    Open,

    /// 已关闭，没有合并。
    Closed,

    /// 已合并。
    Merged,
}

/// 请求与目标分支合并时的代码冲突状态。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PullRequestConflictStatus {
    /// 可以干净合并，没有代码冲突。
    Clean,

    /// 与目标分支存在代码冲突。
    Conflicts,

    /// 托管服务仍在后台计算合并状态。
    Checking,

    /// 无法确定（如请求已关闭 / 合并，或列表接口未提供合并字段）。
    Unknown,
}

/// 请求的一侧：所在项目、分支与提交。
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct PullRequestBranch {
    /// 分支所在的项目路径；Fork 已被删除时为 `None`。
    pub project: Option<String>,

    /// 分支名。
    pub branch: String,

    /// 分支当前的提交；托管服务没有给出时为空字符串。
    pub sha: String,
}

/// 请求或项目上的一个标签。
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct PullRequestLabel {
    /// 标签名称。
    pub name: String,

    /// 底色：6 位小写十六进制，不带 “#”；托管服务没有给出或写法认不出时为 `None`。
    pub color: Option<String>,

    /// 标签说明；没有时为空字符串。
    pub description: String,
}

impl PullRequestLabel {
    /// 创建标签，并将可选颜色规范化为 6 位小写十六进制。
    pub fn new(
        name: impl Into<String>,
        color: Option<&str>,
        description: impl Into<String>,
    ) -> Self {
        Self {
            name: name.into(),
            color: color.and_then(normalize_label_color),
            description: description.into(),
        }
    }
}

/// 把标签颜色写成 6 位小写十六进制：去掉可选开头的 “#”，3 位写法每位重复一遍；认不出时为 `None`。
pub fn normalize_label_color(color: &str) -> Option<String> {
    let trimmed = color.strip_prefix('#').unwrap_or(color);
    let bytes = trimmed.as_bytes();

    if !matches!(bytes.len(), 3 | 6) || !bytes.iter().all(u8::is_ascii_hexdigit) {
        return None;
    }

    let lower = trimmed.to_ascii_lowercase();

    if lower.len() == 3 {
        let mut expanded = String::with_capacity(6);

        for ch in lower.chars() {
            expanded.push(ch);
            expanded.push(ch);
        }

        Some(expanded)
    } else {
        Some(lower)
    }
}

/// 托管服务上的一个 Pull Request 或 Merge Request。
#[derive(Clone, Debug, PartialEq)]
pub struct PullRequest {
    /// 请求身份。
    pub id: PullRequestId,

    /// 标题。
    pub title: String,

    /// 描述；没有描述时为空字符串。
    pub body: String,

    /// 状态。
    pub state: PullRequestState,

    /// 是否为草稿。
    pub is_draft: bool,

    /// 作者。
    pub author: HostingUser,

    /// 创建时刻的 Unix 纪元秒数。
    pub created_at_epoch_secs: f64,

    /// 最后更新时刻的 Unix 纪元秒数。
    pub updated_at_epoch_secs: f64,

    /// 源分支。
    pub source: PullRequestBranch,

    /// 目标分支。
    pub target: PullRequestBranch,

    /// 指派的用户。
    pub assignees: Vec<HostingUser>,

    /// 标签，按托管服务给出的顺序。
    pub labels: Vec<PullRequestLabel>,

    /// 网页地址。
    pub web_url: Option<String>,

    /// 托管服务算出的合并基准；GitHub 不提供，为 `None`。
    pub merge_base: Option<String>,

    /// 请求与目标分支合并时的代码冲突状态。
    pub conflict_status: PullRequestConflictStatus,
}

impl PullRequest {
    /// 源分支在另一个项目里，即来自 Fork。
    pub fn is_from_fork(&self) -> bool {
        self.source.project != self.target.project
    }
}

/// 一页请求列表及下一页页码。
#[derive(Clone, Debug, PartialEq)]
pub struct PullRequestPage {
    /// 当前页的请求列表。
    pub items: Vec<PullRequest>,

    /// 下一页页码；无下一页时为 `None`。
    pub next_page: Option<i64>,
}

/// 请求下的一条评论。
#[derive(Clone, Debug, PartialEq)]
pub struct PullRequestComment {
    /// 托管服务上的评论编号。
    pub id: i64,

    /// 作者。
    pub author: HostingUser,

    /// 内容，Markdown。
    pub body: String,

    /// 发表时刻的 Unix 纪元秒数。
    pub created_at_epoch_secs: f64,

    /// 最后更新时刻的 Unix 纪元秒数；托管服务没有给出时为 `None`。
    pub updated_at_epoch_secs: Option<f64>,

    /// 是否为代码 Review 行内或文件级评论。
    pub is_review_comment: bool,

    /// 所属讨论线程编号（GitLab 为十六进制讨论 ID，GitHub 通常为 `None`）。
    pub discussion_id: Option<String>,
}

/// 代码评审提交的状态。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PullRequestReviewState {
    /// 批准通过。
    Approved,

    /// 要求修改。
    ChangesRequested,

    /// 仅发表评审意见。
    Commented,

    /// 评审已被驳回或撤销。
    Dismissed,
}

/// 请求讨论时间线中的事件类型。
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum PullRequestEventKind {
    /// 添加了标签。
    Labeled(PullRequestLabel),

    /// 移除了标签。
    Unlabeled(PullRequestLabel),

    /// 关联了里程碑。
    Milestoned(String),

    /// 取消了里程碑。
    Demilestoned(String),

    /// 指派了负责人。
    Assigned(HostingUser),

    /// 取消了负责人。
    Unassigned(HostingUser),

    /// 请求指定用户或团队评审。
    ReviewRequested(String),

    /// 取消了对指定用户或团队的评审请求。
    ReviewRequestRemoved(String),

    /// 修改了标题。
    Renamed {
        /// 原标题。
        from: String,

        /// 新标题。
        to: String,
    },

    /// 关闭了请求。
    Closed,

    /// 重新打开了请求。
    Reopened,

    /// 合并了请求。
    Merged,

    /// 转为草稿状态。
    MarkedDraft,

    /// 标记为可评审状态。
    MarkedReady,

    /// 修改了目标分支。
    TargetBranchChanged {
        /// 原目标分支；服务端未提供时为 `None`。
        from: Option<String>,

        /// 新目标分支；服务端未提供时为 `None`。
        to: Option<String>,
    },

    /// 源分支被强制推送更新。
    ForcePushed,

    /// 源分支被删除。
    SourceBranchDeleted,

    /// 源分支被恢复。
    SourceBranchRestored,

    /// 锁定了对话。
    Locked {
        /// 锁定原因；未指定时为 `None`。
        reason: Option<String>,
    },

    /// 解锁了对话。
    Unlocked,

    /// 提交了一次代码评审。
    ReviewSubmitted {
        /// 评审结论状态。
        state: PullRequestReviewState,

        /// 评审附带的总结说明。
        body: String,
    },

    /// 托管服务生成的其余系统事件文本。
    SystemNote(String),
}

/// 请求讨论区中的一条时间线事件。
#[derive(Clone, Debug, PartialEq)]
pub struct PullRequestEvent {
    /// 事件唯一标识。
    pub id: String,

    /// 触发事件的用户；系统操作或账号已注销时为 `None`。
    pub actor: Option<HostingUser>,

    /// 事件发生时刻的 Unix 纪元秒数。
    pub created_at_epoch_secs: f64,

    /// 事件类型与详情。
    pub kind: PullRequestEventKind,
}

/// 代码评审评论所在的 Diff 侧别。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PullRequestDiffSide {
    /// 变更前（左侧 / 旧版本）。
    Left,

    /// 变更后（右侧 / 新版本）。
    Right,
}

/// 代码评审评论在 Diff 中的精确位置及片段上下文。
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct PullRequestCodeLocation {
    /// 文件路径（通常为新版本路径）。
    pub path: String,

    /// 重命名前的旧路径；未重命名或服务端未给出时为 `None`。
    pub original_path: Option<String>,

    /// 多行评论的起始行号；单行或文件级评论为 `None`。
    pub start_line: Option<i64>,

    /// 目标行号（单行评论所在行，或多行评论的结束行）；文件级评论为 `None`。
    pub end_line: Option<i64>,

    /// 目标行所在的 Diff 侧别。
    pub side: PullRequestDiffSide,

    /// 多行评论起始行所在的 Diff 侧别；未单独给出时为 `None`。
    pub start_side: Option<PullRequestDiffSide>,

    /// 带 `@@ ... @@` 头的统一 Diff 上下文片段。
    pub diff_hunk: String,

    /// 对应代码行在最新提交中是否已过时或被移动。
    pub is_outdated: bool,

    /// 是否为整文件级评论（不指向具体代码行）。
    pub is_file_level: bool,
}

/// 一组围绕同一代码位置展开的评审评论线程。
#[derive(Clone, Debug, PartialEq)]
pub struct PullRequestReviewThread {
    /// 线程唯一标识（GitHub 为根评论编号字符串，GitLab 为讨论 ID）。
    pub id: String,

    /// 线程关联的代码位置与 Diff 片段。
    pub location: PullRequestCodeLocation,

    /// 线程是否已标记为已解决。
    pub is_resolved: bool,

    /// 线程内的评论列表，按时间先后排序。
    pub comments: Vec<PullRequestComment>,
}

/// 请求讨论区的完整内容：普通评论、时间线事件与代码评审线程。
#[derive(Clone, Debug, PartialEq)]
pub struct PullRequestDiscussion {
    /// 普通对话评论列表。
    pub comments: Vec<PullRequestComment>,

    /// 时间线事件列表。
    pub events: Vec<PullRequestEvent>,

    /// 行内或文件级代码评审线程列表。
    pub review_threads: Vec<PullRequestReviewThread>,
}

/// 合并方式：GitHub 可选其一；GitLab 的合并策略由项目决定，此处仅区分是否压缩。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PullRequestMergeMethod {
    /// 生成合并提交。
    Merge,

    /// 把提交变基到目标分支上。
    Rebase,

    /// 压缩成一个提交。
    Squash,
}

impl PullRequestMergeMethod {
    /// 返回与托管 API 协议对应的字符串标识。
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Merge => "merge",
            Self::Rebase => "rebase",
            Self::Squash => "squash",
        }
    }
}

/// 现在不能合并的原因。
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum PullRequestMergeBlock {
    /// 请求已关闭或已合并。
    NotOpen,

    /// 当前账号没有合并权限。
    Permission,

    /// 是草稿。
    Draft,

    /// 与目标分支有冲突。
    Conflicts,

    /// 托管服务按项目规则拒绝合并；附带服务端给出的状态。
    Policy(String),

    /// 托管服务还在计算能否合并。
    Checking,
}

/// 按平台能力、项目设置与当前账号权限给出的合并选项。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PullRequestMergeOptions {
    /// 可选的合并方式，第一项是默认；GitLab 只有 `Merge`，或在项目要求时只有 `Squash`。
    pub methods: Vec<PullRequestMergeMethod>,

    /// GitLab 可以在合并时压缩提交；GitHub 的压缩是一种合并方式，此处为 `false`。
    pub allows_squash_option: bool,

    /// GitLab 默认压缩提交。
    pub squashes_by_default: bool,

    /// GitLab 项目要求压缩，不能取消。
    pub requires_squash: bool,

    /// 合并后默认删除源分支。
    pub deletes_source_branch_by_default: bool,

    /// 可以在合并时删除源分支：源分支与目标在同一项目里。
    pub can_delete_source_branch: bool,

    /// GitLab 项目的合并策略，如 `merge`、`rebase_merge`、`ff`；GitHub 为 `None`。
    pub project_merge_method: Option<String>,

    /// 现在不能合并的原因；可以合并时为 `None`。
    pub block: Option<PullRequestMergeBlock>,
}

/// 平台合并的结果：服务端的说明与合并后目标分支上的提交。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PullRequestMergeResult {
    /// 合并后的提交；服务端没有给出时为 `None`。
    pub sha: Option<String>,

    /// 服务端的说明。
    pub message: String,
}

/// 新建请求的内容：源与目标的项目和分支、标题与描述。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PullRequestDraft {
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

/// 一项检查、一个作业，或请求 CI/CD 整体的状态（按声明优先级排列）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PullRequestCheckState {
    /// 没有通过：失败、出错或超时。
    Failure,

    /// 被取消。
    Cancelled,

    /// 等人处理：GitHub 的 `action_required`，GitLab 的手动作业。
    Manual,

    /// 正在运行。
    Running,

    /// 还没开始：排队、等待资源或已安排。
    Pending,

    /// 通过。
    Success,

    /// 结束了，既不算通过也不算失败：GitHub 的 `neutral` 与 `stale`，以及认不出的状态。
    Neutral,

    /// 被跳过。
    Skipped,
}

impl PullRequestCheckState {
    /// 严格按声明优先级排序的全部状态列表。
    const PRIORITY: [Self; 8] = [
        Self::Failure,
        Self::Cancelled,
        Self::Manual,
        Self::Running,
        Self::Pending,
        Self::Success,
        Self::Neutral,
        Self::Skipped,
    ];

    /// 还会自己变化：等待中或运行中。
    pub fn is_active(self) -> bool {
        matches!(self, Self::Pending | Self::Running)
    }

    /// 几项状态合成的整体状态：按声明先后取其中最靠前的一种；一项都没有时为 `None`。
    pub fn overall<I>(states: I) -> Option<Self>
    where
        I: IntoIterator<Item = Self>,
    {
        let mut present = [false; 8];
        let mut any = false;

        for state in states {
            any = true;

            if let Some(index) = Self::PRIORITY.iter().position(|&item| item == state) {
                present[index] = true;
            }
        }

        if !any {
            return None;
        }

        Self::PRIORITY
            .iter()
            .enumerate()
            .find(|(index, _)| present[*index])
            .map(|(_, &state)| state)
    }

    /// 由 GitHub 检查运行的状态与结论转换。
    pub fn from_github_run(status: &str, conclusion: Option<&str>) -> Self {
        if status != "completed" {
            return if status == "in_progress" {
                Self::Running
            } else {
                Self::Pending
            };
        }

        match conclusion {
            Some("success") => Self::Success,
            Some("failure" | "timed_out" | "startup_failure") => Self::Failure,
            Some("cancelled") => Self::Cancelled,
            Some("skipped") => Self::Skipped,
            Some("action_required") => Self::Manual,
            _ => Self::Neutral,
        }
    }

    /// 由 GitHub 提交状态转换。
    pub fn from_github_status(state: &str) -> Self {
        match state {
            "success" => Self::Success,
            "pending" => Self::Pending,
            "failure" | "error" => Self::Failure,
            _ => Self::Neutral,
        }
    }

    /// 由 GitLab 流水线或作业状态转换；`canceling` 与取消完成一样算被取消。
    pub fn from_gitlab_status(status: &str) -> Self {
        match status {
            "success" => Self::Success,
            "failed" => Self::Failure,
            "canceled" | "canceling" => Self::Cancelled,
            "skipped" => Self::Skipped,
            "manual" => Self::Manual,
            "running" => Self::Running,
            "created"
            | "waiting_for_resource"
            | "preparing"
            | "waiting_for_callback"
            | "pending"
            | "scheduled" => Self::Pending,
            _ => Self::Neutral,
        }
    }
}

/// 请求 CI/CD 里的一项：GitHub 的检查运行或提交状态，GitLab 流水线里的一个作业。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PullRequestCheck {
    /// 身份：种类加托管服务上的编号，同一个请求里不重复。
    pub id: String,

    /// 名称：检查运行的名字、提交状态的 context，或作业名。
    pub name: String,

    /// 所属的一组：GitHub 是写下检查运行的应用，GitLab 是作业所在的阶段；提交状态为 `None`。
    pub group: Option<String>,

    /// 状态。
    pub state: PullRequestCheckState,

    /// 读取日志的 API 路径：GitHub Actions 已结束且未跳过的作业与 GitLab 流水线作业才有。
    pub log_path: Option<String>,

    /// 读取步骤的 API 路径，等待中或运行中的 GitHub Actions 作业才有。
    pub steps_path: Option<String>,

    /// 托管服务上可以直接打开的检查或作业网页。
    pub web_url: Option<String>,
}

impl PullRequestCheck {
    /// 是否可以展开查看步骤或日志。
    pub fn is_expandable(&self) -> bool {
        self.log_path.is_some() || self.steps_path.is_some()
    }
}

/// GitHub Actions 作业中的一个步骤，按作业内编号排列。
#[derive(Clone, Debug, PartialEq)]
pub struct PullRequestCheckStep {
    /// 作业内唯一的编号。
    pub number: i64,

    /// 步骤名称。
    pub name: String,

    /// 步骤状态，沿用检查项的状态分类。
    pub state: PullRequestCheckState,

    /// 步骤开始的 Unix 纪元秒数；服务端未提供时为 `None`。
    pub started_at_epoch_secs: Option<f64>,

    /// 步骤结束的 Unix 纪元秒数；服务端未提供时为 `None`。
    pub completed_at_epoch_secs: Option<f64>,
}

/// 请求的 CI/CD 状态：整体状态与其中的各项。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PullRequestChecks {
    /// 整体状态：GitHub 由各项合成，GitLab 是流水线的状态；没有检查或流水线时为 `None`。
    pub state: Option<PullRequestCheckState>,

    /// 各项：GitHub 先是检查运行、再是提交状态，GitLab 是流水线里的作业；检查运行与作业按创建的先后。
    pub items: Vec<PullRequestCheck>,
}

impl PullRequestChecks {
    /// 整体或其中某一项是否还在运行或等待。
    pub fn is_active(&self) -> bool {
        self.state.is_some_and(PullRequestCheckState::is_active)
            || self.items.iter().any(|item| item.state.is_active())
    }
}
