use anyhow::{Context, Result, ensure};
use image::{ImageReader, Limits};
use std::io::Cursor;

pub(super) fn render(bytes: Vec<u8>, args: &serde_json::Value) -> Result<Vec<u8>> {
    if args.get("crop").is_none() && args.get("max_side").is_none() {
        return Ok(bytes);
    }
    let crop = args
        .get("crop")
        .map(|v| serde_json::from_value::<[u32; 4]>(v.clone()))
        .transpose()?;
    let side = args
        .get("max_side")
        .map(|v| {
            v.as_u64()
                .filter(|n| (32..=2048).contains(n))
                .context("max_side must be 32..2048")
        })
        .transpose()?;
    super::text::image_mime(&bytes)?;
    let mut reader = ImageReader::new(Cursor::new(&bytes)).with_guessed_format()?;
    let mut limits = Limits::default();
    limits.max_image_width = Some(16384);
    limits.max_image_height = Some(16384);
    limits.max_alloc = Some(96 * 1024 * 1024);
    reader.limits(limits);
    let mut image = reader.decode()?;
    if let Some([x, y, w, h]) = crop {
        ensure!(
            w > 0
                && h > 0
                && x.checked_add(w).is_some_and(|r| r <= image.width())
                && y.checked_add(h).is_some_and(|b| b <= image.height()),
            "crop outside image"
        );
        image = image.crop_imm(x, y, w, h);
    }
    if let Some(side) = side.map(|v| v as u32)
        && image.width().max(image.height()) > side
    {
        image = image.thumbnail(side, side);
    }
    ensure!(
        u64::from(image.width()) * u64::from(image.height()) <= 4194304,
        "select smaller crop or max_side"
    );
    let mut out = Cursor::new(Vec::new());
    image.write_to(&mut out, image::ImageFormat::Png)?;
    ensure!(out.get_ref().len() <= 8 * 1024 * 1024, "preview too large");
    Ok(out.into_inner())
}

#[test]
fn crops_before_resizing_and_checks_bounds() {
    let mut png = Cursor::new(Vec::new());
    image::DynamicImage::new_rgb8(160, 100)
        .write_to(&mut png, image::ImageFormat::Png)
        .unwrap();
    let raw = png.into_inner();
    let out = render(
        raw.clone(),
        &serde_json::json!({"crop":[5,7,100,50],"max_side":40}),
    )
    .unwrap();
    let image = image::load_from_memory(&out).unwrap();
    assert_eq!((image.width(), image.height()), (40, 20));
    assert!(render(raw, &serde_json::json!({"crop":[155,0,10,5]})).is_err());
}
