//! `RepositoryCommand` 远程传输 `ActivityTarget` 派生规则与静态执行元数据（纯跨平台计算）。

use super::activity::{ActivityTarget, ActivityTransfer};

/// `RepositoryCommand` 涉及远端传输与工作区触碰的轻量命令路由描述。
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum RepositoryCommandPlan {
    /// 获取远端更新（`remote` 为 `None` 表示获取全部远端）。
    Fetch {
        /// 目标远端名。
        remote: Option<String>,
    },

    /// 拉取远端分支。
    Pull {
        /// 来源远端名。
        remote: Option<String>,

        /// 来源远端上的完整分支引用名。
        branch: Option<String>,
    },

    /// 推送本地分支到远端目标分支。
    Push {
        /// 目标远端名。
        remote: String,

        /// 本地源分支短名。
        branch: String,

        /// 远端目标分支短名。
        destination: String,
    },

    /// 发布本地分支到远端。
    PublishBranch {
        /// 目标远端名。
        remote: String,

        /// 本地源分支短名。
        branch: String,

        /// 远端目标分支短名。
        destination: String,
    },

    /// 推送指定版本到远端目标引用。
    PushRevision {
        /// 目标远端名。
        remote: String,
    },

    /// 发布单个标签到远端。
    PublishTag {
        /// 目标远端名。
        remote: String,
    },

    /// 删除本地标签，可选同步删除远端标签。
    DeleteTags {
        /// 可选远端名。
        remote: Option<String>,
    },

    /// 重命名远端分支。
    RenameRemoteBranch {
        /// 目标远端名。
        remote: String,
    },

    /// Git SVN 远端同步操作（获取、更新、核对或发布）。
    Svn {
        /// 目标 SVN 远端名。
        remote: String,

        /// 对应的活动传输类别（获取 / 拉取 / 推送）。
        transfer: ActivityTransfer,

        /// 是否会修改工作区或索引（更新与发布为 `true`）。
        touches_working_copy: bool,
    },

    /// 仅在本地执行、不产生远端传输记录的其余仓库命令。
    LocalOnly {
        /// 该命令是否修改工作区文件或暂存区索引。
        touches_working_copy: bool,
    },
}

/// 命令的静态执行元数据。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RepositoryCommandExecutionMeta {
    /// 关联的 Activity 远端传输目标；纯本地命令为 `None`。
    pub activity_target: Option<ActivityTarget>,

    /// 该命令是否涉及工作区文件或暂存区索引修改。
    pub touches_working_copy: bool,
}

impl RepositoryCommandPlan {
    /// 派生命令关联的 Activity 远端传输对象（严格对齐 `RepositoryCommand.activityTarget` 的 8 种规则）。
    pub fn activity_target(&self) -> Option<ActivityTarget> {
        match self {
            Self::Fetch { remote } => Some(ActivityTarget::new(
                ActivityTransfer::Fetch,
                remote.clone(),
                None,
            )),

            Self::Pull { remote, branch } => Some(ActivityTarget::new(
                ActivityTransfer::Pull,
                remote.clone(),
                branch.clone(),
            )),

            Self::Push {
                remote,
                branch,
                destination,
            }
            | Self::PublishBranch {
                remote,
                branch,
                destination,
            } => Some(ActivityTarget::new(
                ActivityTransfer::Push,
                Some(remote.clone()),
                Some(branch_push_refspec(branch, destination)),
            )),

            Self::PushRevision { remote }
            | Self::PublishTag { remote }
            | Self::RenameRemoteBranch { remote } => {
                Some(ActivityTarget::push(Some(remote.clone()), None))
            }

            Self::DeleteTags { remote } => remote
                .as_ref()
                .map(|name| ActivityTarget::push(Some(name.clone()), None)),

            Self::Svn {
                remote, transfer, ..
            } => Some(ActivityTarget::new(
                *transfer,
                Some(format!("SVN · {remote}")),
                None,
            )),

            Self::LocalOnly { .. } => None,
        }
    }

    /// 判断该命令是否会修改工作区文件或索引。
    pub fn touches_working_copy(&self) -> bool {
        match self {
            Self::Pull { .. } => true,

            Self::Fetch { .. }
            | Self::Push { .. }
            | Self::PublishBranch { .. }
            | Self::PushRevision { .. }
            | Self::PublishTag { .. }
            | Self::DeleteTags { .. }
            | Self::RenameRemoteBranch { .. } => false,

            Self::Svn {
                touches_working_copy,
                ..
            }
            | Self::LocalOnly {
                touches_working_copy,
            } => *touches_working_copy,
        }
    }

    /// 一次性计算命令的静态执行元数据。
    pub fn execution_meta(&self) -> RepositoryCommandExecutionMeta {
        RepositoryCommandExecutionMeta {
            activity_target: self.activity_target(),
            touches_working_copy: self.touches_working_copy(),
        }
    }
}

/// 拼接推送与发布分支使用的标准 refspec（`refs/heads/<branch>:refs/heads/<destination>`）。
pub fn branch_push_refspec(branch: &str, destination: &str) -> String {
    format!("refs/heads/{branch}:refs/heads/{destination}")
}
