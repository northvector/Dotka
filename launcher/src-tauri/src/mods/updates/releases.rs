//! Resolve a repository to a fixed API origin. Only read the stable tag.
use anyhow::{Context, Result, ensure};
use reqwest::{blocking::Client, header::ACCEPT, redirect::Policy};
use serde::Deserialize;
use std::{io::Read, time::Duration};

const MAX_METADATA_BYTES: u64 = 2 * 1024 * 1024;
const INVALID: &str =
    "Use owner/repo or an HTTPS repository URL on github.com, git.vodka.build or codeberg.org.";
const MALFORMED: &str = "Invalid release metadata.";
const UNREACHABLE: &str = "Cannot reach the repository host.";
const TIMEOUT: &str = "Connection timed out.";

#[derive(Deserialize)]
struct Metadata {
    tag_name: String,
    draft: bool,
    prerelease: bool,
}

struct Repository {
    name: String,
    endpoint: String,
    accept: &'static str,
}

fn repository(input: &str) -> Result<Repository> {
    ensure!(!input.chars().any(char::is_control), INVALID);
    let input = input.trim();
    let (host, repo) = match input.strip_prefix("https://") {
        Some(url) => url.split_once('/').context(INVALID)?,
        None => ("github.com", input),
    };
    let host = host.to_ascii_lowercase();
    let repo = repo.strip_suffix('/').unwrap_or(repo);
    let repo = repo.strip_suffix(".git").unwrap_or(repo);
    let (owner, project) = repo.split_once('/').context(INVALID)?;
    let valid = |part: &str| {
        (1..=100).contains(&part.len())
            && !matches!(part, "." | "..")
            && part
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_' | b'.'))
    };
    ensure!(
        valid(owner) && valid(project) && !project.to_ascii_lowercase().ends_with(".git"),
        INVALID
    );
    let (name, api, accept) =
        match host.as_str() {
            "github.com" => {
                ensure!(
                    owner.len() <= 39
                        && owner.split('-').all(|part| !part.is_empty()
                            && part.bytes().all(|c| c.is_ascii_alphanumeric())),
                    INVALID
                );
                (
                    repo.to_owned(),
                    "https://api.github.com/repos",
                    "application/vnd.github+json",
                )
            }
            "git.vodka.build" | "codeberg.org" => {
                ensure!(owner.bytes().any(|c| c.is_ascii_alphanumeric()), INVALID);
                let api = if host == "git.vodka.build" {
                    "https://git.vodka.build/api/v1/repos"
                } else {
                    "https://codeberg.org/api/v1/repos"
                };
                (format!("https://{host}/{repo}"), api, "application/json")
            }
            _ => anyhow::bail!(INVALID),
        };
    Ok(Repository {
        name,
        endpoint: format!("{api}/{repo}/releases/latest"),
        accept,
    })
}

pub(super) fn normalize_repo(input: &str) -> Result<String> {
    Ok(repository(input)?.name)
}

#[derive(Debug, PartialEq, Eq)]
enum Failure {
    Legal,
    Missing,
    Throttled,
    Timeout,
    Unavailable,
}

impl Failure {
    fn message(&self) -> &'static str {
        match self {
            Self::Legal => "Unavailable for legal reasons (HTTP 451).",
            Self::Missing => "No public stable release found.",
            Self::Throttled => "Too many requests. Try again later.",
            Self::Timeout => TIMEOUT,
            Self::Unavailable => "Repository unavailable.",
        }
    }
}

fn status(code: u16, limited: bool) -> Result<(), Failure> {
    match code {
        200 => Ok(()),
        451 => Err(Failure::Legal),
        404 => Err(Failure::Missing),
        429 => Err(Failure::Throttled),
        403 if limited => Err(Failure::Throttled),
        408 | 504 => Err(Failure::Timeout),
        _ => Err(Failure::Unavailable),
    }
}

pub(super) fn latest_tag(repo: &str) -> Result<String> {
    // Revalidate even a hand-edited registry. No mirror, redirects, or retries.
    let repo = repository(repo)?;
    let response = Client::builder()
        .https_only(true)
        .referer(false)
        .redirect(Policy::none())
        .retry(reqwest::retry::never())
        .connect_timeout(Duration::from_secs(8))
        .timeout(Duration::from_secs(15))
        .user_agent(concat!("VODKA-Launcher/", env!("CARGO_PKG_VERSION")))
        .build()
        .and_then(|client| client.get(repo.endpoint).header(ACCEPT, repo.accept).send())
        .map_err(|e| anyhow::anyhow!(if e.is_timeout() { TIMEOUT } else { UNREACHABLE }))?;
    let limited = response
        .headers()
        .get("x-ratelimit-remaining")
        .is_some_and(|v| v == "0")
        || response.headers().contains_key("retry-after");
    status(response.status().as_u16(), limited).map_err(|e| anyhow::anyhow!(e.message()))?;
    let mut bytes = Vec::new();
    response
        .take(MAX_METADATA_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| {
            anyhow::anyhow!(if e.kind() == std::io::ErrorKind::TimedOut {
                TIMEOUT
            } else {
                UNREACHABLE
            })
        })?;
    parse_tag(&bytes)
}

fn parse_tag(bytes: &[u8]) -> Result<String> {
    ensure!(bytes.len() as u64 <= MAX_METADATA_BYTES, MALFORMED);
    let metadata: Metadata =
        serde_json::from_slice(bytes).map_err(|_| anyhow::anyhow!(MALFORMED))?;
    let tag = metadata.tag_name;
    ensure!(
        !metadata.draft
            && !metadata.prerelease
            && !tag.trim().is_empty()
            && tag.len() <= 255
            && !tag.chars().any(char::is_control),
        MALFORMED
    );
    Ok(tag)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn checks_tag_even_when_the_release_has_no_assets() {
        let bytes = br#"{"tag_name":"v2.0.0","draft":false,"prerelease":false,"assets":[]}"#;
        assert_eq!(parse_tag(bytes).unwrap(), "v2.0.0");
        assert!(parse_tag(br#"{"tag_name":"v3","draft":false,"prerelease":true}"#).is_err());
        assert!(parse_tag(br#"{"tag_name":"","draft":false,"prerelease":false}"#).is_err());
        assert!(parse_tag(&vec![b' '; MAX_METADATA_BYTES as usize + 1]).is_err());
    }

    #[test]
    fn accepts_names_or_github_urls_but_not_other_hosts_or_paths() {
        assert_eq!(
            normalize_repo("https://github.com/alice/mod.git/").unwrap(),
            "alice/mod"
        );
        assert!(normalize_repo("https://example.com/alice/mod").is_err());
        assert!(normalize_repo("alice/mod/releases").is_err());
        assert!(normalize_repo("alice/..").is_err());
    }

    #[test]
    fn normalizes_only_supported_origins_and_revalidates_stored_links() {
        for host in ["git.vodka.build", "codeberg.org"] {
            let url = format!("https://{host}/my_team/mod.v2");
            let normalized = normalize_repo(&format!("{url}.git/")).unwrap();
            assert_eq!(normalized, url);
            assert_eq!(
                repository(&normalized).unwrap().endpoint,
                format!("https://{host}/api/v1/repos/my_team/mod.v2/releases/latest")
            );
        }
        assert_eq!(
            repository("a/b").unwrap().endpoint,
            "https://api.github.com/repos/a/b/releases/latest"
        );
        for bad in [
            "https://github.com.example/a/b",
            "http://git.vodka.build/a/b",
            "https://git.vodka.build@other.org/a/b",
            "https://github.com:443/a/b",
            "https://codeberg.org/a/../b",
            "https://git.vodka.build/a/b?x",
            "a/b#v",
            "a/%2e%2e",
            "a/b.git.git",
            "a/b//",
            "a/b\n",
            "a/\\b",
            "/b",
            "a/",
            "a--b/c",
        ] {
            assert!(normalize_repo(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn blocked_and_failed_checks_cannot_be_successful_releases() {
        assert_eq!(status(451, true), Err(Failure::Legal));
        assert!(Failure::Legal.message().contains("451"));
        assert_eq!(status(403, false), Err(Failure::Unavailable));
        assert_eq!(status(403, true), Err(Failure::Throttled));
        assert_eq!(status(429, false), Err(Failure::Throttled));
        assert_eq!(status(404, false), Err(Failure::Missing));
        assert_eq!(status(504, false), Err(Failure::Timeout));
        assert_eq!(status(302, false), Err(Failure::Unavailable));
        assert_eq!(status(200, false), Ok(()));
        assert!(parse_tag(b"{}").is_err());
        assert!(parse_tag(br#"{"tag_name":"v2","draft":true,"prerelease":false}"#).is_err());
    }
}
