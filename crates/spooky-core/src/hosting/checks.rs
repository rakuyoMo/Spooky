//! `HostingClient` 的 CI/CD 检查项、流水线作业、步骤与日志读取实现。

use serde::Deserialize;

use crate::runtime::CancelToken;

use super::check_log::{PullRequestCheckLog, clean_check_log};
use super::client::{HostingClient, check_web_url};
use super::encoding::{encoded_segment, github_repository_path, gitlab_project_path};
use super::error::HostingError;
use super::gitlab_merge::GitLabMergeDetail;
use super::iso8601::serde_opt_iso8601;
use super::pull_request_types::{
    PullRequest, PullRequestCheck, PullRequestCheckState, PullRequestCheckStep, PullRequestChecks,
    PullRequestId,
};
use super::types::HostingService;

/// GitHub 检查运行分页响应。
#[derive(Deserialize)]
struct GitHubCheckRunsResponse {
    /// 当前页的检查运行条目。
    check_runs: Vec<GitHubCheckRun>,
}

/// GitHub 单条检查运行。
#[derive(Deserialize)]
struct GitHubCheckRun {
    /// 编号。
    id: i64,

    /// 名称。
    name: String,

    /// 状态。
    status: String,

    /// 完成结论。
    conclusion: Option<String>,

    /// 所属应用。
    app: Option<GitHubCheckApp>,

    /// 网页地址。
    html_url: Option<String>,

    /// 外部详情地址。
    details_url: Option<String>,
}

/// 写入检查运行的 GitHub 应用。
#[derive(Deserialize)]
struct GitHubCheckApp {
    /// 显示名。
    name: Option<String>,

    /// 标识名（GitHub Actions 为 `"github-actions"`）。
    slug: Option<String>,
}

/// GitHub Actions 作业详情响应。
#[derive(Deserialize)]
struct GitHubActionsJob {
    /// 已生成的步骤列表；排队时可能缺失。
    steps: Option<Vec<GitHubActionsStep>>,
}

/// GitHub Actions 作业中的单步。
#[derive(Deserialize)]
struct GitHubActionsStep {
    /// 作业内步骤编号。
    number: i64,

    /// 步骤名。
    name: String,

    /// 步骤状态。
    status: String,

    /// 步骤结论。
    conclusion: Option<String>,

    /// 开始时间。
    #[serde(default, with = "serde_opt_iso8601")]
    started_at: Option<f64>,

    /// 完成时间。
    #[serde(default, with = "serde_opt_iso8601")]
    completed_at: Option<f64>,
}

/// GitHub 提交合并状态分页响应。
#[derive(Deserialize)]
struct GitHubCombinedStatusResponse {
    /// 各 context 最近的一条状态。
    statuses: Vec<GitHubCommitStatus>,
}

/// GitHub 单条提交状态。
#[derive(Deserialize)]
struct GitHubCommitStatus {
    /// 编号。
    id: i64,

    /// 状态值。
    state: String,

    /// 上下文名称。
    context: String,

    /// 外部详情地址。
    target_url: Option<String>,
}

/// GitLab 流水线作业响应模型。
#[derive(Deserialize)]
struct GitLabJob {
    /// 作业编号。
    id: i64,

    /// 作业名。
    name: String,

    /// 所在阶段。
    stage: Option<String>,

    /// 状态。
    status: String,

    /// 网页地址。
    web_url: Option<String>,
}

impl HostingClient {
    /// 读取请求的 CI/CD 检查项与整体状态。
    pub async fn checks(
        &self,
        request: &PullRequest,
        cancel: CancelToken,
    ) -> Result<PullRequestChecks, HostingError> {
        match self.instance.service {
            HostingService::GitHub => self.github_checks(request, cancel).await,
            HostingService::GitLab => self.gitlab_checks(&request.id, cancel).await,
        }
    }

    /// 仅读取请求的 CI/CD 整体状态；GitLab 不额外拉取作业列表。
    pub async fn check_state(
        &self,
        request: &PullRequest,
        cancel: CancelToken,
    ) -> Result<Option<PullRequestCheckState>, HostingError> {
        match self.instance.service {
            HostingService::GitHub => self.github_checks(request, cancel).await.map(|c| c.state),

            HostingService::GitLab => {
                let detail = self.gitlab_merge_detail(&request.id, cancel).await?;
                Ok(detail
                    .resolved_pipeline()
                    .and_then(|pipeline| pipeline.status.as_deref())
                    .map(PullRequestCheckState::from_gitlab_status))
            }
        }
    }

    /// 读取并清理一项检查或作业的日志；无日志路径时返回 `Ok(None)` 且不发送请求。
    pub async fn log(
        &self,
        check: &PullRequestCheck,
        cancel: CancelToken,
    ) -> Result<Option<PullRequestCheckLog>, HostingError> {
        let Some(path) = check.log_path.as_deref() else {
            return Ok(None);
        };

        let raw = self.text(path, cancel).await?;
        Ok(Some(clean_check_log(&raw, self.instance.service)))
    }

    /// 读取 GitHub Actions 作业的步骤，按编号升序排列；无步骤路径时返回 `Ok(None)`。
    pub async fn steps(
        &self,
        check: &PullRequestCheck,
        cancel: CancelToken,
    ) -> Result<Option<Vec<PullRequestCheckStep>>, HostingError> {
        let Some(path) = check.steps_path.as_deref() else {
            return Ok(None);
        };

        let (job, _) = self
            .send_json::<GitHubActionsJob>("GET", path, &[], None, cancel)
            .await?;

        let mut raw_steps = job.steps.unwrap_or_default();
        raw_steps.sort_by_key(|step| step.number);

        let steps = raw_steps
            .into_iter()
            .map(|step| PullRequestCheckStep {
                number: step.number,
                name: step.name,
                state: PullRequestCheckState::from_github_run(
                    &step.status,
                    step.conclusion.as_deref(),
                ),
                started_at_epoch_secs: step.started_at,
                completed_at_epoch_secs: step.completed_at,
            })
            .collect();

        Ok(Some(steps))
    }

    /// 并发读取 GitHub 源分支提交的检查运行与提交状态并合成整体状态。
    async fn github_checks(
        &self,
        request: &PullRequest,
        cancel: CancelToken,
    ) -> Result<PullRequestChecks, HostingError> {
        if request.source.sha.is_empty() {
            return Ok(PullRequestChecks {
                state: None,
                items: Vec::new(),
            });
        }

        let repository = github_repository_path(&request.id.project);
        let commit = format!(
            "{repository}/commits/{}",
            encoded_segment(&request.source.sha)
        );

        let (runs, statuses) = tokio::try_join!(
            self.github_check_runs(&commit, &repository, cancel.clone()),
            self.github_statuses(&commit, cancel)
        )?;

        let mut items = runs;
        items.extend(statuses);

        let state = PullRequestCheckState::overall(items.iter().map(|item| item.state));

        Ok(PullRequestChecks { state, items })
    }

    /// 逐页读取检查运行并按 ID 升序排列。
    async fn github_check_runs(
        &self,
        commit: &str,
        repository: &str,
        cancel: CancelToken,
    ) -> Result<Vec<PullRequestCheck>, HostingError> {
        let path = format!("{commit}/check-runs");
        let mut runs = Vec::new();
        let mut page = Some(1_i64);

        while let Some(current) = page {
            let query = vec![
                ("per_page".to_owned(), "100".to_owned()),
                ("page".to_owned(), current.to_string()),
            ];

            let (response, next) = self
                .send_json::<GitHubCheckRunsResponse>("GET", &path, &query, None, cancel.clone())
                .await?;

            runs.extend(response.check_runs);
            page = next;
        }

        runs.sort_by_key(|run| run.id);

        let checks = runs
            .into_iter()
            .map(|run| {
                let state =
                    PullRequestCheckState::from_github_run(&run.status, run.conclusion.as_deref());
                let is_actions =
                    run.app.as_ref().and_then(|app| app.slug.as_deref()) == Some("github-actions");
                let job_path = is_actions.then(|| format!("{repository}/actions/jobs/{}", run.id));

                let log_path = if !state.is_active() && state != PullRequestCheckState::Skipped {
                    job_path.as_ref().map(|path| format!("{path}/logs"))
                } else {
                    None
                };

                let steps_path = if state.is_active() { job_path } else { None };

                let web_url = check_web_url(run.html_url.as_deref())
                    .or_else(|| check_web_url(run.details_url.as_deref()));

                PullRequestCheck {
                    id: format!("run-{}", run.id),
                    name: run.name,
                    group: run.app.and_then(|app| app.name),
                    state,
                    log_path,
                    steps_path,
                    web_url,
                }
            })
            .collect();

        Ok(checks)
    }

    /// 逐页读取提交上合并后的各 context 最新提交状态。
    async fn github_statuses(
        &self,
        commit: &str,
        cancel: CancelToken,
    ) -> Result<Vec<PullRequestCheck>, HostingError> {
        let path = format!("{commit}/status");
        let mut statuses = Vec::new();
        let mut page = Some(1_i64);

        while let Some(current) = page {
            let query = vec![
                ("per_page".to_owned(), "100".to_owned()),
                ("page".to_owned(), current.to_string()),
            ];

            let (response, next) = self
                .send_json::<GitHubCombinedStatusResponse>(
                    "GET",
                    &path,
                    &query,
                    None,
                    cancel.clone(),
                )
                .await?;

            statuses.extend(response.statuses);
            page = next;
        }

        let checks = statuses
            .into_iter()
            .map(|status| PullRequestCheck {
                id: format!("status-{}", status.id),
                name: status.context,
                group: None,
                state: PullRequestCheckState::from_github_status(&status.state),
                log_path: None,
                steps_path: None,
                web_url: check_web_url(status.target_url.as_deref()),
            })
            .collect();

        Ok(checks)
    }

    /// 读取 GitLab Merge Request 详情以获取最新流水线信息。
    async fn gitlab_merge_detail(
        &self,
        id: &PullRequestId,
        cancel: CancelToken,
    ) -> Result<GitLabMergeDetail, HostingError> {
        let path = format!(
            "{}/merge_requests/{}",
            gitlab_project_path(&id.project),
            id.number
        );
        let (detail, _) = self
            .send_json::<GitLabMergeDetail>("GET", &path, &[], None, cancel)
            .await?;

        Ok(detail)
    }

    /// 读取 GitLab 最新流水线及其全部作业，按作业编号升序排列。
    async fn gitlab_checks(
        &self,
        id: &PullRequestId,
        cancel: CancelToken,
    ) -> Result<PullRequestChecks, HostingError> {
        let detail = self.gitlab_merge_detail(id, cancel.clone()).await?;

        let Some(pipeline) = detail.resolved_pipeline() else {
            return Ok(PullRequestChecks {
                state: None,
                items: Vec::new(),
            });
        };

        let state = pipeline
            .status
            .as_deref()
            .map(PullRequestCheckState::from_gitlab_status);

        let Some(pipeline_id) = pipeline.id else {
            return Ok(PullRequestChecks {
                state,
                items: Vec::new(),
            });
        };

        // 来自 Fork 的流水线可能位于源项目下，优先按流水线响应中的项目编号读取作业与日志。
        let project = pipeline.project_id.map_or_else(
            || gitlab_project_path(&id.project),
            |pid| format!("projects/{pid}"),
        );
        let jobs_path = format!("{project}/pipelines/{pipeline_id}/jobs");
        let mut jobs = Vec::new();
        let mut page = Some(1_i64);

        while let Some(current) = page {
            let query = vec![
                ("per_page".to_owned(), "100".to_owned()),
                ("page".to_owned(), current.to_string()),
            ];

            let (items, next) = self
                .send_json::<Vec<GitLabJob>>("GET", &jobs_path, &query, None, cancel.clone())
                .await?;

            jobs.extend(items);
            page = next;
        }

        jobs.sort_by_key(|job| job.id);

        let items = jobs
            .into_iter()
            .map(|job| PullRequestCheck {
                id: format!("job-{}", job.id),
                name: job.name,
                group: job.stage,
                state: PullRequestCheckState::from_gitlab_status(&job.status),
                log_path: Some(format!("{project}/jobs/{}/trace", job.id)),
                steps_path: None,
                web_url: check_web_url(job.web_url.as_deref()),
            })
            .collect();

        Ok(PullRequestChecks { state, items })
    }
}
