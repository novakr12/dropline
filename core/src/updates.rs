use std::io;
use std::path::Path;
use std::process::Stdio;
use std::time::Duration;

pub const DOWNLOADS: &str = "https://github.com/novakr12/dropline/releases/latest";

pub const CHECKS_DAILY: bool = cfg!(target_os = "windows");

const LATEST: &str = "https://api.github.com/repos/novakr12/dropline/releases/latest";
const CHECK_FILE: &str = "update-check";
const CHECK_EVERY: Duration = Duration::from_secs(24 * 60 * 60);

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

pub async fn daily_check(config_dir: &Path, current: &str) -> Option<String> {
    let file = config_dir.join(CHECK_FILE);
    if !checked_recently(&file) {
        let latest = match check(current).await {
            UpdateCheck::Available(version) => Some(version),
            UpdateCheck::UpToDate => Some(current.to_string()),
            _ => None,
        };
        if let Some(latest) = latest {
            let _ = std::fs::write(&file, latest);
        }
    }
    remembered_update(&file, current)
}

fn checked_recently(file: &Path) -> bool {
    std::fs::metadata(file)
        .and_then(|meta| meta.modified())
        .is_ok_and(|time| time.elapsed().is_ok_and(|age| age < CHECK_EVERY))
}

fn remembered_update(file: &Path, current: &str) -> Option<String> {
    let latest = std::fs::read_to_string(file).ok()?;
    (parse_version(&latest)? > parse_version(current)?).then_some(latest)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs::File;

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

    #[test]
    fn the_daily_answer_is_remembered() {
        let dir =
            std::env::temp_dir().join(format!("dropline-update-check-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join(CHECK_FILE);
        assert!(!checked_recently(&file));
        std::fs::write(&file, "0.1.10").unwrap();
        assert!(checked_recently(&file));
        assert_eq!(
            remembered_update(&file, "0.1.9"),
            Some("0.1.10".to_string())
        );
        assert_eq!(remembered_update(&file, "0.1.10"), None);
        let old = std::time::SystemTime::now() - Duration::from_secs(25 * 60 * 60);
        File::options()
            .write(true)
            .open(&file)
            .unwrap()
            .set_modified(old)
            .unwrap();
        assert!(!checked_recently(&file));
        let future = std::time::SystemTime::now() + Duration::from_secs(60 * 60);
        File::options()
            .write(true)
            .open(&file)
            .unwrap()
            .set_modified(future)
            .unwrap();
        assert!(!checked_recently(&file));
        std::fs::write(&file, "junk").unwrap();
        assert_eq!(remembered_update(&file, "0.1.9"), None);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
