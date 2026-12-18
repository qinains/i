use super::*;
use std::{
    path::Path,
    process::{Child, Command, Stdio},
};

pub(super) struct Capture {
    child: Child,
    dir: tempfile::TempDir,
    started: Instant,
    caption: String,
}

impl Drop for Capture {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn start(workspace: &Path, line: &str) -> io::Result<Capture> {
    let fail = io::Error::other;
    if line.contains(['\n', '\r']) {
        return Err(fail("Expected a single command"));
    }
    let dir = tempfile::tempdir()?;
    let mut cmd = Command::new("ffmpeg");
    cmd.env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap_or_default());
    cmd.current_dir(dir.path())
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .args(["-nostdin", "-loglevel", "error", "-threads", "2"]);
    let (caption, count, filter) = if line == "/camera capture" {
        if cfg!(target_os = "macos") {
            cmd.args(["-f", "avfoundation", "-framerate", "30", "-i", "0:none"]);
        } else if cfg!(target_os = "linux") {
            cmd.args(["-f", "v4l2", "-i", "/dev/video0"]);
        } else {
            return Err(fail("Camera capture requires macOS or Linux"));
        }
        (
            "Camera snapshot (no audio): ".into(),
            "1",
            "scale=960:960:force_original_aspect_ratio=decrease",
        )
    } else if let Some(args) = line.strip_prefix("/video ") {
        let usage = "Use /video [--start SECONDS] PATH";
        let (offset, path) = if let Some(rest) = args.trim().strip_prefix("--start ") {
            let (n, path) = rest.split_once(' ').ok_or_else(|| fail(usage))?;
            (n.parse::<u32>().map_err(|_| fail(usage))?, path.trim())
        } else {
            (0, args.trim())
        };
        let path = path
            .strip_prefix('"')
            .and_then(|s| s.strip_suffix('"'))
            .or_else(|| path.strip_prefix('\'').and_then(|s| s.strip_suffix('\'')))
            .unwrap_or(path);
        let file = workspace
            .join(path)
            .canonicalize()
            .map_err(|_| fail("Local video not found"))?;
        if !file.is_file() {
            return Err(fail(usage));
        }
        cmd.args([
            "-protocol_whitelist",
            "file",
            "-format_whitelist",
            "mov,mp4,m4a,3gp,3g2,mj2,matroska,webm,avi",
            "-ss",
        ])
        .arg(offset.to_string())
        .arg("-i")
        .arg(file);
        (
            format!("Video samples from {offset}s, ~1 frame/s in order (no audio): "),
            "6",
            "fps=1:start_time=0:round=up,scale=960:960:force_original_aspect_ratio=decrease",
        )
    } else {
        return Err(fail(
            "Use /video PATH or /camera capture for one photo. Review before sending.",
        ));
    };
    let child = cmd
        .args([
            "-map",
            "0:v:0",
            "-an",
            "-sn",
            "-dn",
            "-vf",
            filter,
            "-frames:v",
            count,
            "-pix_fmt",
            "rgb24",
            "-threads",
            "2",
            "frame-%d.png",
        ])
        .spawn()
        .map_err(|_| fail("Cannot start FFmpeg; install ffmpeg on PATH"))?;
    Ok(Capture {
        child,
        dir,
        started: Instant::now(),
        caption,
    })
}

impl Ui {
    pub(super) fn start_media(&mut self) -> io::Result<()> {
        if self.media.is_some()
            || self.editor.approval_pending
            || !self.images.is_empty()
            || self.local_shell.is_some()
        {
            return self.note("[Finish the active prompt or remove attachments first]");
        }
        let Some(workspace) = &self.editor.workspace else {
            return self.note("[Local workspace required]");
        };
        match start(workspace, self.editor.text.trim()) {
            Ok(job) => {
                self.editor.submit_with_images(&[]);
                self.media = Some(job);
                self.note("[Capturing locally · Esc cancels · nothing sent]")
            }
            Err(error) => self.note(&format!("[{error}]")),
        }
    }

    pub(super) fn poll_media(&mut self) -> io::Result<()> {
        let Some(job) = self.media.as_mut() else {
            return Ok(());
        };
        let status = match job.child.try_wait() {
            Ok(None) if job.started.elapsed() < Duration::from_secs(20) => return Ok(()),
            other => other,
        };
        let job = self.media.take().unwrap();
        if !matches!(status,Ok(Some(exit)) if exit.success()) {
            return self
                .note("[Capture failed or timed out · check video format or camera permission]");
        }
        let mut images = Vec::new();
        for i in 1..=6 {
            let path = job.dir.path().join(format!("frame-{i}.png"));
            if !path.exists() {
                break;
            }
            let Ok(bytes) = i_session::state::read_bounded(&path, 8 * 1024 * 1024) else {
                return self.note("[Could not read captured frame]");
            };
            images.push(bytes);
        }
        if images.is_empty() {
            return self.note("[No frames at this position]");
        }
        if self.picker.is_some()
            || self.editor.approval_pending
            || !self.editor.text.is_empty()
            || !self.images.is_empty()
            || !self.restore_draft(&job.caption, images, &[])?
        {
            return self.note("[Frames discarded · draft changed or image limit reached]");
        }
        self.note("[Frames ready · add a question, then Enter to send · Ctrl-U clears]")
    }
}
