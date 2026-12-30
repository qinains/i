//! Resolve only an explicit local paste of one Apple Universal Clipboard item.
use anyhow::{Context, Result, ensure};
use image::{ImageDecoder, ImageFormat, ImageReader, imageops::FilterType};
use std::{
    io::{Cursor, Read},
    path::{Path, PathBuf},
};

const ITEMS: &str =
    "Library/Group Containers/group.com.apple.coreservices.useractivityd/shared-pasteboard/items";
const MAX_PNG: usize = 8 * 1024 * 1024;

pub(crate) fn pasted_image(text: &str) -> Option<impl FnOnce() -> Result<Vec<u8>> + use<>> {
    let root = dirs_next::home_dir()?.join(ITEMS);
    let path = item_path(text, &root)?;
    Some(move || read_item(&path))
}

fn item_path(text: &str, root: &Path) -> Option<PathBuf> {
    let text = text.trim();
    if text.chars().any(char::is_control) {
        return None;
    }
    let text = text
        .strip_prefix('\'')
        .and_then(|s| s.strip_suffix('\''))
        .or_else(|| text.strip_prefix('"').and_then(|s| s.strip_suffix('"')))
        .unwrap_or(text);
    let path = if text.starts_with("file:///") {
        let url = url::Url::parse(text).ok()?;
        if url.query().is_some() || url.fragment().is_some() {
            return None;
        }
        url.to_file_path().ok()?
    } else {
        PathBuf::from(text.replace("\\ ", " "))
    };
    let id = path.parent()?.strip_prefix(root).ok()?.to_str()?;
    if id.len() != 36 || uuid::Uuid::parse_str(id).is_err() {
        return None;
    }
    let ext = path.extension()?.to_str()?.to_ascii_lowercase();
    matches!(ext.as_str(), "jpeg" | "jpg" | "png").then_some(path)
}

fn read_item(path: &Path) -> Result<Vec<u8>> {
    let root = path
        .parent()
        .and_then(Path::parent)
        .context("missing pasteboard directory")?;
    ensure!(
        path.canonicalize()? == root.canonicalize()?.join(path.strip_prefix(root)?),
        "unexpected pasteboard link"
    );
    ensure!(
        path.symlink_metadata()?.is_file(),
        "expected a pasteboard file"
    );
    let mut bytes = Vec::new();
    let limit = 32 * 1024 * 1024;
    std::fs::File::open(path)?
        .take(limit + 1)
        .read_to_end(&mut bytes)?;
    ensure!(
        bytes.len() as u64 <= limit,
        "pasteboard image exceeds 32 MiB"
    );
    let format = image::guess_format(&bytes)?;
    ensure!(
        matches!(format, ImageFormat::Jpeg | ImageFormat::Png),
        "expected JPEG or PNG"
    );
    let mut reader = ImageReader::with_format(Cursor::new(&bytes), format);
    let mut limits = image::Limits::default();
    limits.max_alloc = Some(192 * 1024 * 1024);
    reader.limits(limits);
    let mut decoder = reader.into_decoder()?;
    let (w, h) = decoder.dimensions();
    ensure!(
        u64::from(w) * u64::from(h) <= 32_000_000,
        "pasteboard image too large"
    );
    let orientation = decoder.orientation()?;
    let mut image = image::DynamicImage::from_decoder(decoder)?;
    image.apply_orientation(orientation);
    let original =
        std::env::var_os("I_CLIPBOARD_ORIGINAL").as_deref() == Some(std::ffi::OsStr::new("1"));
    let mut side = w.max(h);
    if !original && side > 1024 {
        side = (side * 3 + 2) / 4;
        image = image.resize(side, side, FilterType::Triangle);
    }
    loop {
        let mut png = Cursor::new(Vec::new());
        image.write_to(&mut png, ImageFormat::Png)?;
        if png.get_ref().len() <= MAX_PNG {
            return Ok(png.into_inner());
        }
        ensure!(!original && side > 1024, "pasteboard PNG exceeds 8 MiB");
        side = side * 3 / 4;
        image = image.resize(side, side, FilterType::Triangle);
    }
}

#[test]
fn universal_clipboard_accepts_only_one_local_image_and_rejects_links() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path().join(ITEMS);
    let folder = root.join("3293A804-15E3-4256-9CC3-9E6516741579");
    std::fs::create_dir_all(&folder)?;
    let file = folder.join("IMG_5241.jpeg");
    let name = file.to_str().unwrap();
    for paste in [
        format!("'{name}' "),
        name.replace(' ', "\\ "),
        url::Url::from_file_path(&file).unwrap().to_string(),
    ] {
        assert_eq!(item_path(&paste, &root).as_ref(), Some(&file));
    }
    for paste in [
        format!("see {name}"),
        format!("{name}\n{name}"),
        format!("{name}.txt"),
        format!("{name}/../other.jpg"),
        "/tmp/a.jpg".into(),
    ] {
        assert!(item_path(&paste, &root).is_none());
    }
    image::RgbImage::new(48, 32).save(&file)?;
    assert_eq!(image::load_from_memory(&read_item(&file)?)?.width(), 48);
    let link = folder.join("link.jpeg");
    std::os::unix::fs::symlink(&file, &link)?;
    assert!(read_item(&link).is_err());
    Ok(())
}
