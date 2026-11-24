//! Проверка обновлений через GitHub Releases.

use fortuna_core::{FortunaError, Result};
use serde_json::Value;
use std::time::Duration;

pub const DEFAULT_REPOSITORY: &str = "Kiwichek/Fartu";

#[derive(Debug, Clone)]
pub struct Release {
    pub version: String,
    pub page: String,
    pub download: Option<String>,
}

/// Вернуть информацию о новой версии, если она доступна.
pub fn check(repository: &str, current: &str) -> Result<Option<Release>> {
    let client = reqwest::blocking::Client::builder()
        .user_agent("Fortuna")
        .timeout(Duration::from_secs(6))
        .build()
        .map_err(|err| FortunaError::Update(err.to_string()))?;

    let url = format!("https://api.github.com/repos/{repository}/releases/latest");
    let response = client
        .get(url)
        .send()
        .map_err(|err| FortunaError::Update(err.to_string()))?;
    if !response.status().is_success() {
        return Err(FortunaError::Update(format!(
            "GitHub вернул HTTP {}",
            response.status()
        )));
    }
    let json: Value = response
        .json()
        .map_err(|err| FortunaError::Update(err.to_string()))?;

    let version = json["tag_name"]
        .as_str()
        .unwrap_or_default()
        .trim_start_matches('v')
        .to_string();
    if version.is_empty() {
        return Err(FortunaError::Update(
            "в ответе нет поля tag_name".to_string(),
        ));
    }
    if !is_newer(&version, current) {
        return Ok(None);
    }

    Ok(Some(Release {
        version,
        page: json["html_url"].as_str().unwrap_or_default().to_string(),
        download: json["assets"].as_array().and_then(|assets| {
            assets
                .iter()
                .find(|asset| asset["browser_download_url"].is_string())
                .and_then(|asset| asset["browser_download_url"].as_str())
                .map(str::to_string)
        }),
    }))
}

fn is_newer(latest: &str, current: &str) -> bool {
    let parse = |version: &str| {
        let version = version.strip_prefix('v').unwrap_or(version);
        if let Some((major, minor)) = version.split_once('.')
            && !major.is_empty()
            && !minor.is_empty()
            && major
                .bytes()
                .chain(minor.bytes())
                .all(|byte| byte.is_ascii_digit())
        {
            return semver::Version::parse(&format!("{version}.0"));
        }
        semver::Version::parse(version)
    };
    matches!((parse(latest), parse(current)), (Ok(latest), Ok(current))
        if latest.cmp_precedence(&current).is_gt())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compares_versions() {
        assert!(is_newer("0.2.0", "0.1.0"));
        assert!(!is_newer("0.1.0", "0.1.0"));
        assert!(!is_newer("v0.1.0", "0.2.0"));
        assert!(is_newer("1.0", "0.9.9"));
        assert!(!is_newer("1.0.0-beta", "1.0.0"));
        assert!(!is_newer("1.0.0+new", "1.0.0+old"));
        assert!(!is_newer("2026.dev", "1.0.0"));
    }
}
