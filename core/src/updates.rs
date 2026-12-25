use std::io;
use std::process::Stdio;

pub const DOWNLOADS: &str = "https://github.com/novakr12/dropline/releases/latest";

const LATEST: &str = "https://api.github.com/repos/novakr12/dropline/releases/latest";

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum UpdateCheck {
    #[default]
    Idle,
    Checking,
    UpToDate,
    Available(String),
    Failed(String),
}

#[derive(serde::Deserialize)]
struct Release {
    tag_name: String,
}

fn parse_version(raw: &str) -> Option<[u64; 3]> {
    let trimmed = raw.strip_prefix('v').unwrap_or(raw);
    let mut parts = trimmed.split('.');
    let mut version = [0u64; 3];
    for slot in version.iter_mut() {
        let part = parts.next()?;
        if part.is_empty() || !part.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        *slot = part.parse().ok()?;
    }
    if parts.next().is_some() {
        return None;
    }
    Some(version)
}

fn compare(current: &str, answer: &[u8]) -> Option<UpdateCheck> {
    let release: Release = serde_json::from_slice(answer).ok()?;
    let latest = parse_version(&release.tag_name)?;
    let current = parse_version(current)?;
    if latest > current {
        Some(UpdateCheck::Available(format!(
            "{}.{}.{}",
            latest[0], latest[1], latest[2]
        )))
    } else {
        Some(UpdateCheck::UpToDate)
    }
}

async fn fetch_latest() -> io::Result<Vec<u8>> {
    let mut cmd = tokio::process::Command::new(crate::own_folder::installed_program("curl")?);
    cmd.args([
        "--fail",
        "--silent",
        "--max-time",
        "10",
        "--max-filesize",
        "1000000",
        "--proto",
        "=https",
        "--user-agent",
        "dropline",
        "--header",
        "Accept: application/vnd.github+json",
        LATEST,
    ])
    .stdin(Stdio::null())
    .stderr(Stdio::null())
    .kill_on_drop(true);
    #[cfg(target_os = "windows")]
    cmd.creation_flags(crate::CREATE_NO_WINDOW);
    let output = cmd.output().await?;
    if !output.status.success() {
        return Err(io::Error::other("curl failed"));
    }
    Ok(output.stdout)
}

pub async fn check(current: &str) -> UpdateCheck {
    match fetch_latest().await {
        Ok(answer) => compare(current, &answer)
            .unwrap_or_else(|| UpdateCheck::Failed("Couldn't check for updates.".into())),
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            UpdateCheck::Failed("Install curl to check for updates.".into())
        }
        Err(_) => UpdateCheck::Failed("Couldn't check for updates.".into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_higher_version_counts_as_an_update() {
        let answer = |tag: &str| format!("{{\"tag_name\":\"{tag}\"}}");
        let check = |tag: &str| compare("0.1.9", answer(tag).as_bytes());
        assert_eq!(
            check("v0.1.10"),
            Some(UpdateCheck::Available("0.1.10".to_string()))
        );
        assert_eq!(check("v0.1.9"), Some(UpdateCheck::UpToDate));
        assert_eq!(check("v0.1.8"), Some(UpdateCheck::UpToDate));
        assert_eq!(
            check("v1.0.0"),
            Some(UpdateCheck::Available("1.0.0".to_string()))
        );
        assert_eq!(compare("0.1.9", b"not json"), None);
        for tag in ["nightly", "v0.2", "v0.2.0-beta"] {
            assert_eq!(check(tag), None);
        }
    }
}
