use gpui_updater_core::{
    Asset, CodeSigning, EngineConfig, Error, FallbackSource, GitHubSource, Release, UpdateEngine,
    UpdateSource, Verification, Version, VersionBinding,
};
use std::path::PathBuf;

pub const DEFAULT_REPO_OWNER: &str = "brunostjohn";
pub const DEFAULT_REPO_NAME: &str = "kindle-thing";
pub const CHECKSUMS_ASSET: &str = "SHA256SUMS.txt";
pub const MAX_DOWNLOAD_BYTES: u64 = 512 * 1024 * 1024;

pub fn update_repo() -> (&'static str, &'static str) {
    if let Some(slug) = option_env!("KINDLE_THING_UPDATE_REPO")
        && let Some((owner, repo)) = slug.trim().split_once('/')
    {
        let owner = owner.trim();
        let repo = repo.trim();
        if !owner.is_empty() && !repo.is_empty() {
            return (owner, repo);
        }
    }
    (DEFAULT_REPO_OWNER, DEFAULT_REPO_NAME)
}

pub fn minisign_public_keys() -> Vec<&'static str> {
    option_env!("KINDLE_THING_MINISIGN_PUBKEY")
        .map(|raw| {
            raw.split(|c: char| c.is_whitespace() || c == ',')
                .map(str::trim)
                .filter(|k| !k.is_empty())
                .collect()
        })
        .unwrap_or_default()
}

pub fn windows_arch_slug(arch: &str) -> Option<&'static str> {
    match arch {
        "x86_64" => Some("amd64"),
        "aarch64" => Some("aarch64"),
        _ => None,
    }
}

pub fn msi_asset_name(arch: &str) -> Option<String> {
    let slug = windows_arch_slug(arch)?;
    Some(format!("Kindle-Thing-windows-{slug}.msi"))
}

pub fn msi_asset_patterns(arch: &str) -> Option<Vec<String>> {
    let slug = windows_arch_slug(arch)?;
    Some(vec![
        "windows".to_string(),
        slug.to_string(),
        ".msi".to_string(),
    ])
}

/// Parse `<64-hex-sha256>  [*]<filename>` from a `SHA256SUMS.txt` file.
pub fn parse_sha256_from_sums(sums: &str, filename: &str) -> Option<String> {
    for line in sums.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let mut parts = trimmed.splitn(2, char::is_whitespace);
        let hash = parts.next()?.trim();
        let rest = parts.next()?.trim().trim_start_matches('*');
        if rest == filename && hash.len() == 64 && hash.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Some(hash.to_ascii_lowercase());
        }
    }
    None
}

/// Direct GitHub Release download fallback that avoids the 60 req/hr unauthenticated
/// GitHub REST API limit right after a legacy standalone binary just queried `/releases/latest`.
pub struct DirectTagMsiSource {
    owner: String,
    repo: String,
    version: Version,
    msi_name: String,
    with_minisig: bool,
}

impl DirectTagMsiSource {
    pub fn new(
        owner: impl Into<String>,
        repo: impl Into<String>,
        version: Version,
        msi_name: impl Into<String>,
        with_minisig: bool,
    ) -> Self {
        Self {
            owner: owner.into(),
            repo: repo.into(),
            version,
            msi_name: msi_name.into(),
            with_minisig,
        }
    }

    pub fn base_download_url(&self) -> String {
        format!(
            "https://github.com/{}/{}/releases/download/v{}",
            self.owner, self.repo, self.version
        )
    }
}

impl UpdateSource for DirectTagMsiSource {
    fn fetch_latest(&self) -> gpui_updater_core::Result<Release> {
        let base = self.base_download_url();
        let sums_url = format!("{base}/{CHECKSUMS_ASSET}");
        let sums_text = ureq::get(&sums_url)
            .call()
            .map_err(|e| Error::Http(format!("GET {sums_url}: {e}")))?
            .into_body()
            .read_to_string()
            .map_err(|e| Error::Http(format!("reading {sums_url}: {e}")))?;

        let sha256 = parse_sha256_from_sums(&sums_text, &self.msi_name).ok_or_else(|| {
            Error::Parse(format!(
                "{CHECKSUMS_ASSET} did not list a checksum for {}",
                self.msi_name
            ))
        })?;

        let msi_url = format!("{base}/{}", self.msi_name);
        let mut release = Release::new(
            self.version.clone(),
            Asset::new(self.msi_name.clone(), msi_url, 0),
        )
        .with_sha256(sha256)
        .with_release_url(format!(
            "https://github.com/{}/{}/releases/tag/v{}",
            self.owner, self.repo, self.version
        ));

        if self.with_minisig {
            release =
                release.with_minisign_signature_url(format!("{base}/{}.minisig", self.msi_name));
        }

        Ok(release)
    }
}

pub fn build_msi_engine(
    download_dir: PathBuf,
    arch: &str,
) -> Result<UpdateEngine<FallbackSource>, String> {
    let patterns = msi_asset_patterns(arch)
        .ok_or_else(|| format!("Unsupported Windows architecture: {arch}"))?;
    let msi_name =
        msi_asset_name(arch).ok_or_else(|| format!("Unsupported Windows architecture: {arch}"))?;
    let (owner, repo) = update_repo();
    let keys = minisign_public_keys();
    let baked_version = Version::parse(env!("CARGO_PKG_VERSION"))
        .map_err(|e| format!("Invalid migrator version: {e}"))?;

    let mut primary = GitHubSource::new(owner, repo)
        .asset_patterns(patterns)
        .with_checksums(CHECKSUMS_ASSET)
        .include_prereleases(!baked_version.pre.is_empty());
    if !keys.is_empty() {
        primary = primary.with_minisig();
    }

    let fallback = DirectTagMsiSource::new(owner, repo, baked_version, msi_name, !keys.is_empty());
    let source = FallbackSource::new(primary).or(fallback);

    // Version 0.0.0 ensures any published release is newer and eligible to download.
    let mut config = EngineConfig::new(Version::new(0, 0, 0))
        .download_dir(download_dir)
        .max_download_size(MAX_DOWNLOAD_BYTES)
        .code_signing(CodeSigning::MatchInstalled);
    if keys.is_empty() {
        config = config.verification(Verification::Checksum);
    } else {
        for key in keys {
            config = config.minisign_public_key(key);
        }
        config = config
            .verification(Verification::Strict)
            .version_binding(VersionBinding::Required);
    }

    Ok(UpdateEngine::new(source, config))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_sha256_lines_with_and_without_binary_star() {
        let hash = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
        let sums = format!(
            "# comment\n\
             {hash}  Kindle-Thing-windows-amd64.msi\n\
             {hash} *Kindle-Thing-windows-aarch64.msi\n\
             badhash  Kindle-Thing-broken.msi\n"
        );
        assert_eq!(
            parse_sha256_from_sums(&sums, "Kindle-Thing-windows-amd64.msi").as_deref(),
            Some(hash)
        );
        assert_eq!(
            parse_sha256_from_sums(&sums, "Kindle-Thing-windows-aarch64.msi").as_deref(),
            Some(hash)
        );
        assert_eq!(
            parse_sha256_from_sums(&sums, "Kindle-Thing-broken.msi"),
            None
        );
        assert_eq!(parse_sha256_from_sums(&sums, "missing.msi"), None);
    }

    #[test]
    fn builds_engine_for_windows_arches() {
        let dir = std::env::temp_dir().join("kt-win-migrator-test");
        assert!(build_msi_engine(dir.clone(), "x86_64").is_ok());
        assert!(build_msi_engine(dir.clone(), "aarch64").is_ok());
        assert!(build_msi_engine(dir, "riscv64").is_err());
    }

    #[test]
    fn formats_direct_download_url_from_tag() {
        let src = DirectTagMsiSource::new(
            "brunostjohn",
            "kindle-thing",
            Version::new(0, 5, 0),
            "Kindle-Thing-windows-amd64.msi",
            false,
        );
        assert_eq!(
            src.base_download_url(),
            "https://github.com/brunostjohn/kindle-thing/releases/download/v0.5.0"
        );
    }
}
