//! Reads git remotes straight from the repository files. No `git` process is
//! started, so the shim stays fast and works where git is not installed.

use std::fs;
use std::path::{Path, PathBuf};

/// Remote URLs of the repository containing `cwd`, normalized.
///
/// An SSH remote can go through a host alias from `~/.ssh/config`, as in
/// `git@github-work:acme/app.git`. When the alias has a `HostName`, the
/// remote is also given with that real host, first, so that a rule written
/// for `github.com/acme/*` applies. The form with the alias is kept after it.
pub fn remotes(home: &Path, cwd: &Path) -> Vec<String> {
    let Some(git_dir) = find_git_dir(cwd) else {
        return Vec::new();
    };
    let Ok(text) = fs::read_to_string(git_dir.join("config")) else {
        return Vec::new();
    };
    let mut ssh_config: Option<String> = None;
    let mut remotes = Vec::new();
    for url in parse_remote_urls(&text) {
        let remote = normalize_remote(&url);
        if is_ssh(&url) {
            let config = ssh_config.get_or_insert_with(|| {
                fs::read_to_string(home.join(".ssh/config")).unwrap_or_default()
            });
            if let Some(real) = with_real_host(config, &remote) {
                remotes.push(real);
            }
        }
        remotes.push(remote);
    }
    remotes
}

/// True for the URL forms that go through ssh: `user@host:path`,
/// `ssh://…`, `git+ssh://…` and `ssh+git://…`.
fn is_ssh(url: &str) -> bool {
    let url = url.trim().to_lowercase();
    match url.split_once("://") {
        Some((scheme, _)) => matches!(scheme, "ssh" | "git+ssh" | "ssh+git"),
        // A local path has no colon before its first slash.
        None => url
            .find(':')
            .is_some_and(|colon| !url[..colon].contains('/')),
    }
}

/// `github-work/acme/app` with `Host github-work` / `HostName github.com`
/// in the ssh config gives `github.com/acme/app`. `None` when the host is
/// not an alias with a different `HostName`.
fn with_real_host(ssh_config: &str, remote: &str) -> Option<String> {
    let (alias, rest) = remote.split_once('/')?;
    let real = ssh_host_name(ssh_config, alias)?;
    (real != alias).then(|| format!("{real}/{rest}"))
}

/// The `HostName` that ssh would use for `alias`: the first one given in a
/// `Host` block whose patterns match it. Only `~/.ssh/config` itself is
/// read; `Include` and `Match` blocks are not followed.
fn ssh_host_name(config: &str, alias: &str) -> Option<String> {
    let mut applies = false;
    for line in config.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let split = line
            .find(|c: char| c.is_whitespace() || c == '=')
            .unwrap_or(line.len());
        let key = line[..split].to_lowercase();
        let value = line[split..]
            .trim_start()
            .trim_start_matches('=')
            .trim()
            .trim_matches('"');
        match key.as_str() {
            "host" => applies = host_patterns_match(value, alias),
            "match" => applies = false,
            "hostname" if applies => {
                let real = value.replace("%h", alias).to_lowercase();
                return (!real.is_empty()).then_some(real);
            }
            _ => {}
        }
    }
    None
}

/// `Host` patterns: `*` and `?` wildcards, and `!` to exclude.
fn host_patterns_match(patterns: &str, alias: &str) -> bool {
    let mut matched = false;
    for pattern in patterns.split_whitespace() {
        let pattern = pattern.to_lowercase();
        if let Some(negated) = pattern.strip_prefix('!') {
            if wildcard_match(negated.as_bytes(), alias.as_bytes()) {
                return false;
            }
        } else if wildcard_match(pattern.as_bytes(), alias.as_bytes()) {
            matched = true;
        }
    }
    matched
}

fn wildcard_match(pattern: &[u8], text: &[u8]) -> bool {
    match (pattern.first(), text.first()) {
        (None, None) => true,
        (Some(b'*'), _) => {
            wildcard_match(&pattern[1..], text)
                || (!text.is_empty() && wildcard_match(pattern, &text[1..]))
        }
        (Some(b'?'), Some(_)) => wildcard_match(&pattern[1..], &text[1..]),
        (Some(p), Some(t)) if p == t => wildcard_match(&pattern[1..], &text[1..]),
        _ => false,
    }
}

/// Finds the folder holding the repository `config` file. Handles normal
/// clones, and worktrees or submodules where `.git` is a file.
fn find_git_dir(cwd: &Path) -> Option<PathBuf> {
    for dir in cwd.ancestors() {
        let dot_git = dir.join(".git");
        if dot_git.is_dir() {
            return Some(dot_git);
        }
        if dot_git.is_file() {
            let text = fs::read_to_string(&dot_git).ok()?;
            let target = text.lines().find_map(|line| line.strip_prefix("gitdir:"))?;
            let git_dir = dir.join(target.trim());
            // A worktree points to the main repository through `commondir`.
            if let Ok(common) = fs::read_to_string(git_dir.join("commondir")) {
                return Some(git_dir.join(common.trim()));
            }
            return Some(git_dir);
        }
    }
    None
}

fn parse_remote_urls(config: &str) -> Vec<String> {
    let mut urls = Vec::new();
    let mut in_remote = false;
    for line in config.lines() {
        let line = line.trim();
        if line.starts_with('[') {
            in_remote = line.starts_with("[remote ");
            continue;
        }
        if !in_remote {
            continue;
        }
        if let Some((key, value)) = line.split_once('=') {
            if key.trim() == "url" {
                urls.push(value.trim().to_string());
            }
        }
    }
    urls
}

/// Turns any remote form into `host/owner/repo`, lowercase:
/// `git@github.com:Acme/App.git` and `https://github.com/acme/app` both give
/// `github.com/acme/app`.
pub fn normalize_remote(url: &str) -> String {
    let mut text = url.trim().to_lowercase();
    if let Some(index) = text.find("://") {
        text = text[index + 3..].to_string();
    } else if let Some(colon) = text.find(':') {
        // scp-like form: user@host:owner/repo
        if !text[..colon].contains('/') {
            text.replace_range(colon..=colon, "/");
        }
    }
    let host_end = text.find('/').unwrap_or(text.len());
    if let Some(at) = text[..host_end].rfind('@') {
        text = text[at + 1..].to_string();
    }
    // A port is not part of the host: `github.com:22/acme/app` gives
    // `github.com/acme/app`.
    let host_end = text.find('/').unwrap_or(text.len());
    if let Some(colon) = text[..host_end].rfind(':') {
        if text[colon + 1..host_end]
            .bytes()
            .all(|b| b.is_ascii_digit())
        {
            text.replace_range(colon..host_end, "");
        }
    }
    let text = text.trim_end_matches('/');
    text.strip_suffix(".git").unwrap_or(text).to_string()
}

/// Wildcard match where `*` stands for any run of characters.
pub fn glob_match(pattern: &str, text: &str) -> bool {
    let (p, t) = (pattern.as_bytes(), text.as_bytes());
    let (mut pi, mut ti) = (0, 0);
    let mut star: Option<usize> = None;
    let mut mark = 0;
    while ti < t.len() {
        if pi < p.len() && p[pi] == b'*' {
            star = Some(pi);
            mark = ti;
            pi += 1;
        } else if pi < p.len() && p[pi] == t[ti] {
            pi += 1;
            ti += 1;
        } else if let Some(star_index) = star {
            pi = star_index + 1;
            mark += 1;
            ti = mark;
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == b'*' {
        pi += 1;
    }
    pi == p.len()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_every_remote_form() {
        for url in [
            "git@github.com:Acme/App.git",
            "https://github.com/acme/app.git",
            "https://token@github.com/acme/app/",
            "ssh://git@github.com/acme/app.git",
            "ssh://git@github.com:22/acme/app.git",
            "https://github.com:443/acme/app",
        ] {
            assert_eq!(normalize_remote(url), "github.com/acme/app", "{url}");
        }
    }

    #[test]
    fn glob_matches_with_stars() {
        assert!(glob_match("github.com/acme/*", "github.com/acme/app"));
        assert!(glob_match("*/acme/*", "gitlab.com/acme/tools/cli"));
        assert!(glob_match("github.com/acme/app", "github.com/acme/app"));
        assert!(!glob_match("github.com/acme/*", "github.com/acme-labs/app"));
        assert!(!glob_match("github.com/acme/app", "github.com/acme/app2"));
    }

    #[test]
    fn tells_ssh_urls_apart() {
        assert!(is_ssh("git@github-work:acme/app.git"));
        assert!(is_ssh("ssh://git@github-work/acme/app.git"));
        assert!(is_ssh("git+ssh://git@github-work/acme/app.git"));
        assert!(!is_ssh("https://github.com/acme/app.git"));
        assert!(!is_ssh("/srv/git/app.git"));
        assert!(!is_ssh("../app"));
    }

    #[test]
    fn finds_the_host_name_of_an_alias() {
        let config = "\
# accounts
Host github-work work-gh
    HostName github.com
    IdentityFile ~/.ssh/work

Host=gitlab-*
\tHostName=gitlab.example.com

Host *.internal !secret.internal
    HostName %h.corp.example.com

Host github.com
    User git
";
        let real = |alias| ssh_host_name(config, alias);
        assert_eq!(real("github-work").as_deref(), Some("github.com"));
        assert_eq!(real("work-gh").as_deref(), Some("github.com"));
        assert_eq!(real("gitlab-acme").as_deref(), Some("gitlab.example.com"));
        assert_eq!(
            real("git.internal").as_deref(),
            Some("git.internal.corp.example.com")
        );
        assert_eq!(real("secret.internal"), None);
        assert_eq!(real("github.com"), None);
        assert_eq!(real("bitbucket.org"), None);
    }

    #[test]
    fn the_first_host_name_wins() {
        let config = "Host work\n  HostName github.com\nHost *\n  HostName other.example\n";
        assert_eq!(ssh_host_name(config, "work").as_deref(), Some("github.com"));
        let config = "Match host work\n  HostName nope\nHost other\n";
        assert_eq!(ssh_host_name(config, "work"), None);
    }

    #[test]
    fn remotes_give_the_real_host_of_an_ssh_alias() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path();
        fs::create_dir_all(home.join(".ssh")).unwrap();
        fs::write(
            home.join(".ssh/config"),
            "Host github-work\n  HostName github.com\n",
        )
        .unwrap();
        let repo = home.join("app");
        fs::create_dir_all(repo.join(".git")).unwrap();
        fs::write(
            repo.join(".git/config"),
            "[remote \"origin\"]\n\turl = git@github-work:Acme/App.git\n\
             [remote \"mirror\"]\n\turl = https://github-work/acme/app\n",
        )
        .unwrap();
        assert_eq!(
            remotes(home, &repo),
            vec![
                "github.com/acme/app",
                "github-work/acme/app",
                // Not ssh: the alias means nothing there.
                "github-work/acme/app",
            ]
        );
    }

    #[test]
    fn reads_only_remote_urls() {
        let config = "[core]\n\turl = nope\n[remote \"origin\"]\n\turl = git@github.com:acme/app.git\n\tfetch = +refs\n[branch \"main\"]\n\tremote = origin\n";
        assert_eq!(
            parse_remote_urls(config),
            vec!["git@github.com:acme/app.git"]
        );
    }
}
