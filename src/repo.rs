//! Which repo you're in, and whether an Argo CD Application deploys it.

use std::path::Path;
use std::process::Command;

pub struct Repo {
    /// `github.com/acme/api`
    pub remote: Option<String>,
    /// `api`
    pub name: String,
}

/// `git@github.com:acme/api.git`, `https://github.com/acme/api` → `github.com/acme/api`.
pub fn normalize(url: &str) -> String {
    let mut s = url.trim().to_lowercase();
    for p in ["https://", "http://", "ssh://", "git://", "git+ssh://"] {
        if let Some(rest) = s.strip_prefix(p) {
            s = rest.to_string();
        }
    }
    if let Some(at) = s.find('@')
        && !s[..at].contains('/')
    {
        s = s[at + 1..].to_string();
    }
    if let Some(colon) = s.find(':')
        && !s[colon + 1..].starts_with(|c: char| c.is_ascii_digit())
    {
        s.replace_range(colon..=colon, "/");
    } else if let Some(colon) = s.find(':') {
        let end = s[colon..].find('/').map_or(s.len(), |i| colon + i);
        s.replace_range(colon..end, "");
    }
    s.trim_end_matches('/').trim_end_matches(".git").to_string()
}

pub fn at(dir: &Path) -> Repo {
    let root = herdr_kit::scope::project_root(dir);
    let name = root
        .file_name()
        .map(|n| n.to_string_lossy().to_lowercase())
        .unwrap_or_default();
    let remote = Command::new("git")
        .arg("-C")
        .arg(&root)
        .args(["remote", "get-url", "origin"])
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| normalize(&String::from_utf8_lossy(&o.stdout)));
    let name = remote
        .as_deref()
        .and_then(|r| r.rsplit('/').next())
        .map(String::from)
        .unwrap_or(name);
    Repo { remote, name }
}

/// `ghcr.io/acme/api:1.2`, `acme/api-worker@sha256:…` for the repo `api`.
pub fn image_named(repo: &Repo, image: &str) -> bool {
    let path = image.split('@').next().unwrap_or(image);
    let path = path
        .rsplit_once(':')
        .filter(|(_, tag)| !tag.contains('/'))
        .map_or(path, |(p, _)| p);
    path.rsplit('/')
        .next()
        .is_some_and(|last| last == repo.name || last.starts_with(&format!("{}-", repo.name)))
}

/// Why an app belongs to this repo: its source is the repo, one of its images is named after it,
/// or it is.
pub fn matches(
    repo: &Repo,
    app_name: &str,
    sources: &[String],
    images: &[String],
) -> Option<&'static str> {
    if let Some(r) = &repo.remote
        && sources.iter().any(|s| normalize(s) == *r)
    {
        return Some("source");
    }
    if repo.name.len() < 3 {
        return None;
    }
    if images.iter().any(|i| image_named(repo, i)) {
        return Some("image");
    }
    let app = app_name.to_lowercase();
    if app == repo.name
        || app.starts_with(&format!("{}-", repo.name))
        || app.ends_with(&format!("-{}", repo.name))
    {
        return Some("name");
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_remotes() {
        assert_eq!(
            normalize("git@github.com:Acme/api.git"),
            "github.com/acme/api"
        );
        assert_eq!(
            normalize("https://github.com/acme/api"),
            "github.com/acme/api"
        );
        assert_eq!(
            normalize("https://user@gitlab.com/acme/api.git/"),
            "gitlab.com/acme/api"
        );
        assert_eq!(
            normalize("ssh://git@git.acme.io:2222/acme/api.git"),
            "git.acme.io/acme/api"
        );
    }

    #[test]
    fn matches_by_source_image_or_name() {
        let repo = Repo {
            remote: Some("github.com/acme/api".into()),
            name: "api".into(),
        };
        assert_eq!(
            matches(&repo, "x", &["git@github.com:acme/api.git".into()], &[]),
            Some("source")
        );
        assert_eq!(
            matches(&repo, "x", &[], &["ghcr.io/acme/api:1.2".into()]),
            Some("image")
        );
        assert_eq!(
            matches(
                &repo,
                "x",
                &[],
                &["ghcr.io/acme/api-worker@sha256:ab".into()]
            ),
            Some("image")
        );
        assert_eq!(
            matches(&repo, "x", &[], &["ghcr.io/acme/apigw:1".into()]),
            None
        );
        assert_eq!(matches(&repo, "api-stg", &[], &[]), Some("name"));
        assert_eq!(matches(&repo, "rapid", &[], &[]), None);
    }
}
