//! 撤销快照与反向操作使用的纯解析器及辅助判断逻辑。

use std::collections::{BTreeMap, HashSet};

use memchr::memchr;

use crate::git::is_valid_object_id;

use super::{BranchPublication, BranchSetting, RemoteRemovalRecord, StashRecord, UndoError};

pub use crate::file_views::TreeEntry;

/// 读取分支、标签与储藏引用的 `for-each-ref` 格式：引用名、对象与剥离后的对象，各以 NUL 结尾。
pub const REFERENCE_FORMAT: &str = "--format=%(refname)%00%(objectname)%00%(*objectname)%00";

/// 读取储藏列表的格式：哈希、父提交与说明，各以 NUL 结尾。
pub const STASH_FORMAT: &str = "--format=tformat:%H%x00%P%x00%gs";

/// `parse_references` 的解析结果：分支与标签的对象、剥离后的对象，以及是否存在储藏。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedReferences {
    /// 引用指向的对象，以完整引用名为键。
    pub references: BTreeMap<String, String>,

    /// 剥离附注标签后的目标对象，以完整引用名为键。
    pub peeled: BTreeMap<String, String>,

    /// 仓库中是否存在 `refs/stash` 引用。
    pub has_stash: bool,
}

/// 解析 `for-each-ref` 输出：返回分支与标签的对象、剥离后的对象，以及是否存在储藏。
///
/// `for-each-ref` 会在每条记录后补一个换行，按 NUL 切开后下一条的引用名开头会多出这个换行。
pub fn parse_references(data: &[u8]) -> Result<ParsedReferences, UndoError> {
    if data.is_empty() {
        return Ok(ParsedReferences {
            references: BTreeMap::new(),
            peeled: BTreeMap::new(),
            has_stash: false,
        });
    }

    let mut fields: Vec<String> = data
        .split(|&byte| byte == 0)
        .map(|chunk| String::from_utf8_lossy(chunk).into_owned())
        .collect();

    // 最后一个 NUL 之后只剩换行，切分后多出一条纯换行尾段。
    if fields
        .last()
        .is_some_and(|last| last.trim_matches(is_newline).is_empty())
    {
        fields.pop();
    }

    if !fields.len().is_multiple_of(3) {
        return Err(UndoError::MalformedOutput("for-each-ref".to_owned()));
    }

    let mut references = BTreeMap::new();
    let mut peeled = BTreeMap::new();
    let mut has_stash = false;

    for chunk in fields.as_chunks::<3>().0 {
        let name = chunk[0].trim_matches(is_newline);
        let object = &chunk[1];
        let target = &chunk[2];

        if !name.starts_with("refs/")
            || !is_valid_object_id(object)
            || (!target.is_empty() && !is_valid_object_id(target))
        {
            return Err(UndoError::MalformedOutput("for-each-ref".to_owned()));
        }

        if name == "refs/stash" {
            has_stash = true;
        } else {
            references.insert(name.to_owned(), object.clone());

            let peeled_target = if target.is_empty() { object } else { target };
            peeled.insert(name.to_owned(), peeled_target.clone());
        }
    }

    Ok(ParsedReferences {
        references,
        peeled,
        has_stash,
    })
}

/// 解析 `config -z --get-regexp` 读出的分支段：每条是键、换行、值，没有值的键只有键本身。
///
/// 键的第一个点与最后一个点之间是分支名，分支名本身可以含点。
pub fn parse_branch_settings(data: &[u8]) -> Result<Vec<BranchSetting>, UndoError> {
    let mut settings = Vec::new();

    for record in data
        .split(|&byte| byte == 0)
        .filter(|record| !record.is_empty())
    {
        let (key, value) = match memchr(b'\n', record) {
            Some(pos) => (
                String::from_utf8_lossy(&record[..pos]).into_owned(),
                Some(String::from_utf8_lossy(&record[pos + 1..]).into_owned()),
            ),

            None => (String::from_utf8_lossy(record).into_owned(), None),
        };

        let Some(rest) = key.strip_prefix("branch.") else {
            return Err(UndoError::MalformedOutput("branch config".to_owned()));
        };

        let Some((branch, _)) = rest.rsplit_once('.') else {
            return Err(UndoError::MalformedOutput("branch config".to_owned()));
        };

        if branch.is_empty() {
            return Err(UndoError::MalformedOutput("branch config".to_owned()));
        }

        settings.push(BranchSetting {
            branch: branch.to_owned(),
            key,
            value,
        });
    }

    Ok(settings)
}

/// 解析 `stash list -z` 按 `STASH_FORMAT` 的输出，每条三个字段。
pub fn parse_stashes(data: &[u8]) -> Result<Vec<StashRecord>, UndoError> {
    if data.is_empty() {
        return Ok(Vec::new());
    }

    if data.last() != Some(&0) {
        return Err(UndoError::MalformedOutput("stash list".to_owned()));
    }

    let body = &data[..data.len() - 1];

    let fields: Vec<String> = body
        .split(|&byte| byte == 0)
        .map(|chunk| String::from_utf8_lossy(chunk).into_owned())
        .collect();

    if !fields.len().is_multiple_of(3) {
        return Err(UndoError::MalformedOutput("stash list".to_owned()));
    }

    let mut records = Vec::with_capacity(fields.len() / 3);

    for chunk in fields.as_chunks::<3>().0 {
        let id = &chunk[0];
        let parents: Vec<&str> = chunk[1]
            .split(' ')
            .filter(|part| !part.is_empty())
            .collect();
        let message = &chunk[2];

        if !is_valid_object_id(id)
            || !(2..=3).contains(&parents.len())
            || !parents.iter().all(|parent| is_valid_object_id(parent))
        {
            return Err(UndoError::MalformedOutput("stash list".to_owned()));
        }

        records.push(StashRecord {
            id: id.clone(),
            message: message.clone(),
            untracked: (parents.len() == 3).then(|| parents[2].to_owned()),
        });
    }

    Ok(records)
}

/// 解析 `ls-tree -z` 的输出：每条记录形如 “模式 类型 哈希\t路径”，以 NUL 结尾。
pub fn parse_tree_entries(data: &[u8]) -> Result<Vec<TreeEntry>, UndoError> {
    Ok(crate::file_views::parse_tree_entries(data)?)
}

impl RemoteRemovalRecord {
    /// 删除远端时 Git 会从分支段里去掉的项：指向这些远端的 `remote` 与同一分支的 `merge`，以及指向它们的 `pushRemote`。
    pub fn is_tracking(
        setting: &BranchSetting,
        section: &[&BranchSetting],
        names: &HashSet<&str>,
    ) -> bool {
        let prefix = format!("branch.{}.", setting.branch);

        let Some(variable) = setting.key.strip_prefix(&prefix) else {
            return false;
        };

        match variable {
            "remote" | "pushremote" => setting
                .value
                .as_deref()
                .is_some_and(|value| names.contains(value)),

            "merge" => {
                let remote_key = format!("{prefix}remote");

                section.iter().any(|item| {
                    item.key == remote_key
                        && item
                            .value
                            .as_deref()
                            .is_some_and(|value| names.contains(value))
                })
            }

            _ => false,
        }
    }

    /// 相关的分支段是否只少了删除远端时去掉的项：其余的项都还在、顺序不变，也没有多出来的项。
    ///
    /// 不同版本的 Git 去掉的范围不完全相同，所以跟踪设置留着与去掉都算。
    pub fn can_restore_branch_settings(&self, current: &[BranchSetting]) -> bool {
        let names: HashSet<&str> = self.names.iter().map(String::as_str).collect();
        let mut grouped: BTreeMap<&str, Vec<&BranchSetting>> = BTreeMap::new();

        for setting in &self.branch_settings {
            grouped
                .entry(setting.branch.as_str())
                .or_default()
                .push(setting);
        }

        grouped.into_iter().all(|(branch, section)| {
            let now: Vec<&BranchSetting> = current
                .iter()
                .filter(|setting| setting.branch == branch)
                .collect();

            let expected: Vec<&BranchSetting> = section
                .iter()
                .copied()
                .filter(|setting| {
                    !Self::is_tracking(setting, &section, &names) || now.contains(setting)
                })
                .collect();

            expected == now
        })
    }
}

impl BranchPublication {
    /// 分支段是否仍跟踪发布的远端分支。
    pub fn is_tracked(&self, section: &[BranchSetting]) -> bool {
        let prefix = format!("branch.{}.", self.branch);

        let remote_setting = BranchSetting {
            branch: self.branch.clone(),
            key: format!("{prefix}remote"),
            value: Some(self.remote.clone()),
        };

        let merge_setting = BranchSetting {
            branch: self.branch.clone(),
            key: format!("{prefix}merge"),
            value: Some(format!("refs/heads/{}", self.destination)),
        };

        section.contains(&remote_setting) && section.contains(&merge_setting)
    }

    /// 分支段里跟踪设置以外的项：发布只改 `remote` 与 `merge` 两项。
    pub fn other_settings(&self, section: &[BranchSetting]) -> Vec<BranchSetting> {
        let remote_key = format!("branch.{}.remote", self.branch);
        let merge_key = format!("branch.{}.merge", self.branch);

        section
            .iter()
            .filter(|setting| setting.key != remote_key && setting.key != merge_key)
            .cloned()
            .collect()
    }
}

/// 以 NUL 结尾逐条拼接，供 `-z --stdin` 读取。
pub fn nul_list(items: &[String]) -> Vec<u8> {
    let capacity = items.iter().map(|item| item.len() + 1).sum();
    let mut buffer = Vec::with_capacity(capacity);

    for item in items {
        buffer.extend_from_slice(item.as_bytes());
        buffer.push(0);
    }

    buffer
}

/// 按 NUL 切开的路径列表，忽略空段与结尾 NUL。
pub fn nul_paths(data: &[u8]) -> Vec<String> {
    data.split(|&byte| byte == 0)
        .filter(|segment| !segment.is_empty())
        .map(|segment| String::from_utf8_lossy(segment).into_owned())
        .collect()
}

/// 判断字符是否属于 Git 行尾可能输出的换行字符集。
fn is_newline(ch: char) -> bool {
    matches!(
        ch,
        '\n' | '\r' | '\u{000b}' | '\u{000c}' | '\u{0085}' | '\u{2028}' | '\u{2029}'
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_references_handles_branches_tags_stash_and_errors() {
        let oid_a = "0123456789abcdef0123456789abcdef01234567";
        let oid_b = "1111111111111111111111111111111111111111";
        let oid_c = "2222222222222222222222222222222222222222";

        let raw = format!(
            "refs/heads/main\0{oid_a}\0\0\nrefs/tags/v1.0\0{oid_b}\0{oid_c}\0\nrefs/stash\0{oid_a}\0\0\n"
        );

        let parsed = parse_references(raw.as_bytes()).expect("valid refs");
        assert!(parsed.has_stash);
        assert_eq!(
            parsed.references.get("refs/heads/main").map(String::as_str),
            Some(oid_a)
        );
        assert_eq!(
            parsed.peeled.get("refs/heads/main").map(String::as_str),
            Some(oid_a)
        );
        assert_eq!(
            parsed.references.get("refs/tags/v1.0").map(String::as_str),
            Some(oid_b)
        );
        assert_eq!(
            parsed.peeled.get("refs/tags/v1.0").map(String::as_str),
            Some(oid_c)
        );
        assert!(!parsed.references.contains_key("refs/stash"));

        assert_eq!(
            parse_references(&[]).expect("empty refs"),
            ParsedReferences {
                references: BTreeMap::new(),
                peeled: BTreeMap::new(),
                has_stash: false,
            }
        );

        assert!(matches!(
            parse_references(b"refs/heads/main\0bad\0\0\n"),
            Err(UndoError::MalformedOutput(ctx)) if ctx == "for-each-ref"
        ));
    }

    #[test]
    fn parse_branch_settings_supports_dots_in_branch_name_and_bool_keys() {
        let raw = b"branch.feat.v1.remote\norigin\0branch.feat.v1.spooky-pinned\0";
        let settings = parse_branch_settings(raw).expect("valid branch settings");

        assert_eq!(
            settings,
            vec![
                BranchSetting {
                    branch: "feat.v1".to_owned(),
                    key: "branch.feat.v1.remote".to_owned(),
                    value: Some("origin".to_owned()),
                },
                BranchSetting {
                    branch: "feat.v1".to_owned(),
                    key: "branch.feat.v1.spooky-pinned".to_owned(),
                    value: None,
                },
            ]
        );

        assert!(matches!(
            parse_branch_settings(b"branch..remote\norigin\0"),
            Err(UndoError::MalformedOutput(ctx)) if ctx == "branch config"
        ));
    }

    #[test]
    fn parse_stashes_and_nul_helpers_preserve_contract() {
        let oid_a = "0123456789abcdef0123456789abcdef01234567";
        let oid_b = "1111111111111111111111111111111111111111";
        let oid_c = "2222222222222222222222222222222222222222";
        let oid_d = "3333333333333333333333333333333333333333";

        let raw = format!("{oid_a}\0{oid_b} {oid_c} {oid_d}\0On main: demo\0");
        let stashes = parse_stashes(raw.as_bytes()).expect("valid stashes");
        assert_eq!(
            stashes,
            vec![StashRecord {
                id: oid_a.to_owned(),
                message: "On main: demo".to_owned(),
                untracked: Some(oid_d.to_owned()),
            }]
        );

        let two_parent_raw = format!("{oid_a}\0{oid_b} {oid_c}\0On main: tracked only\0");
        let two_parent_stashes =
            parse_stashes(two_parent_raw.as_bytes()).expect("valid two-parent stash");
        assert_eq!(
            two_parent_stashes,
            vec![StashRecord {
                id: oid_a.to_owned(),
                message: "On main: tracked only".to_owned(),
                untracked: None,
            }]
        );

        assert!(matches!(
            parse_stashes(b"missing-nul"),
            Err(UndoError::MalformedOutput(ctx)) if ctx == "stash list"
        ));

        let list = vec!["a/b.txt".to_owned(), "c d.txt".to_owned()];
        let encoded = nul_list(&list);
        assert_eq!(encoded, b"a/b.txt\0c d.txt\0");
        assert_eq!(nul_paths(&encoded), list);
    }
}
