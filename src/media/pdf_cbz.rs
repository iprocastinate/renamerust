use anyhow::{Context, Result, bail};
use image::ImageFormat;
use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use tokio::process::Command;
use zip::ZipArchive;
use zip::write::SimpleFileOptions;

/// Extracts `.cbz`/`.zip`, `.7z`, or `.cbr`/`.rar` (via `bsdtar`) safely, preventing Zip-Slip path traversal.
pub async fn extract_archive_safe(archive_path: &Path, dest_dir: &Path) -> Result<Vec<PathBuf>> {
    let ext = archive_path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();

    tokio::fs::create_dir_all(dest_dir).await?;

    match ext.as_str() {
        "cbz" | "zip" => {
            let src = archive_path.to_path_buf();
            let dst = dest_dir.to_path_buf();
            tokio::task::spawn_blocking(move || extract_zip_safe(&src, &dst)).await?
        }
        "7z" | "cb7" => {
            let src = archive_path.to_path_buf();
            let dst = dest_dir.to_path_buf();
            tokio::task::spawn_blocking(move || extract_7z_safe(&src, &dst)).await?
        }
        "cbr" | "rar" => extract_with_bsdtar(archive_path, dest_dir).await,
        other => bail!("Unsupported archive extension: .{other}"),
    }
}

fn extract_zip_safe(archive_path: &Path, dest_dir: &Path) -> Result<Vec<PathBuf>> {
    let file = File::open(archive_path)?;
    let mut archive = ZipArchive::new(file)?;
    let canon_dest = fs::canonicalize(dest_dir)?;
    let mut extracted = Vec::new();

    for i in 0..archive.len() {
        let mut entry = archive.by_index(i)?;
        let Some(rel) = entry.enclosed_name() else {
            continue;
        };
        let out_path = canon_dest.join(rel);
        if entry.is_dir() {
            fs::create_dir_all(&out_path)?;
            continue;
        }
        if let Some(parent) = out_path.parent() {
            fs::create_dir_all(parent)?;
        }
        let mut out_file = File::create(&out_path)?;
        let mut buf = [0u8; 64 * 1024];
        loop {
            let n = entry.read(&mut buf)?;
            if n == 0 {
                break;
            }
            out_file.write_all(&buf[..n])?;
        }
        extracted.push(out_path);
    }
    Ok(extracted)
}

fn extract_7z_safe(archive_path: &Path, dest_dir: &Path) -> Result<Vec<PathBuf>> {
    sevenz_rust2::decompress_file(archive_path, dest_dir).context("7z decompression failed")?;
    collect_files_sorted(dest_dir)
}

async fn extract_with_bsdtar(archive_path: &Path, dest_dir: &Path) -> Result<Vec<PathBuf>> {
    let output = Command::new("bsdtar")
        .arg("-xf")
        .arg(archive_path)
        .arg("-C")
        .arg(dest_dir)
        .kill_on_drop(true)
        .output()
        .await
        .context("Failed to execute bsdtar for CBR/RAR extraction")?;
    if !output.status.success() {
        bail!(
            "bsdtar exited with {}: {}",
            output.status,
            String::from_utf8_lossy(&output.stderr)
        );
    }
    collect_files_sorted(dest_dir)
}

/// Packages a sorted list of image paths into a `.cbz` archive.
pub async fn pack_images_to_cbz(images: Vec<PathBuf>, out_cbz: PathBuf) -> Result<PathBuf> {
    tokio::task::spawn_blocking(move || -> Result<PathBuf> {
        if let Some(parent) = out_cbz.parent() {
            fs::create_dir_all(parent)?;
        }
        let file = File::create(&out_cbz)?;
        let mut zip = zip::ZipWriter::new(file);
        let opts =
            SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated);

        for (idx, img_path) in images.iter().enumerate() {
            let ext = img_path
                .extension()
                .and_then(|e| e.to_str())
                .unwrap_or("jpg");
            let entry_name = format!("{:04}.{ext}", idx + 1);
            zip.start_file(entry_name, opts)?;
            let data = fs::read(img_path)?;
            zip.write_all(&data)?;
        }
        zip.finish()?;
        Ok(out_cbz)
    })
    .await?
}

/// Renders `.pdf` pages to sorted JPEG files via `pdftoppm` (`poppler-utils`).
pub async fn pdf_to_images(pdf_path: &Path, out_dir: &Path) -> Result<Vec<PathBuf>> {
    tokio::fs::create_dir_all(out_dir).await?;
    let prefix = out_dir.join("page");
    let output = Command::new("pdftoppm")
        .arg("-jpeg")
        .arg("-r")
        .arg("150")
        .arg(pdf_path)
        .arg(&prefix)
        .kill_on_drop(true)
        .output()
        .await
        .context("Failed to execute pdftoppm")?;
    if !output.status.success() {
        bail!(
            "pdftoppm exited with {}: {}",
            output.status,
            String::from_utf8_lossy(&output.stderr)
        );
    }
    collect_files_sorted(out_dir)
}

/// Removes 1-based (or negative from end) pages from a `.pdf` using `qpdf`.
pub async fn pdf_remove_pages(pdf_path: &Path, out_pdf: &Path, remove_spec: &str) -> Result<bool> {
    let info_out = Command::new("qpdf")
        .arg("--show-npages")
        .arg(pdf_path)
        .kill_on_drop(true)
        .output()
        .await
        .context("Failed to execute qpdf --show-npages")?;
    if !info_out.status.success() {
        return Ok(false);
    }
    let total_pages: isize = String::from_utf8_lossy(&info_out.stdout)
        .trim()
        .parse()
        .unwrap_or(0);
    if total_pages <= 1 {
        return Ok(false);
    }
    let mut remove_set = std::collections::HashSet::new();
    for tok in remove_spec.split([',', ' ']).filter(|s| !s.is_empty()) {
        if let Ok(n) = tok.parse::<isize>() {
            let page = if n < 0 { total_pages + 1 + n } else { n };
            if page >= 1 && page <= total_pages {
                remove_set.insert(page);
            }
        }
    }
    if remove_set.is_empty() || remove_set.len() as isize >= total_pages {
        return Ok(false);
    }
    let keep_pages: Vec<String> = (1..=total_pages)
        .filter(|p| !remove_set.contains(p))
        .map(|p| p.to_string())
        .collect();
    let pages_arg = keep_pages.join(",");

    let out = Command::new("qpdf")
        .arg(pdf_path)
        .arg("--pages")
        .arg(".")
        .arg(&pages_arg)
        .arg("--")
        .arg(out_pdf)
        .kill_on_drop(true)
        .output()
        .await
        .context("Failed to execute qpdf page filter")?;
    Ok(out.status.success() && out_pdf.exists())
}

/// Normalizes/resizes thumbnail images to JPEG (`max_dim` px) using pure-Rust `image` crate.
pub fn normalize_thumbnail_jpeg(input: &Path, output: &Path, max_dim: u32) -> Result<()> {
    let img = image::open(input).context("Failed to decode thumbnail image")?;
    let resized = img.thumbnail(max_dim, max_dim);
    resized
        .to_rgb8()
        .save_with_format(output, ImageFormat::Jpeg)
        .context("Failed to write JPEG thumbnail")?;
    Ok(())
}

fn collect_files_sorted(dir: &Path) -> Result<Vec<PathBuf>> {
    let mut files = Vec::new();
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let p = entry.path();
        if p.is_dir() {
            files.extend(collect_files_sorted(&p)?);
        } else {
            files.push(p);
        }
    }
    files.sort();
    Ok(files)
}

#[cfg(test)]
mod tests {
    use super::*;
    use uuid::Uuid;

    #[tokio::test]
    async fn packs_and_safely_extracts_cbz_archive() {
        let dir =
            std::env::temp_dir().join(format!("autorename_rs_cbz_{}", Uuid::new_v4().simple()));
        let src_dir = dir.join("src");
        let out_dir = dir.join("out");
        tokio::fs::create_dir_all(&src_dir).await.unwrap();

        let p1 = src_dir.join("page1.jpg");
        let p2 = src_dir.join("page2.png");
        let img = image::RgbImage::from_fn(32, 32, |x, y| {
            image::Rgb([(x * 8) as u8, (y * 8) as u8, 128])
        });
        img.save_with_format(&p1, ImageFormat::Jpeg).unwrap();
        img.save_with_format(&p2, ImageFormat::Png).unwrap();

        let thumb = dir.join("thumb.jpg");
        normalize_thumbnail_jpeg(&p2, &thumb, 16).unwrap();
        assert!(thumb.exists());

        let cbz = dir.join("chapter.cbz");
        pack_images_to_cbz(vec![p1, p2], cbz.clone()).await.unwrap();
        let extracted = extract_archive_safe(&cbz, &out_dir).await.unwrap();
        assert_eq!(extracted.len(), 2);

        let _ = tokio::fs::remove_dir_all(&dir).await;
    }
}
