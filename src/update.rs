use crate::config::Result;
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::path::Path;

const REPO: &str = "MD220411/Agento";
const ASSET: &str = if cfg!(windows) {
    "agento-x86_64-pc-windows-msvc.exe"
} else {
    "agento-x86_64-unknown-linux-musl"
};

/// Replaces the running program with the latest GitHub release.
pub async fn run(check_only: bool) -> Result<()> {
    if !cfg!(all(
        target_arch = "x86_64",
        any(windows, target_os = "linux")
    )) {
        return Err("Für dieses System gibt es keine fertigen Programme".into());
    }
    // A download that stalls would otherwise wait forever.
    let http = reqwest::Client::builder()
        .user_agent("agento")
        .connect_timeout(std::time::Duration::from_secs(30))
        .read_timeout(std::time::Duration::from_secs(60))
        .build()?;
    let release: Value = http
        .get(format!(
            "https://api.github.com/repos/{REPO}/releases/latest"
        ))
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    let tag = release["tag_name"]
        .as_str()
        .ok_or("Die Veröffentlichung hat keine Versionsnummer")?;
    let current = env!("CARGO_PKG_VERSION");
    if parse(tag).ok_or("Unbekannte Versionsnummer")? <= parse(current).unwrap_or_default() {
        println!("agento {current} ist aktuell");
        return Ok(());
    }
    if check_only {
        println!("agento {current} -> {tag} verfügbar; `agento update` installiert sie");
        return Ok(());
    }

    let base = format!("https://github.com/{REPO}/releases/download/{tag}");
    let get = |file: &str| http.get(format!("{base}/{file}")).send();
    let sums = get("SHA256SUMS").await?.error_for_status()?.text().await?;
    let binary = get(ASSET).await?.error_for_status()?.bytes().await?;
    let expected = checksum(&sums, ASSET).ok_or("Für dieses Programm fehlt die Prüfsumme")?;
    if format!("{:x}", Sha256::digest(&binary)) != expected {
        return Err("Die Prüfsumme stimmt nicht; nichts wurde geändert".into());
    }
    let exe = std::env::current_exe()?.canonicalize()?;
    replace(&exe, &binary)
        .map_err(|e| format!("{} lässt sich nicht ersetzen: {e}", exe.display()))?;
    println!("agento {current} -> {tag}");
    Ok(())
}

fn parse(version: &str) -> Option<(u64, u64, u64)> {
    let mut parts = version
        .trim_start_matches('v')
        .split('.')
        .map(|p| p.parse().ok());
    Some((parts.next()??, parts.next()??, parts.next()??))
}

/// Finds a file's hash in `sha256sum` output.
fn checksum<'a>(sums: &'a str, file: &str) -> Option<&'a str> {
    sums.lines().find_map(|line| {
        let (hash, name) = line.split_once(char::is_whitespace)?;
        (name.trim().trim_start_matches('*') == file).then_some(hash)
    })
}

/// Writes next to the target and renames, so a failed write leaves the
/// working program in place.
fn replace(exe: &Path, binary: &[u8]) -> std::io::Result<()> {
    let new = exe.with_extension("new");
    let result = swap(exe, &new, binary);
    if result.is_err() {
        let _ = std::fs::remove_file(&new);
    }
    result
}

fn swap(exe: &Path, new: &Path, binary: &[u8]) -> std::io::Result<()> {
    std::fs::write(new, binary)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(new, std::fs::Permissions::from_mode(0o755))?;
    }
    // Windows cannot overwrite a running program, but it can rename it.
    if cfg!(windows) {
        let mut old = exe.with_extension("old");
        // The one of the previous update may still run.
        if std::fs::remove_file(&old).is_err() && old.exists() {
            old = exe.with_extension(format!("old-{}", std::process::id()));
        }
        std::fs::rename(exe, &old)?;
        return std::fs::rename(new, exe).inspect_err(|_| {
            let _ = std::fs::rename(&old, exe);
        });
    }
    std::fs::rename(new, exe)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compares_versions_numerically() {
        assert!(parse("v0.10.0") > parse("0.9.9"));
        assert_eq!(parse("v1.2.3"), Some((1, 2, 3)));
        assert_eq!(parse("nightly"), None);
    }

    #[test]
    fn finds_checksums() {
        let sums = "aa  agento-other\nbb *agento.exe\n";
        assert_eq!(checksum(sums, "agento-other"), Some("aa"));
        assert_eq!(checksum(sums, "agento.exe"), Some("bb"));
        assert_eq!(checksum(sums, "agento"), None);
    }

    #[test]
    fn replaces_a_program() {
        let exe = crate::tools::temp_project("replace").join("agento.exe");
        std::fs::write(&exe, "old").unwrap();
        replace(&exe, b"new").unwrap();
        assert_eq!(std::fs::read(&exe).unwrap(), b"new");
        assert!(!exe.with_extension("new").exists());
    }
}
