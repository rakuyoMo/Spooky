//! 文件视图与单文件补丁使用的 Git 路径参数、原始字节比对与 pathspec 构造规则。

use std::collections::HashSet;

/// 路径按字面匹配，并关闭 macOS 上把命令行参数转成 NFC 的处理：树中以 NFD 存储的路径只能按原样命中。
pub const STORED_PATH_OPTIONS: &[&str] =
    &["--literal-pathspecs", "-c", "core.precomposeunicode=false"];

/// 对象查询保留原始 Unicode 字节，路径中的魔法前缀由每个 pathspec 明确控制。
pub const FILE_PATH_OPTIONS: &[&str] = &[
    "--no-literal-pathspecs",
    "-c",
    "core.precomposeunicode=false",
];

/// 新旧路径互为祖先时，需要完整变更集定位其它分叉子树。
pub fn needs_file_change_scope(paths: &[String]) -> bool {
    paths.iter().any(|parent| {
        paths
            .iter()
            .any(|candidate| is_descendant(candidate, parent))
    })
}

/// 单文件补丁的字面包含与子项排除，保留祖先路径之间的重命名配对。
///
/// `paths` 为要读取的真实新旧路径；`changed_paths` 为互为祖先时同一比较范围的全部新旧变更路径。
pub fn file_pathspecs(paths: &[String], changed_paths: &[String]) -> Vec<String> {
    let wanted = unique_paths(paths);
    let mut excluded: Vec<String> = Vec::new();

    for path in &wanted {
        let descendants: Vec<&str> = wanted
            .iter()
            .filter(|candidate| is_descendant(candidate, path))
            .map(String::as_str)
            .collect();

        // 目标路径没有被同时选中的后代时，只排除该路径名下的所有子项。
        if descendants.is_empty() {
            excluded.push(format!("{path}/"));
            continue;
        }

        // 目标路径下存在被选中的后代时，把其它分叉子树截断到最小公共前缀后的下一段，避免误杀重命名配对。
        for other in changed_paths {
            if !is_descendant(other, path) {
                continue;
            }

            let overlaps_wanted = wanted
                .iter()
                .any(|item| same_path(item, other) || is_descendant(item, other));

            if overlaps_wanted {
                continue;
            }

            let components: Vec<&str> = other.split('/').collect();

            let longest = descendants
                .iter()
                .map(|candidate| {
                    let candidate_parts = candidate.split('/').filter(|part| !part.is_empty());

                    components
                        .iter()
                        .zip(candidate_parts)
                        .take_while(|(left, right)| same_path(left, right))
                        .count()
                })
                .max()
                .unwrap_or(0);

            let prefix_len = (longest + 1).min(components.len());
            excluded.push(components[..prefix_len].join("/"));
        }
    }

    let unique_excluded = unique_paths(&excluded);

    // 已被更短排除路径覆盖的子项不再重复输出，保持最小排除集。
    let minimal: Vec<&str> = unique_excluded
        .iter()
        .filter(|candidate| {
            !unique_excluded
                .iter()
                .any(|other| !same_path(other, candidate) && is_descendant(candidate, other))
        })
        .map(String::as_str)
        .collect();

    let mut result: Vec<String> = wanted
        .iter()
        .map(|path| format!(":(top,literal){path}"))
        .collect();

    result.extend(minimal.into_iter().map(exclusion));
    result
}

/// 目录归属按 UTF-8 字节与路径组件边界判断。
pub fn directory_contains_path(path: &str, directory: &str) -> bool {
    same_path(path, directory) || is_descendant(path, directory)
}

/// Git 路径不进行 Unicode 规范等价折叠，严格按原始 UTF-8 字节比对。
fn same_path(first: &str, second: &str) -> bool {
    first.as_bytes() == second.as_bytes()
}

/// 子项必须在父路径后的斜线边界内。
fn is_descendant(path: &str, parent: &str) -> bool {
    let path_bytes = path.as_bytes();
    let parent_bytes = parent.as_bytes();

    path_bytes.starts_with(parent_bytes) && path_bytes.get(parent_bytes.len()) == Some(&b'/')
}

/// 构造一条排除 pathspec：以斜线结尾时只排除目录内子项，否则按字面排除路径本身及其子项。
///
/// 字面的 `目录/` 也会排除同名子模块；glob 写法的 `目录/**` 只匹配子项。
fn exclusion(path: &str) -> String {
    if !path.ends_with('/') {
        return format!(":(top,exclude,literal){path}");
    }

    // 路径里的通配字符逐个转义，按字面匹配。
    let mut escaped = String::with_capacity(path.len());

    for ch in path.chars() {
        if matches!(ch, '\\' | '*' | '?' | '[') {
            escaped.push('\\');
        }

        escaped.push(ch);
    }

    format!(":(top,exclude,glob){escaped}**")
}

/// 保持首次出现顺序，按 Git 使用的原始 UTF-8 字节去重。
fn unique_paths(paths: &[String]) -> Vec<String> {
    let mut seen: HashSet<Vec<u8>> = HashSet::new();

    paths
        .iter()
        .filter(|path| seen.insert(path.as_bytes().to_vec()))
        .cloned()
        .collect()
}
