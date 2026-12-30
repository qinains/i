use super::*;
use anyhow::{Context, ensure};
use std::{
    fs,
    io::{self, Read, Write},
    process::Command,
};

pub struct NativeFs {
    root: PathBuf,
    restricted: bool,
    external_reads: bool,
    external_writes: bool,
}

fn private_name(name: &std::ffi::OsStr) -> bool {
    let Some(name) = name.to_str() else {
        return true;
    };
    let name = name.trim_end_matches([' ', '.']).to_ascii_lowercase();
    name.starts_with('.')
        || name.contains(':')
        || matches!(
            name.as_str(),
            "id_rsa"
                | "id_ed25519"
                | "id_ecdsa"
                | "credentials"
                | "credentials.json"
                | "secrets"
                | "secrets.json"
                | "secrets.yaml"
                | "secrets.yml"
        )
        || [".pem", ".key", ".p12", ".pfx", ".jks", ".kdbx", ".env"]
            .iter()
            .any(|suffix| name.ends_with(suffix))
}

fn restricted_entry(meta: &fs::Metadata) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if meta.is_file() && meta.nlink() != 1 {
            return true;
        }
    }
    !meta.is_dir() && !meta.is_file()
}
impl NativeFs {
    pub fn archive_target(&self, relative: &Path) -> Result<PathBuf> {
        let target = self.path(relative)?;
        let mut current = self.root.clone();
        for part in relative.components() {
            current.push(part);
            match fs::symlink_metadata(&current) {
                Ok(meta) => ensure!(
                    !meta.file_type().is_symlink(),
                    "archive output cannot contain symbolic links"
                ),
                Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                Err(e) => return Err(e.into()),
            }
        }
        Ok(target)
    }
    pub fn write_archive(&self, relative: &Path, bytes: &[u8]) -> Result<()> {
        let target = self.archive_target(relative)?;
        let parent = target.parent().context("missing archive parent")?;
        fs::create_dir_all(parent)?;
        let mut temp = tempfile::NamedTempFile::new_in(parent)?;
        temp.write_all(bytes)?;
        temp.as_file().sync_all()?;
        // Replacing the directory entry never writes through an existing hard link.
        temp.persist(target).map_err(|e| e.error)?;
        Ok(())
    }
    pub fn new(root: PathBuf) -> Result<Self> {
        let root = dunce::canonicalize(root)?;
        ensure!(root.is_dir(), "workspace must be a directory");
        Ok(Self {
            root,
            restricted: false,
            external_reads: false,
            external_writes: false,
        })
    }
    pub fn restricted(mut self) -> Self {
        self.restricted = true;
        self.external_reads = false;
        self.external_writes = false;
        self
    }
    pub fn with_external_reads(mut self) -> Self {
        self.external_reads = !self.restricted;
        self
    }

    pub fn with_external_writes(mut self) -> Self {
        self.external_writes = !self.restricted;
        self.with_external_reads()
    }

    // Keep archive extraction and unchecked writes workspace-only. Only the
    // staged replacement/restore path accepts an explicit external target.
    pub fn mutation_target(&self, path: &Path) -> Result<PathBuf> {
        if !self.external_writes || !path.is_absolute() {
            return self.archive_target(path);
        }
        use std::path::Component;
        let mut current = PathBuf::new();
        ensure!(path.file_name().is_some(), "expected a file path");
        for component in path.components() {
            match component {
                Component::ParentDir => {
                    ensure!(current.is_dir(), "expected an existing parent directory");
                    ensure!(current.pop(), "path above filesystem root");
                    continue;
                }
                Component::Normal(name) => {
                    ensure!(
                        !name.to_string_lossy().contains(':'),
                        "invalid file component"
                    );
                    current.push(name);
                }
                _ => {
                    current.push(component);
                    continue;
                }
            }
            #[cfg(target_os = "macos")]
            if matches!(current.to_str(), Some("/tmp" | "/var" | "/etc")) {
                let expected = Path::new("/private").join(current.file_name().unwrap());
                ensure!(
                    dunce::canonicalize(&current)? == expected,
                    "unexpected system link"
                );
                current = expected;
            }
            match fs::symlink_metadata(&current) {
                Ok(meta) => ensure!(
                    !restricted_entry(&meta),
                    "external file must not be a link or special file"
                ),
                Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                Err(e) => return Err(e.into()),
            }
        }
        ensure!(current.file_name().is_some(), "expected a file path");
        Ok(current)
    }
    fn read_path(&self, path: &Path) -> Result<PathBuf> {
        if self.external_reads && path.is_absolute() {
            return Ok(path.to_owned());
        }
        self.path(path)
    }
    pub fn path(&self, relative: &Path) -> Result<PathBuf> {
        ensure!(
            !relative.is_absolute()
                && relative.components().all(|c| matches!(
                    c,
                    std::path::Component::Normal(_) | std::path::Component::CurDir
                )),
            "invalid workspace path"
        );
        let candidate = self.root.join(relative);
        if self.restricted {
            let mut current = self.root.clone();
            for component in relative.components() {
                let std::path::Component::Normal(name) = component else {
                    continue;
                };
                ensure!(!private_name(name), "restricted workspace path");
                current.push(name);
                match fs::symlink_metadata(&current) {
                    Ok(meta) => ensure!(!restricted_entry(&meta), "restricted workspace entry"),
                    Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                    Err(e) => return Err(e.into()),
                }
            }
        }
        let mut ancestor = candidate.as_path();
        loop {
            match fs::symlink_metadata(ancestor) {
                Ok(_) => break,
                Err(e) if e.kind() == io::ErrorKind::NotFound => {
                    ancestor = ancestor.parent().context("no parent")?
                }
                Err(e) => return Err(e.into()),
            }
        }
        ensure!(
            dunce::canonicalize(ancestor)?.starts_with(&self.root),
            "path escapes workspace"
        );
        Ok(candidate)
    }
}
impl FileSystem for NativeFs {
    fn observation_path<'a>(&self, path: &'a Path) -> std::borrow::Cow<'a, Path> {
        if self.external_reads && path.is_absolute() {
            let full = dunce::canonicalize(path).unwrap_or_else(|_| path.to_owned());
            if let Ok(relative) = full.strip_prefix(&self.root) {
                return relative.to_owned().into();
            }
            return full.into();
        }
        path.into()
    }

    fn resolve_path(&self, name: &str, allow_root: bool) -> Result<PathBuf> {
        let path = Path::new(name);
        if self.external_reads
            && (path.is_absolute()
                || path
                    .components()
                    .any(|c| c == std::path::Component::ParentDir))
        {
            ensure!(!name.contains('\0'), "invalid path");
            #[cfg(windows)]
            ensure!(
                !path.has_root()
                    || matches!(path.components().next(),
                    Some(std::path::Component::Prefix(p)) if matches!(p.kind(), std::path::Prefix::Disk(_))),
                "expected a local disk path"
            );
            let full = self.root.join(path);
            if self.external_writes {
                let target = self.mutation_target(&full)?;
                return Ok(target
                    .strip_prefix(&self.root)
                    .map(Path::to_owned)
                    .unwrap_or(target));
            }
            return Ok(full);
        }
        crate::workspace::path::validate(name, allow_root)
    }
    async fn read_file_limited(&self, path: &Path, limit: usize) -> Result<Vec<u8>> {
        let source = self.read_path(path)?;
        if self.external_reads {
            ensure!(source.metadata()?.is_file(), "expected a regular file");
        }
        let file = fs::File::open(source)?;
        ensure!(file.metadata()?.is_file(), "expected a regular file");
        let mut bytes = Vec::new();
        file.take(limit as u64 + 1).read_to_end(&mut bytes)?;
        ensure!(bytes.len() <= limit, "file exceeds byte limit");
        Ok(bytes)
    }
    async fn write_file(&self, path: &Path, content: &[u8]) -> Result<()> {
        let target = self.path(path)?;
        fs::create_dir_all(target.parent().context("no parent")?)?;
        fs::write(target, content)?;
        Ok(())
    }
    async fn write_checked(
        &self,
        path: &Path,
        expected: Option<&[u8]>,
        content: &[u8],
    ) -> Result<()> {
        let target = self.mutation_target(path)?;
        if let Some(old) = expected {
            let meta = fs::symlink_metadata(&target)?;
            ensure!(
                meta.is_file() && !meta.permissions().readonly() && !restricted_entry(&meta),
                "expected writable regular file without hard links"
            );
            fs::OpenOptions::new().write(true).open(&target)?;
            self.restore_file(path, old, Some(content))
                .await
                .context("checked replacement failed; read again before retrying")
        } else {
            fs::create_dir_all(target.parent().context("missing parent")?)?;
            self.restore_missing(path, content)
                .await
                .context("exclusive creation failed; check whether the file already exists")
        }
    }
    async fn restore_missing(&self, path: &Path, before: &[u8]) -> Result<()> {
        let target = self.mutation_target(path)?;
        let mut pending =
            tempfile::NamedTempFile::new_in(target.parent().context("missing parent")?)?;
        pending.write_all(before)?;
        pending.as_file().sync_all()?;
        ensure!(
            self.mutation_target(path)? == target,
            "rewind target changed"
        );
        // PersistError owns the staged file. Drop it before returning so a caller
        // retaining the error cannot keep a failed write in the output directory.
        pending.persist_noclobber(target).map_err(|e| e.error)?;
        Ok(())
    }
    async fn restore_file(
        &self,
        path: &Path,
        expected: &[u8],
        before: Option<&[u8]>,
    ) -> Result<()> {
        let target = self.mutation_target(path)?;
        let metadata = fs::symlink_metadata(&target)?;
        ensure!(metadata.is_file(), "not a regular file; rewind refused");
        let temporary = if let Some(before) = before {
            let mut pending =
                tempfile::NamedTempFile::new_in(target.parent().context("file has no parent")?)?;
            pending.write_all(before)?;
            pending.as_file().set_permissions(metadata.permissions())?;
            pending.as_file().sync_all()?;
            Some(pending)
        } else {
            None
        };
        ensure!(
            self.mutation_target(path)? == target
                && self.read_file_limited(path, expected.len()).await? == expected,
            "file changed after preview; rewind refused"
        );
        if let Some(pending) = temporary {
            pending.persist(target)?;
        } else {
            fs::remove_file(target)?;
        }
        Ok(())
    }
    async fn create_dir_all(&self, path: &Path) -> Result<()> {
        Ok(fs::create_dir_all(self.path(path)?)?)
    }
    async fn remove_file(&self, path: &Path) -> Result<()> {
        Ok(fs::remove_file(self.path(path)?)?)
    }
    async fn read_dir(&self, path: &Path) -> Result<Vec<PathBuf>> {
        let mut entries = Vec::new();
        for entry in fs::read_dir(self.read_path(path)?)? {
            let entry = entry?;
            if self.external_reads && path.is_absolute() && entry.file_type()?.is_symlink() {
                continue;
            }
            if self.restricted
                && (private_name(&entry.file_name()) || restricted_entry(&entry.metadata()?))
            {
                continue;
            }
            ensure!(
                !entry.file_type()?.is_symlink(),
                "directory contains a symbolic link"
            );
            entries.push(path.join(entry.file_name()));
        }
        entries.sort();
        Ok(entries)
    }
    async fn metadata(&self, path: &Path) -> Result<Option<FileMetadata>> {
        match fs::metadata(self.read_path(path)?) {
            Ok(m) => Ok(Some(FileMetadata {
                len: m.len(),
                is_file: m.is_file(),
                is_dir: m.is_dir(),
            })),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e.into()),
        }
    }
    async fn canonicalize(&self, path: &Path) -> Result<PathBuf> {
        Ok(dunce::canonicalize(self.path(path)?)?
            .strip_prefix(&self.root)?
            .to_path_buf())
    }
}
pub struct NativeTerminal {
    pub readline: fn(&str) -> Result<String>,
}
impl Terminal for NativeTerminal {
    async fn read_line(&self, prompt: &str) -> Result<String> {
        (self.readline)(prompt)
    }
    fn write(&self, text: &str) -> Result<()> {
        io::stdout().write_all(text.as_bytes())?;
        Ok(())
    }
    async fn approve(&self, description: &str) -> Result<bool> {
        Ok((self.readline)(&format!("{description}\nAllow? [y/N] "))?.eq_ignore_ascii_case("y"))
    }
}
pub struct NativeProcess;
impl ProcessRunner for NativeProcess {
    async fn execute(&self, program: &str, args: &[&str]) -> Result<ProcessOutput> {
        let out = Command::new(program).args(args).output()?;
        Ok(ProcessOutput {
            status: out.status.code().unwrap_or(-1),
            stdout: out.stdout,
            stderr: out.stderr,
        })
    }
    fn is_supported(&self) -> bool {
        true
    }
}
pub struct NativePlatform {
    pub fs: NativeFs,
    pub terminal: NativeTerminal,
    pub process: NativeProcess,
}
impl Platform for NativePlatform {
    type FileSystem = NativeFs;
    type Terminal = NativeTerminal;
    type Process = NativeProcess;
    fn fs(&self) -> &NativeFs {
        &self.fs
    }
    fn terminal(&self) -> &NativeTerminal {
        &self.terminal
    }
    fn process(&self) -> &NativeProcess {
        &self.process
    }
    fn capabilities(&self) -> Capabilities {
        Capabilities::NATIVE
    }
}
