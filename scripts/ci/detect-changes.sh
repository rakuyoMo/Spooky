#!/bin/bash

set -euo pipefail

# 从脚本位置定位仓库根目录，Git 命令与相对路径都以它为基准。
project_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
cd "$project_root"

run_rust_lint=false
run_swift_lint=false
run_rust_test=false
run_test=false
run_bundle=false
run_windows=false

has_source_code=false
is_release_metadata=false
baseline_sha=""
diff_tmp=""

# 退出时自动清理临时文件。
cleanup() {
    if [[ -n "$diff_tmp" ]]; then
        rm -f "$diff_tmp"
    fi
}
trap cleanup EXIT

# 将所有 6 个 CI job 标记置为 true，用于异常或未识别路径的保守回退。
enable_all_jobs() {
    run_rust_lint=true
    run_swift_lint=true
    run_rust_test=true
    run_test=true
    run_bundle=true
    run_windows=true
}

# 写出检测结果到 GITHUB_OUTPUT，并向标准输出打印摘要。
write_outputs() {
    if [[ -n "${GITHUB_OUTPUT:-}" ]]; then
        {
            echo "run-rust-lint=$run_rust_lint"
            echo "run-swift-lint=$run_swift_lint"
            echo "run-rust-test=$run_rust_test"
            echo "run-test=$run_test"
            echo "run-bundle=$run_bundle"
            echo "run-windows=$run_windows"
        } >> "$GITHUB_OUTPUT"
    fi

    echo "变更分流结果（event=${EVENT_NAME:-unknown}, baseline=${baseline_sha:-none}）："
    echo "  run-rust-lint=$run_rust_lint"
    echo "  run-swift-lint=$run_swift_lint"
    echo "  run-rust-test=$run_rust_test"
    echo "  run-test=$run_test"
    echo "  run-bundle=$run_bundle"
    echo "  run-windows=$run_windows"
}

# 校验 Info.plist 是否仅改动了合法的 CFBundleShortVersionString 与 CFBundleVersion。
is_release_info_plist_only() {
    local base_sha="$1"

    # PR 场景必须以 “release:” 开头（不区分大小写）才视为发布元数据变更。
    if [[ "${EVENT_NAME:-}" == "pull_request" ]] && [[ "${PR_TITLE:-}" != [Rr][Ee][Ll][Ee][Aa][Ss][Ee]:* ]]; then
        return 1
    fi

    python3 - "$base_sha" <<'PY'
import plistlib
import re
import subprocess
import sys

base_sha = sys.argv[1]

try:
    old_raw = subprocess.check_output(
        ["git", "show", f"{base_sha}:Sources/Spooky/Info.plist"],
        stderr=subprocess.DEVNULL,
    )
    with open("Sources/Spooky/Info.plist", "rb") as f:
        new_raw = f.read()

    old_plist = plistlib.loads(old_raw)
    new_plist = plistlib.loads(new_raw)
except Exception:
    sys.exit(1)

if not isinstance(old_plist, dict) or not isinstance(new_plist, dict):
    sys.exit(1)

build = new_plist.get("CFBundleVersion")
short_version = new_plist.get("CFBundleShortVersionString")

if not isinstance(build, str) or not re.fullmatch(r"[1-9][0-9]*", build):
    sys.exit(1)

version_pattern = r"(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)(-(alpha|beta)\.([1-9][0-9]*))?"

if not isinstance(short_version, str) or not re.fullmatch(version_pattern, short_version):
    sys.exit(1)

old_plist.pop("CFBundleShortVersionString", None)
old_plist.pop("CFBundleVersion", None)
new_plist.pop("CFBundleShortVersionString", None)
new_plist.pop("CFBundleVersion", None)

if old_plist != new_plist:
    sys.exit(1)
PY
}

# 1. 根据事件类型确定对比基线提交。
case "${EVENT_NAME:-}" in
    pull_request)
        if ! baseline_sha="$(git rev-parse HEAD^1 2>/dev/null)"; then
            echo "无法解析 HEAD^1，回退全量运行"
            enable_all_jobs
            write_outputs
            exit 0
        fi
        ;;
    push)
        zero_sha="0000000000000000000000000000000000000000"

        if [[ "${FORCED:-}" == "true" ]] \
            || [[ -z "${BEFORE_SHA:-}" ]] \
            || [[ "$BEFORE_SHA" == "$zero_sha" ]]; then
            echo "强制推送或缺少有效 BEFORE_SHA，回退全量运行"
            enable_all_jobs
            write_outputs
            exit 0
        fi

        if ! git cat-file -e "$BEFORE_SHA^{commit}" 2>/dev/null \
            && ! git fetch --no-tags --depth=1 origin "$BEFORE_SHA" >/dev/null 2>&1; then
            echo "无法获取基线提交 $BEFORE_SHA，回退全量运行"
            enable_all_jobs
            write_outputs
            exit 0
        fi

        baseline_sha="$BEFORE_SHA"
        ;;
    *)
        echo "未知事件类型 “${EVENT_NAME:-}”，回退全量运行"
        enable_all_jobs
        write_outputs
        exit 0
        ;;
esac

# 2. 使用 NUL 分隔读取变更文件列表，正确处理含空格与 Unicode 的路径。
diff_tmp="$(mktemp)"

if ! git diff --name-only -z "$baseline_sha" HEAD > "$diff_tmp"; then
    echo "读取 git diff 失败，回退全量运行"
    enable_all_jobs
    write_outputs
    exit 0
fi

changed_files=()

while IFS= read -r -d '' file; do
    changed_files+=("$file")
done < "$diff_tmp"

if [[ ${#changed_files[@]} -eq 0 ]]; then
    echo "变更文件列表为空，回退全量运行"
    enable_all_jobs
    write_outputs
    exit 0
fi

# 3. 按路径分类逐个置位所需的 job 标志（具体路径排在通配路径之前）。
for file in "${changed_files[@]}"; do
    case "$file" in
        .github/workflows/ci.yml | .github/actions/* | scripts/ci/* | mise.toml)
            enable_all_jobs
            ;;
        crates/*/tests/* | crates/*/tests.rs | crates/*/*_tests.rs | crates/*/tests_*.rs | crates/spooky-core/src/git/test_support.rs)
            run_rust_lint=true
            run_rust_test=true
            run_test=true
            run_windows=true
            ;;
        crates/spooky-core/*)
            run_rust_lint=true
            run_rust_test=true
            run_test=true
            run_windows=true
            has_source_code=true
            ;;
        crates/spooky-windows/*)
            run_rust_lint=true
            run_windows=true
            has_source_code=true
            ;;
        crates/* | Cargo.toml | Cargo.lock)
            run_rust_lint=true
            run_rust_test=true
            run_test=true
            run_bundle=true
            run_windows=true
            ;;
        rustfmt.toml)
            run_rust_lint=true
            ;;
        scripts/rust/*)
            run_rust_test=true
            run_test=true
            run_bundle=true
            ;;
        Package.swift | Package.resolved)
            run_swift_lint=true
            run_test=true
            run_bundle=true
            ;;
        Sources/Spooky/Info.plist)
            if is_release_info_plist_only "$baseline_sha"; then
                is_release_metadata=true
            else
                run_test=true
                run_bundle=true
            fi
            ;;
        Sources/*.swift)
            run_swift_lint=true
            run_test=true
            has_source_code=true
            ;;
        Sources/*)
            run_test=true
            run_bundle=true
            ;;
        Tests/SpookyKitTests/Fixtures/*)
            run_rust_test=true
            run_test=true
            run_windows=true
            ;;
        Tests/*.swift)
            run_swift_lint=true
            run_test=true
            ;;
        Tests/*)
            run_test=true
            ;;
        scripts/bundle/*)
            run_test=true
            run_bundle=true
            ;;
        scripts/release/*)
            run_test=true
            ;;
        scripts/icons/* | LICENSE)
            run_bundle=true
            ;;
        website/src/content/docs/*)
            run_test=true
            ;;
        docs/release-notes/*)
            is_release_metadata=true
            ;;
        docs/* | website/* | README.md | README-ZH.md | AGENTS.md | .agents/* | .claude/* | artifacts/* | .github/ISSUE_TEMPLATE/* | .github/workflows/website.yml | .github/workflows/release-check.yml | .github/workflows/release.yml | .github/workflows/rerun-unassigned.yml)
            ;;
        *)
            enable_all_jobs
            ;;
    esac
done

# 4. 合并进 main 且改动了核心或应用源码时额外触发打包，验证发布链路并预热打包缓存。
if [[ "$EVENT_NAME" == "push" && "$has_source_code" == "true" ]]; then
    run_bundle=true
fi

# 5. 若无需运行任何 job，对发布元数据或 push 事件核验基线在 main 上已绿灯，否则回退全量运行。
if [[ "$run_rust_lint" == "false" ]] \
    && [[ "$run_swift_lint" == "false" ]] \
    && [[ "$run_rust_test" == "false" ]] \
    && [[ "$run_test" == "false" ]] \
    && [[ "$run_bundle" == "false" ]] \
    && [[ "$run_windows" == "false" ]]; then
    if [[ "$is_release_metadata" == "true" || "$EVENT_NAME" == "push" ]]; then
        baseline_green="false"

        if [[ -n "${GH_TOKEN:-}" ]] && [[ -n "${GITHUB_REPOSITORY:-}" ]] && command -v gh >/dev/null 2>&1; then
            baseline_green="$(
                gh api \
                    "repos/$GITHUB_REPOSITORY/actions/workflows/ci.yml/runs?event=push&head_sha=$baseline_sha&status=completed&per_page=20" \
                    --jq '[.workflow_runs[] | select(.conclusion == "success" and .head_sha == "'"$baseline_sha"'")] | length > 0' \
                    2>/dev/null || echo "false"
            )"
        fi

        if [[ "$baseline_green" != "true" ]]; then
            echo "基线提交 $baseline_sha 在 main 上尚无成功的 CI 运行记录，回退全量运行"
            enable_all_jobs
        fi
    fi
fi

write_outputs
