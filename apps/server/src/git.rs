use anyhow::{Context, bail};
use serde::Serialize;
use serde_json::json;
use std::path::Path;
use tokio::process::Command;

#[derive(Serialize)]
pub struct Ref {
    name: String,
    full: String,
    target: String,
    is_tag: bool,
}

impl Ref {
    pub fn name(&self) -> &str {
        &self.name
    }
}

#[derive(Serialize)]
pub struct Commit {
    sha: String,
    parents: Vec<String>,
    author: String,
    email: String,
    date: String,
    committer: String,
    subject: String,
    body: String,
}

#[derive(Serialize)]
pub struct TreeEntry {
    mode: String,
    #[serde(rename = "type")]
    pub(crate) kind: String,
    sha: String,
    size: i64,
    path: String,
    pub(crate) name: String,
}

pub async fn run(repo: &Path, args: &[&str]) -> anyhow::Result<Vec<u8>> {
    let output = Command::new("git")
        .arg(format!("--git-dir={}", repo.display()))
        .args(args)
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_ASKPASS", "/bin/true")
        .output()
        .await
        .with_context(|| format!("failed to run git {}", args.join(" ")))?;
    if !output.status.success() {
        bail!(
            "git {}: {}",
            args.join(" "),
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    Ok(output.stdout)
}

pub async fn refs(repo: &Path, prefix: &str, is_tag: bool) -> anyhow::Result<Vec<Ref>> {
    let output = run(
        repo,
        &[
            "for-each-ref",
            "--format=%(refname:short)%00%(refname)%00%(objectname)",
            prefix,
        ],
    )
    .await?;
    Ok(output
        .split(|byte| *byte == b'\n')
        .filter_map(|line| {
            let fields: Vec<_> = line.splitn(3, |byte| *byte == 0).collect();
            (fields.len() == 3).then(|| Ref {
                name: String::from_utf8_lossy(fields[0]).into_owned(),
                full: String::from_utf8_lossy(fields[1]).into_owned(),
                target: String::from_utf8_lossy(fields[2]).into_owned(),
                is_tag,
            })
        })
        .collect())
}

pub async fn head(repo: &Path) -> String {
    run(repo, &["symbolic-ref", "--short", "HEAD"])
        .await
        .ok()
        .map(|v| String::from_utf8_lossy(&v).trim().to_owned())
        .unwrap_or_default()
}

pub async fn commits(
    repo: &Path,
    rev: &str,
    limit: usize,
    path: &str,
) -> anyhow::Result<Vec<Commit>> {
    validate_revision(rev)?;
    validate_path(path)?;
    let limit = format!("-n{}", limit.clamp(1, 500));
    let mut args = vec![
        "log",
        "--date=iso-strict",
        "--format=%H%x1f%P%x1f%an%x1f%ae%x1f%ad%x1f%cn%x1f%s%x1f%b%x1e",
        &limit,
        rev,
    ];
    if !path.is_empty() {
        args.extend(["--", path]);
    }
    let output = run(repo, &args).await?;
    Ok(output
        .split(|byte| *byte == 0x1e)
        .filter_map(|record| {
            let record = record.strip_prefix(b"\n").unwrap_or(record);
            let fields: Vec<_> = record.splitn(8, |byte| *byte == 0x1f).collect();
            (fields.len() == 8).then(|| Commit {
                sha: text(fields[0]),
                parents: text(fields[1])
                    .split_whitespace()
                    .map(str::to_owned)
                    .collect(),
                author: text(fields[2]),
                email: text(fields[3]),
                date: text(fields[4]),
                committer: text(fields[5]),
                subject: text(fields[6]),
                body: text(fields[7]).trim_end().to_owned(),
            })
        })
        .collect())
}

pub async fn commit_count(repo: &Path, rev: &str) -> anyhow::Result<usize> {
    validate_revision(rev)?;
    let output = run(repo, &["rev-list", "--count", rev]).await?;
    Ok(text(&output).trim().parse()?)
}

pub async fn tree(repo: &Path, rev: &str, path: &str) -> anyhow::Result<Vec<TreeEntry>> {
    validate_revision(rev)?;
    validate_path(path)?;
    let target = if path.is_empty() {
        rev.to_owned()
    } else {
        format!("{rev}:{path}")
    };
    let output = run(repo, &["ls-tree", "--long", "-z", &target]).await?;
    Ok(output
        .split(|byte| *byte == 0)
        .filter_map(|record| {
            let tab = record.iter().position(|byte| *byte == b'\t')?;
            let (meta, name_with_tab) = record.split_at(tab);
            let name = &name_with_tab[1..];
            let fields: Vec<_> = meta
                .split(|byte| *byte == b' ')
                .filter(|v| !v.is_empty())
                .collect();
            if fields.len() < 3 {
                return None;
            }
            let name = text(name);
            Some(TreeEntry {
                mode: text(fields[0]),
                kind: text(fields[1]),
                sha: text(fields[2]),
                size: fields
                    .get(3)
                    .and_then(|v| text(v).parse().ok())
                    .unwrap_or(0),
                path: if path.is_empty() {
                    name.clone()
                } else {
                    format!("{}/{name}", path.trim_end_matches('/'))
                },
                name,
            })
        })
        .collect())
}

pub async fn blob(
    repo: &Path,
    rev: &str,
    path: &str,
    max: usize,
) -> anyhow::Result<(String, usize, Vec<u8>, bool)> {
    validate_revision(rev)?;
    validate_path(path)?;
    if path.is_empty() {
        bail!("path required");
    }
    let spec = format!("{rev}:{path}");
    let sha = text(&run(repo, &["rev-parse", &spec]).await?)
        .trim()
        .to_owned();
    let size: usize = text(&run(repo, &["cat-file", "-s", &sha]).await?)
        .trim()
        .parse()?;
    let mut data = run(repo, &["cat-file", "blob", &sha]).await?;
    let truncated = data.len() > max;
    data.truncate(max);
    Ok((sha, size, data, truncated))
}

pub fn is_binary(data: &[u8]) -> bool {
    data.iter().take(8000).any(|byte| *byte == 0)
}

fn validate_revision(value: &str) -> anyhow::Result<()> {
    let range_valid = value.split_once("..").is_some_and(|(left, right)| {
        !left.is_empty() && !right.is_empty() && !left.contains("..") && !right.contains("..")
    });
    if value.is_empty()
        || (value.contains("..") && !range_valid)
        || value.starts_with('-')
        || value
            .bytes()
            .any(|b| !(b.is_ascii_alphanumeric() || b"._-/".contains(&b)))
    {
        bail!("invalid revision");
    }
    Ok(())
}

fn validate_path(value: &str) -> anyhow::Result<()> {
    if value.contains('\0') || value.split('/').any(|part| part == "..") {
        bail!("invalid path");
    }
    Ok(())
}

fn text(value: &[u8]) -> String {
    String::from_utf8_lossy(value).into_owned()
}

pub async fn run_plain(args: &[&str]) -> anyhow::Result<Vec<u8>> {
    let output = Command::new("git")
        .args(args)
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_ASKPASS", "/bin/true")
        .output()
        .await
        .with_context(|| format!("failed to run git {}", args.join(" ")))?;
    if !output.status.success() {
        bail!(
            "git {}: {}",
            args.join(" "),
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    Ok(output.stdout)
}

pub async fn show(repo: &Path, sha: &str) -> anyhow::Result<(Commit, String)> {
    validate_revision(sha)?;
    let mut commits = commits(repo, sha, 1, "").await?;
    let commit = commits.pop().context("commit not found")?;
    let patch = text(&run(repo, &["show", "--no-color", "--format=", sha]).await?);
    Ok((commit, patch))
}
pub async fn diff(repo: &Path, sha: &str) -> anyhow::Result<String> {
    validate_revision(sha)?;
    Ok(text(
        &run(repo, &["diff-tree", "-p", "--no-color", "--root", sha]).await?,
    ))
}
pub async fn tree_meta(
    repo: &Path,
    rev: &str,
    path: &str,
) -> anyhow::Result<serde_json::Map<String, serde_json::Value>> {
    let entries = tree(repo, rev, path).await?;
    let mut meta = serde_json::Map::new();
    for entry in entries {
        let output = run(
            repo,
            &[
                "log",
                "-1",
                "--format=%H%x1f%at%x1f%an%x1f%s",
                rev,
                "--",
                &entry.path,
            ],
        )
        .await
        .unwrap_or_default();
        let fields: Vec<_> = output.splitn(4, |b| *b == 0x1f).collect();
        if fields.len() == 4 {
            meta.insert(entry.name,json!({"sha":text(fields[0]),"time":text(fields[1]).trim().parse::<i64>().unwrap_or(0),"author":text(fields[2]),"subject":text(fields[3]).trim()}));
        }
    }
    Ok(meta)
}

pub async fn merge_refs(
    repo: &Path,
    target: &str,
    source: &str,
    message: &str,
    squash: bool,
) -> anyhow::Result<String> {
    validate_revision(target)?;
    validate_revision(source)?;
    let target_ref = format!("refs/heads/{target}");
    let source_ref = format!("refs/heads/{source}");
    let target_sha = text(&run(repo, &["rev-parse", &target_ref]).await?)
        .trim()
        .to_owned();
    let source_sha = text(&run(repo, &["rev-parse", &source_ref]).await?)
        .trim()
        .to_owned();
    let tree = text(
        &run(
            repo,
            &["merge-tree", "--write-tree", &target_sha, &source_sha],
        )
        .await?,
    )
    .lines()
    .next()
    .unwrap_or("")
    .trim()
    .to_owned();
    if tree.len() != 40 {
        bail!("merge conflict");
    }
    let mut command = Command::new("git");
    command.arg(format!("--git-dir={}", repo.display())).args([
        "-c",
        "user.name=Gitbase",
        "-c",
        "user.email=gitbase@localhost",
        "commit-tree",
        &tree,
        "-p",
        &target_sha,
    ]);
    if !squash {
        command.args(["-p", &source_sha]);
    }
    command.args(["-m", message]);
    let output = command.output().await?;
    if !output.status.success() {
        bail!("commit-tree: {}", String::from_utf8_lossy(&output.stderr));
    }
    let sha = text(&output.stdout).trim().to_owned();
    run(repo, &["update-ref", &target_ref, &sha, &target_sha]).await?;
    Ok(sha)
}
pub async fn branch_stats(
    repo: &Path,
    base: &str,
    head: &str,
) -> anyhow::Result<(i64, i64, String, i64, i64, i64, bool)> {
    validate_revision(base)?;
    validate_revision(head)?;
    let ahead = text(&run(repo, &["rev-list", "--count", &format!("{base}..{head}")]).await?)
        .trim()
        .parse()
        .unwrap_or(0);
    let behind = text(&run(repo, &["rev-list", "--count", &format!("{head}..{base}")]).await?)
        .trim()
        .parse()
        .unwrap_or(0);
    let patch = text(
        &run(repo, &["diff", "--no-color", &format!("{base}...{head}")])
            .await
            .unwrap_or_default(),
    );
    let mut files = 0;
    let mut additions = 0;
    let mut deletions = 0;
    for line in patch.lines() {
        if line.starts_with("diff --git ") {
            files += 1;
        } else if line.starts_with('+') && !line.starts_with("+++") {
            additions += 1;
        } else if line.starts_with('-') && !line.starts_with("---") {
            deletions += 1;
        }
    }
    let mergeable = run(repo, &["merge-tree", "--write-tree", base, head])
        .await
        .is_ok();
    Ok((ahead, behind, patch, additions, deletions, files, mergeable))
}

pub async fn rebase_merge(
    repo: &Path,
    base: &str,
    head: &str,
    tmp_root: &Path,
) -> anyhow::Result<String> {
    validate_revision(base)?;
    validate_revision(head)?;
    let dir = tmp_root.join(format!(
        "rebase-{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos()
    ));
    tokio::fs::create_dir_all(tmp_root).await?;
    let dir_text = dir.to_string_lossy().to_string();
    run(repo, &["worktree", "add", &dir_text, head]).await?;
    let result = async {
        let output = Command::new("git")
            .args([
                "-c",
                "user.name=Gitbase",
                "-c",
                "user.email=gitbase@localhost",
                "-C",
                &dir_text,
                "rebase",
                base,
            ])
            .output()
            .await?;
        if !output.status.success() {
            bail!("rebase failed: {}", String::from_utf8_lossy(&output.stderr));
        }
        let sha = text(&run(repo, &["rev-parse", head]).await?)
            .trim()
            .to_owned();
        run(repo, &["update-ref", &format!("refs/heads/{base}"), &sha]).await?;
        Ok::<_, anyhow::Error>(sha)
    }
    .await;
    let _ = run(repo, &["worktree", "remove", "--force", &dir_text]).await;
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn production_repo() -> Option<PathBuf> {
        let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../experiment/_data/repos/open-source/gitbase.git");
        path.exists().then_some(path)
    }

    #[tokio::test]
    async fn reads_refs_commits_tree_and_blob_from_production_repo() {
        let Some(repo) = production_repo() else {
            return;
        };
        let branches = refs(&repo, "refs/heads/", false).await.unwrap();
        assert!(!branches.is_empty());
        let head = head(&repo).await;
        assert!(!head.is_empty());
        assert!(commit_count(&repo, &head).await.unwrap() > 0);
        assert!(!commits(&repo, &head, 5, "").await.unwrap().is_empty());
        assert!(!tree(&repo, &head, "").await.unwrap().is_empty());
        let (_sha, size, data, _) = blob(&repo, &head, "README.md", 5 * 1024 * 1024)
            .await
            .unwrap();
        assert!(size > 0);
        assert!(!data.is_empty());
        assert!(!is_binary(&data));
    }
}
