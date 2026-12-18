use anyhow::{Context, Result, ensure};
use command_group::CommandGroup;
#[cfg(target_os = "macos")]
mod universal;
use std::{
    io::Read,
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant},
};
#[cfg(target_os = "macos")]
pub(crate) use universal::pasted_image;

pub(crate) fn write_markdown(text: &str) -> Result<()> {
    use std::io::{Seek, Write};
    let mut command = if cfg!(target_os = "macos") {
        let mut c = Command::new("/usr/bin/pbcopy");
        c.env("LC_ALL", "en_US.UTF-8");
        c
    } else if cfg!(windows) {
        let mut c = Command::new("powershell.exe");
        c.args(["-NoProfile", "-NonInteractive", "-STA", "-Command",
            "Add-Type -AssemblyName System.Windows.Forms; [Console]::InputEncoding = [Text.Encoding]::UTF8; [System.Windows.Forms.Clipboard]::SetText([Console]::In.ReadToEnd())"]);
        c
    } else if std::env::var_os("WAYLAND_DISPLAY").is_some() {
        Command::new("wl-copy")
    } else {
        let mut c = Command::new("xclip");
        c.args(["-selection", "clipboard", "-in"]);
        c
    };
    // Keep model text out of shell arguments and avoid blocking on a full pipe.
    let mut input = tempfile::tempfile()?;
    input.write_all(text.as_bytes())?;
    input.rewind()?;
    command
        .stdin(input)
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    ensure!(
        clipboard_status(&mut command)?,
        "Clipboard write failed; use /raw instead"
    );
    Ok(())
}

// Called only for an explicit Ctrl-V, never on startup or while polling input.
pub(crate) fn read_png() -> Result<Vec<u8>> {
    let file = tempfile::NamedTempFile::new()?;
    let mut command = if cfg!(target_os = "macos") {
        let mut c = Command::new("osascript");
        c.args(["-e","on run argv\nset f to open for access POSIX file (item 1 of argv) with write permission\ntry\nset eof f to 0\nwrite (the clipboard as \u{ab}class PNGf\u{bb}) to f\nclose access f\non error m\nclose access f\nerror m\nend try\nend run"]);
        c.arg(file.path()).stdout(Stdio::null());
        c
    } else if cfg!(windows) {
        let mut c = Command::new("powershell.exe");
        c.args(["-NoProfile","-NonInteractive","-STA","-Command","Add-Type -AssemblyName System.Windows.Forms; Add-Type -AssemblyName System.Drawing; $img=[System.Windows.Forms.Clipboard]::GetImage(); if ($null -eq $img) { exit 1 }; try { $img.Save($env:HARNESS_CLIPBOARD_OUTPUT,[System.Drawing.Imaging.ImageFormat]::Png) } finally { $img.Dispose() }"]);
        c.env("HARNESS_CLIPBOARD_OUTPUT", file.path())
            .stdout(Stdio::null());
        c
    } else {
        let mut c = Command::new("wl-paste");
        c.args(["--no-newline", "--type", "image/png"]);
        c.stdout(Stdio::from(file.reopen()?));
        c
    };
    command.stdin(Stdio::null()).stderr(Stdio::null());
    ensure!(
        clipboard_status(&mut command)?,
        "Clipboard does not contain a readable PNG image"
    );
    ensure!(
        file.as_file().metadata()?.len() <= 8 * 1024 * 1024,
        "Clipboard image exceeds 8 MiB"
    );
    let mut bytes = Vec::new();
    file.reopen()?
        .take(8 * 1024 * 1024 + 1)
        .read_to_end(&mut bytes)?;
    ensure!(
        bytes.len() <= 8 * 1024 * 1024 && bytes.starts_with(&[137, 80, 78, 71, 13, 10, 26, 10]),
        "Invalid clipboard PNG"
    );
    if std::env::var_os("I_CLIPBOARD_ORIGINAL").as_deref() == Some(std::ffi::OsStr::new("1")) {
        return Ok(bytes);
    }
    Ok(scaled_png(&bytes)?.unwrap_or(bytes))
}

fn clipboard_status(command: &mut Command) -> Result<bool> {
    let mut child = command
        .group_spawn()
        .context("Clipboard helper unavailable")?;
    let deadline = Instant::now() + Duration::from_secs(3);
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break status;
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            anyhow::bail!("Clipboard operation timed out");
        }
        thread::sleep(Duration::from_millis(10));
    };
    Ok(status.success())
}

fn scaled_png(bytes: &[u8]) -> Result<Option<Vec<u8>>> {
    use image::{ImageFormat, ImageReader, imageops::FilterType};
    use std::io::Cursor;
    let reader = || ImageReader::with_format(Cursor::new(bytes), ImageFormat::Png);
    let (width, height) = reader().into_dimensions()?;
    let longest = width.max(height);
    if longest <= 1024 {
        return Ok(None);
    }
    ensure!(
        u64::from(width) * u64::from(height) <= 32_000_000,
        "Clipboard image too large to resize"
    );
    let mut decoder = reader();
    let mut limits = image::Limits::default();
    limits.max_alloc = Some(192 * 1024 * 1024);
    decoder.limits(limits);
    let side = (longest * 3 + 2) / 4;
    let reduced = decoder.decode()?.resize(side, side, FilterType::Triangle);
    let mut out = Cursor::new(Vec::new());
    reduced.write_to(&mut out, ImageFormat::Png)?;
    Ok((out.get_ref().len() < bytes.len()).then(|| out.into_inner()))
}

#[test]
fn clipboard_scales_once_and_keeps_small_images() {
    for (width, expected) in [(640, None), (1600, Some(1200)), (2560, Some(1920))] {
        let mut out = std::io::Cursor::new(Vec::new());
        image::RgbaImage::new(width, 400)
            .write_to(&mut out, image::ImageFormat::Png)
            .unwrap();
        let scaled = scaled_png(out.get_ref()).unwrap();
        assert_eq!(
            scaled.map(|data| image::load_from_memory(&data).unwrap().width()),
            expected
        );
    }
}
