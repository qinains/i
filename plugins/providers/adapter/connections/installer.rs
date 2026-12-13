use super::*;

pub(super) fn download_config(
    proxy: &super::super::proxy::Setting,
) -> Result<ureq::config::Config> {
    Ok(ureq::Agent::config_builder()
        .proxy(proxy.download_proxy()?)
        .https_only(true)
        .timeout_global(Some(Duration::from_secs(120)))
        .timeout_connect(Some(Duration::from_secs(10)))
        .timeout_resolve(Some(Duration::from_secs(10)))
        .timeout_recv_response(Some(Duration::from_secs(30)))
        .tls_config(
            ureq::tls::TlsConfig::builder()
                .provider(ureq::tls::TlsProvider::NativeTls)
                .root_certs(ureq::tls::RootCerts::PlatformVerifier)
                .build(),
        )
        .build())
}
pub(super) fn download(
    url: &str,
    limit: usize,
    progress: &super::super::installation::Context,
) -> Result<Vec<u8>> {
    progress.check()?;
    let config = download_config(&progress.proxy)?;
    let mut response = ureq::Agent::new_with_config(config)
        .get(url)
        .header("User-Agent", "lninl-i-plugin-installer")
        .call()
        .context("Cannot download the official plugin release; check network/proxy")?;
    let total = response
        .headers()
        .get("content-length")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.parse::<usize>().ok());
    ensure!(
        total.is_none_or(|n| n <= limit),
        "Plugin download exceeds size limit"
    );
    let mut bytes = Vec::new();
    let mut chunk = [0u8; 64 * 1024];
    let mut reported = 0;
    let mut reader = response.body_mut().as_reader();
    loop {
        progress.check()?;
        let n = reader
            .read(&mut chunk)
            .context("Plugin download interrupted or timed out; check network/proxy and retry")?;
        if n == 0 {
            break;
        }
        ensure!(
            bytes.len().saturating_add(n) <= limit,
            "Plugin download exceeds size limit"
        );
        bytes.extend_from_slice(&chunk[..n]);
        if bytes.len() - reported >= 256 * 1024 {
            reported = bytes.len();
            progress.progress(format!(
                "Downloading plugin: {} KiB{}",
                bytes.len() / 1024,
                total
                    .map(|n| format!(" / {} KiB", n / 1024))
                    .unwrap_or_default()
            ))?;
        }
    }
    progress.check()?;
    Ok(bytes)
}
pub(super) fn extract(bytes: &[u8], directory: &Path, expected_target: &str) -> Result<()> {
    let mut zip = zip::ZipArchive::new(std::io::Cursor::new(bytes))?;
    let bin_names = [
        format!("bin/{}", executable("chatgpt")),
        format!("bin/{}", executable("claude")),
    ];
    let names: Vec<&str> = bin_names
        .iter()
        .map(String::as_str)
        .chain([
            "BUILD.json",
            "LICENSE",
            "README.txt",
            "THIRD_PARTY_LICENSES.txt",
        ])
        .collect();
    ensure!(
        zip.len() == names.len(),
        "Unexpected plugin archive members"
    );
    let mut seen = std::collections::HashSet::new();
    for index in 0..zip.len() {
        let mut file = zip.by_index(index)?;
        let name = std::str::from_utf8(file.name_raw())
            .context("Invalid plugin member name")?
            .to_owned();
        ensure!(
            names.contains(&name.as_str()) && seen.insert(name.clone()),
            "Unexpected or duplicate plugin path"
        );
        ensure!(
            file.size() <= LIMIT as u64
                && !file.is_dir()
                && file
                    .unix_mode()
                    .is_none_or(|mode| mode & 0o170000 != 0o120000),
            "Unsafe plugin member"
        );
        let path = directory.join(&name);
        fs::create_dir_all(path.parent().unwrap())?;
        let mut output = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)?;
        let n = std::io::copy(&mut file.by_ref().take(LIMIT as u64 + 1), &mut output)?;
        ensure!(n <= LIMIT as u64, "Expanded plugin exceeds limit");
        output.flush()?;
        output.sync_all()?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(
                &path,
                fs::Permissions::from_mode(if bin_names.contains(&name) {
                    0o700
                } else {
                    0o600
                }),
            )?;
        }
    }
    let build: Value =
        serde_json::from_slice(&state::read_bounded(&directory.join("BUILD.json"), 8192)?)?;
    ensure!(
        build["format_version"] == 1
            && build["kind"] == "optional-connections"
            && build["target"] == expected_target,
        "Plugin package target/format mismatch"
    );
    Ok(())
}
pub(super) fn install(
    paths: &AppPaths,
    id: &str,
    progress: super::super::installation::Context,
) -> Result<()> {
    valid(id)?;
    let target = target()?;
    progress.progress("Checking the latest official plugin release… /cancel cancels")?;
    let release: Value = serde_json::from_slice(&download(
        "https://api.github.com/repos/qinains/i/releases/latest",
        2_000_000,
        &progress,
    )?)?;
    let tag = release["tag_name"]
        .as_str()
        .context("Missing release version")?;
    ensure!(
        tag.starts_with('v')
            && tag.len() < 40
            && tag
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b".-".contains(&b)),
        "Invalid release version"
    );
    let name = format!("i-connections-{target}.zip");
    let asset = release["assets"]
        .as_array()
        .context("Missing release assets")?
        .iter()
        .find(|asset| asset["name"] == name)
        .context("This release has no connection package for this platform")?;
    let digest = asset["digest"]
        .as_str()
        .and_then(|v| v.strip_prefix("sha256:"))
        .context("Release has no verified SHA256 digest")?;
    ensure!(
        digest.len() == 64 && digest.bytes().all(|b| b.is_ascii_hexdigit()),
        "Invalid release digest"
    );
    progress.progress(format!("Downloading {name} ({tag})… /cancel cancels"))?;
    let bytes = download(
        &format!("https://github.com/qinains/i/releases/download/{tag}/{name}"),
        LIMIT,
        &progress,
    )?;
    progress.progress("Verifying SHA-256 and package contents…")?;
    ensure!(
        hash(&bytes) == digest,
        "Plugin download checksum mismatch; nothing installed"
    );
    install_bytes(paths, id, &bytes, tag, progress)
}
pub(super) fn install_local(
    paths: &AppPaths,
    id: &str,
    file: &Path,
    progress: super::super::installation::Context,
) -> Result<()> {
    valid(id)?;
    progress.progress("Checking local plugin package (not a verified official release)…")?;
    let bytes = state::read_bounded(file, LIMIT)?;
    install_bytes(paths, id, &bytes, "local-build", progress)
}
pub(super) fn install_bytes(
    paths: &AppPaths,
    id: &str,
    bytes: &[u8],
    tag: &str,
    progress: super::super::installation::Context,
) -> Result<()> {
    let target = target()?;
    fs::create_dir_all(&paths.data_dir)?;
    let packages = state::inside(&paths.data_dir, Path::new("connections/packages"))?;
    fs::create_dir_all(&packages)?;
    let stage = tempfile::tempdir_in(&packages)?;
    extract(bytes, stage.path(), target)?;
    progress.check()?;
    let executable_hash = hash(&state::read_bounded(
        &stage.path().join("bin").join(executable(id)),
        LIMIT,
    )?);
    // Unique publication avoids replacing code another running session is using.
    let name = uuid::Uuid::new_v4().to_string();
    progress.progress("Saving the verified plugin (disabled until you enable it)…")?;
    fs::create_dir_all(&paths.config_dir)?;
    let _lock = state::Lock::acquire(&paths.config_dir.join("native-plugins.lock"))?;
    progress.commit(|| {
        let mut value = selection(paths)?;
        fs::rename(stage.path(), packages.join(&name))?;
        value[id] = json!({"enabled":false,"release":tag,"sha256":executable_hash,
            "executable":format!("connections/packages/{name}/bin/{}", executable(id))});
        state::atomic(&paths.config_dir.join("native-plugins.json"), &value)
    })
}
